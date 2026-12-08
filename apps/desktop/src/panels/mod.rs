pub mod browser_view;
pub mod conversation;
pub mod diff_view;
pub mod files_view;
pub mod left_rail;
pub mod right_rail;
pub mod settings;
pub mod status_bar;
pub mod subagents_view;
pub mod terminal_view;
pub mod timeline_row;

pub use browser_view::build_browser_view;
pub use conversation::build_center_stage;
pub use diff_view::build_diff_view;
pub use files_view::build_files_view;
pub use left_rail::{build_left_rail, build_settings_sidebar};
pub use right_rail::build_dock_tool_pane;
pub use settings::build_settings_view;
pub use status_bar::build_composer_footer_bar;
pub use subagents_view::build_subagents_view;
pub use terminal_view::{build_terminal_dock_view, build_terminal_view};
pub use timeline_row::build_timeline_row;

use nana_ui::CardKind;
use nana_ui::runtime::{
    AlignSpec, Card, ElevationRole, FlexDirection, JustifySpec, LengthSpec, SemanticColorRole,
    Stack,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, SpacingStep, SquareSize};

pub(crate) const CHAT_CONTENT_MAX_WIDTH: f32 = 760.0;
pub(crate) const PANEL_INSET_X: SpacingStep = SpacingStep::Lg;

pub(crate) fn surface_item_card(gap: impl Into<SpacingStep>) -> Card {
    let mut card = Card::new().kind(CardKind::Surface);
    card.style = card
        .style
        .clone()
        .border(SemanticColorRole::BorderSoft, HAIRLINE)
        .radius(RadiusTier::Lg)
        .gap_step(gap);
    card
}

pub(crate) fn timeline_icon_disc() -> Stack {
    let disc = Stack::row(0.0)
        .align(AlignSpec::Center)
        .justify(JustifySpec::Center)
        .shrink(0.0)
        .surface(SemanticColorRole::Background);
    let style = disc
        .node_style()
        .square(SquareSize::IconButton)
        .radius(RadiusTier::Full);
    disc.style(style)
}

pub(crate) fn composer_card_with_focus(focused: bool) -> Card {
    let border_role = if focused {
        SemanticColorRole::BorderStrong
    } else {
        SemanticColorRole::BorderSoft
    };
    let mut card = Card::new().kind(CardKind::Surface);
    card.style = card
        .style
        .clone()
        .surface(SemanticColorRole::Raised)
        .border(border_role, HAIRLINE)
        .radius(RadiusTier::Xxl)
        .gap_step(SpacingStep::Xs)
        .padding_step(SpacingStep::Md, SpacingStep::Sm);
    card.style.set_elevation(Some(ElevationRole::Surface));
    {
        let layout = card.style.layout_mut();
        layout.direction = Some(FlexDirection::Column);
        layout.width = Some(LengthSpec::Percent(100.0));
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.flex_grow = Some(0.0);
        layout.flex_shrink = Some(0.0);
        layout.height = Some(LengthSpec::Shrink);
    }
    card
}
