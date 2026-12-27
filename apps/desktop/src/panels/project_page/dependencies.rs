//! What a task waits for and what waits for it.

use std::sync::Arc;

use lilia_contracts::{ProductTask, ProductTaskStatus, TaskId};
use lilia_product::{TaskChange, readiness};
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    Computed, EntityRef, IntoView, Store, StorePath, button, computed, dynamic, each, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Dialog, DialogToggled, IconButton,
    JustifySpec, LengthSpec, ListItem, ListItemRole, MenuItemMark, PopoverAlignment, ScrollAxes,
    ScrollView, SemanticColorRole, Stack, Text,
};
use nana_ui::theme::{RadiusTier, SpacingRole};
use nana_ui::{ButtonKind, DialogSize};

use super::detail::Shown;
use super::list::sort_as_listed;
use super::parts::{column, hint, row, section_heading, select_chip};
use super::picker::{TaskPicker, build_task_picker};
use super::{send, status_glyph};
use crate::messages::ProjectPageMsg;
use crate::panels::truncating_text;
use crate::store::{
    ProjectPageStoreStoreFields, ProjectPageView, WorkbenchStore, WorkbenchStoreStoreFields,
    dependency_choices, show_project_view, shown_task, status_label, waiting_for,
};
use crate::target_ids::{self, bind_target};

pub(super) const ROW_HEIGHT_PX: f32 = 32.0;
/// The half row shows that there are more.
pub(super) const OPEN_LIST_MAX_PX: f32 = ROW_HEIGHT_PX * 8.5;
pub(super) const DIALOG_WIDTH_PX: f32 = 440.0;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct RelatedTask {
    pub id: String,
    pub title: String,
    /// `None` if the task cannot be read.
    status: Option<ProductTaskStatus>,
    pub archived: bool,
    /// How many tasks one that is still to do waits for, where that is of interest.
    waiting: usize,
    deleted: bool,
}

impl RelatedTask {
    fn of(task: &ProductTask) -> Self {
        Self {
            id: task.id.as_str().to_owned(),
            title: task.title.clone(),
            status: Some(task.status),
            archived: task.archived,
            waiting: 0,
            deleted: false,
        }
    }

    pub(super) fn deleted(id: &str, title: &str) -> Self {
        Self {
            id: id.to_owned(),
            title: title.to_owned(),
            status: None,
            archived: false,
            waiting: 0,
            deleted: true,
        }
    }

    /// Says of a task that waits for others how many they are.
    pub(super) fn with_waiting(task: &ProductTask, tasks: &[ProductTask]) -> Self {
        let waiting = match task.status {
            ProductTaskStatus::Todo => readiness(task, tasks).waiting_for.len(),
            _ => 0,
        };
        Self {
            waiting,
            ..Self::of(task)
        }
    }

    pub(super) fn is_done(&self) -> bool {
        self.status == Some(ProductTaskStatus::Done)
    }

    /// An archived task nobody can finish says so, because that is what keeps the others waiting.
    fn state(&self) -> String {
        if self.deleted {
            String::from("已删除")
        } else if self.archived && !self.is_done() {
            String::from("已归档")
        } else if self.waiting > 0 {
            format!("等待 {} 项", self.waiting)
        } else {
            self.status.map(status_label).unwrap_or_default().to_owned()
        }
    }
}

fn listed<'a>(tasks: impl Iterator<Item = &'a ProductTask>) -> impl Iterator<Item = RelatedTask> {
    let mut tasks: Vec<&ProductTask> = tasks.collect();
    sort_as_listed(&mut tasks);
    tasks.into_iter().map(RelatedTask::of)
}

/// What still has to be done first, then the rest.
fn dependencies_of(task: &ProductTask, tasks: &[ProductTask]) -> Vec<RelatedTask> {
    let is_known = |id: &TaskId| tasks.iter().any(|other| &other.id == id);
    let unreadable = task
        .depends_on
        .iter()
        .filter(|id| !is_known(id))
        .map(|id| RelatedTask {
            id: id.as_str().to_owned(),
            title: String::from("内容已损坏的任务"),
            status: None,
            archived: false,
            waiting: 0,
            deleted: false,
        });
    let known = tasks
        .iter()
        .filter(|other| task.depends_on.contains(&other.id));
    let mut related: Vec<RelatedTask> = listed(known).chain(unreadable).collect();
    related.sort_by_key(RelatedTask::is_done);
    related
}

pub(super) fn build_dependencies(shown: &Shown) -> impl IntoView + use<> {
    let store = shown.store;
    let page = store.project_page();
    let (task, editable) = (shown.task, shown.editable);
    let rows = computed(move || {
        task.with(|task| {
            let task = task.as_ref()?;
            Some(page.tasks().with(|tasks| dependencies_of(task, tasks)))
        })
        .unwrap_or_default()
    });
    let waiting = computed(move || {
        task.with(|task| {
            let task = task.as_ref()?;
            (task.status != ProductTaskStatus::Done).then(|| {
                page.tasks()
                    .with(|tasks| listed(waiting_for(task, tasks)).collect())
            })
        })
        .unwrap_or_default()
    });
    let heading = section_heading(move || {
        rows.with(|rows| match rows.len() {
            0 => String::from("依赖"),
            all => {
                let done = rows.iter().filter(|row| row.is_done()).count();
                format!("依赖 · {done} / {all}")
            }
        })
    });
    let picker = {
        let shown = shown.clone();
        when(move || editable.get(), move || build_picker(&shown))
    };
    let list = {
        let id = Arc::clone(&shown.id);
        each(rows, Clone::clone, move |dependency| {
            let task_id = Arc::clone(&id);
            let title = dependency.title.clone();
            let target = target_ids::task_dependency_remove_target_id(&dependency.id);
            let removed = TaskId::new(&dependency.id).ok();
            let remove = when(
                move || editable.get(),
                move || {
                    let (task_id, removed) = (Arc::clone(&task_id), removed.clone());
                    bind_target(
                        widget(IconButton::tool(tabler::X, format!("移除依赖：{title}"))).on_cx(
                            move |_, _: &Activate, cx| {
                                if let Some(dependency) = removed.clone() {
                                    send(
                                        cx,
                                        ProjectPageMsg::RemoveDependency {
                                            task_id: task_id.to_string(),
                                            dependency,
                                        },
                                    );
                                }
                            },
                        ),
                        target.clone(),
                    )
                },
            );
            widget(row(4.0)).children((related_task(store, dependency), remove))
        })
    };
    let reminder = {
        let shown = shown.clone();
        when(
            move || rows.with(|rows| !rows.is_empty()),
            move || build_reminder(&shown),
        )
    };
    widget(column(20.0)).children((
        widget(column(0.0)).children((
            widget(row(0.0)).children((heading, widget(Stack::spacer()), picker)),
            list,
            reminder,
        )),
        when(
            move || waiting.with(|rows: &Vec<RelatedTask>| !rows.is_empty()),
            move || {
                widget(column(0.0)).children((
                    section_heading(|| String::from("等待此任务的")),
                    each(waiting, Clone::clone, move |task| related_task(store, task)),
                ))
            },
        ),
    ))
}

/// Opens the task when chosen, unless it cannot be read.
pub(super) fn related_task(store: Store<WorkbenchStore>, task: RelatedTask) -> impl IntoView {
    let target = target_ids::task_related_target_id(&task.id);
    related_task_at(store, task, target)
}

pub(super) fn related_task_at(
    store: Store<WorkbenchStore>,
    task: RelatedTask,
    target: String,
) -> impl IntoView {
    let done = task.is_done();
    let state = task.state();
    let mut item = ListItem::new(format!("{}，{state}", task.title)).role(ListItemRole::Button);
    item.read_only = task.status.is_none();
    item.gap = 9.0;
    item.style.set_control_padding_x(None);
    item.style = item.style.clone().radius(RadiusTier::Md);
    if done || task.status.is_none() {
        item.style.set_foreground(Some(SemanticColorRole::Muted));
    }
    let layout = item.style.layout_mut();
    layout.width = Some(LengthSpec::Fill);
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.min_height = Some(LengthSpec::Px(ROW_HEIGHT_PX));
    layout.flex_shrink = Some(1.0);
    layout.padding_left = Some(LengthSpec::Px(0.0));
    layout.padding_right = Some(LengthSpec::Px(0.0));
    let color = item
        .style
        .foreground_role()
        .unwrap_or(SemanticColorRole::Text);
    // The state stays readable beside a long title.
    let content = widget(row(9.0)).children((
        truncating_text(task.title).foreground(Some(color)),
        widget(Stack::spacer()),
        widget(hint().nowrap(true)).flex_shrink(0.0).value(state),
    ));
    let id = task.id;
    bind_target(
        widget(item)
            .leading(status_glyph(task.status.unwrap_or(ProductTaskStatus::Todo)))
            .content(content)
            .on(move |_: &Activate| {
                let page = store.project_page();
                page.selected().set(id.clone());
                show_project_view(store, ProjectPageView::Tasks);
            }),
        target,
    )
}

fn build_reminder(shown: &Shown) -> impl IntoView + use<> {
    const LABELS: [(bool, &str); 2] = [(true, "提醒我"), (false, "不提醒")];
    let editable = shown.editable;
    let remind = shown.read(|task| task.remind_when_ready);
    let choice = {
        let shown = shown.clone();
        dynamic(
            move || (remind(), editable.get()),
            move |&(remind, editable)| {
                let label = if remind { LABELS[0].1 } else { LABELS[1].1 };
                if !editable {
                    return widget(Text::new(label)).into_any();
                }
                let shown = shown.clone();
                bind_target(
                    widget(
                        ActionMenu::new()
                            .trigger(label)
                            .accessible_name(format!("全部完成后：{label}"))
                            .trigger_kind(ButtonKind::Subtle)
                            .compact_trigger(true)
                            .alignment(PopoverAlignment::End),
                    )
                    .trigger(select_chip((), label))
                    .with(move |menu| {
                        for (wanted, label) in LABELS {
                            let shown = shown.clone();
                            menu.add(bind_target(
                                widget(ActionMenuItem::new(label))
                                    .bind(move |item| {
                                        item.mark = MenuItemMark::Radio(wanted == remind);
                                    })
                                    .on_cx(move |_, _: &Activate, cx| {
                                        if wanted != remind {
                                            let change = TaskChange::SetReadyReminder(wanted);
                                            send(cx, shown.change(change));
                                        }
                                    }),
                                target_ids::task_ready_reminder_choice_target_id(wanted),
                            ));
                        }
                    }),
                    target_ids::TASK_READY_REMINDER,
                )
                .into_any()
            },
        )
    };
    widget(row(8.0).with_layout(|layout| layout.padding_top = Some(LengthSpec::Px(6.0)))).children(
        (
            widget(
                Text::new("全部完成后")
                    .color(SemanticColorRole::Muted)
                    .nowrap(true),
            ),
            widget(Stack::spacer()),
            choice,
        ),
    )
}

fn build_picker(shown: &Shown) -> impl IntoView + use<> {
    let (store, task) = (shown.store, shown.task);
    let id = Arc::clone(&shown.id);
    build_task_picker(TaskPicker {
        label: "添加依赖",
        target: target_ids::TASK_ADD_DEPENDENCY,
        choices: move |search: &str| {
            task.with(|task| {
                let tasks = store.project_page().tasks();
                let task = task.as_ref()?;
                Some(tasks.with(|tasks| dependency_choices(task, tasks, search)))
            })
            .unwrap_or_default()
        },
        choose: move |dependency| ProjectPageMsg::AddDependency {
            task_id: id.to_string(),
            dependency,
        },
    })
}

/// The tasks a dialog asks about, which it has room for whatever their number.
pub(super) fn open_tasks(label: &'static str, tasks: Computed<Vec<RelatedTask>>) -> impl IntoView {
    let rows = each(tasks, Clone::clone, |task| {
        let state = task.state();
        widget(row(9.0).with_layout(|layout| {
            layout.min_height = Some(LengthSpec::Px(ROW_HEIGHT_PX));
        }))
        .children((
            task.status.map(status_glyph),
            truncating_text(task.title),
            widget(Stack::spacer()),
            widget(hint().nowrap(true)).flex_shrink(0.0).value(state),
        ))
    });
    widget(
        ScrollView::new(ScrollAxes::Vertical)
            .label(label)
            .with_layout(|layout| {
                layout.width = Some(LengthSpec::Fill);
                layout.min_width = Some(LengthSpec::Px(0.0));
                layout.max_height = Some(LengthSpec::Px(OPEN_LIST_MAX_PX));
            }),
    )
    .children(widget(column(0.0)).children(rows))
}

/// Asks before a conversation is started for a task that still waits for others.
pub fn build_start_early_dialog(
    store: Store<WorkbenchStore>,
    dialog_ref: EntityRef<Dialog>,
) -> impl IntoView {
    let page = store.project_page();
    let open = computed(move || {
        let task = page
            .start_early()
            .get()
            .and_then(|id| shown_task(store, &id));
        task.map(|task| {
            page.tasks().with(|tasks| {
                let mut open = dependencies_of(&task, tasks);
                open.retain(|task| task.status.is_some() && !task.is_done());
                open
            })
        })
        .unwrap_or_default()
    });
    let count = move || {
        let task = page
            .start_early()
            .get()
            .and_then(|id| shown_task(store, &id));
        task.map_or(0, |task| {
            page.tasks()
                .with(|tasks| readiness(&task, tasks).waiting_for.len())
        })
    };
    let body = widget(column(12.0)).children((
        open_tasks("还没有完成的依赖", open),
        widget(Text::new("现在开始不会移除这些依赖。").color(SemanticColorRole::Muted)),
    ));
    bind_target(
        widget(Dialog::new("").size(DialogSize::capped(DIALOG_WIDTH_PX, 92.0)))
            .entity_ref(dialog_ref)
            .bind(move |dialog| {
                dialog.title = Arc::from(format!("还有 {} 个依赖没有完成", count()));
            })
            .open(move || count() > 0)
            .body(body)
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
                            .on(move |_: &Activate| page.start_early().set(None)),
                        target_ids::START_EARLY_CANCEL,
                    ),
                    bind_target(
                        button("仍要开始").kind(ButtonKind::Primary).on_cx(
                            move |_, _: &Activate, cx| {
                                if let Some(id) = page.start_early().get_untracked() {
                                    send(cx, ProjectPageMsg::StartAnyway(id));
                                }
                            },
                        ),
                        target_ids::START_EARLY_CONFIRM,
                    ),
                )),
            )
            .on(move |toggled: &DialogToggled| {
                if !toggled.open && page.start_early().get_untracked().is_some() {
                    page.start_early().set(None);
                }
            }),
        target_ids::START_EARLY_DIALOG,
    )
}
