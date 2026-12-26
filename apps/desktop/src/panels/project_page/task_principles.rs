//! The design principles the agent gets for a task.

use std::sync::Arc;

use lilia_contracts::{AssetUsage, ProjectAssetId};
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{IntoView, computed, dynamic, each, untrack, when, widget};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, IconButton, LengthSpec, MenuItemMark, PopoverAlignment,
    PopoverPlacement, SemanticColorRole, Stack, Text,
};

use super::detail::Shown;
use super::parts::{column, hint, row, section_heading};
use super::run_detail::glyph;
use super::send;
use crate::messages::ProjectPageMsg;
use crate::panels::truncating_text;
use crate::store::{TaskPrinciple, principles_of_task, usage_label};
use crate::target_ids::{self, bind_target};

const ROW_HEIGHT_PX: f32 = 32.0;
const CHECK_PX: f32 = 15.0;

pub(super) fn build_task_principles(shown: &Shown) -> impl IntoView + use<> {
    let (store, task) = (shown.store, shown.task);
    let principles = computed(move || {
        task.with(|task| {
            let task = task.as_ref();
            task.map(|task| principles_of_task(store, task))
                .unwrap_or_default()
        })
    });
    let given = computed(move || principles.with(|(given, _)| given.clone()));
    let to_choose = computed(move || principles.with(|(_, to_choose)| to_choose.clone()));
    let shown = shown.clone();
    when(
        move || principles.with(|(given, to_choose)| !given.is_empty() || !to_choose.is_empty()),
        move || {
            let editable = shown.editable;
            let id = Arc::clone(&shown.id);
            let choice = dynamic(move || to_choose.get(), {
                let shown = shown.clone();
                move |to_choose: &Vec<TaskPrinciple>| {
                    let to_choose = to_choose.clone();
                    let shown = shown.clone();
                    let can_choose = !to_choose.is_empty();
                    when(
                        move || can_choose && editable.get(),
                        move || build_choice(&shown, to_choose.clone()),
                    )
                }
            });
            let nothing = when(
                move || given.with(Vec::is_empty),
                || widget(Text::new("没有选择原则").color(SemanticColorRole::Muted)),
            );
            let shown = shown.clone();
            let rows = each(given, Clone::clone, move |principle| {
                build_row(&shown, Arc::clone(&id), principle)
            });
            widget(column(0.0)).children((
                widget(row(0.0)).children((
                    section_heading(|| String::from("设计原则")),
                    widget(Stack::spacer()),
                    choice,
                )),
                nothing,
                rows,
            ))
        },
    )
}

fn choose(task: &str, principle: &ProjectAssetId, chosen: bool) -> ProjectPageMsg {
    ProjectPageMsg::ChoosePrinciple {
        task_id: task.to_owned(),
        principle: principle.clone(),
        chosen,
    }
}

fn build_choice(shown: &Shown, to_choose: Vec<TaskPrinciple>) -> impl IntoView + use<> {
    let (task, id) = (shown.task, Arc::clone(&shown.id));
    bind_target(
        widget(
            ActionMenu::new()
                .trigger("选择原则")
                .trigger_kind(ButtonKind::Subtle)
                .placement(PopoverPlacement::Bottom)
                .alignment(PopoverAlignment::End),
        )
        .with(move |menu| {
            for TaskPrinciple {
                id: principle,
                title,
                ..
            } in to_choose
            {
                let is_chosen = {
                    let principle = principle.clone();
                    computed(move || {
                        task.with(|task| {
                            let task = task.as_ref();
                            task.is_some_and(|task| task.principle_ids.contains(&principle))
                        })
                    })
                };
                let target = target_ids::task_principle_choice_target_id(principle.as_str());
                let id = Arc::clone(&id);
                menu.add(bind_target(
                    widget(ActionMenuItem::new(title).keep_open(true))
                        .bind(move |item| item.mark = MenuItemMark::Check(is_chosen.get()))
                        .on_cx(move |_, _: &Activate, cx| {
                            send(cx, choose(&id, &principle, !untrack(|| is_chosen.get())));
                        }),
                    target,
                ));
            }
        }),
        target_ids::TASK_PRINCIPLES,
    )
}

fn build_row(shown: &Shown, task: Arc<str>, principle: TaskPrinciple) -> impl IntoView + use<> {
    let editable = shown.editable;
    let TaskPrinciple { id, title, usage } = principle;
    let role = match usage {
        AssetUsage::WithTask => SemanticColorRole::Accent,
        AssetUsage::Always | AssetUsage::Disabled => SemanticColorRole::Muted,
    };
    let note = (usage != AssetUsage::WithTask).then(|| widget(hint()).value(usage_label(usage)));
    let label = format!("移除原则：{title}");
    let remove = when(
        move || usage != AssetUsage::Always && editable.get(),
        move || {
            let (task, id) = (Arc::clone(&task), id.clone());
            let target = target_ids::task_principle_remove_target_id(id.as_str());
            bind_target(
                widget(IconButton::tool(tabler::X, label.clone())).on_cx(
                    move |_, _: &Activate, cx| {
                        send(cx, choose(&task, &id, false));
                    },
                ),
                target,
            )
        },
    );
    widget(row(8.0).min_height(LengthSpec::Px(ROW_HEIGHT_PX))).children((
        glyph(tabler::CHECK, CHECK_PX, role),
        truncating_text(title),
        widget(Stack::spacer()),
        note,
        remove,
    ))
}
