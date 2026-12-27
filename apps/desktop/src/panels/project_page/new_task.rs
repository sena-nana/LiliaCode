use std::sync::Arc;

use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    EntityRef, IntoView, Store, StorePath, button, dynamic, text_area, text_input, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Dialog, DialogToggled, IconButton,
    JustifySpec, LengthSpec, MenuItemMark, SemanticColorRole, Stack, Text,
};
use nana_ui::theme::{SpacingRole, TypeRole};
use nana_ui::{ButtonKind, DialogSize};

use super::list::project_tags;
use super::send;
use crate::messages::ProjectPageMsg;
use crate::store::{
    NewTaskDraftStoreFields, PRIORITIES, ProjectPageStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, priority_label,
};
use crate::target_ids::{self, bind_target};

pub(super) const DIALOG_WIDTH_PX: f32 = 520.0;
pub(super) const DESCRIPTION_HEIGHT_PX: f32 = 72.0;

pub(in crate::panels) fn field(label: &'static str, input: impl IntoView) -> impl IntoView {
    widget(
        Stack::column(6.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Text::new(label)
                .role(TypeRole::Hint)
                .color(SemanticColorRole::Muted),
        ),
        input,
    ))
}

fn build_choices(store: Store<WorkbenchStore>) -> impl IntoView {
    let draft = store.project_page().new_task();
    let priority = dynamic(
        move || (draft.priority().get(), draft.creating().get()),
        move |&(chosen, creating)| {
            let label = format!("优先级：{}", priority_label(chosen));
            bind_target(
                widget(
                    ActionMenu::new()
                        .picker_trigger(None, label)
                        .trigger_kind(ButtonKind::Subtle)
                        .disabled(creating),
                )
                .with(move |menu| {
                    for priority in PRIORITIES {
                        menu.add(
                            widget(ActionMenuItem::new(priority_label(priority)))
                                .bind(move |item| {
                                    item.mark = MenuItemMark::Radio(chosen == priority)
                                })
                                .on(move |_: &Activate| draft.priority().set(priority)),
                        );
                    }
                }),
                target_ids::NEW_TASK_PRIORITY,
            )
        },
    );
    // Only tags the project already uses. New ones are added to the task afterwards.
    let tags = dynamic(
        move || (project_tags(store), draft.creating().get()),
        move |(tags, creating)| {
            if tags.is_empty() {
                return ().into_any();
            }
            let tags = tags.clone();
            bind_target(
                widget(
                    ActionMenu::new()
                        .picker_trigger(None, "标签")
                        .trigger_kind(ButtonKind::Subtle)
                        .disabled(*creating),
                )
                .label(move || {
                    let chosen = draft.tags().get();
                    Arc::from(if chosen.is_empty() {
                        String::from("标签")
                    } else {
                        format!("标签：{}", chosen.join("、"))
                    })
                })
                .with(move |menu| {
                    for tag in &tags {
                        let (marked, toggled) = (tag.clone(), tag.clone());
                        menu.add(
                            widget(ActionMenuItem::new(tag.as_str()).keep_open(true))
                                .bind(move |item| {
                                    item.mark =
                                        MenuItemMark::Check(draft.tags().get().contains(&marked))
                                })
                                .on(move |_: &Activate| {
                                    draft.tags().update(|tags| {
                                        if tags.contains(&toggled) {
                                            tags.retain(|tag| tag != &toggled);
                                        } else {
                                            tags.push(toggled.clone());
                                        }
                                    })
                                }),
                        );
                    }
                }),
                target_ids::NEW_TASK_TAGS,
            )
            .into_any()
        },
    );
    widget(Stack::row(8.0).align(AlignSpec::Center)).children((priority, tags))
}

pub fn build_new_task_dialog(
    store: Store<WorkbenchStore>,
    dialog_ref: EntityRef<Dialog>,
) -> impl IntoView {
    let page = store.project_page();
    let draft = page.new_task();
    let cannot_create = move || draft.creating().get() || draft.title().get().trim().is_empty();
    let create = |label: &'static str, kind: ButtonKind, start_conversation: bool, target| {
        bind_target(
            button(label)
                .kind(kind)
                .disabled(cannot_create)
                .on_cx(move |_, _: &Activate, cx| {
                    send(cx, ProjectPageMsg::CreateTask { start_conversation });
                }),
            target,
        )
    };
    let title = bind_target(
        text_input()
            .label("标题")
            .model(draft.title())
            .disabled(move || draft.creating().get())
            .on_cx(|_, _: &nana_ui::runtime::TextSubmitted, cx| {
                send(
                    cx,
                    ProjectPageMsg::CreateTask {
                        start_conversation: false,
                    },
                );
            }),
        target_ids::NEW_TASK_TITLE,
    );
    let description = bind_target(
        text_area()
            .label("说明")
            .placeholder("可选")
            .model(draft.description())
            .disabled(move || draft.creating().get()),
        target_ids::NEW_TASK_DESCRIPTION,
    )
    .height(LengthSpec::Px(DESCRIPTION_HEIGHT_PX));
    let body = widget(
        Stack::column(14.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        field("标题", title),
        field("说明", description),
        build_choices(store),
    ));
    bind_target(
        widget(Dialog::new("新建任务").size(DialogSize::capped(DIALOG_WIDTH_PX, 92.0)))
            .entity_ref(dialog_ref)
            .open(move || page.new_task_open().get())
            .body(body)
            .close_action(
                widget(IconButton::tool(tabler::X, "关闭"))
                    .on_cx(|_, _: &Activate, cx| send(cx, ProjectPageMsg::HideNewTask)),
            )
            .footer(
                widget(
                    Stack::row(0.0)
                        .gap_step(SpacingRole::Buttons)
                        .justify(JustifySpec::End)
                        .align(AlignSpec::Center)
                        .width(LengthSpec::Fill),
                )
                .children((
                    bind_target(
                        button("取消")
                            .kind(ButtonKind::Ghost)
                            .on_cx(|_, _: &Activate, cx| send(cx, ProjectPageMsg::CancelNewTask)),
                        target_ids::NEW_TASK_CANCEL,
                    ),
                    create(
                        "创建并开始会话",
                        ButtonKind::Subtle,
                        true,
                        target_ids::NEW_TASK_CREATE_AND_START,
                    ),
                    create(
                        "创建",
                        ButtonKind::Primary,
                        false,
                        target_ids::NEW_TASK_CREATE,
                    ),
                )),
            )
            .on_cx(move |_, toggled: &DialogToggled, cx| {
                if !toggled.open && page.new_task_open().get_untracked() {
                    send(cx, ProjectPageMsg::HideNewTask);
                }
            }),
        target_ids::NEW_TASK_DIALOG,
    )
}
