use std::hash::{Hash, Hasher};
use std::sync::Arc;

use lilia_harness::LiliaMode;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, button, dynamic, each_virtual, status_badge, text, when,
    widget,
};
use nana_ui::runtime::{
    ActionId, ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, Card, ControlSize,
    ElevationRole, FlexDirection, Icon, IconGlyph, JustifySpec, LengthSpec, LineHeightSpec,
    MenuItemMark, PopoverPlacement, SemanticColorRole, Stack, StatusTone, Text, TextArea,
    TextHorizontalAlignment, TextSubmitted, WhiteSpaceSpec,
};
use nana_ui::theme::{RadiusTier, TextWeight, TypeRole, space};
use nana_ui::{ButtonKind, CardKind, UI_METRICS};

use crate::actions::{ACTION_MODE_CODE, ACTION_NEW_TASK, action_id_for_mode};
use crate::panels::{
    CHAT_CONTENT_MAX_WIDTH, build_composer_status_bar, build_plugins_view, build_right_rail,
    build_settings_view, build_timeline_row, composer_card, composer_send_button,
    flatten_composer_textarea, vertical_fill_scroll,
};
use crate::store::{
    ApprovalRowStoreFields, SettingsSection, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkbenchTab, mode_label_zh,
};
use crate::timeline::TimelineEntryRow;
use crate::view::DesktopMessage;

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
                    move || build_right_rail(store),
                ),
            ))
            .into_any(),
        },
    )
    .grow()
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
                    widget({
                        let mut t = Text::new("").color(SemanticColorRole::Text);
                        let layout = Arc::make_mut(&mut t.style.layout);
                        layout.width = Some(LengthSpec::Fill);
                        layout.white_space = WhiteSpaceSpec::Normal;
                        t
                    })
                    .value(move || store.streaming_reply_text().get())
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

fn build_composer_block(store: Store<WorkbenchStore>) -> impl IntoView {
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

    let prompt_area = widget(flatten_composer_textarea(
        TextArea::new("").auto_grow(2, 6).submit_on_enter(true),
    ))
    .placeholder("向 LiliaCode 描述任务，按 Enter 发送...")
    .model(store.draft_prompt())
    .on_cx(|_, _: &TextSubmitted, cx| {
        cx.dispatch_program_all(DesktopMessage::SubmitPrompt);
    });

    let left_controls = widget(Stack::row(space::XXS).align(AlignSpec::Center).shrink(0.0))
        .children((build_quick_action_menu(), build_mode_picker_menu(store)));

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
                    .disabled(move || store.draft_prompt().get().trim().is_empty())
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

    let card = widget(composer_card()).children((edit_banner, prompt_area, toolbar));

    widget(
        Stack::column(6.0)
            .width(LengthSpec::Percent(100.0))
            .min_width(LengthSpec::Px(0.0))
            .shrink(0.0),
    )
    .children((card, build_composer_status_bar(store)))
}
