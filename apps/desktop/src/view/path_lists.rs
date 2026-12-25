//! What the dialogs about undoing have in common.

use lilia_harness::visible;
use nana_ui::runtime::view::{AnyView, IntoView, each_virtual, entity_ref, signal, widget};
use nana_ui::runtime::{
    ControlSize, LengthSpec, ListItem, NodeStyle, PathText, ScrollAxes, ScrollView,
    SemanticColorRole, Stack, Text,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, SpacingStep, TypeRole};
use nana_ui_core::PointerEventsSpec;

use crate::panels::nowrap_text;

pub(super) const WIDTH_PX: f32 = 560.0;
/// An estimate for rows that were not on screen yet.
const ROW_HEIGHT_PX: f32 = 28.0;
const LIST_MAX_HEIGHT_PX: f32 = 164.0;

pub(super) fn column(gap: SpacingStep) -> Stack {
    Stack::column(0.0)
        .gap_step(gap)
        .width(LengthSpec::Fill)
        .min_width(LengthSpec::Px(0.0))
}

pub(super) fn code_style() -> NodeStyle {
    let mut style = NodeStyle::default();
    let layout = style.layout_mut();
    layout.pointer_events = Some(PointerEventsSpec::None);
    layout.text_ext.font_family = Some(String::from("monospace"));
    style
}

/// One line that stays short and names all of `text` under the pointer.
pub(super) fn row(text: String, content: impl IntoView, note: Option<&'static str>) -> AnyView {
    let item = ListItem::new(text.clone())
        .size(ControlSize::Small)
        .read_only(true)
        .with_tooltip(text);
    let mut content = widget(item).content(content);
    if let Some(note) = note {
        content = content
            .trailing(nowrap_text(note.to_owned()).foreground(Some(SemanticColorRole::Muted)));
    }
    content.into_any()
}

pub(super) fn path_row(path: &str, note: Option<&'static str>) -> AnyView {
    let path = visible(path);
    let content = widget(PathText::new(path.clone()).style(code_style()))
        .flex_shrink(1.0)
        .min_width(LengthSpec::Px(0.0));
    row(path, content, note)
}

pub(super) fn moved_row(from: &str, to: &str, note: Option<&'static str>) -> AnyView {
    let (from, to) = (visible(from), visible(to));
    // Halves, so that neither name pushes the other one out.
    let half = |path: &str| {
        let mut style = code_style();
        let layout = style.layout_mut();
        layout.width = Some(LengthSpec::Px(0.0));
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.flex_grow = Some(1.0);
        widget(PathText::new(path.to_owned()).style(style))
    };
    let content = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Sm)
            .width(LengthSpec::Fill)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        half(&from),
        nowrap_text(String::from("→")).foreground(Some(SemanticColorRole::Muted)),
        half(&to),
    ));
    row(format!("{from} → {to}"), content, note)
}

/// What restoring files does to later work of the user.
pub(super) fn later_changes(changed_later: bool) -> &'static str {
    if changed_later {
        "有些文件在回答之后又改过，后来的改动也会一起还原。"
    } else {
        "之后对这些文件的其他改动也会一起还原。"
    }
}

pub(super) fn list<T: Clone + Send + 'static>(
    (title, count): (&str, usize),
    items: Vec<T>,
    row: impl Fn(&T) -> AnyView + Send + 'static,
) -> AnyView {
    let title = format!("{title}（{count}）");
    let scroll = entity_ref::<ScrollView>();
    let rows = each_virtual(
        signal(items.into_iter().enumerate().collect::<Vec<_>>()),
        |(index, _)| *index,
        ROW_HEIGHT_PX,
        move |(_, item)| row(&item),
    )
    .measured()
    .gap_step(SpacingStep::Xxs)
    .within(scroll.node_ref());
    widget(column(SpacingStep::Xs))
        .children((
            widget(
                Text::new(title.clone())
                    .role(TypeRole::Hint)
                    .color(SemanticColorRole::Muted),
            ),
            widget(
                column(SpacingStep::Xxs)
                    .padding_step(SpacingStep::Xs, SpacingStep::Xs)
                    .surface(SemanticColorRole::Surface)
                    .border(SemanticColorRole::Border, HAIRLINE)
                    .radius(RadiusTier::Md),
            )
            .children(
                widget(
                    ScrollView::new(ScrollAxes::Vertical)
                        .label(title)
                        .with_layout(|layout| {
                            layout.width = Some(LengthSpec::Fill);
                            layout.min_width = Some(LengthSpec::Px(0.0));
                            layout.max_height = Some(LengthSpec::Px(LIST_MAX_HEIGHT_PX));
                        }),
                )
                .entity_ref(scroll)
                .children(rows),
            ),
        ))
        .into_any()
}

pub(super) fn muted(text: impl Into<String>) -> AnyView {
    widget(
        Text::new(text.into())
            .role(TypeRole::Body)
            .color(SemanticColorRole::Muted),
    )
    .into_any()
}
