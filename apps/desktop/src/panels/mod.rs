pub mod browser_view;
pub mod center_stage;
pub mod command_palette;
pub mod diff_view;
pub mod files_view;
pub mod left_rail;
pub mod plugins_view;
pub mod right_rail;
pub mod settings_view;
pub mod status_bar;
pub mod subagents_view;
pub mod terminal_view;
pub mod timeline_row;

pub use browser_view::build_browser_view;
pub use center_stage::build_center_stage;
pub use command_palette::build_command_palette_overlay;
pub use diff_view::build_diff_view;
pub use files_view::build_files_view;
pub use left_rail::build_left_rail;
pub use plugins_view::build_plugins_view;
pub use right_rail::build_right_rail;
pub use settings_view::build_settings_view;
pub use status_bar::{build_composer_status_bar, build_toast_overlay};
pub use subagents_view::build_subagents_view;
pub use terminal_view::build_terminal_view;
pub use timeline_row::build_timeline_row;

use std::sync::Arc;

use nana_ui::runtime::{
    Button, Card, ControlSize, ElevationRole, FlexDirection, IconButton, LengthSpec,
    LineHeightSpec, ScrollAxes, ScrollView, SemanticColorRole, SettingsCard, Stack, TextArea,
};
use nana_ui::theme::{RadiusTier, space};
use nana_ui::{ButtonKind, CardKind, Icon, UI_METRICS};

pub(crate) const CHAT_CONTENT_MAX_WIDTH: f32 = 760.0;
const COMPOSER_SEND_SIZE: f32 = 32.0;
const PILL_RADIUS: f32 = 999.0;

pub(crate) fn vertical_fill_scroll(label: &'static str) -> ScrollView {
    ScrollView::new(ScrollAxes::Vertical)
        .label(label)
        .with_layout(|layout| {
            layout.width = Some(LengthSpec::Fill);
            layout.height = Some(LengthSpec::Fill);
            layout.min_width = Some(LengthSpec::Px(0.0));
            layout.min_height = Some(LengthSpec::Px(0.0));
            layout.flex_grow = Some(1.0);
            layout.flex_shrink = Some(1.0);
            layout.allow_shrink = true;
        })
}

pub(crate) fn inset_grouped_card(padding_x: f32, padding_y: f32) -> Stack {
    Stack::column(0.0)
        .width(LengthSpec::Percent(100.0))
        .min_width(LengthSpec::Px(0.0))
        .padding_xy(padding_x, padding_y)
        .surface(SemanticColorRole::Subtle)
        .border(SemanticColorRole::BorderSoft, 1.0)
        .radius(RadiusTier::Md)
}

pub(crate) fn settings_card(title: &'static str) -> SettingsCard {
    let mut card = SettingsCard::new(title);
    card.style.border = Some(SemanticColorRole::BorderSoft);
    card.style.radius = Some(RadiusTier::Lg);
    card.style.surface_padding = None;
    let layout = Arc::make_mut(&mut card.style.layout);
    layout.border_width = Some(1.0);
    layout.padding_left = Some(LengthSpec::Px(space::PAGE_TIGHT));
    layout.padding_right = Some(LengthSpec::Px(space::PAGE_TIGHT));
    layout.padding_top = Some(LengthSpec::Px(space::XXXL));
    layout.padding_bottom = Some(LengthSpec::Px(space::XXXL));
    card
}

pub(crate) fn composer_card() -> Card {
    let mut card = Card::new().kind(CardKind::Outlined).padding(0.0);
    card.style.background = Some(SemanticColorRole::Surface);
    card.style.border = Some(SemanticColorRole::BorderSoft);
    card.style.set_elevation(Some(ElevationRole::Surface));
    let layout = Arc::make_mut(&mut card.style.layout);
    layout.direction = Some(FlexDirection::Column);
    layout.width = Some(LengthSpec::Percent(100.0));
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.flex_grow = Some(0.0);
    layout.flex_shrink = Some(0.0);
    layout.height = Some(LengthSpec::Shrink);
    layout.padding_left = Some(LengthSpec::Px(18.0));
    layout.padding_right = Some(LengthSpec::Px(18.0));
    layout.padding_top = Some(LengthSpec::Px(14.0));
    layout.padding_bottom = Some(LengthSpec::Px(12.0));
    layout.gap = Some(LengthSpec::Px(10.0));
    layout.border_width = Some(1.0);
    layout.border_radius = Some(16.0);
    card
}

pub(crate) fn flatten_composer_textarea(area: TextArea) -> TextArea {
    let mut style = area.style.clone();
    style.background = None;
    style.border = None;
    style.interaction.hovered.border = None;
    style.interaction.focused.border = None;
    style.interaction.disabled.background = None;
    style.interaction.disabled.border = None;
    style.control_padding_y = None;
    let layout = Arc::make_mut(&mut style.layout);
    layout.border_width = Some(0.0);
    layout.border_radius = Some(0.0);
    layout.line_height = Some(LineHeightSpec::Absolute(ControlSize::Medium.line_height()));
    layout.min_height = Some(LengthSpec::Px(44.0));
    layout.padding_left = Some(LengthSpec::Px(4.0));
    layout.padding_right = Some(LengthSpec::Px(4.0));
    layout.padding_top = Some(LengthSpec::Px(4.0));
    layout.padding_bottom = Some(LengthSpec::Px(4.0));
    area.style(style)
}

pub(crate) fn composer_send_button() -> IconButton {
    let mut button = IconButton::new(Icon::ArrowUp, "发送")
        .kind(ButtonKind::Primary)
        .with_tooltip("发送");
    let layout = Arc::make_mut(&mut button.style.layout);
    let edge = LengthSpec::Px(COMPOSER_SEND_SIZE);
    layout.min_width = Some(edge);
    layout.min_height = Some(edge);
    layout.width = Some(edge);
    layout.height = Some(edge);
    layout.flex_shrink = Some(0.0);
    layout.padding_left = Some(LengthSpec::Px(0.0));
    layout.padding_right = Some(LengthSpec::Px(0.0));
    layout.border_radius = Some(COMPOSER_SEND_SIZE * 0.5);
    button
}

pub(crate) fn pill_button(label: &str, kind: ButtonKind) -> Button {
    let mut button = Button::new(label).kind(kind).size(ControlSize::Small);
    let layout = Arc::make_mut(&mut button.style.layout);
    layout.min_height = Some(LengthSpec::Px(UI_METRICS.compact_control_height));
    layout.padding_left = Some(LengthSpec::Px(UI_METRICS.compact_control_padding_x));
    layout.padding_right = Some(LengthSpec::Px(UI_METRICS.compact_control_padding_x));
    layout.border_radius = Some(PILL_RADIUS);
    button
}
