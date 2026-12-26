use std::sync::Arc;

use lilia_contracts::LocalDate;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    EntityRef, IntoView, Store, StorePath, button, computed, text_area, text_input, untrack, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Dialog, DialogToggled, IconButton, JustifySpec, LengthSpec,
    PopoverAlignment, SemanticColorRole, Stack, Text, TextSubmitted,
};
use nana_ui::theme::SpacingRole;
use nana_ui::{ButtonKind, DialogSize};

use super::date_field::{DateField, build_date_field};
use super::dependencies::{DIALOG_WIDTH_PX, RelatedTask, open_tasks};
use super::new_task::{self, field};
use super::parts::{column, row};
use super::send;
use crate::messages::MilestoneMsg;
use crate::store::{
    NewMilestoneDraftStoreFields, ProjectPageStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, overview_of, tasks_of, today,
};
use crate::target_ids::{self, bind_target};

pub(super) fn buttons(actions: impl IntoView) -> impl IntoView {
    widget(
        Stack::row(0.0)
            .gap_step(SpacingRole::Buttons)
            .justify(JustifySpec::End)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill),
    )
    .children(actions)
}

pub fn build_new_milestone_dialog(
    store: Store<WorkbenchStore>,
    dialog_ref: EntityRef<Dialog>,
) -> impl IntoView {
    let page = store.project_page();
    let draft = page.new_milestone();
    let creating = move || draft.creating().get();
    let title = bind_target(
        text_input()
            .label("标题")
            .model(draft.title())
            .disabled(creating)
            .on_cx(|_, _: &TextSubmitted, cx| send(cx, MilestoneMsg::Create)),
        target_ids::NEW_MILESTONE_TITLE,
    );
    let description = bind_target(
        text_area()
            .label("说明")
            .placeholder("可选")
            .model(draft.description())
            .disabled(creating),
        target_ids::NEW_MILESTONE_DESCRIPTION,
    )
    .height(LengthSpec::Px(new_task::DESCRIPTION_HEIGHT_PX));
    let today = computed(move || today(store));
    let start = computed(move || draft.start_date().get());
    let due = computed(move || draft.due_date().get());
    let editable = computed(move || !draft.creating().get());
    let dates = widget(row(8.0)).children((
        build_date_field(DateField {
            name: "开始日期",
            target: target_ids::NEW_MILESTONE_START,
            value: start,
            range: move || (None, untrack(|| due.get())),
            today,
            alignment: PopoverAlignment::Start,
            editable,
            choose: move |date: Option<LocalDate>| draft.start_date().set(date),
        }),
        widget(Text::new("至").color(SemanticColorRole::Muted)),
        build_date_field(DateField {
            name: "截止日期",
            target: target_ids::NEW_MILESTONE_DUE,
            value: due,
            range: move || (untrack(|| start.get()), None),
            today,
            alignment: PopoverAlignment::End,
            editable,
            choose: move |date: Option<LocalDate>| draft.due_date().set(date),
        }),
    ));
    let body = widget(column(14.0)).children((
        field("标题", title),
        field("说明", description),
        field("日期", dates),
    ));
    bind_target(
        widget(Dialog::new("新建里程碑").size(DialogSize::capped(new_task::DIALOG_WIDTH_PX, 92.0)))
            .entity_ref(dialog_ref)
            .open(move || page.new_milestone_open().get())
            .body(body)
            .close_action(
                widget(IconButton::tool(tabler::X, "关闭"))
                    .on_cx(|_, _: &Activate, cx| send(cx, MilestoneMsg::HideNew)),
            )
            .footer(buttons((
                bind_target(
                    button("取消")
                        .kind(ButtonKind::Ghost)
                        .on_cx(|_, _: &Activate, cx| send(cx, MilestoneMsg::CancelNew)),
                    target_ids::NEW_MILESTONE_CANCEL,
                ),
                bind_target(
                    button("创建")
                        .kind(ButtonKind::Primary)
                        .disabled(move || creating() || draft.title().get().trim().is_empty())
                        .on_cx(|_, _: &Activate, cx| send(cx, MilestoneMsg::Create)),
                    target_ids::NEW_MILESTONE_CREATE,
                ),
            )))
            .on_cx(move |_, toggled: &DialogToggled, cx| {
                if !toggled.open && page.new_milestone_open().get_untracked() {
                    send(cx, MilestoneMsg::HideNew);
                }
            }),
        target_ids::NEW_MILESTONE_DIALOG,
    )
}

/// Asks before a milestone with unfinished tasks is completed.
pub fn build_complete_early_dialog(
    store: Store<WorkbenchStore>,
    dialog_ref: EntityRef<Dialog>,
) -> impl IntoView {
    let page = store.project_page();
    let unfinished = computed(move || {
        let Some(id) = page.complete_early().get() else {
            return Vec::new();
        };
        let today = today(store);
        let open = overview_of(store, &id, today)
            .map(|shown| shown.progress.unfinished)
            .unwrap_or_default();
        page.tasks().with(|tasks| {
            let open = tasks_of(&id, tasks).filter(|task| open.contains(&task.id));
            let mut open: Vec<_> = open.collect();
            super::list::sort_as_listed(&mut open);
            open.into_iter()
                .map(|task| RelatedTask::with_waiting(task, tasks))
                .collect()
        })
    });
    let count = move || unfinished.with(|tasks: &Vec<RelatedTask>| tasks.len());
    let body = widget(column(12.0)).children((
        open_tasks("没有完成的任务", unfinished),
        widget(Text::new("完成里程碑不会修改这些任务。").color(SemanticColorRole::Muted)),
    ));
    bind_target(
        widget(Dialog::new("").size(DialogSize::capped(DIALOG_WIDTH_PX, 92.0)))
            .entity_ref(dialog_ref)
            .bind(move |dialog| {
                dialog.title = Arc::from(format!("还有 {} 个任务没有完成", count()));
            })
            .open(move || count() > 0)
            .body(body)
            .footer(buttons((
                bind_target(
                    button("取消")
                        .kind(ButtonKind::Ghost)
                        .on(move |_: &Activate| page.complete_early().set(None)),
                    target_ids::COMPLETE_EARLY_CANCEL,
                ),
                bind_target(
                    button("仍要完成").kind(ButtonKind::Primary).on_cx(
                        move |_, _: &Activate, cx| {
                            if let Some(id) = page.complete_early().get_untracked() {
                                send(cx, MilestoneMsg::CompleteAnyway(id));
                            }
                        },
                    ),
                    target_ids::COMPLETE_EARLY_CONFIRM,
                ),
            )))
            .on(move |toggled: &DialogToggled| {
                if !toggled.open && page.complete_early().get_untracked().is_some() {
                    page.complete_early().set(None);
                }
            }),
        target_ids::COMPLETE_EARLY_DIALOG,
    )
}
