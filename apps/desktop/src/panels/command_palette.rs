use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StorePath, divider, dynamic, status_badge, text, when, widget,
};
use nana_ui::runtime::{
    ActionId, Activate, AlignSpec, Button, ControlSize, ElevationRole, IconButton, IconGlyph,
    JustifySpec, LengthSpec, OverflowSpec, SemanticColorMix, SemanticColorRole, Stack, StatusTone,
    Text, TextChanged, TextHorizontalAlignment, TextInput, TextSubmitted,
};
use nana_ui::theme::{RadiusTier, TextWeight, TypeRole, space};

use crate::actions::{build_action_registry, search_palette_actions};
use crate::panels::vertical_fill_scroll;
use crate::store::{WorkbenchStore, WorkbenchStoreStoreFields};
use crate::view::DesktopMessage;

const PALETTE_MAX_WIDTH: f32 = 560.0;
const PALETTE_LIST_MAX_HEIGHT: f32 = 340.0;

pub fn build_command_palette_overlay(store: Store<WorkbenchStore>) -> impl IntoView {
    let registry = Arc::new(build_action_registry());

    when(
        move || store.command_palette_open().get(),
        move || {
            let registry = Arc::clone(&registry);

            let search_input = widget(
                TextInput::new("")
                    .placeholder("输入命令名称或关键词...")
                    .size(ControlSize::Medium),
            )
            .model(store.command_palette_query())
            .on_cx(move |_, _: &TextChanged, _| {
                if store.command_palette_selected().get_untracked() != 0 {
                    store.command_palette_selected().set(0);
                }
            })
            .on_cx(|_, _: &TextSubmitted, cx| {
                cx.dispatch_program_all(DesktopMessage::ConfirmCommandPalette);
            });

            let header = widget(
                Stack::bar(space::SM)
                    .align(AlignSpec::Center)
                    .padding_xy(space::XXL, space::LG)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    IconGlyph::new(tabler::SEARCH)
                        .size(16.0)
                        .role(SemanticColorRole::Muted),
                ),
                widget(
                    Stack::fill_row(0.0)
                        .grow(1.0)
                        .shrink(1.0)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children(search_input),
                widget(
                    IconButton::new(tabler::X, "关闭命令面板")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small)
                        .with_tooltip("关闭 (Esc)"),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::CloseCommandPalette);
                }),
            ));

            let results = dynamic(
                move || {
                    let query = store.command_palette_query().get();
                    let selected = store.command_palette_selected().get();
                    (query, selected)
                },
                move |(query, selected)| {
                    let items = search_palette_actions(&registry, query);
                    if items.is_empty() {
                        widget(
                            Stack::column(space::XS)
                                .padding_xy(space::XXL, space::XXXL)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children(
                            text("未找到匹配的命令").foreground(Some(SemanticColorRole::Muted)),
                        )
                        .into_any()
                    } else {
                        let clamped_selected = (*selected).min(items.len().saturating_sub(1));
                        let list = widget(
                            Stack::column(space::XXS)
                                .padding_xy(space::SM, space::SM)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .with(|col| {
                            for (idx, item) in items.into_iter().enumerate() {
                                let is_selected = idx == clamped_selected;
                                let action_id = ActionId::new(item.id.clone());
                                let label = item.label.clone();
                                let category = item.category.clone();
                                let shortcut = item.shortcut.clone();

                                let row_content = widget(
                                    Stack::bar(space::SM)
                                        .align(AlignSpec::Center)
                                        .width(LengthSpec::Fill)
                                        .min_width(LengthSpec::Px(0.0)),
                                )
                                .children((
                                    widget(
                                        Text::new(label)
                                            .role(TypeRole::Body)
                                            .weight(if is_selected {
                                                TextWeight::Semibold
                                            } else {
                                                TextWeight::Regular
                                            })
                                            .color(SemanticColorRole::Text),
                                    ),
                                    status_badge(Arc::<str>::from(category))
                                        .tone(StatusTone::Neutral)
                                        .compact(true),
                                    widget(Stack::spacer()),
                                    (!shortcut.is_empty()).then(|| {
                                        status_badge(Arc::<str>::from(shortcut))
                                            .tone(StatusTone::Info)
                                            .compact(true)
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
                                layout.padding_left = Some(LengthSpec::Px(space::LG));
                                layout.padding_right = Some(LengthSpec::Px(space::LG));
                                layout.padding_top = Some(LengthSpec::Px(space::SM));
                                layout.padding_bottom = Some(LengthSpec::Px(space::SM));

                                col.add(widget(btn).children(row_content).on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            DesktopMessage::ExecuteCommandPaletteAction(
                                                action_id.clone(),
                                            ),
                                        );
                                    },
                                ));
                            }
                        });

                        widget(
                            Stack::column(0.0)
                                .min_width(LengthSpec::Px(0.0))
                                .with_layout(|layout| {
                                    layout.max_height =
                                        Some(LengthSpec::Px(PALETTE_LIST_MAX_HEIGHT));
                                    layout.overflow_y = OverflowSpec::Hidden;
                                }),
                        )
                        .children(widget(vertical_fill_scroll("命令列表")).children(list))
                        .into_any()
                    }
                },
            );

            let footer = widget(
                Stack::bar(space::SM)
                    .align(AlignSpec::Center)
                    .padding_xy(space::XXL, space::SM)
                    .surface(SemanticColorRole::Subtle)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    Text::new("↑↓ 选择 · Enter 执行 · Esc 关闭")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Muted),
                ),
                widget(Stack::spacer()),
                widget(
                    Text::new("Ctrl+K")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Faint),
                ),
            ));

            let card = widget(
                Stack::column(0.0)
                    .width(LengthSpec::Percent(100.0))
                    .max_width(PALETTE_MAX_WIDTH)
                    .surface(SemanticColorRole::Surface)
                    .border(SemanticColorRole::Border, 1.0)
                    .radius(RadiusTier::Lg)
                    .elevation(ElevationRole::Overlay)
                    .hittable()
                    .with_layout(|layout| {
                        layout.overflow_x = OverflowSpec::Hidden;
                        layout.overflow_y = OverflowSpec::Hidden;
                        layout.z_index = Some(2);
                    }),
            )
            .children((header, divider(), results, divider(), footer));

            let mut backdrop_btn = Button::new("").kind(ButtonKind::Ghost);
            backdrop_btn.accessible_name = String::from("关闭命令面板");
            backdrop_btn.style.background = None;
            backdrop_btn.style.border = None;
            backdrop_btn.style.interaction = Default::default();
            {
                let layout = Arc::make_mut(&mut backdrop_btn.style.layout);
                layout.set_absolute_fill();
                layout.border_width = Some(0.0);
                layout.border_radius = Some(0.0);
                layout.z_index = Some(1);
            }
            let backdrop = widget(backdrop_btn).on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::CloseCommandPalette);
            });

            widget(
                Stack::column(0.0)
                    .align(AlignSpec::Center)
                    .justify(JustifySpec::Start)
                    .surface_mix(SemanticColorMix::alpha(SemanticColorRole::Background, 0.52))
                    .with_layout(|layout| {
                        layout.set_absolute_fill();
                        layout.z_index = Some(120);
                        layout.padding_top = Some(LengthSpec::Px(84.0));
                        layout.padding_left = Some(LengthSpec::Px(space::XXXL));
                        layout.padding_right = Some(LengthSpec::Px(space::XXXL));
                    }),
            )
            .children((backdrop, card))
        },
    )
}
