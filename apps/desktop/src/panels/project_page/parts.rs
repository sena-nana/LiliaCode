//! What the details of a task, a milestone, a principle and a diagram are made of.

use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoProp, IntoView, NodeRef, Signal, button, dynamic, node_ref, on_mount, signal, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, AppContext, Entity, FlexWrap, FocusWithinChanged, IconButton, IconGlyph,
    LengthSpec, LineHeightSpec, ListItem, ListItemRole, ScrollAxes, ScrollView, SemanticColorRole,
    SizeChanged, StableNodeId, Stack, Text, TextArea, TextChanged, TextSubmitted, ViewContext,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, TextWeight, ThemeToken, TypeRole};

use super::send;
use crate::messages::{DesktopMessage, ProjectPageMsg};
use crate::panels::truncating_text;
use crate::target_ids::{self, bind_target};

const INSET_PX: f32 = 18.0;
const SECTION_GAP_PX: f32 = 20.0;
const LABEL_WIDTH_PX: f32 = 64.0;
const FIELD_HEIGHT_PX: f32 = 32.0;
/// What is left beside the label of a field.
const CHIP_MAX_PX: f32 = 250.0;
pub(super) const CHIP_HEIGHT_PX: f32 = 28.0;
pub(super) const CHEVRON_PX: f32 = 12.0;
const DONE_OPACITY: f32 = 0.6;
pub(super) const TEXT_LINE_PX: f32 = 21.0;
const REVEAL_MARGIN_PX: f32 = 8.0;
const NOTE_ICON_PX: f32 = 16.0;

pub(in crate::panels) fn column(gap: f32) -> Stack {
    Stack::column(gap)
        .width(LengthSpec::Fill)
        .min_width(LengthSpec::Px(0.0))
}

pub(in crate::panels) fn row(gap: f32) -> Stack {
    Stack::row(gap)
        .align(AlignSpec::Center)
        .width(LengthSpec::Fill)
        .min_width(LengthSpec::Px(0.0))
}

pub(in crate::panels) fn hint() -> Text {
    Text::new("")
        .role(TypeRole::Hint)
        .color(SemanticColorRole::Muted)
        .nowrap(true)
}

pub(in crate::panels) fn section_heading(
    text: impl Fn() -> String + Send + 'static,
) -> impl IntoView {
    widget(hint().weight(TextWeight::Medium)).value(text)
}

/// Gives `node` the focus once it is there.
pub(in crate::panels) fn focus_on_mount(node: NodeRef) {
    on_mount(move |cx: &mut AppContext| {
        if let Some(node) = node.get_untracked()
            && let Some(document) = cx.world().document_of(node)
        {
            let _ = cx.focus_node(document, node);
        }
    });
}

pub(in crate::panels) fn name(text: impl Fn() -> String + Send + 'static) -> impl IntoView {
    let text_view = Text::new("")
        .role(TypeRole::Section)
        .weight(TextWeight::Semibold);
    widget(text_view)
        .width(LengthSpec::Fill)
        .min_width(LengthSpec::Px(0.0))
        .value(text)
}

/// The top of a detail stays in view, `sections` scroll below it.
pub(in crate::panels) fn detail_frame(
    label: impl Into<Arc<str>>,
    top: impl IntoView,
    sections: impl IntoView,
) -> impl IntoView {
    widget(Stack::column(0.0).with_layout(|layout| {
        layout.width = Some(LengthSpec::Fill);
        layout.height = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.min_height = Some(LengthSpec::Px(0.0));
    }))
    .children((
        top,
        widget(
            ScrollView::new(ScrollAxes::Vertical)
                .label(label)
                .with_layout(|layout| {
                    layout.width = Some(LengthSpec::Fill);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.min_height = Some(LengthSpec::Px(0.0));
                    layout.flex_grow = Some(1.0);
                    layout.flex_shrink = Some(1.0);
                }),
        )
        .children(
            widget(column(SECTION_GAP_PX).with_layout(|layout| {
                layout.padding_top = Some(LengthSpec::Px(4.0));
                layout.padding_right = Some(LengthSpec::Px(INSET_PX));
                layout.padding_bottom = Some(LengthSpec::Px(INSET_PX));
                layout.padding_left = Some(LengthSpec::Px(INSET_PX));
            }))
            .children(sections),
        ),
    ))
}

/// `footer` stays in view below the detail.
pub(in crate::panels) fn with_footer(
    detail: impl IntoView,
    footer: impl IntoView,
) -> impl IntoView {
    let part = |height| {
        Stack::column(0.0).with_layout(move |layout| {
            layout.width = Some(LengthSpec::Fill);
            layout.height = Some(height);
            layout.min_width = Some(LengthSpec::Px(0.0));
            layout.min_height = Some(LengthSpec::Px(0.0));
        })
    };
    widget(part(LengthSpec::Fill)).children((
        widget(part(LengthSpec::Px(0.0)).grow(1.0).shrink(1.0)).children(detail),
        footer,
    ))
}

/// The look of what [`with_footer`] keeps below a detail.
pub(in crate::panels) fn footer(content: Stack) -> Stack {
    content
        .width(LengthSpec::Fill)
        .shrink(0.0)
        .border(SemanticColorRole::BorderSoft, 0.0)
        .padding_xy(INSET_PX, 10.0)
        .with_layout(|layout| layout.border_sides.top_width = Some(HAIRLINE))
}

/// A line that opens something, high enough to press.
pub(super) fn link_row(label: String, height: f32, inset: f32) -> ListItem {
    let mut item = ListItem::new(label).role(ListItemRole::Button);
    item.auto_height = false;
    item.style.set_control_padding_x(None);
    item.style = item.style.clone().radius(RadiusTier::Md);
    let layout = item.style.layout_mut();
    layout.width = Some(LengthSpec::Fill);
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.height = Some(LengthSpec::Px(height));
    layout.min_height = Some(LengthSpec::Px(height));
    layout.padding_left = Some(LengthSpec::Px(inset));
    layout.padding_right = Some(LengthSpec::Px(inset));
    item
}

pub(in crate::panels) fn detail_top(
    leading: impl IntoView,
    menu: impl IntoView,
    close: impl Fn(&mut ViewContext<'_, IconButton>) + Send + 'static,
) -> impl IntoView {
    widget(
        Stack::row(0.0)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .shrink(0.0)
            .with_layout(|layout| {
                layout.padding_top = Some(LengthSpec::Px(10.0));
                layout.padding_right = Some(LengthSpec::Px(10.0));
                layout.padding_left = Some(LengthSpec::Px(INSET_PX));
            }),
    )
    .children((
        leading,
        widget(Stack::spacer()),
        menu,
        bind_target(
            widget(IconButton::tool(tabler::X, "关闭详情"))
                .on_cx(move |_, _: &Activate, cx| close(cx)),
            target_ids::TASK_CLOSE,
        ),
    ))
}

fn note_action<M: Into<DesktopMessage>>(
    label: &'static str,
    kind: ButtonKind,
    target: &'static str,
    message: impl Fn() -> M + Send + 'static,
) -> impl IntoView {
    bind_target(
        button(label)
            .kind(kind)
            .on_cx(move |_, _: &Activate, cx| send(cx, message())),
        target,
    )
}

fn drop_edits<M: Into<DesktopMessage>>(
    kind: ButtonKind,
    message: impl Fn() -> M + Send + 'static,
) -> impl IntoView {
    note_action("放弃我的修改", kind, target_ids::TASK_DROP_EDITS, message)
}

pub(in crate::panels) fn conflict_note<M: Into<DesktopMessage>>(
    title: &str,
    text: String,
    keep: impl Fn() -> M + Send + 'static,
    drop: impl Fn() -> M + Send + 'static,
) -> impl IntoView {
    let label = "在新版本上保留我的修改";
    let keep = note_action(label, ButtonKind::Subtle, target_ids::TASK_KEEP_EDITS, keep);
    note_box(title, text, (keep, drop_edits(ButtonKind::Ghost, drop)))
}

pub(in crate::panels) fn unsaved_note<M: Into<DesktopMessage>>(
    text: String,
    save: impl Fn() -> M + Send + 'static,
    drop: impl Fn() -> M + Send + 'static,
) -> impl IntoView {
    let save = note_action(
        "再试一次",
        ButtonKind::Subtle,
        target_ids::TASK_SAVE_EDITS,
        save,
    );
    note_box(
        "没有保存成功",
        text,
        (save, drop_edits(ButtonKind::Ghost, drop)),
    )
}

pub(super) fn lost_note<M: Into<DesktopMessage>>(
    text: String,
    seen: impl Fn() -> M + Send + 'static,
    drop: impl Fn() -> M + Send + 'static,
) -> impl IntoView {
    let kind = ButtonKind::Subtle;
    let seen = note_action("知道了", kind, target_ids::DIAGRAM_LOST_SEEN, seen);
    let actions = (seen, drop_edits(ButtonKind::Ghost, drop));
    note_box("别处的一部分修改没有保留", text, actions)
}

pub(in crate::panels) fn deleted_note<M: Into<DesktopMessage>>(
    title: &str,
    drop: impl Fn() -> M + Send + 'static,
) -> impl IntoView {
    note_box(
        title,
        String::from("你没保存的内容还在下面，需要时可以先复制。"),
        drop_edits(ButtonKind::Subtle, drop),
    )
}

fn note_box(title: &str, text: String, actions: impl IntoView) -> impl IntoView {
    widget(
        Stack::column(10.0)
            .surface(SemanticColorRole::WarningSoft)
            .radius(RadiusTier::Lg)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .padding(12.0),
    )
    .children((
        widget(
            Stack::row(8.0)
                .align(AlignSpec::Start)
                .width(LengthSpec::Fill)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            widget(
                IconGlyph::new(tabler::ALERT_TRIANGLE)
                    .size(NOTE_ICON_PX)
                    .role(SemanticColorRole::Warning)
                    .decorative(),
            ),
            widget(
                Stack::column(2.0)
                    .grow(1.0)
                    .shrink(1.0)
                    .width(LengthSpec::Px(0.0))
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(Text::new(title.to_owned()).weight(TextWeight::Medium)),
                widget(Text::new(text).color(SemanticColorRole::Muted)),
            )),
        )),
        widget(
            Stack::row(8.0)
                .align(AlignSpec::Center)
                .width(LengthSpec::Fill)
                .min_width(LengthSpec::Px(0.0))
                .with_layout(|layout| {
                    layout.flex_wrap = FlexWrap::Wrap;
                    layout.padding_left = Some(LengthSpec::Px(NOTE_ICON_PX + 8.0));
                }),
        )
        .children(actions),
    ))
}

/// A `field` that opened with what belongs to it in `container`. It gets the focus, and all of it
/// comes into view.
pub(super) fn opened_field(
    container: Stack,
    field: NodeRef,
    content: impl IntoView,
) -> impl IntoView {
    let whole = node_ref();
    // Before that there is no place to scroll to.
    let placed = signal(false);
    let show = dynamic(
        move || placed.get(),
        move |placed| {
            if *placed {
                on_mount(move |cx| show_whole(cx, field, whole));
            }
        },
    );
    widget(container)
        .node_ref(whole)
        .on(move |_: &SizeChanged| {
            if !placed.get_untracked() {
                placed.set(true);
            }
        })
        .children((content, show))
}

fn show_whole(cx: &mut AppContext, field: NodeRef, whole: NodeRef) {
    let (Some(field), Some(whole)) = (field.get_untracked(), whole.get_untracked()) else {
        return;
    };
    if let Some(document) = cx.world().document_of(field) {
        let _ = cx.focus_node(document, field);
    }
    bring_into_view(cx, whole);
}

pub(crate) fn bring_into_view(cx: &mut AppContext, whole: StableNodeId) {
    let mut parent = cx.world().parent_id(whole);
    while let Some(node) = parent {
        let scroll = Entity::<ScrollView>::from_stable_id(node);
        if cx.read(scroll, |_| ()).is_ok() {
            let _ = cx.scroll_into_view(scroll, whole, REVEAL_MARGIN_PX);
            return;
        }
        parent = cx.world().parent_id(node);
    }
}

pub(super) fn field_row(label: &'static str, content: impl IntoView) -> impl IntoView {
    widget(
        Stack::row(8.0)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .with_layout(|layout| layout.min_height = Some(LengthSpec::Px(FIELD_HEIGHT_PX))),
    )
    .children((
        widget(
            Stack::row(0.0)
                .shrink(0.0)
                .width(LengthSpec::Px(LABEL_WIDTH_PX)),
        )
        .children(widget(
            Text::new(label)
                .color(SemanticColorRole::Muted)
                .nowrap(true),
        )),
        content,
    ))
}

/// The look of a button that opens a choice.
pub(in crate::panels) fn select_chip(
    leading: impl IntoView,
    label: impl IntoProp<String>,
) -> impl IntoView {
    widget(
        Stack::row(6.0)
            .align(AlignSpec::Center)
            .height(LengthSpec::Px(CHIP_HEIGHT_PX))
            .min_width(LengthSpec::Px(0.0))
            .with_layout(|layout| layout.max_width = Some(LengthSpec::Px(CHIP_MAX_PX)))
            .padding_xy(8.0, 0.0),
    )
    .children((
        leading,
        truncating_text(label),
        widget(
            IconGlyph::new(tabler::CHEVRON_DOWN)
                .size(CHEVRON_PX)
                .role(SemanticColorRole::Muted)
                .decorative(),
        ),
    ))
}

/// A text of a task or milestone that is edited in place.
pub(super) trait EditableText: Clone + Send + 'static {
    /// What the user typed and is not saved.
    fn typed(&self) -> Option<String>;
    fn saved(&self) -> String;
    fn set_typed(&self, text: Option<String>);
    fn save(&self) -> ProjectPageMsg;
    fn is_editable(&self) -> bool;
    fn is_done(&self) -> bool {
        false
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TextKind {
    Title,
    Line,
    Paragraphs,
}

/// Text that looks like text and is edited in place. What is typed goes to the draft at once and
/// is saved when the user leaves the field.
pub(super) fn editable_text<T: EditableText, L: Fn() -> String + Send + 'static>(
    text: T,
    kind: TextKind,
    label: L,
    placeholder: &'static str,
    target: String,
    adding: Option<Signal<bool>>,
) -> impl IntoView + use<T, L> {
    let input = node_ref();
    let single_line = kind != TextKind::Paragraphs;
    let mut area = TextArea::new("")
        .bare(true)
        .auto_grow(1, if single_line { 4 } else { 24 })
        .submit_on_enter(single_line);
    {
        let layout = area.style.layout_mut();
        layout.line_height = Some(LineHeightSpec::Absolute(TEXT_LINE_PX));
        layout.theme.line_height = None;
        if kind == TextKind::Title {
            layout.theme.font_size = Some(ThemeToken::Type(TypeRole::Section).into());
            layout.theme.font_weight = Some(ThemeToken::Weight(TextWeight::Semibold).into());
        }
        layout.width = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
    }
    let cancelled = text.clone();
    on_mount(move |cx| {
        let Some(node) = input.get_untracked() else {
            return;
        };
        let entity = Entity::<TextArea>::from_stable_id(node);
        if adding.is_some()
            && let Some(document) = cx.world().document_of(node)
        {
            let _ = cx.focus_node(document, node);
        }
        let _ = cx.on_key(entity, move |key| {
            if key.state != nana_ui::KeyState::Pressed || key.logical.0.as_ref() != "Escape" {
                return false;
            }
            let typed = cancelled.typed().is_some();
            if typed {
                cancelled.set_typed(None);
            }
            if let Some(adding) = adding {
                adding.set(false);
            }
            typed || adding.is_some()
        });
    });
    let (shown, state, typed) = (text.clone(), text.clone(), text.clone());
    let save = move || text.typed().is_some().then(|| text.save());
    let submit = save.clone();
    bind_target(
        widget(area)
            .label(move || Some(Arc::from(label())))
            .placeholder(placeholder)
            .value(move || shown.typed().unwrap_or_else(|| shown.saved()))
            .bind(move |area| {
                area.read_only = !state.is_editable();
                area.style.layout_mut().opacity = state.is_done().then_some(DONE_OPACITY);
            })
            .on(move |changed: &TextChanged| typed.set_typed(Some(changed.value.to_string())))
            .on_cx(move |_, _: &TextSubmitted, cx| {
                if let Some(message) = submit() {
                    send(cx, message);
                }
            })
            .on_cx(move |_, focus: &FocusWithinChanged, cx| {
                if !focus.focused
                    && let Some(message) = save()
                {
                    send(cx, message);
                }
            }),
        target,
    )
    .node_ref(input)
}
