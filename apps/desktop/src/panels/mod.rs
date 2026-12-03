pub mod browser_view;
pub mod center_stage;
pub mod diff_view;
pub mod files_view;
pub mod left_rail;
pub mod right_rail;
pub mod settings_view;
pub mod status_bar;
pub mod subagents_view;
pub mod terminal_view;
pub mod timeline_row;

pub use browser_view::build_browser_view;
pub use center_stage::build_center_stage;
pub use diff_view::build_diff_view;
pub use files_view::build_files_view;
pub use left_rail::build_left_rail;
pub use right_rail::build_right_rail;
pub use settings_view::build_settings_view;
pub use status_bar::build_composer_status_bar;
pub use subagents_view::build_subagents_view;
pub use terminal_view::build_terminal_view;
pub use timeline_row::build_timeline_row;

use std::sync::Arc;

use nana_ui::runtime::{
    Card, ControlSize, ElevationRole, FlexDirection, IconButton, LengthSpec, LineHeightSpec,
    ScrollAxes, ScrollView, SemanticColorRole, SettingsCard, TextArea,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, SpacingStep, SquareSize, space};
use nana_ui::{ButtonKind, CardKind, Icon};

pub(crate) const CHAT_CONTENT_MAX_WIDTH: f32 = 760.0;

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

pub(crate) fn settings_card(title: &'static str) -> SettingsCard {
    let mut card = SettingsCard::new(title);
    card.style = card
        .style
        .clone()
        .border(SemanticColorRole::BorderSoft, HAIRLINE)
        .radius(RadiusTier::Lg)
        .padding_step(SpacingStep::PageTight, SpacingStep::Xxxl);
    card.style.surface_padding = None;
    card
}

pub(crate) fn composer_card() -> Card {
    let mut card = Card::new().kind(CardKind::Outlined).padding(0.0);
    card.style = card
        .style
        .clone()
        .border(SemanticColorRole::BorderSoft, HAIRLINE)
        .radius(RadiusTier::Lg)
        .padding_step(SpacingStep::Xl, SpacingStep::Lg);
    card.style.background = Some(SemanticColorRole::Surface);
    card.style.set_elevation(Some(ElevationRole::Surface));
    let layout = Arc::make_mut(&mut card.style.layout);
    layout.direction = Some(FlexDirection::Column);
    layout.width = Some(LengthSpec::Percent(100.0));
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.flex_grow = Some(0.0);
    layout.flex_shrink = Some(0.0);
    layout.height = Some(LengthSpec::Shrink);
    layout.gap = Some(LengthSpec::Px(space::MD));
    card
}

pub(crate) fn flatten_composer_textarea(area: TextArea) -> TextArea {
    let mut style = area.style.clone();
    style.background = None;
    style.border = None;
    style.clear_corners();
    style.interaction.hovered.border = None;
    style.interaction.focused.border = None;
    style.interaction.disabled.background = None;
    style.interaction.disabled.border = None;
    style.control_padding_y = None;
    style = style.padding_step(SpacingStep::Xs, SpacingStep::Xs);
    let layout = Arc::make_mut(&mut style.layout);
    layout.border_width = Some(0.0);
    layout.line_height = Some(LineHeightSpec::Absolute(ControlSize::Medium.line_height()));
    layout.min_height = Some(LengthSpec::Px(44.0));
    area.style(style)
}

pub(crate) fn composer_send_button() -> IconButton {
    let mut button = IconButton::new(Icon::ArrowUp, "发送")
        .kind(ButtonKind::Primary)
        .size(ControlSize::Medium)
        .with_tooltip("发送");
    button.style = button
        .style
        .clone()
        .square(SquareSize::Control(ControlSize::Medium))
        .radius(RadiusTier::Full);
    let layout = Arc::make_mut(&mut button.style.layout);
    layout.flex_shrink = Some(0.0);
    layout.padding_left = Some(LengthSpec::Px(0.0));
    layout.padding_right = Some(LengthSpec::Px(0.0));
    button
}
