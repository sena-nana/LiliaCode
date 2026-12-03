use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use lilia_harness::LiliaMode;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, button, dynamic, each_virtual, signal, status_badge,
    text, text_input, when, widget,
};
use nana_ui::runtime::{
    ActionId, ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, Card, ControlSize,
    CursorSpec, ElevationRole, FlexDirection, Icon, IconButton, IconGlyph, JustifySpec, LengthSpec,
    LineHeightSpec, MenuItemMark, NativeMarkdown, NodeStyle, OverflowSpec, PointerDragPhase,
    PointerDragged, PointerHoverChanged, PopoverPlacement, SemanticColorRole, Stack, StatusTone,
    Text, TextArea, TextChanged, TextHorizontalAlignment, TextInput, TextSubmitted, WhiteSpaceSpec,
};
use nana_ui::theme::{RadiusTier, TextWeight, TypeRole, space};
use nana_ui::{ButtonKind, CardKind, UI_METRICS};

use crate::actions::{ACTION_MODE_CODE, ACTION_NEW_TASK, action_id_for_mode};
use crate::composer::{
    active_mention_query, format_attachment_size, match_workspace_mentions, matching_slash_commands,
};
use crate::panels::{
    CHAT_CONTENT_MAX_WIDTH, build_composer_status_bar, build_plugins_view, build_right_rail,
    build_settings_view, build_timeline_row, composer_card, composer_send_button,
    flatten_composer_textarea, vertical_fill_scroll,
};
use crate::store::{
    ApprovalRowStoreFields, ComposerAttachmentRowStoreFields, SettingsSection, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab, mode_label_zh,
};
use crate::timeline::TimelineEntryRow;
use crate::view::{DesktopMessage, INSPECTOR_MAX_WIDTH_PX, INSPECTOR_MIN_WIDTH_PX};

pub fn build_center_stage(store: Store<WorkbenchStore>) -> impl IntoView {
    dynamic(
        move || match store.active_tab().get() {
            WorkbenchTab::Settings => 1u8,
            WorkbenchTab::Plugins => 2u8,
            _ => 0u8,
        },
        move |page| match page {
            1 => build_settings_view(store).into_any(),
            2 => build_plugins_view(store).into_any(),
            _ => widget(
                Stack::fill_row(0.0)
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0)),
            )
            .children((
                build_conversation_canvas(store),
                when(
                    move || store.inspector_visible().get(),
                    move || {
                        widget(
                            Stack::row(0.0)
                                .align(AlignSpec::Stretch)
                                .height(LengthSpec::Fill)
                                .shrink(0.0)
                                .min_height(LengthSpec::Px(0.0)),
                        )
                        .children((
                            build_inspector_resize_handle(store),
                            build_right_rail(store),
                        ))
                    },
                ),
            ))
            .into_any(),
        },
    )
    .grow()
}

fn build_inspector_resize_handle(store: Store<WorkbenchStore>) -> impl IntoView {
    let hovered = signal(false);
    let dragging = signal(false);
    let drag_start_width = Arc::new(Mutex::new(store.inspector_width_px().get_untracked() as f32));

    let grip_bar = widget(
        Stack::column(0.0)
            .width(LengthSpec::Px(2.0))
            .height(LengthSpec::Px(48.0))
            .radius_px(1.0)
            .surface(SemanticColorRole::BorderSoft),
    )
    .bind(move |bar| {
        let active = hovered.get() || dragging.get();
        let role = if active {
            SemanticColorRole::Accent
        } else {
            SemanticColorRole::BorderSoft
        };
        *bar = bar.clone().surface(role);
    });

    widget(
        Stack::fill_column(0.0)
            .align(AlignSpec::Center)
            .justify(JustifySpec::Center)
            .width(LengthSpec::Px(10.0))
            .shrink(0.0)
            .min_height(LengthSpec::Px(0.0))
            .hittable()
            .with_layout(|layout| {
                layout.cursor = Some(CursorSpec::EwResize);
            }),
    )
    .children(grip_bar)
    .on(move |event: &PointerHoverChanged| {
        hovered.set_if_changed(event.hovered);
    })
    .on_cx(move |_, drag: &PointerDragged, cx| match drag.phase {
        PointerDragPhase::Started => {
            dragging.set_if_changed(true);
            if let Ok(mut start) = drag_start_width.lock() {
                *start = store.inspector_width_px().get_untracked() as f32;
            }
        }
        PointerDragPhase::Moved => {
            if let Ok(start) = drag_start_width.lock() {
                let next = (*start - drag.dx).clamp(INSPECTOR_MIN_WIDTH_PX, INSPECTOR_MAX_WIDTH_PX);
                cx.dispatch_program_all(DesktopMessage::ResizeInspector(next));
            }
        }
        PointerDragPhase::Ended => {
            dragging.set_if_changed(false);
        }
        PointerDragPhase::Cancelled => {
            dragging.set_if_changed(false);
            if let Ok(start) = drag_start_width.lock() {
                cx.dispatch_program_all(DesktopMessage::ResizeInspector(*start));
            }
        }
    })
}

fn build_conversation_canvas(store: Store<WorkbenchStore>) -> impl IntoView {
    let body = dynamic(
        move || {
            let active_generating = store.is_generating().get()
                && store.generating_task_id().get() == store.active_task_id().get();
            store.timeline_entries().is_empty() && !active_generating
        },
        move |is_empty| {
            if *is_empty {
                widget(
                    Stack::fill_column(space::PAGE_TIGHT)
                        .align(AlignSpec::Center)
                        .justify(JustifySpec::Center)
                        .width(LengthSpec::Percent(100.0))
                        .max_width(CHAT_CONTENT_MAX_WIDTH)
                        .min_width(LengthSpec::Px(0.0))
                        .with_layout(|layout| {
                            layout.margin_left = Some(LengthSpec::Auto);
                            layout.margin_right = Some(LengthSpec::Auto);
                        }),
                )
                .children((
                    build_welcome_header(store),
                    build_approval_section(store),
                    build_plan_review_section(store),
                    build_ask_user_section(store),
                    build_composer_block(store),
                    build_starter_card_group(store),
                ))
                .into_any()
            } else {
                widget(
                    Stack::fill_column(space::XL)
                        .width(LengthSpec::Percent(100.0))
                        .max_width(CHAT_CONTENT_MAX_WIDTH)
                        .min_width(LengthSpec::Px(0.0))
                        .with_layout(|layout| {
                            layout.margin_left = Some(LengthSpec::Auto);
                            layout.margin_right = Some(LengthSpec::Auto);
                        }),
                )
                .children((
                    build_message_timeline(store),
                    build_live_streaming_row(store),
                    build_approval_section(store),
                    build_plan_review_section(store),
                    build_ask_user_section(store),
                    build_composer_block(store),
                ))
                .into_any()
            }
        },
    )
    .grow();

    widget(
        Stack::fill_column(0.0)
            .grow(1.0)
            .shrink(1.0)
            .padding_xy(24.0, 20.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(body)
}

fn conversation_headline() -> Text {
    let mut text = Text::new("今天想推进什么任务？").color(SemanticColorRole::Text);
    let layout = Arc::make_mut(&mut text.style.layout);
    layout.font_size = Some(26.0);
    layout.font_weight = Some(500);
    layout.line_height = Some(LineHeightSpec::Relative(1.25));
    layout.width = Some(LengthSpec::Percent(100.0));
    layout.max_width = Some(LengthSpec::Px(680.0));
    text.style.text_horizontal_alignment = TextHorizontalAlignment::Center;
    text
}

fn build_welcome_header(store: Store<WorkbenchStore>) -> impl IntoView {
    let brand_badge = widget(
        Stack::column(0.0)
            .align(AlignSpec::Center)
            .justify(JustifySpec::Center)
            .width(LengthSpec::Px(36.0))
            .height(LengthSpec::Px(36.0))
            .surface(SemanticColorRole::AccentSoft)
            .border(SemanticColorRole::BorderSoft, 1.0)
            .radius(RadiusTier::Md),
    )
    .children(widget(
        IconGlyph::new(tabler::SPARKLES)
            .size(18.0)
            .role(SemanticColorRole::Accent),
    ));

    let subtitle = widget({
        let mut t = Text::new("")
            .role(TypeRole::Hint)
            .color(SemanticColorRole::Muted);
        t.style.text_horizontal_alignment = TextHorizontalAlignment::Center;
        t
    })
    .value(move || {
        let mode = mode_label_zh(&store.active_mode().get());
        if let Some(project) = active_project_name(store) {
            format!("{mode}模式 · 当前项目 {project}")
        } else {
            format!("{mode}模式 · 输入任务或从下方卡片快速开始")
        }
    });

    widget(
        Stack::column(space::XS)
            .align(AlignSpec::Center)
            .width(LengthSpec::Percent(100.0))
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((brand_badge, widget(conversation_headline()), subtitle))
}

fn starter_card_frame() -> Card {
    let mut card = Card::new().kind(CardKind::Surface).padding(0.0);
    card.style.background = Some(SemanticColorRole::Surface);
    card.style.border = Some(SemanticColorRole::BorderSoft);
    let layout = Arc::make_mut(&mut card.style.layout);
    layout.direction = Some(FlexDirection::Column);
    layout.align_items = AlignSpec::Stretch;
    layout.flex_grow = Some(1.0);
    layout.flex_shrink = Some(1.0);
    layout.flex_basis = Some(LengthSpec::Px(0.0));
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.border_width = Some(1.0);
    layout.border_radius = Some(UI_METRICS.radius_lg);
    card
}

fn starter_card_button() -> Button {
    let mut button = Button::new("")
        .kind(ButtonKind::Ghost)
        .content_align(TextHorizontalAlignment::Start);
    button.style.control_height = None;
    button.style.control_padding_x = None;
    let layout = Arc::make_mut(&mut button.style.layout);
    layout.border_width = Some(0.0);
    layout.direction = Some(FlexDirection::Column);
    layout.width = Some(LengthSpec::Percent(100.0));
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.flex_grow = Some(1.0);
    layout.align_items = AlignSpec::Stretch;
    layout.justify_content = JustifySpec::Start;
    layout.padding_left = Some(LengthSpec::Px(space::XXXL));
    layout.padding_right = Some(LengthSpec::Px(space::XXXL));
    layout.padding_top = Some(LengthSpec::Px(space::XXL));
    layout.padding_bottom = Some(LengthSpec::Px(space::XXL));
    layout.gap = Some(LengthSpec::Px(space::SM));
    layout.border_radius = Some(UI_METRICS.radius_lg);
    layout.white_space = WhiteSpaceSpec::Normal;
    button
}

fn starter_card(
    icon_fn: impl Fn() -> (Icon, SemanticColorRole) + Send + Sync + 'static,
    title_fn: impl Fn() -> String + Send + Sync + 'static,
    hint_fn: impl Fn() -> String + Send + Sync + 'static,
    make_msg: impl Fn() -> DesktopMessage + Send + Sync + 'static,
) -> impl IntoView {
    let title_for_name = Arc::new(title_fn);
    let title_for_text = Arc::clone(&title_for_name);

    let icon_badge = widget(
        Stack::column(0.0)
            .align(AlignSpec::Center)
            .justify(JustifySpec::Center)
            .width(LengthSpec::Px(28.0))
            .height(LengthSpec::Px(28.0))
            .surface(SemanticColorRole::Subtle)
            .border(SemanticColorRole::BorderSoft, 1.0)
            .radius(RadiusTier::Sm),
    )
    .children(
        widget(IconGlyph::new(tabler::FOLDER_OPEN).size(15.0)).bind(move |glyph| {
            let (icon, role) = icon_fn();
            glyph.icon = icon;
            glyph.style.foreground = Some(role);
        }),
    );

    let top_row = widget(
        Stack::bar(space::XS)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        icon_badge,
        widget(Stack::spacer()),
        widget(
            IconGlyph::new(tabler::CHEVRON_RIGHT)
                .size(14.0)
                .role(SemanticColorRole::Faint),
        ),
    ));

    let title_view = widget(
        Text::new("")
            .role(TypeRole::Body)
            .weight(TextWeight::Semibold)
            .color(SemanticColorRole::Text),
    )
    .value(move || title_for_text());

    let hint_view = widget({
        let mut hint = Text::new("")
            .role(TypeRole::Hint)
            .color(SemanticColorRole::Muted);
        let layout = Arc::make_mut(&mut hint.style.layout);
        layout.width = Some(LengthSpec::Percent(100.0));
        layout.min_width = Some(LengthSpec::Px(0.0));
        hint
    })
    .value(hint_fn);

    let content = widget(
        Stack::column(space::XS)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((top_row, title_view, hint_view));

    widget(starter_card_frame()).children(
        widget(starter_card_button())
            .bind(move |button| {
                button.accessible_name = title_for_name();
            })
            .children(content)
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(make_msg());
            }),
    )
}

fn build_starter_card_group(store: Store<WorkbenchStore>) -> impl IntoView {
    let open_project_card = starter_card(
        || (tabler::FOLDER_OPEN, SemanticColorRole::Muted),
        || String::from("打开本地项目"),
        || String::from("选择或切换本地代码仓库"),
        || DesktopMessage::PickProjectFolder,
    );

    let code_mode_card = starter_card(
        move || {
            let role = if store.active_mode().get() == LiliaMode::Code.as_str() {
                SemanticColorRole::Accent
            } else {
                SemanticColorRole::Muted
            };
            (tabler::CODE, role)
        },
        move || {
            if store.active_mode().get() == LiliaMode::Code.as_str() {
                String::from("代码模式已启用")
            } else {
                String::from("切换代码模式")
            }
        },
        move || {
            if store.active_mode().get() == LiliaMode::Code.as_str() {
                String::from("编码、Git 差异与终端工具已就绪")
            } else {
                String::from("启用编码、Git 差异与终端工具")
            }
        },
        || DesktopMessage::DispatchAction(ActionId::new(ACTION_MODE_CODE)),
    );

    let provider_or_new_task_card = starter_card(
        move || {
            if store.provider_ready().get() {
                (tabler::MESSAGE_PLUS, SemanticColorRole::Muted)
            } else {
                (tabler::KEY, SemanticColorRole::Warning)
            }
        },
        move || {
            if store.provider_ready().get() {
                String::from("新建会话")
            } else {
                String::from("配置模型服务")
            }
        },
        move || {
            if store.provider_ready().get() {
                String::from("在当前工作区开启新对话任务")
            } else {
                String::from("添加 OpenAI / Anthropic / DeepSeek 接口")
            }
        },
        move || {
            if store.provider_ready().get_untracked() {
                DesktopMessage::DispatchAction(ActionId::new(ACTION_NEW_TASK))
            } else {
                DesktopMessage::SelectSettingsSection(SettingsSection::Providers)
            }
        },
    );

    let cards_row = widget(
        Stack::row(space::XL)
            .align(AlignSpec::Stretch)
            .width(LengthSpec::Percent(100.0))
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((open_project_card, code_mode_card, provider_or_new_task_card));

    let caption = widget(
        Text::new("快速开始")
            .role(TypeRole::Hint)
            .weight(TextWeight::Medium)
            .color(SemanticColorRole::Muted),
    );

    widget(
        Stack::column(space::MD)
            .width(LengthSpec::Percent(100.0))
            .max_width(CHAT_CONTENT_MAX_WIDTH)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((caption, cards_row))
}

fn timeline_entry_key(row: &TimelineEntryRow) -> (String, u64) {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    row.role_kind.hash(&mut hasher);
    row.step_kind.hash(&mut hasher);
    row.tone.hash(&mut hasher);
    row.title.hash(&mut hasher);
    row.detail.hash(&mut hasher);
    row.markdown.hash(&mut hasher);
    row.expanded.hash(&mut hasher);
    row.can_expand.hash(&mut hasher);
    row.can_retry.hash(&mut hasher);
    row.can_copy.hash(&mut hasher);
    row.can_branch.hash(&mut hasher);
    row.user_turn_index.hash(&mut hasher);
    (row.id.clone(), hasher.finish())
}

fn build_live_streaming_row(store: Store<WorkbenchStore>) -> impl IntoView {
    when(
        move || {
            store.is_generating().get()
                && store.generating_task_id().get() == store.active_task_id().get()
        },
        move || {
            let icon_disc = widget(
                Stack::row(0.0)
                    .align(AlignSpec::Center)
                    .justify(JustifySpec::Center)
                    .width(LengthSpec::Px(22.0))
                    .height(LengthSpec::Px(22.0))
                    .shrink(0.0)
                    .surface(SemanticColorRole::Background)
                    .radius_px(11.0),
            )
            .children(widget(
                IconGlyph::new(tabler::SPARKLES)
                    .size(14.0)
                    .role(SemanticColorRole::Accent),
            ));

            let rail = widget(
                Stack::column(0.0)
                    .align(AlignSpec::Center)
                    .width(LengthSpec::Px(28.0))
                    .shrink(0.0),
            )
            .children(icon_disc);

            let status_line = when(
                move || {
                    store.streaming_reply_text().get().trim().is_empty()
                        && !store.streaming_status_label().get().trim().is_empty()
                },
                move || {
                    text(move || store.streaming_status_label().get())
                        .foreground(Some(SemanticColorRole::Muted))
                },
            );

            let reasoning_block = when(
                move || !store.streaming_reasoning_text().get().trim().is_empty(),
                move || {
                    widget(
                        Stack::column(space::XXS)
                            .padding_xy(space::LG, space::MD)
                            .surface(SemanticColorRole::Subtle)
                            .border(SemanticColorRole::BorderSoft, 1.0)
                            .radius(RadiusTier::Sm)
                            .width(LengthSpec::Fill)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Text::new("思考过程")
                                .role(TypeRole::Hint)
                                .weight(TextWeight::Semibold)
                                .color(SemanticColorRole::Muted),
                        ),
                        widget({
                            let mut t = Text::new("")
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Muted);
                            let layout = Arc::make_mut(&mut t.style.layout);
                            layout.width = Some(LengthSpec::Fill);
                            layout.white_space = WhiteSpaceSpec::Normal;
                            t
                        })
                        .value(move || store.streaming_reasoning_text().get()),
                    ))
                },
            );

            let reply_text = when(
                move || !store.streaming_reply_text().get().is_empty(),
                move || {
                    dynamic(
                        move || store.streaming_reply_text().get(),
                        move |source| {
                            let mut style = NodeStyle::default();
                            {
                                let layout = Arc::make_mut(&mut style.layout);
                                layout.width = Some(LengthSpec::Fill);
                                layout.min_width = Some(LengthSpec::Px(0.0));
                            }
                            widget(NativeMarkdown::parse(source).style(style))
                        },
                    )
                },
            );

            let body = widget(
                Stack::column(space::XS)
                    .grow(1.0)
                    .shrink(1.0)
                    .width(LengthSpec::Px(0.0))
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((status_line, reasoning_block, reply_text));

            widget(
                Stack::row(0.0)
                    .align(AlignSpec::Start)
                    .width(LengthSpec::Fill)
                    .padding_xy(0.0, space::SM)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((rail, body))
        },
    )
}

fn build_message_timeline(store: Store<WorkbenchStore>) -> impl IntoView {
    each_virtual(
        store.timeline_entries(),
        timeline_entry_key,
        64.0,
        build_timeline_row,
    )
    .measured()
    .gap(0.0)
    .scroll_view(vertical_fill_scroll("对话时间线"))
    .grow()
}

fn pending_approval_card() -> Card {
    let mut card = Card::new()
        .kind(CardKind::Outlined)
        .padding_xy(space::XXXL, space::XXL);
    card.style.background = Some(SemanticColorRole::Surface);
    card.style.border = Some(SemanticColorRole::BorderSoft);
    card.style.set_elevation(Some(ElevationRole::Surface));
    let layout = Arc::make_mut(&mut card.style.layout);
    layout.direction = Some(FlexDirection::Column);
    layout.width = Some(LengthSpec::Percent(100.0));
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.gap = Some(LengthSpec::Px(space::LG));
    layout.align_items = AlignSpec::Stretch;
    layout.border_width = Some(1.0);
    layout.border_radius = Some(UI_METRICS.radius_lg);
    card
}

fn build_approval_section(store: Store<WorkbenchStore>) -> impl IntoView {
    when(
        move || !store.approvals().is_empty(),
        move || {
            widget(Stack::column(space::MD).min_width(LengthSpec::Px(0.0))).children((
                widget(
                    Text::new("待确认操作")
                        .role(TypeRole::Hint)
                        .weight(TextWeight::Semibold)
                        .color(SemanticColorRole::Warning),
                ),
                store
                    .approvals()
                    .keyed(|item| item.action_id.clone())
                    .each(|item| {
                        let session_id = item.session_id().get_untracked();
                        let turn_id = item.turn_id().get_untracked();
                        let action_id = item.action_id().get_untracked();
                        let version = item.version().get_untracked();

                        let approve_session = session_id.clone();
                        let approve_turn = turn_id.clone();
                        let approve_action = action_id.clone();

                        widget(pending_approval_card()).children((
                            widget(Stack::bar(space::XS)).children((
                                text(move || format!("操作: {}", item.tool().get()))
                                    .foreground(Some(SemanticColorRole::Text)),
                                widget(Stack::spacer()),
                                status_badge("等待批准")
                                    .tone(StatusTone::Warning)
                                    .compact(true),
                            )),
                            text(item.summary()).foreground(Some(SemanticColorRole::Muted)),
                            widget(Stack::bar(space::SM).wrap(true).justify(JustifySpec::End))
                                .children((
                                    button("拒绝").kind(ButtonKind::Subtle).on_cx(
                                        move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(
                                                DesktopMessage::ResolveApproval {
                                                    session_id: session_id.clone(),
                                                    turn_id: turn_id.clone(),
                                                    action_id: action_id.clone(),
                                                    version,
                                                    approved: false,
                                                },
                                            );
                                        },
                                    ),
                                    button("批准").kind(ButtonKind::Primary).on_cx(
                                        move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(
                                                DesktopMessage::ResolveApproval {
                                                    session_id: approve_session.clone(),
                                                    turn_id: approve_turn.clone(),
                                                    action_id: approve_action.clone(),
                                                    version,
                                                    approved: true,
                                                },
                                            );
                                        },
                                    ),
                                )),
                        ))
                    })
                    .gap(space::MD),
            ))
        },
    )
}

fn build_plan_review_section(store: Store<WorkbenchStore>) -> impl IntoView {
    when(
        move || !store.pending_plan_reviews().is_empty(),
        move || {
            dynamic(
                move || store.pending_plan_reviews().get(),
                move |plans| {
                    widget(Stack::column(space::MD).min_width(LengthSpec::Px(0.0))).with(|col| {
                        for plan in plans {
                            let approve_id = plan.interaction_id.clone();
                            let revise_id = plan.interaction_id.clone();
                            let cancel_id = plan.interaction_id.clone();

                            let header = widget(
                                Stack::bar(space::XS)
                                    .align(AlignSpec::Center)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
                                widget(
                                    IconGlyph::new(tabler::LIST_NUMBERS)
                                        .size(16.0)
                                        .role(SemanticColorRole::Accent),
                                ),
                                widget(
                                    Text::new(plan.title.clone())
                                        .role(TypeRole::Body)
                                        .weight(TextWeight::Semibold)
                                        .color(SemanticColorRole::Text),
                                ),
                                widget(Stack::spacer()),
                                status_badge("待确认计划")
                                    .tone(StatusTone::Warning)
                                    .compact(true),
                            ));

                            let summary_view = (!plan.summary.trim().is_empty()).then(|| {
                                widget(
                                    Text::new(plan.summary.clone())
                                        .role(TypeRole::Hint)
                                        .color(SemanticColorRole::Muted),
                                )
                            });

                            let steps_view = (!plan.steps.is_empty()).then(|| {
                                widget(
                                    Stack::column(space::XS)
                                        .padding_xy(space::LG, space::MD)
                                        .surface(SemanticColorRole::Subtle)
                                        .border(SemanticColorRole::BorderSoft, 1.0)
                                        .radius(RadiusTier::Sm)
                                        .min_width(LengthSpec::Px(0.0)),
                                )
                                .with(|step_col| {
                                    for (idx, step) in plan.steps.iter().enumerate() {
                                        let line = if step.detail.trim().is_empty() {
                                            format!("{}. {}", idx + 1, step.title)
                                        } else {
                                            format!("{}. {} — {}", idx + 1, step.title, step.detail)
                                        };
                                        step_col.add(widget(
                                            Text::new(line)
                                                .role(TypeRole::Hint)
                                                .color(SemanticColorRole::Text),
                                        ));
                                    }
                                })
                            });

                            let plan_md_view = (!plan.plan_markdown.trim().is_empty()).then(|| {
                                let mut md_style = NodeStyle::default();
                                {
                                    let layout = Arc::make_mut(&mut md_style.layout);
                                    layout.width = Some(LengthSpec::Fill);
                                    layout.min_width = Some(LengthSpec::Px(0.0));
                                }
                                widget(
                                    Stack::column(0.0)
                                        .width(LengthSpec::Fill)
                                        .min_width(LengthSpec::Px(0.0))
                                        .with_layout(|layout| {
                                            layout.max_height = Some(LengthSpec::Px(180.0));
                                            layout.overflow_y = OverflowSpec::Hidden;
                                        }),
                                )
                                .children(widget(
                                    NativeMarkdown::parse(&plan.plan_markdown).style(md_style),
                                ))
                            });

                            let risks_view = (!plan.risks.is_empty()).then(|| {
                                widget(Stack::column(space::XXS).min_width(LengthSpec::Px(0.0)))
                                    .with(|risk_col| {
                                        risk_col.add(widget(
                                            Text::new("注意事项与风险")
                                                .role(TypeRole::Hint)
                                                .weight(TextWeight::Semibold)
                                                .color(SemanticColorRole::Warning),
                                        ));
                                        for risk in &plan.risks {
                                            risk_col.add(widget(
                                                Text::new(format!("• {risk}"))
                                                    .role(TypeRole::Hint)
                                                    .color(SemanticColorRole::Muted),
                                            ));
                                        }
                                    })
                            });

                            let feedback_input = text_input()
                                .placeholder("如需调整计划，请输入修改意见...")
                                .model(store.plan_revision_feedback());

                            let actions = widget(
                                Stack::bar(space::SM)
                                    .wrap(true)
                                    .justify(JustifySpec::End)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
                                button("取消").kind(ButtonKind::Text).on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            DesktopMessage::CancelInteraction {
                                                interaction_id: cancel_id.clone(),
                                            },
                                        );
                                    },
                                ),
                                button("提交修改意见")
                                    .kind(ButtonKind::Subtle)
                                    .disabled(move || {
                                        store.plan_revision_feedback().get().trim().is_empty()
                                    })
                                    .on_cx(move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::RevisePlan {
                                            interaction_id: revise_id.clone(),
                                        });
                                    }),
                                button("批准并执行").kind(ButtonKind::Primary).on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::ApprovePlan {
                                            interaction_id: approve_id.clone(),
                                        });
                                    },
                                ),
                            ));

                            col.add(widget(pending_approval_card()).children((
                                header,
                                summary_view,
                                steps_view,
                                plan_md_view,
                                risks_view,
                                feedback_input,
                                actions,
                            )));
                        }
                    })
                },
            )
        },
    )
}

fn build_ask_user_section(store: Store<WorkbenchStore>) -> impl IntoView {
    when(
        move || !store.pending_ask_users().is_empty(),
        move || {
            dynamic(
                move || {
                    (
                        store.pending_ask_users().get(),
                        store.ask_user_selected().get(),
                    )
                },
                move |(forms, selected)| {
                    widget(Stack::column(space::MD).min_width(LengthSpec::Px(0.0))).with(|col| {
                        for form in forms {
                            let submit_id = form.interaction_id.clone();
                            let cancel_id = form.interaction_id.clone();

                            let header = widget(
                                Stack::bar(space::XS)
                                    .align(AlignSpec::Center)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
                                widget(
                                    IconGlyph::new(tabler::HELP_CIRCLE)
                                        .size(16.0)
                                        .role(SemanticColorRole::Accent),
                                ),
                                widget(
                                    Text::new(if form.prompt.trim().is_empty() {
                                        String::from("需要你的确认")
                                    } else {
                                        form.prompt.clone()
                                    })
                                    .role(TypeRole::Body)
                                    .weight(TextWeight::Semibold)
                                    .color(SemanticColorRole::Text),
                                ),
                                widget(Stack::spacer()),
                                status_badge("等待回答")
                                    .tone(StatusTone::Info)
                                    .compact(true),
                            ));

                            let questions_col =
                                widget(Stack::column(space::MD).min_width(LengthSpec::Px(0.0)))
                                    .with(|qcol| {
                                        for q in &form.questions {
                                            let q_label = widget(
                                                Text::new(if q.multi_select {
                                                    format!("{}（可多选）", q.question)
                                                } else {
                                                    q.question.clone()
                                                })
                                                .role(TypeRole::Body)
                                                .color(SemanticColorRole::Text),
                                            );
                                            let opts_row = (!q.options.is_empty()).then(|| {
                                                widget(
                                                    Stack::row(space::XS)
                                                        .wrap(true)
                                                        .min_width(LengthSpec::Px(0.0)),
                                                )
                                                .with(|orow| {
                                                    for opt in &q.options {
                                                        let key = format!(
                                                            "{}::{}::{}",
                                                            form.interaction_id, q.id, opt.value
                                                        );
                                                        let is_chosen =
                                                            selected.iter().any(|s| s == &key);
                                                        let inter_id = form.interaction_id.clone();
                                                        let q_id = q.id.clone();
                                                        let opt_val = opt.value.clone();
                                                        let multi = q.multi_select;
                                                        let label =
                                                            if opt.description.trim().is_empty() {
                                                                opt.label.clone()
                                                            } else {
                                                                format!(
                                                                    "{} · {}",
                                                                    opt.label, opt.description
                                                                )
                                                            };
                                                        orow.add(
                                                            widget(
                                                                Button::new(label)
                                                                    .kind(if is_chosen {
                                                                        ButtonKind::Selected
                                                                    } else {
                                                                        ButtonKind::Subtle
                                                                    })
                                                                    .size(ControlSize::Small),
                                                            )
                                                            .on_cx(move |_, _: &Activate, cx| {
                                                                cx.dispatch_program_all(
                                                            DesktopMessage::ToggleAskUserOption {
                                                                interaction_id: inter_id.clone(),
                                                                question_id: q_id.clone(),
                                                                value: opt_val.clone(),
                                                                multi_select: multi,
                                                            },
                                                        );
                                                            }),
                                                        );
                                                    }
                                                })
                                            });
                                            let free_text_key =
                                                format!("{}::{}", form.interaction_id, q.id);
                                            let q_free_input = q.allow_free_text.then(|| {
                                                let initial_val = store
                                                    .ask_user_free_texts()
                                                    .get_untracked()
                                                    .get(&free_text_key)
                                                    .cloned()
                                                    .unwrap_or_default();
                                                let free_key = free_text_key.clone();
                                                widget(TextInput::new(initial_val))
                                                    .placeholder("输入补充说明或自定义回答...")
                                                    .on_cx(move |_, ev: &TextChanged, cx| {
                                                        cx.dispatch_program_all(
                                                            DesktopMessage::SetAskUserFreeText {
                                                                key: free_key.clone(),
                                                                value: ev.value.to_string(),
                                                            },
                                                        );
                                                    })
                                            });
                                            qcol.add(
                                                widget(
                                                    Stack::column(space::XS)
                                                        .min_width(LengthSpec::Px(0.0)),
                                                )
                                                .children((q_label, opts_row, q_free_input)),
                                            );
                                        }
                                    });

                            let actions = widget(
                                Stack::bar(space::SM)
                                    .wrap(true)
                                    .justify(JustifySpec::End)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
                                button("取消").kind(ButtonKind::Text).on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            DesktopMessage::CancelInteraction {
                                                interaction_id: cancel_id.clone(),
                                            },
                                        );
                                    },
                                ),
                                button("提交回答").kind(ButtonKind::Primary).on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::SubmitAskUser {
                                            interaction_id: submit_id.clone(),
                                        });
                                    },
                                ),
                            ));

                            col.add(widget(pending_approval_card()).children((
                                header,
                                questions_col,
                                actions,
                            )));
                        }
                    })
                },
            )
        },
    )
}

fn active_project_name(store: Store<WorkbenchStore>) -> Option<String> {
    let project_id = store.active_project_id().get();
    if project_id.is_empty() {
        return None;
    }
    store
        .projects()
        .get()
        .into_iter()
        .find(|row| row.id == project_id)
        .map(|row| row.name)
}

fn mode_icon(mode: LiliaMode) -> Icon {
    match mode {
        LiliaMode::Standard => tabler::MESSAGE_CIRCLE,
        LiliaMode::Code => tabler::CODE,
        LiliaMode::Minimal => tabler::BOLT,
        LiliaMode::Creator => tabler::PALETTE,
    }
}

fn mode_hint_zh(mode: LiliaMode) -> &'static str {
    match mode {
        LiliaMode::Standard => "通用问答与任务推进",
        LiliaMode::Code => "代码、Git 差异与终端工具",
        LiliaMode::Minimal => "轻量快速响应",
        LiliaMode::Creator => "创意策划与内容构建",
    }
}

fn model_chip_label(store: Store<WorkbenchStore>) -> String {
    if !store.provider_ready().get() {
        return String::from("配置模型");
    }
    let providers = store.providers().get();
    let model = providers
        .iter()
        .find(|provider| provider.is_default)
        .or_else(|| providers.first())
        .map(|provider| provider.model.trim().to_owned())
        .filter(|model| !model.is_empty());
    model.unwrap_or_else(|| String::from("模型就绪"))
}

fn build_quick_action_menu() -> impl IntoView {
    widget(
        ActionMenu::new()
            .trigger_icon(tabler::PLUS, "快捷操作")
            .bare_trigger(true)
            .compact_trigger(true)
            .placement(PopoverPlacement::Top)
            .width(220.0),
    )
    .children((
        widget(ActionMenuItem::new("打开本地项目").leading(tabler::FOLDER_OPEN)).on_cx(
            |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::PickProjectFolder);
            },
        ),
        widget(ActionMenuItem::new("新建会话").leading(tabler::MESSAGE_PLUS)).on_cx(
            |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::DispatchAction(ActionId::new(
                    ACTION_NEW_TASK,
                )));
            },
        ),
        widget(ActionMenuItem::new("添加文件或图片附件").leading(tabler::PAPERCLIP)).on_cx(
            |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::PickComposerAttachments);
            },
        ),
        widget(ActionMenuItem::new("粘贴剪贴板图片").leading(tabler::CLIPBOARD)).on_cx(
            |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::PasteClipboardAttachments);
            },
        ),
        widget(ActionMenuItem::new("浏览项目文件").leading(tabler::FILES)).on_cx(
            |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::OpenActivityDetail {
                    tab: WorkbenchTab::Files,
                    focus_id: None,
                });
            },
        ),
        widget(ActionMenuItem::new("查看代码变更").leading(tabler::FILE_DIFF)).on_cx(
            |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::OpenActivityDetail {
                    tab: WorkbenchTab::Diff,
                    focus_id: None,
                });
            },
        ),
        widget(ActionMenuItem::new("压缩上下文").leading(tabler::PACKAGE)).on_cx(
            |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::CompactActiveSession);
            },
        ),
        widget(ActionMenuItem::new("分叉会话").leading(tabler::GIT_BRANCH)).on_cx(
            |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::ForkActiveSession);
            },
        ),
    ))
}

fn build_mode_picker_menu(store: Store<WorkbenchStore>) -> impl IntoView {
    widget(
        ActionMenu::new()
            .bare_trigger(true)
            .placement(PopoverPlacement::Top)
            .width(240.0),
    )
    .label(move || Arc::<str>::from(format!("{} ▾", mode_label_zh(&store.active_mode().get()))))
    .with(|menu| {
        for mode in LiliaMode::ALL {
            let action_id = ActionId::new(action_id_for_mode(mode));
            let mode_id = mode.as_str();
            let label = mode_label_zh(mode_id);
            menu.add(
                widget(
                    ActionMenuItem::new(label)
                        .leading(mode_icon(mode))
                        .hint(mode_hint_zh(mode)),
                )
                .bind(move |item| {
                    item.mark = MenuItemMark::Radio(store.active_mode().get() == mode_id);
                })
                .on_cx(move |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::DispatchAction(action_id.clone()));
                }),
            );
        }
    })
}

fn build_model_picker_control(store: Store<WorkbenchStore>) -> impl IntoView {
    dynamic(
        move || store.providers().get(),
        move |providers| {
            if providers.is_empty() {
                widget(
                    Button::new("配置模型")
                        .kind(ButtonKind::Warning)
                        .size(ControlSize::Small)
                        .icon(tabler::KEY),
                )
                .max_width(LengthSpec::Px(180.0))
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::SelectSettingsSection(
                        SettingsSection::Providers,
                    ));
                })
                .into_any()
            } else {
                widget(
                    ActionMenu::new()
                        .bare_trigger(true)
                        .placement(PopoverPlacement::Top)
                        .width(260.0),
                )
                .label(move || Arc::<str>::from(format!("{} ▾", model_chip_label(store))))
                .with(|menu| {
                    for provider in providers {
                        let id = provider.id.clone();
                        let label = format!("{} · {}", provider.label, provider.model);
                        let hint = provider.endpoint.clone();
                        let is_default = provider.is_default;
                        menu.add(
                            widget(ActionMenuItem::new(label).leading(tabler::CPU).hint(hint))
                                .bind(move |item| {
                                    item.mark = MenuItemMark::Radio(is_default);
                                })
                                .on_cx(move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::SetDefaultProvider(
                                        id.clone(),
                                    ));
                                }),
                        );
                    }
                    menu.add(
                        widget(ActionMenuItem::new("管理模型服务...").leading(tabler::SETTINGS))
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::SelectSettingsSection(
                                    SettingsSection::Providers,
                                ));
                            }),
                    );
                })
                .into_any()
            }
        },
    )
}

fn build_composer_attachments_row(store: Store<WorkbenchStore>) -> impl IntoView {
    when(
        move || !store.composer_attachments().is_empty(),
        move || {
            widget(
                Stack::row(space::XS)
                    .wrap(true)
                    .align(AlignSpec::Center)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(
                store
                    .composer_attachments()
                    .keyed(|item| item.id.clone())
                    .each(|item| {
                        let remove_id = item.id().get_untracked();
                        let icon = if item.is_image().get_untracked() {
                            tabler::PHOTO
                        } else {
                            tabler::PAPERCLIP
                        };
                        let label_text = format!(
                            "{} · {}",
                            item.filename().get_untracked(),
                            format_attachment_size(item.size_bytes().get_untracked())
                        );
                        widget(
                            Stack::row(space::XXS)
                                .align(AlignSpec::Center)
                                .padding_xy(space::SM, 3.0)
                                .surface(SemanticColorRole::Subtle)
                                .border(SemanticColorRole::BorderSoft, 1.0)
                                .radius(RadiusTier::Sm)
                                .shrink(0.0),
                        )
                        .children((
                            widget(
                                IconGlyph::new(icon)
                                    .size(13.0)
                                    .role(SemanticColorRole::Accent),
                            ),
                            widget(
                                Text::new(label_text)
                                    .role(TypeRole::Hint)
                                    .color(SemanticColorRole::Text),
                            ),
                            widget(
                                IconButton::new(tabler::X, "移除附件")
                                    .kind(ButtonKind::Text)
                                    .size(ControlSize::Small)
                                    .with_tooltip("移除附件"),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::RemoveComposerAttachment(
                                    remove_id.clone(),
                                ));
                            }),
                        ))
                    }),
            )
        },
    )
}

fn build_composer_autocomplete_popup(store: Store<WorkbenchStore>) -> impl IntoView {
    dynamic(
        move || {
            let dismissed = store.composer_popup_dismissed().get();
            let selected = store.composer_popup_selected().get();
            let draft = store.draft_prompt().get();
            let files = store.workspace_files().get();
            let skills = store.discovered_skills().get();
            (dismissed, selected, draft, files, skills)
        },
        move |(dismissed, selected, draft, files, skills)| {
            if *dismissed {
                return widget(Stack::column(0.0)).into_any();
            }

            // Priority 1: `/` slash command popup at start of composer
            let slash_matches = matching_slash_commands(draft, skills, 8);
            if !slash_matches.is_empty() {
                let selected_idx = (*selected).min(slash_matches.len() - 1);
                let rows =
                    widget(
                        Stack::column(space::XXS)
                            .padding_xy(space::XS, space::XS)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .with(|col| {
                        for (idx, cmd) in slash_matches.into_iter().enumerate() {
                            let is_selected = idx == selected_idx;
                            let exec_cmd = cmd.command.clone();
                            let label = cmd.label.clone();
                            let desc = cmd.description.clone();
                            let cat = cmd.category.clone();

                            let content = widget(
                                Stack::bar(space::SM)
                                    .align(AlignSpec::Center)
                                    .width(LengthSpec::Fill)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
                                widget(
                                    Text::new(label)
                                        .role(TypeRole::Body)
                                        .weight(TextWeight::Semibold)
                                        .color(SemanticColorRole::Accent),
                                ),
                                widget(
                                    Text::new(desc)
                                        .role(TypeRole::Hint)
                                        .color(SemanticColorRole::Muted)
                                        .truncating(),
                                ),
                                widget(Stack::spacer()),
                                status_badge(Arc::<str>::from(cat))
                                    .tone(StatusTone::Neutral)
                                    .compact(true),
                            ));

                            let mut btn = Button::new("")
                                .kind(if is_selected {
                                    ButtonKind::Selected
                                } else {
                                    ButtonKind::Ghost
                                })
                                .content_align(TextHorizontalAlignment::Start);
                            let layout = Arc::make_mut(&mut btn.style.layout);
                            layout.width = Some(LengthSpec::Fill);
                            layout.min_width = Some(LengthSpec::Px(0.0));
                            layout.padding_left = Some(LengthSpec::Px(space::MD));
                            layout.padding_right = Some(LengthSpec::Px(space::MD));
                            layout.padding_top = Some(LengthSpec::Px(space::XS));
                            layout.padding_bottom = Some(LengthSpec::Px(space::XS));

                            col.add(widget(btn).children(content).on_cx(
                                move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::ExecuteSlashCommand(
                                        exec_cmd.clone(),
                                    ));
                                },
                            ));
                        }
                    });

                return widget(
                    Stack::column(0.0)
                        .width(LengthSpec::Percent(100.0))
                        .surface(SemanticColorRole::Surface)
                        .border(SemanticColorRole::Border, 1.0)
                        .radius(RadiusTier::Md)
                        .elevation(ElevationRole::Overlay)
                        .min_width(LengthSpec::Px(0.0))
                        .with_layout(|layout| {
                            layout.max_height = Some(LengthSpec::Px(240.0));
                            layout.overflow_y = OverflowSpec::Hidden;
                        }),
                )
                .children((
                    widget(
                        Stack::bar(space::XS)
                            .padding_xy(space::MD, space::XS)
                            .surface(SemanticColorRole::Subtle)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Text::new("快捷命令")
                                .role(TypeRole::Hint)
                                .weight(TextWeight::Semibold)
                                .color(SemanticColorRole::Muted),
                        ),
                        widget(Stack::spacer()),
                        widget(
                            Text::new("点击执行或按 Enter 发送")
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Faint),
                        ),
                    )),
                    widget(vertical_fill_scroll("斜杠命令列表")).children(rows),
                ))
                .into_any();
            }

            // Priority 2: `@file` fuzzy workspace file autocomplete
            if let Some(mention) = active_mention_query(draft) {
                let candidates = match_workspace_mentions(files, &mention.query, 8);
                if !candidates.is_empty() {
                    let selected_idx = (*selected).min(candidates.len() - 1);
                    let rows = widget(
                        Stack::column(space::XXS)
                            .padding_xy(space::XS, space::XS)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .with(|col| {
                        for (idx, cand) in candidates.into_iter().enumerate() {
                            let is_selected = idx == selected_idx;
                            let target_path = cand.path.clone();
                            let name = cand.name.clone();
                            let parent = cand.parent_path.clone();

                            let content = widget(
                                Stack::bar(space::SM)
                                    .align(AlignSpec::Center)
                                    .width(LengthSpec::Fill)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
                                widget(
                                    IconGlyph::new(tabler::FILE_TEXT)
                                        .size(14.0)
                                        .role(SemanticColorRole::Accent),
                                ),
                                widget(
                                    Text::new(name)
                                        .role(TypeRole::Body)
                                        .weight(TextWeight::Medium)
                                        .color(SemanticColorRole::Text),
                                ),
                                widget(Stack::spacer()),
                                (!parent.is_empty()).then(|| {
                                    widget(
                                        Text::new(parent)
                                            .role(TypeRole::Hint)
                                            .color(SemanticColorRole::Muted)
                                            .truncating(),
                                    )
                                }),
                            ));

                            let mut btn = Button::new("")
                                .kind(if is_selected {
                                    ButtonKind::Selected
                                } else {
                                    ButtonKind::Ghost
                                })
                                .content_align(TextHorizontalAlignment::Start);
                            let layout = Arc::make_mut(&mut btn.style.layout);
                            layout.width = Some(LengthSpec::Fill);
                            layout.min_width = Some(LengthSpec::Px(0.0));
                            layout.padding_left = Some(LengthSpec::Px(space::MD));
                            layout.padding_right = Some(LengthSpec::Px(space::MD));
                            layout.padding_top = Some(LengthSpec::Px(space::XS));
                            layout.padding_bottom = Some(LengthSpec::Px(space::XS));

                            col.add(widget(btn).children(content).on_cx(
                                move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::SelectMentionFile(
                                        target_path.clone(),
                                    ));
                                },
                            ));
                        }
                    });

                    return widget(
                        Stack::column(0.0)
                            .width(LengthSpec::Percent(100.0))
                            .surface(SemanticColorRole::Surface)
                            .border(SemanticColorRole::Border, 1.0)
                            .radius(RadiusTier::Md)
                            .elevation(ElevationRole::Overlay)
                            .min_width(LengthSpec::Px(0.0))
                            .with_layout(|layout| {
                                layout.max_height = Some(LengthSpec::Px(240.0));
                                layout.overflow_y = OverflowSpec::Hidden;
                            }),
                    )
                    .children((
                        widget(
                            Stack::bar(space::XS)
                                .padding_xy(space::MD, space::XS)
                                .surface(SemanticColorRole::Subtle)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            widget(
                                Text::new("引用工作区文件")
                                    .role(TypeRole::Hint)
                                    .weight(TextWeight::Semibold)
                                    .color(SemanticColorRole::Muted),
                            ),
                            widget(Stack::spacer()),
                            widget(
                                Text::new("点击插入文件引用")
                                    .role(TypeRole::Hint)
                                    .color(SemanticColorRole::Faint),
                            ),
                        )),
                        widget(vertical_fill_scroll("文件补全列表")).children(rows),
                    ))
                    .into_any();
                }
            }

            widget(Stack::column(0.0)).into_any()
        },
    )
}

fn build_composer_block(store: Store<WorkbenchStore>) -> impl IntoView {
    let drop_banner = when(
        move || store.file_drag_hovering().get(),
        move || {
            widget(
                Stack::bar(space::XS)
                    .padding_xy(space::MD, space::XS)
                    .surface(SemanticColorRole::AccentSoft)
                    .border(SemanticColorRole::Accent, 1.0)
                    .radius(RadiusTier::Sm)
                    .align(AlignSpec::Center)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    IconGlyph::new(tabler::UPLOAD)
                        .size(14.0)
                        .role(SemanticColorRole::Accent),
                ),
                widget(
                    Text::new("松开鼠标以添加文件或图片附件")
                        .role(TypeRole::Hint)
                        .weight(TextWeight::Medium)
                        .color(SemanticColorRole::Text),
                ),
            ))
        },
    );

    let edit_banner = when(
        move || store.editing_user_turn_index().get().is_some(),
        move || {
            widget(
                Stack::bar(space::XS)
                    .padding_xy(space::MD, space::XS)
                    .surface(SemanticColorRole::AccentSoft)
                    .border(SemanticColorRole::BorderSoft, 1.0)
                    .radius(RadiusTier::Sm)
                    .align(AlignSpec::Center)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    Text::new("正在编辑历史消息，发送后将从此处重新生成")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Text),
                ),
                widget(Stack::spacer()),
                widget(
                    Button::new("取消")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::CancelEditUserMessage);
                }),
            ))
        },
    );

    let attachments_row = build_composer_attachments_row(store);

    let prompt_area = widget(flatten_composer_textarea(
        TextArea::new("").auto_grow(2, 6).submit_on_enter(true),
    ))
    .placeholder("向 LiliaCode 描述任务（输入 @ 引用文件，输入 / 使用命令，Ctrl+V 可粘贴图片）...")
    .model(store.draft_prompt())
    .on_cx(move |_, _: &TextChanged, _| {
        if store.composer_popup_dismissed().get_untracked() {
            store.composer_popup_dismissed().set(false);
        }
        if store.composer_popup_selected().get_untracked() != 0 {
            store.composer_popup_selected().set(0);
        }
    })
    .on_cx(|_, _: &TextSubmitted, cx| {
        cx.dispatch_program_all(DesktopMessage::SubmitPrompt);
    });

    let attach_btn = widget(
        IconButton::new(tabler::PAPERCLIP, "添加附件")
            .kind(ButtonKind::Text)
            .size(ControlSize::Small)
            .with_tooltip("添加文件或图片附件"),
    )
    .on_cx(|_, _: &Activate, cx| {
        cx.dispatch_program_all(DesktopMessage::PickComposerAttachments);
    });

    let plan_toggle_btn = widget(
        Button::new("计划")
            .kind(ButtonKind::Text)
            .size(ControlSize::Small)
            .icon(tabler::LIST_NUMBERS),
    )
    .label(move || {
        if store.plan_mode_enabled().get() {
            String::from("计划中")
        } else {
            String::from("计划")
        }
    })
    .kind(move || {
        if store.plan_mode_enabled().get() {
            ButtonKind::Selected
        } else {
            ButtonKind::Text
        }
    })
    .on_cx(|_, _: &Activate, cx| {
        cx.dispatch_program_all(DesktopMessage::TogglePlanMode);
    });

    let left_controls = widget(Stack::row(space::XXS).align(AlignSpec::Center).shrink(0.0))
        .children((
            build_quick_action_menu(),
            attach_btn,
            build_mode_picker_menu(store),
            plan_toggle_btn,
        ));

    let model_chip = build_model_picker_control(store);

    let action_button = dynamic(
        move || {
            store.is_generating().get()
                && store.generating_task_id().get() == store.active_task_id().get()
        },
        move |generating| {
            if *generating {
                widget(
                    Button::new("停止")
                        .kind(ButtonKind::Danger)
                        .size(ControlSize::Small)
                        .icon(tabler::PLAYER_STOP),
                )
                .flex_shrink(0.0)
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::StopGeneration);
                })
                .into_any()
            } else {
                widget(composer_send_button())
                    .flex_shrink(0.0)
                    .disabled(move || {
                        store.draft_prompt().get().trim().is_empty()
                            && store.composer_attachments().is_empty()
                    })
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::SubmitPrompt);
                    })
                    .into_any()
            }
        },
    );

    let right_controls = widget(Stack::row(space::XS).align(AlignSpec::Center).shrink(0.0))
        .children((model_chip, action_button));

    let toolbar = widget(
        Stack::bar(space::XS)
            .align(AlignSpec::Center)
            .justify(JustifySpec::SpaceBetween)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((left_controls, widget(Stack::spacer()), right_controls));

    let card = widget(composer_card())
        .bind(move |card| {
            card.style.border = Some(if store.file_drag_hovering().get() {
                SemanticColorRole::Accent
            } else {
                SemanticColorRole::BorderSoft
            });
        })
        .children((
            drop_banner,
            edit_banner,
            attachments_row,
            prompt_area,
            toolbar,
        ));

    widget(
        Stack::column(6.0)
            .width(LengthSpec::Percent(100.0))
            .min_width(LengthSpec::Px(0.0))
            .shrink(0.0),
    )
    .children((
        build_composer_autocomplete_popup(store),
        card,
        build_composer_status_bar(store),
    ))
}
