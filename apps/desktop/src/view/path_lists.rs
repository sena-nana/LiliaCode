//! What the dialogs about undoing have in common.

use lilia_harness::{KeptPath, KeptReason, visible};
use nana_ui::runtime::view::{AnyView, IntoView, each_virtual, entity_ref, signal, widget};
use nana_ui::runtime::{
    AlignSpec, ControlSize, LengthSpec, ListItem, NodeStyle, PathText, ScrollAxes, ScrollView,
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
        content = content.trailing(muted_note(note));
    }
    content.into_any()
}

fn muted_note(note: &str) -> impl IntoView + use<> {
    nowrap_text(note.to_owned()).foreground(Some(SemanticColorRole::Muted))
}

pub(super) fn path_row(path: &str, note: Option<&'static str>) -> AnyView {
    let path = visible(path);
    row(path.clone(), path_content(path), note)
}

fn path_content(path: String) -> AnyView {
    widget(PathText::new(path).style(code_style()))
        .flex_shrink(1.0)
        .min_width(LengthSpec::Px(0.0))
        .into_any()
}

pub(super) fn moved_row(from: &str, to: &str, note: Option<&'static str>) -> AnyView {
    let (from, to) = (visible(from), visible(to));
    row(format!("{from} → {to}"), moved_content(&from, &to), note)
}

fn moved_content(from: &str, to: &str) -> AnyView {
    // Halves, so that neither name pushes the other one out.
    let half = |path: &str| {
        let mut style = code_style();
        let layout = style.layout_mut();
        layout.width = Some(LengthSpec::Px(0.0));
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.flex_grow = Some(1.0);
        widget(PathText::new(path.to_owned()).style(style))
    };
    widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Sm)
            .width(LengthSpec::Fill)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        half(from),
        nowrap_text(String::from("→")).foreground(Some(SemanticColorRole::Muted)),
        half(to),
    ))
    .into_any()
}

/// What restoring files does if they were changed again.
pub(super) const LATER_CHANGES: &str = "有些文件在回答之后又改过，后来的改动也会一起还原。";

fn kept_reason(reason: KeptReason) -> &'static str {
    match reason {
        KeptReason::OtherConversation => "另一个会话也改过",
        KeptReason::ChangedSince => "之后又有改动",
        KeptReason::DuringHook => "Hook 运行时改动",
    }
}

const OTHERS_SHOWN: usize = 8;

/// Names the first `shown` of `paths`, and how many there are if that is not all.
pub(super) fn shown_names<'a>(
    paths: impl ExactSizeIterator<Item = &'a str>,
    shown: usize,
) -> String {
    let count = paths.len();
    let names: Vec<String> = paths.take(shown).map(visible).collect();
    let names = names.join("、");
    if count > shown {
        format!("{names} 等 {count} 项")
    } else {
        names
    }
}

/// The body of a dialog: `content` scrolls if it is too high, and `below` stays in view.
pub(super) fn scrolled(label: &str, content: impl IntoView, below: impl IntoView) -> impl IntoView {
    widget(column(SpacingStep::Lg)).children((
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

/// What stays unless `choice` says otherwise, and what else that would change.
pub(super) fn kept_row(kept: &KeptPath, choice: Option<AnyView>) -> AnyView {
    let path = visible(&kept.path);
    let (text, name) = match &kept.moved_from {
        Some(from) => {
            let from = visible(from);
            (format!("{path} → {from}"), moved_content(&path, &from))
        }
        None => (path.clone(), path_content(path)),
    };
    let others = (choice.is_some() && !kept.others.is_empty()).then(|| {
        let names = shown_names(kept.others.iter().map(String::as_str), OTHERS_SHOWN);
        widget(
            Text::new(format!("还原它也会移动或替换：{names}"))
                .role(TypeRole::Hint)
                .color(SemanticColorRole::Muted),
        )
    });
    let item = ListItem::new(text.clone())
        .size(ControlSize::Small)
        .read_only(true)
        .with_tooltip(text);
    let trailing = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Md)
            .align(AlignSpec::Center),
    )
    .children((muted_note(kept_reason(kept.reason)), choice));
    widget(item)
        .content(
            widget(
                column(SpacingStep::Xxs)
                    .width(LengthSpec::Px(0.0))
                    .grow(1.0)
                    .shrink(1.0),
            )
            .children((name, others)),
        )
        .trailing(trailing)
        .into_any()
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
                    // Wide enough that the scrollbar clears that of the dialog.
                    .padding_step(SpacingStep::Md, SpacingStep::Xs)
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
