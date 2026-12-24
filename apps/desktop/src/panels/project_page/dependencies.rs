//! What a task waits for and what waits for it.

use std::sync::Arc;

use lilia_contracts::{ProductTask, ProductTaskStatus, TaskId};
use lilia_product::{TaskChange, readiness};
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    EntityRef, IntoView, NodeRef, Store, StorePath, button, computed, dynamic, each, entity_ref, node_ref, on_mount,
    search_input, signal, use_context, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, ControlSize, Dialog, DialogToggled, Entity,
    IconButton, JustifySpec, LengthSpec, ListItem, ListItemRole, MenuItemMark, Popover,
    PopoverAlignment, PopoverPlacement, PopoverToggled, ScrollAxes, ScrollView, SemanticColorRole,
    Stack, Text, TextInput,
};
use nana_ui::theme::{RadiusTier, SpacingRole, TypeRole};
use nana_ui::{ButtonKind, DialogSize};

use super::detail::{Shown, hint, section_heading, select_chip};
use super::list::sort_as_listed;
use super::{send, status_glyph};
use crate::messages::ProjectPageMsg;
use crate::panels::truncating_text;
use crate::store::{
    DependencyChoice, ProjectPageStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    dependency_choices, shown_task, status_label, waiting_for,
};
use crate::target_ids::{self, bind_target};
use crate::view::DesktopDispatcher;

const ROW_HEIGHT_PX: f32 = 32.0;
const PICKER_WIDTH_PX: f32 = 330.0;
const PICKER_LIST_MAX_PX: f32 = 280.0;
const OPEN_LIST_MAX_PX: f32 = ROW_HEIGHT_PX * 8.0;
const CHOICE_HEIGHT_PX: f32 = 34.0;
const DIALOG_WIDTH_PX: f32 = 440.0;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RelatedTask {
    id: String,
    title: String,
    /// `None` if the task cannot be read.
    status: Option<ProductTaskStatus>,
    archived: bool,
}

impl RelatedTask {
    fn of(task: &ProductTask) -> Self {
        Self {
            id: task.id.as_str().to_owned(),
            title: task.title.clone(),
            status: Some(task.status),
            archived: task.archived,
        }
    }

    fn is_done(&self) -> bool {
        self.status == Some(ProductTaskStatus::Done)
    }

    /// An archived task nobody can finish says so, because that is what keeps the others waiting.
    fn state(&self) -> &'static str {
        if self.archived && !self.is_done() {
            "已归档"
        } else {
            self.status.map(status_label).unwrap_or_default()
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
        });
    let known = tasks
        .iter()
        .filter(|other| task.depends_on.contains(&other.id));
    let mut related: Vec<RelatedTask> = listed(known).chain(unreadable).collect();
    related.sort_by_key(RelatedTask::is_done);
    related
}

fn column(gap: f32) -> Stack {
    Stack::column(gap)
        .width(LengthSpec::Fill)
        .min_width(LengthSpec::Px(0.0))
}

fn row(gap: f32) -> Stack {
    Stack::row(gap)
        .align(AlignSpec::Center)
        .width(LengthSpec::Fill)
        .min_width(LengthSpec::Px(0.0))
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
fn related_task(store: Store<WorkbenchStore>, task: RelatedTask) -> impl IntoView {
    let done = task.is_done();
    let state = task.state();
    let mut item = ListItem::new(format!("{}，{state}", task.title)).role(ListItemRole::Button);
    item.read_only = task.status.is_none();
    item.gap = 9.0;
    item.style.control_padding_x = None;
    item.style = item.style.clone().radius(RadiusTier::Md);
    if done || task.status.is_none() {
        item.style.foreground = Some(SemanticColorRole::Muted);
    }
    let layout = item.style.layout_mut();
    layout.width = Some(LengthSpec::Fill);
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.min_height = Some(LengthSpec::Px(ROW_HEIGHT_PX));
    layout.flex_shrink = Some(1.0);
    layout.padding_left = Some(LengthSpec::Px(0.0));
    layout.padding_right = Some(LengthSpec::Px(0.0));
    let color = item.style.foreground.unwrap_or(SemanticColorRole::Text);
    // The state stays readable beside a long title.
    let content = widget(row(9.0)).children((
        truncating_text(task.title).foreground(Some(color)),
        widget(Stack::spacer()),
        widget(hint().nowrap(true)).flex_shrink(0.0).value(state.to_owned()),
    ));
    let target = target_ids::task_related_target_id(&task.id);
    let id = task.id;
    bind_target(
        widget(item)
            .leading(status_glyph(task.status.unwrap_or(ProductTaskStatus::Todo)))
            .content(content)
            .on(move |_: &Activate| store.project_page().selected().set(id.clone())),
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
                    .trigger(select_chip(None, label))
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
    let open = signal(false);
    // Counts how often the search ended by a key or a choice. After a press elsewhere the focus
    // belongs there.
    let left = signal(0_usize);
    let trigger = node_ref();
    let shown = shown.clone();
    let content = when(
        move || open.get(),
        move || {
            build_choices(&shown, move || {
                open.set(false);
                left.update(|left| *left += 1);
            })
        },
    );
    let refocus = dynamic(
        move || left.get(),
        move |left| {
            if *left > 0 {
                on_mount(move |cx| {
                    if let Some(node) = trigger.get_untracked()
                        && let Some(document) = cx.world().document_of(node)
                    {
                        let _ = cx.focus_node(document, node);
                    }
                });
            }
        },
    );
    let popover = Popover::new()
        .trigger_icon(tabler::PLUS, "添加依赖")
        .trigger_kind(ButtonKind::Ghost)
        .compact_trigger(true)
        .placement(PopoverPlacement::Bottom)
        .alignment(PopoverAlignment::End)
        .width(PICKER_WIDTH_PX)
        .padding(6.0);
    let popover = bind_target(
        widget(popover)
            .node_ref(trigger)
            .bind(move |popover| popover.open = open.get())
            .on(move |toggled: &PopoverToggled| {
                if open.get_untracked() != toggled.open {
                    open.set(toggled.open);
                }
            })
            .children(content),
        target_ids::TASK_ADD_DEPENDENCY,
    );
    (popover, refocus)
}

fn build_choices<C>(shown: &Shown, close: C) -> impl IntoView + use<C>
where
    C: Fn() + Clone + Send + 'static,
{
    let store = shown.store;
    let page = store.project_page();
    let task = shown.task;
    let query = signal(String::new());
    let highlighted = signal(0_usize);
    let choices = computed(move || {
        task.with(|task| {
            let task = task.as_ref()?;
            let search = query.get();
            Some(
                page.tasks()
                    .with(|tasks| dependency_choices(task, tasks, &search)),
            )
        })
        .unwrap_or_default()
    });
    // They come before the others.
    let selectable = move || {
        choices.with(|choices: &Vec<DependencyChoice>| {
            choices.iter().filter(|c| c.refusal.is_none()).count()
        })
    };
    let dispatcher = use_context::<DesktopDispatcher>();
    let id = Arc::clone(&shown.id);
    let choose = {
        let close = close.clone();
        move |choice: &DependencyChoice| {
            if let Some(dispatcher) = &dispatcher {
                let add = ProjectPageMsg::AddDependency {
                    task_id: id.to_string(),
                    dependency: choice.id.clone(),
                };
                dispatcher.dispatch(add.into());
            }
            close();
        }
    };
    let input = node_ref();
    let scroll = entity_ref::<ScrollView>();
    let choose_highlighted = choose.clone();
    let list = each(choices, Clone::clone, move |choice| {
        let own = choice.id.clone();
        let is_highlighted = move || {
            let at = highlighted.get();
            choices.with(|choices| choices.get(at).is_some_and(|other| other.id == own))
        };
        let row = node_ref();
        let follow = {
            let is_highlighted = is_highlighted.clone();
            dynamic(
                move || is_highlighted().then(|| (highlighted.get(), query.get())),
                move |highlight| {
                    let Some((at, _)) = *highlight else {
                        return;
                    };
                    on_mount(move |cx| {
                        let (Some(scroll), Some(row)) = (scroll.get(), row.get_untracked())
                        else {
                            return;
                        };
                        // The first one can be new and without a place yet.
                        let _ = if at == 0 {
                            cx.scroll_to(scroll, Default::default())
                        } else {
                            cx.scroll_into_view(scroll, row, 0.0)
                        };
                    });
                },
            )
        };
        (build_choice(choice, row, is_highlighted, choose.clone()), follow)
    });
    let search = bind_target(widget(row(0.0)), target_ids::TASK_DEPENDENCY_SEARCH).children(
        search_input(query)
            .placeholder("搜索这个项目的任务")
            .accessible_name("搜索这个项目的任务")
            .clear_label("清空搜索")
            .size(ControlSize::Medium)
            .node_ref(input)
            .on_change(move |_| highlighted.set(0)),
    );
    on_mount(move |cx| {
        let Some(node) = input.get_untracked() else {
            return;
        };
        if let Some(document) = cx.world().document_of(node) {
            let _ = cx.focus_node(document, node);
        }
        // Later than the search field, whose own keys these replace.
        on_mount(move |cx| {
            let _ = cx.on_key(Entity::<TextInput>::from_stable_id(node), move |key| {
                if key.state != nana_ui::KeyState::Pressed {
                    return false;
                }
                let count = selectable();
                let at = highlighted.get_untracked();
                match key.logical.0.as_ref() {
                    "ArrowDown" => highlighted.set((at + 1).min(count.saturating_sub(1))),
                    "ArrowUp" => highlighted.set(at.saturating_sub(1)),
                    "Escape" if query.get_untracked().is_empty() => close(),
                    "Escape" => {
                        query.set(String::new());
                        highlighted.set(0);
                    }
                    "Enter" => {
                        let choice = choices.with(|choices| choices.get(at).cloned());
                        if let Some(choice) = choice.filter(|choice| choice.refusal.is_none()) {
                            choose_highlighted(&choice);
                        }
                    }
                    _ => return false,
                }
                true
            });
        });
    });
    widget(column(4.0)).children((
        search,
        when(
            move || choices.with(Vec::is_empty),
            move || {
                widget(row(0.0).padding_xy(10.0, 8.0)).children(widget(hint()).value(move || {
                    String::from(if query.get().trim().is_empty() {
                        "没有可以添加的任务"
                    } else {
                        "没有符合条件的任务"
                    })
                }))
            },
        ),
        widget(
            ScrollView::new(ScrollAxes::Vertical)
                .label("可以添加的任务")
                .with_layout(|layout| {
                    layout.width = Some(LengthSpec::Fill);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.max_height = Some(LengthSpec::Px(PICKER_LIST_MAX_PX));
                }),
        )
        .entity_ref(scroll)
        .children(widget(column(0.0)).children(list)),
    ))
}

fn build_choice(
    choice: DependencyChoice,
    row: NodeRef,
    is_highlighted: impl Fn() -> bool + Send + 'static,
    choose: impl Fn(&DependencyChoice) + Send + 'static,
) -> impl IntoView {
    let refused = choice.refusal.is_some();
    let name = match &choice.refusal {
        Some(refusal) => format!("{}，{refusal}", choice.title),
        None => choice.title.clone(),
    };
    let mut item = ListItem::new(name).disabled(refused);
    item.auto_height = true;
    item.gap = 9.0;
    item.style.control_padding_x = None;
    item.style = item.style.clone().radius(RadiusTier::Md);
    let layout = item.style.layout_mut();
    layout.width = Some(LengthSpec::Fill);
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.min_height = Some(LengthSpec::Px(CHOICE_HEIGHT_PX));
    layout.padding_top = Some(LengthSpec::Px(5.0));
    layout.padding_bottom = Some(LengthSpec::Px(5.0));
    layout.padding_left = Some(LengthSpec::Px(10.0));
    layout.padding_right = Some(LengthSpec::Px(10.0));
    let refusal = choice.refusal.clone().map(|refusal| {
        widget(
            Text::new(refusal)
                .role(TypeRole::Hint)
                .color(SemanticColorRole::Muted),
        )
    });
    let title = truncating_text(choice.title.clone());
    let content = widget(
        Stack::column(0.0)
            .grow(1.0)
            .shrink(1.0)
            .width(LengthSpec::Px(0.0))
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((title, refusal));
    let target = target_ids::task_dependency_choice_target_id(choice.id.as_str());
    bind_target(
        widget(item)
            .node_ref(row)
            .bind(move |item| item.selected = !refused && is_highlighted())
            .leading(status_glyph(choice.status))
            .content(content)
            .on(move |_: &Activate| choose(&choice)),
        target,
    )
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
    let rows = each(open, Clone::clone, |task| {
        let state = task.state();
        widget(row(9.0).with_layout(|layout| {
            layout.min_height = Some(LengthSpec::Px(ROW_HEIGHT_PX));
        }))
        .children((
            task.status.map(status_glyph),
            truncating_text(task.title),
            widget(Stack::spacer()),
            widget(hint().nowrap(true)).flex_shrink(0.0).value(state.to_owned()),
        ))
    });
    let body = widget(column(12.0)).children((
        widget(
            ScrollView::new(ScrollAxes::Vertical)
                .label("还没有完成的依赖")
                .with_layout(|layout| {
                    layout.width = Some(LengthSpec::Fill);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.max_height = Some(LengthSpec::Px(OPEN_LIST_MAX_PX));
                }),
        )
        .children(widget(column(0.0)).children(rows)),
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
                        button("仍要开始会话").kind(ButtonKind::Primary).on_cx(
                            move |_, _: &Activate, cx| {
                                if let Some(id) = page.start_early().get_untracked() {
                                    send(cx, ProjectPageMsg::StartConversationAnyway(id));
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
