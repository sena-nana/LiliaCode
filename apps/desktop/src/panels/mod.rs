pub mod browser_view;
pub mod conversation;
pub mod diff_view;
pub mod files_view;
pub mod left_rail;
pub mod plugin_view;
pub(crate) mod project_command;
pub mod project_page;
pub mod right_rail;
pub mod settings;
pub mod status_bar;
pub mod subagents_view;
pub mod terminal_view;

pub use browser_view::build_browser_view;
pub use conversation::{build_center_stage, build_timeline_row};
pub use diff_view::build_diff_view;
pub use files_view::build_files_view;
pub use left_rail::{build_left_rail, build_settings_sidebar};
pub use plugin_view::build_plugin_panel;
use project_page::{beside_outputs, bring_into_view};
pub use project_page::{
    build_automation_editor, build_complete_early_dialog, build_enlarged_diagram,
    build_new_milestone_dialog, build_new_task_dialog, build_project_page,
    build_start_early_dialog,
};
pub use right_rail::build_dock_tool_pane;
pub use settings::{build_merge_memories_dialog, build_settings_view};
pub use status_bar::build_composer_footer_bar;
pub use subagents_view::build_subagents_view;
pub use terminal_view::{build_terminal_dock_view, build_terminal_view};

use std::sync::Arc;

use nana_ui::CardKind;
use nana_ui::runtime::view::{
    AnyView, El, IntoProp, IntoView, Store, StorePath, dynamic, node_ref, on_mount, signal,
    status_badge, watch_effect, widget,
};
use nana_ui::runtime::{
    AlignSpec, AppContext, Card, ControlSize, ElevationRole, Entity, FlexDirection, JustifySpec,
    LengthSpec, OverflowSpec, ScrollAxes, ScrollView, SegmentedControl, SegmentedOption,
    SemanticColorRole, SizeChanged, Spinner, StableNodeId, Stack, StatusTone, Text, Toolbar,
};
use nana_ui::theme::{
    HAIRLINE, RadiusTier, SpacingStep, SquareSize, ThemeToken, TypeRole, space, type_scale,
};

use crate::store::{
    ConversationAttention, ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
};

pub(crate) const CHAT_CONTENT_MAX_WIDTH: f32 = 760.0;
/// Trailing mark of a session row: what it waits for, that it runs, or that it has news.
pub(crate) fn attention_mark(attention: ConversationAttention, detail: &str) -> AnyView {
    match attention {
        ConversationAttention::NeedsYou => {
            let label = if detail.is_empty() {
                "待处理"
            } else {
                detail
            };
            status_badge(label.to_owned())
                .tone(StatusTone::Warning)
                .compact(true)
                .into_any()
        }
        ConversationAttention::Running => widget(
            Spinner::new("正在运行")
                .label_visible(false)
                .size(type_scale::META),
        )
        .into_any(),
        ConversationAttention::Unread => {
            let dot = Stack::row(0.0)
                .shrink(0.0)
                .surface(SemanticColorRole::Accent)
                .with_layout(|layout| {
                    layout.width = Some(LengthSpec::Px(space::SM));
                    layout.height = Some(LengthSpec::Px(space::SM));
                });
            let style = dot.node_style().radius(RadiusTier::Full);
            widget(dot.style(style)).into_any()
        }
        ConversationAttention::Stalled | ConversationAttention::Idle => {
            widget(Stack::row(0.0)).into_any()
        }
    }
}

pub(crate) const PANEL_INSET_X: SpacingStep = SpacingStep::Lg;

pub(crate) fn panel_toolbar(label: &'static str) -> Toolbar {
    let mut bar = Toolbar::new().label(label).chrome(false);
    let layout = bar.style.layout_mut();
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.overflow_x = OverflowSpec::Hidden;
    layout.theme.padding_left = Some(ThemeToken::Space(PANEL_INSET_X).into());
    layout.theme.padding_right = Some(ThemeToken::Space(PANEL_INSET_X).into());
    bar
}

pub(crate) fn centered_empty_slot() -> Stack {
    Stack::fill_column(0.0)
        .gap_step(SpacingStep::Md)
        .padding_step(PANEL_INSET_X, SpacingStep::Xxxl)
        .align(AlignSpec::Center)
        .justify(JustifySpec::Center)
        .min_width(LengthSpec::Px(0.0))
        .min_height(LengthSpec::Px(0.0))
}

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
        .square(SquareSize::Control(ControlSize::Small))
        .radius(RadiusTier::Full);
    disc.style(style)
}

pub(crate) fn horizontal_scroll_strip(label: &'static str) -> ScrollView {
    ScrollView::new(ScrollAxes::Horizontal)
        .label(label)
        .with_layout(|layout| {
            layout.width = Some(LengthSpec::Fill);
            layout.min_width = Some(LengthSpec::Px(0.0));
            layout.flex_shrink = Some(0.0);
        })
}

pub(crate) fn single_line_segmented(label: impl Into<Arc<str>>) -> El<SegmentedControl> {
    widget(SegmentedControl::new().wrap(false).label(label))
}

/// Tabs that share a row and are scrolled where the row is too narrow for them. The selected one
/// comes into view when `chosen` changes.
pub(crate) fn scrolled_tabs<T: 'static>(
    label: &'static str,
    chosen: impl Fn() -> T + 'static,
    tabs: impl IntoView,
) -> impl IntoView {
    let strip = node_ref();
    let changes = signal(0_u32);
    watch_effect(move || {
        chosen();
        changes.update(|changes| *changes += 1);
    });
    let follow = dynamic(
        move || changes.get(),
        move |_| {
            on_mount(move |cx| {
                // The tabs hear of the choice at the same time, so they are only looked at then.
                cx.after_flush().run(move |cx| {
                    let tab = strip.get_untracked();
                    if let Some(tab) = tab.and_then(|strip| selected_option(cx, strip)) {
                        bring_into_view(cx, tab);
                    }
                });
            });
        },
    );
    widget(horizontal_scroll_strip(label))
        .node_ref(strip)
        .flex_shrink(1.0)
        .on(move |_: &SizeChanged| changes.update(|changes| *changes += 1))
        .children((tabs, follow))
}

fn selected_option(cx: &AppContext, node: StableNodeId) -> Option<StableNodeId> {
    let option = Entity::<SegmentedOption>::from_stable_id(node);
    if cx.read(option, SegmentedOption::selected).unwrap_or(false) {
        return Some(node);
    }
    let children = cx.world().node(node)?.children;
    children
        .into_iter()
        .find_map(|child| selected_option(cx, child))
}

pub(crate) fn compact_single_line_segmented(label: impl Into<Arc<str>>) -> El<SegmentedControl> {
    widget(
        SegmentedControl::new()
            .wrap(false)
            .compact(true)
            .label(label),
    )
}

pub(crate) fn truncating_text(value: impl IntoProp<String>) -> El<Text> {
    widget(Text::new("").truncating())
        .flex_shrink(1.0)
        .min_width(LengthSpec::Px(0.0))
        .value(value)
}

/// Whether the user is asked before a tool of a plugin runs.
pub(crate) fn tool_consent(asks: bool) -> AnyView {
    if asks {
        return nowrap_text("使用前询问")
            .foreground(Some(SemanticColorRole::Muted))
            .into_any();
    }
    status_badge("使用时不询问")
        .tone(StatusTone::Warning)
        .compact(true)
        .into_any()
}

/// The body of a dialog: `content` scrolls if it is too high, and `below` stays in view.
pub(crate) fn dialog_body(
    label: &'static str,
    content: impl IntoView,
    below: impl IntoView,
) -> impl IntoView {
    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Lg)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            ScrollView::new(ScrollAxes::Vertical)
                .label(label)
                .with_layout(|layout| {
                    layout.width = Some(LengthSpec::Fill);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.min_height = Some(LengthSpec::Px(0.0));
                    layout.flex_shrink = Some(1.0);
                    layout.allow_shrink = true;
                }),
        )
        .children(content),
        below,
    ))
}

pub(crate) fn nowrap_text(value: impl IntoProp<String>) -> El<Text> {
    widget(Text::new("").nowrap(true))
        .flex_shrink(0.0)
        .value(value)
}

pub(crate) fn line_count(text: String, color: SemanticColorRole) -> El<Text> {
    widget(
        Text::new(text)
            .role(TypeRole::Hint)
            .color(color)
            .nowrap(true),
    )
    .flex_shrink(0.0)
}

/// `reason` while `applies`, for a control that cannot be used then.
pub(crate) fn reason_when(applies: bool, reason: &'static str) -> Arc<str> {
    Arc::from(if applies { reason } else { "" })
}

pub(crate) fn needs_project(store: Store<WorkbenchStore>) -> Arc<str> {
    let is_missing = store.shell().active_project_id().get().is_empty();
    reason_when(is_missing, "先打开一个项目")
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
        .padding_step(SpacingStep::Sm, SpacingStep::Sm);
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
