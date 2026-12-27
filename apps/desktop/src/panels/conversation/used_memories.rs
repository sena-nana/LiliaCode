//! The memories that an answer was given, and what the user thinks of them.

use lilia_contracts::{
    MemoryFeedback, MemoryReason, MemoryState, ProductMemory, ProjectId, TimelineRecalledMemory,
};
use lilia_product::{MemoryChange, MemoryPatch, MemoryPlace};
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, Computed, El, IntoProp, IntoView, Store, StorePath, computed, dynamic, use_context,
    when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, Chip, ControlSize, LengthSpec,
    PopoverAlignment, PopoverPlacement, SemanticColorRole, Stack, Text,
};
use nana_ui::theme::{SpacingStep, TypeRole};
use nana_ui::{ButtonKind, Icon};
use nana_ui_core::FlexWrap;

use crate::messages::{DesktopMessage, MemoryMsg};
use crate::panels::truncating_text;
use crate::store::{
    MemoriesStoreStoreFields, MemoryUse, WorkbenchStore, WorkbenchStoreStoreFields,
    active_conversation_project_id, place_name,
};
use crate::target_ids::{
    bind_target, memory_use_target_id, used_memories_read_again_target_id, used_memories_target_id,
    used_memories_view_target_id,
};
use crate::timeline::{TimelineEntryRow, TimelineEntryRowStoreFields};

/// Below the text of the line, beside its icon.
const INDENT_PX: f32 = 21.0;

/// What became of a memory since.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Now {
    Unknown,
    Gone,
    Is(MemoryState),
}

pub(super) fn build_used_memories<P>(row: P) -> impl IntoView
where
    P: StorePath<Value = TimelineEntryRow> + TimelineEntryRowStoreFields,
{
    let wb = use_context::<Store<WorkbenchStore>>();
    dynamic(
        move || (row.turn_id().get(), row.recalled_memories().get()),
        move |(turn, used)| match (wb, turn) {
            (Some(store), Some(turn)) if !used.is_empty() => build_line(store, turn, used),
            _ => ().into_any(),
        },
    )
}

fn build_line(
    store: Store<WorkbenchStore>,
    turn: &str,
    used: &[TimelineRecalledMemory],
) -> AnyView {
    let memories = store.memories();
    let is_open = {
        let turn = turn.to_owned();
        computed(move || memories.open_uses().with(|open| open.contains(&turn)))
    };
    let line = {
        let target = used_memories_target_id(turn);
        let turn = turn.to_owned();
        bind_target(
            widget(
                Button::new(format!("使用了 {} 条记忆", used.len()))
                    .kind(ButtonKind::Ghost)
                    .size(ControlSize::Small),
            )
            .bind(move |line| {
                let is_open = is_open.get();
                line.icon = Some(tabler::BRAIN);
                line.trailing_icon = Some(if is_open {
                    tabler::CHEVRON_UP
                } else {
                    tabler::CHEVRON_DOWN
                });
                line.expanded = Some(is_open);
                line.style.set_foreground(Some(SemanticColorRole::Muted));
            })
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(MemoryMsg::ToggleUses(turn.clone())));
            }),
            target,
        )
    };
    let (turn, used) = (turn.to_owned(), used.to_vec());
    let rows = when(
        move || is_open.get(),
        move || {
            let rows: Vec<_> = used
                .iter()
                .map(|used| build_use(store, &turn, used))
                .collect();
            // Older logs do not name the memories, so they can only be looked for.
            let is_old = used.iter().any(|used| used.provided.is_none());
            widget(
                filling(Stack::column(0.0).gap_step(SpacingStep::Sm))
                    .with_layout(|layout| layout.padding_left = Some(LengthSpec::Px(INDENT_PX))),
            )
            .children((
                rows,
                is_old.then(|| {
                    bind_target(
                        subtle("查看记忆", || MemoryMsg::ViewUsed(None)),
                        used_memories_view_target_id(&turn),
                    )
                }),
                when(move || !is_old && memories.read_failed().get(), {
                    let target = used_memories_read_again_target_id(&turn);
                    move || {
                        problem(
                            "没有读到这些记忆现在的状态",
                            bind_target(subtle("再试一次", || MemoryMsg::Load), target.clone()),
                        )
                    }
                }),
            ))
        },
    );
    widget(filling(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Start),
    ))
    .children((line, rows))
    .into_any()
}

fn filling(stack: Stack) -> Stack {
    stack.width(LengthSpec::Fill).min_width(LengthSpec::Px(0.0))
}

fn subtle(label: &'static str, message: impl Fn() -> MemoryMsg + Send + 'static) -> El<Button> {
    widget(
        Button::new(label)
            .kind(ButtonKind::Subtle)
            .size(ControlSize::Small),
    )
    .on_cx(move |_, _: &Activate, cx| {
        cx.dispatch_program_all(DesktopMessage::from(message()));
    })
}

fn quiet(text: &'static str) -> impl IntoView {
    widget(
        Text::new(text)
            .role(TypeRole::Hint)
            .color(SemanticColorRole::Muted)
            .nowrap(true),
    )
}

fn problem(text: &'static str, again: impl IntoView) -> impl IntoView {
    widget(filling(
        Stack::row(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center),
    ))
    .children((
        widget(
            Text::new(text)
                .role(TypeRole::Hint)
                .color(SemanticColorRole::Danger),
        )
        .flex_shrink(1.0),
        again,
    ))
}

fn scope_name(scope: &str) -> &'static str {
    match scope {
        "project" => "项目",
        "conversation" | "task" => "会话",
        _ => "全局",
    }
}

fn build_use(store: Store<WorkbenchStore>, turn: &str, used: &TimelineRecalledMemory) -> AnyView {
    let name = used.title.clone();
    let title = truncating_text(name.clone());
    let scope = scope_name(&used.scope);
    let Some(provided) = used.provided.clone() else {
        return build_row(title, about_text(scope.to_owned()), ()).into_any();
    };
    let place = MemoryUse {
        turn: turn.to_owned(),
        id: provided.id.as_str().to_owned(),
    };
    let memories = store.memories();
    let current: Computed<Option<ProductMemory>> = {
        let id = provided.id.clone();
        computed(move || {
            let find = |all: &Vec<ProductMemory>| all.iter().find(|one| one.id == id).cloned();
            memories.all().with(find)
        })
    };
    let now = computed(
        move || match current.with(|it| it.as_ref().map(|it| it.state)) {
            Some(state) => Now::Is(state),
            None if memories.loaded().get() => Now::Gone,
            None => Now::Unknown,
        },
    );
    let reason = match provided.reason {
        MemoryReason::Always => "始终提供",
        MemoryReason::Matched => "与这条消息相关",
    };
    let version = provided.version;
    let is_newer = computed(move || {
        current.with(|memory| {
            let memory = memory.as_ref();
            memory.is_some_and(|memory| memory.version > version)
        })
    });
    let is_of_project = used.scope == "project";
    // The memory may be elsewhere by now, but a project only provides its own.
    let provided_by = move || {
        let project = is_of_project.then(|| active_conversation_project_id(store));
        let project = project.and_then(|id| ProjectId::new(id).ok());
        let name = project.map(|id| place_name(store, Some(&MemoryPlace::Project(id))));
        format!("{} ·", name.as_deref().unwrap_or(scope))
    };
    let about = (
        about_text(provided_by),
        about_text(move || {
            let separator = if is_newer.get() { " ·" } else { "" };
            format!("{reason}{separator}")
        }),
        when(
            move || is_newer.get(),
            || about_text(String::from("之后有修改")),
        ),
    );
    let text = {
        let (place, text) = (place.clone(), provided.text.clone());
        when(
            move || memories.shown_texts().with(|shown| shown.contains(&place)),
            move || {
                widget(
                    Text::new(text.clone())
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Text),
                )
                .width(LengthSpec::Fill)
            },
        )
    };
    let failed = {
        let place = place.clone();
        let id = place.id.clone();
        when(
            move || {
                memories
                    .failed_uses()
                    .with(|failed| failed.contains_key(&id))
            },
            move || {
                let again = place.clone();
                problem(
                    "没有保存成功",
                    bind_target(
                        subtle("再试一次", move || {
                            MemoryMsg::ChangeUsedAgain(again.clone())
                        }),
                        memory_use_target_id("again", &place),
                    ),
                )
            },
        )
    };
    let actions = dynamic(
        move || now.get(),
        move |now| build_actions(store, &place, &name, *now, is_newer, current),
    );
    let title = title.foreground(move || {
        let is_used = matches!(now.get(), Now::Is(MemoryState::Active) | Now::Unknown);
        Some(if is_used {
            SemanticColorRole::Text
        } else {
            SemanticColorRole::Muted
        })
    });
    widget(filling(Stack::column(0.0).gap_step(SpacingStep::Xxs)))
        .children((build_row(title, about, actions), text, failed))
        .into_any()
}

/// Breaks the line between its parts, not within one.
fn about_text(value: impl IntoProp<String>) -> El<Text> {
    widget(
        Text::new("")
            .role(TypeRole::Hint)
            .color(SemanticColorRole::Muted)
            .truncating(),
    )
    .max_width(LengthSpec::Percent(100.0))
    .value(value)
}

fn build_row(title: impl IntoView, about: impl IntoView, actions: impl IntoView) -> impl IntoView {
    widget(filling(
        Stack::row(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center),
    ))
    .children((
        widget(
            Stack::column(1.0)
                .width(LengthSpec::Px(0.0))
                .grow(1.0)
                .shrink(1.0),
        )
        .children((
            title,
            widget(
                filling(Stack::row(0.0).gap_step(SpacingStep::Xs))
                    .with_layout(|layout| layout.flex_wrap = FlexWrap::Wrap),
            )
            .children(about),
        )),
        actions,
    ))
}

fn build_actions(
    store: Store<WorkbenchStore>,
    place: &MemoryUse,
    title: &str,
    now: Now,
    is_newer: Computed<bool>,
    current: Computed<Option<ProductMemory>>,
) -> AnyView {
    let row = || {
        widget(
            Stack::row(0.0)
                .gap_step(SpacingStep::Xs)
                .align(AlignSpec::Center)
                .shrink(0.0),
        )
    };
    match now {
        Now::Unknown => ().into_any(),
        Now::Gone => row()
            .children((quiet("已删除"), build_text_button(store, place)))
            .into_any(),
        Now::Is(MemoryState::Active) => row()
            .children((
                build_feedback(place, title, MemoryFeedback::Useful, current),
                build_feedback(place, title, MemoryFeedback::Useless, current),
                build_menu(store, place, true, is_newer),
            ))
            .into_any(),
        Now::Is(MemoryState::Disabled) => {
            let undone = place.clone();
            let enable = MemoryChange::SetState(MemoryState::Active);
            row()
                .children((
                    quiet("已停用"),
                    bind_target(
                        subtle("撤销", move || {
                            MemoryMsg::ChangeUsed(undone.clone(), enable.clone())
                        }),
                        memory_use_target_id("undo", place),
                    ),
                    build_menu(store, place, false, is_newer),
                ))
                .into_any()
        }
        Now::Is(MemoryState::Archived) => row()
            .children((quiet("已归档"), build_menu(store, place, false, is_newer)))
            .into_any(),
    }
}

/// What the user thinks of the memory. A second press takes it back.
fn build_feedback(
    place: &MemoryUse,
    title: &str,
    feedback: MemoryFeedback,
    current: Computed<Option<ProductMemory>>,
) -> impl IntoView + use<> {
    let (label, action) = match feedback {
        MemoryFeedback::Useless => ("无用", "useless"),
        _ => ("有用", "useful"),
    };
    let is_chosen = move || {
        current.with(|memory| {
            let memory = memory.as_ref();
            memory.is_some_and(|memory| memory.feedback == feedback)
        })
    };
    let target = memory_use_target_id(action, place);
    let place = place.clone();
    bind_target(
        widget(
            Chip::new(label)
                .size(ControlSize::Small)
                .accessible_name(format!("{label}：{title}")),
        )
        .bind(move |chip| chip.selected = is_chosen())
        .on_cx(move |chip, _: &Activate, cx| {
            let feedback = if chip.selected {
                MemoryFeedback::None
            } else {
                feedback
            };
            let change = MemoryChange::Edit(MemoryPatch {
                feedback: Some(feedback),
                ..MemoryPatch::default()
            });
            let message = MemoryMsg::ChangeUsed(place.clone(), change);
            cx.dispatch_program_all(DesktopMessage::from(message));
        }),
        target,
    )
}

fn text_label(
    store: Store<WorkbenchStore>,
    place: &MemoryUse,
) -> impl Fn() -> &'static str + use<> {
    let place = place.clone();
    move || {
        let is_shown = store
            .memories()
            .shown_texts()
            .with(|shown| shown.contains(&place));
        if is_shown {
            "收起内容"
        } else {
            "当时的内容"
        }
    }
}

fn build_text_button(store: Store<WorkbenchStore>, place: &MemoryUse) -> impl IntoView + use<> {
    let label = text_label(store, place);
    let toggled = place.clone();
    bind_target(
        subtle("", move || MemoryMsg::ToggleUsedText(toggled.clone()))
            .bind(move |button| button.label = label().to_owned()),
        memory_use_target_id("text", place),
    )
}

fn item(
    place: &MemoryUse,
    label: &'static str,
    icon: Icon,
    action: &str,
    message: fn(MemoryUse) -> MemoryMsg,
) -> El<ActionMenuItem> {
    let target = memory_use_target_id(action, place);
    let place = place.clone();
    let item = widget(ActionMenuItem::new(label).leading(icon));
    bind_target(
        item.on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::from(message(place.clone())));
        }),
        target,
    )
}

/// `is_newer`: whether it says something else than at that time.
fn build_menu(
    store: Store<WorkbenchStore>,
    place: &MemoryUse,
    is_active: bool,
    is_newer: Computed<bool>,
) -> impl IntoView + use<> {
    let disable = is_active.then(|| {
        item(place, "停用", tabler::MINUS, "disable", |place| {
            MemoryMsg::ChangeUsed(place, MemoryChange::SetState(MemoryState::Disabled))
        })
    });
    let view = item(place, "查看", tabler::SEARCH, "view", |place| {
        MemoryMsg::ViewUsed(Some(place.id))
    });
    let text = {
        let place = place.clone();
        when(
            move || is_newer.get(),
            move || {
                let label = text_label(store, &place);
                item(
                    &place,
                    "",
                    tabler::HISTORY,
                    "text",
                    MemoryMsg::ToggleUsedText,
                )
                .bind(move |item| item.label = label().into())
            },
        )
    };
    bind_target(
        widget(
            ActionMenu::new()
                .trigger_icon(tabler::DOTS, "更多操作")
                .trigger_kind(ButtonKind::Ghost)
                .compact_trigger(true)
                .placement(PopoverPlacement::Bottom)
                .alignment(PopoverAlignment::End),
        )
        .children((disable, view, text)),
        memory_use_target_id("menu", place),
    )
}
