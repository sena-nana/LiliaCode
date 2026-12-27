//! The overview of a project and its tasks, milestones, automations, design principles and diagrams: a list and,
//! beside it, the one being looked at.

mod asset_detail;
mod automation_detail;
mod automation_editor;
mod automations;
pub(super) mod date_field;
mod dependencies;
mod design;
mod detail;
mod diagram_detail;
mod diagram_picture;
pub(super) mod list;
mod milestone_detail;
mod milestone_dialogs;
mod milestone_note;
mod milestones;
pub(super) mod new_task;
mod outputs;
mod overview;
pub(super) mod parts;
pub(super) mod picker;
mod run_detail;
mod steps;
mod task_principles;
mod task_team;
pub(super) mod version_history;

pub use automation_editor::build_automation_editor;
pub use dependencies::build_start_early_dialog;
pub use diagram_picture::build_enlarged_diagram;
pub use milestone_dialogs::{build_complete_early_dialog, build_new_milestone_dialog};
pub use new_task::build_new_task_dialog;
pub(super) use outputs::beside_outputs;
pub(crate) use parts::bring_into_view;

use std::sync::Arc;

use lilia_contracts::ProductTaskStatus;
use lilia_product::accepts_tasks;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    Computed, IntoView, Signal, Store, StorePath, button, computed, dynamic, segmented_option,
    signal, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, ControlSize, IconButton, IconGlyph, LengthSpec, SegmentedControl,
    SegmentedOptionChosen, SelectionChrome, SemanticColorRole, SizeChanged, Stack, View,
    ViewContext,
};
use nana_ui::theme::HAIRLINE;
use nana_ui::{ButtonKind, Icon};

use crate::messages::{AutomationMsg, DesktopMessage, MilestoneMsg, ProjectPageMsg};
use crate::panels::left_rail::format_relative_time_compact;
use crate::store::{
    AssetsStoreStoreFields, AutomationsStoreStoreFields, ConversationAttention, ConversationRow,
    OutputsStoreStoreFields, ProjectPageStoreStoreFields, ProjectPageView, ShellStoreStoreFields,
    WorkbenchStore, WorkbenchStoreStoreFields, conversation_attention, count_assets,
    count_automations, project_view, show_project_view,
};
use crate::target_ids::{self, bind_target};

const DETAIL_WIDTH_PX: f32 = 372.0;
/// Below this the detail takes the place of the list.
const SIDE_BY_SIDE_MIN_WIDTH_PX: f32 = 760.0;
/// Below this there is no room for the tabs and the label of the button beside them.
const LABELLED_MIN_WIDTH_PX: f32 = 600.0;
/// Below this the tabs are smaller and have no numbers.
const COUNTED_MIN_WIDTH_PX: f32 = 480.0;
/// Below this the header has hardly a margin.
const SPACED_MIN_WIDTH_PX: f32 = 360.0;
const TABS_INSET_PX: f32 = 12.0;
const STATUS_ICON_PX: f32 = 14.0;

fn send<V: View>(cx: &mut ViewContext<'_, V>, message: impl Into<DesktopMessage>) {
    cx.dispatch_program_all(message.into());
}

pub fn build_project_page(store: Store<WorkbenchStore>) -> impl IntoView {
    let page = store.project_page();
    let narrow = signal(false);
    let shown = move || {
        let view = project_view(store);
        let mut is_run = false;
        let id = match view {
            ProjectPageView::Overview => String::new(),
            ProjectPageView::Tasks => page.selected().get(),
            ProjectPageView::Milestones => page.selected_milestone().get(),
            ProjectPageView::Automations => {
                let automations = page.automations();
                let run = automations.shown_run().get();
                is_run = !run.is_empty();
                if is_run {
                    run
                } else {
                    automations.selected().get()
                }
            }
            ProjectPageView::Design => page.assets().selected().get(),
        };
        (view, id, is_run)
    };
    let has_detail = move || !shown().1.is_empty();
    bind_target(
        widget(
            Stack::row(0.0)
                .with_layout(|layout| {
                    layout.width = Some(LengthSpec::Fill);
                    layout.height = Some(LengthSpec::Fill);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.min_height = Some(LengthSpec::Px(0.0));
                    layout.flex_grow = Some(1.0);
                })
                .surface(SemanticColorRole::Background),
        )
        .on(move |size: &SizeChanged| {
            let is_narrow = size.width < SIDE_BY_SIDE_MIN_WIDTH_PX;
            if narrow.get_untracked() != is_narrow {
                narrow.set(is_narrow);
            }
            outputs::note_width(store, size.width);
        }),
        target_ids::TASKS_PAGE,
    )
    .children((
        when(
            move || !(narrow.get() && has_detail()),
            move || build_side(store),
        ),
        when(has_detail, move || {
            let shows_outputs = move || {
                let (view, id, _) = shown();
                let in_task = store.outputs().in_task().get();
                view == ProjectPageView::Tasks && in_task.is_some_and(|task| task == id)
            };
            let shown = move || (shown(), shows_outputs());
            let detail = dynamic(shown, move |((view, id, is_run), outputs)| match view {
                ProjectPageView::Overview => ().into_any(),
                ProjectPageView::Tasks if *outputs => {
                    outputs::build_outputs_of_task(store, id).into_any()
                }
                ProjectPageView::Tasks => detail::build_task(store, id).into_any(),
                ProjectPageView::Milestones => {
                    milestone_detail::build_milestone(store, id).into_any()
                }
                ProjectPageView::Automations if *is_run => {
                    run_detail::build_run(store, id).into_any()
                }
                ProjectPageView::Automations => {
                    automation_detail::build_automation(store, id).into_any()
                }
                ProjectPageView::Design => asset_detail::build_asset(store, id).into_any(),
            });
            build_aside(narrow, detail)
        }),
    ))
}

/// The list, and above it what it lists.
fn build_side(store: Store<WorkbenchStore>) -> impl IntoView {
    widget(Stack::column(0.0).with_layout(|layout| {
        layout.width = Some(LengthSpec::Px(0.0));
        layout.height = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.min_height = Some(LengthSpec::Px(0.0));
        layout.flex_grow = Some(1.0);
        layout.flex_shrink = Some(1.0);
    }))
    .children((
        build_header(store),
        dynamic(
            move || project_view(store),
            move |view| match view {
                ProjectPageView::Overview => overview::build_overview(store).into_any(),
                ProjectPageView::Tasks => list::build_list(store).into_any(),
                ProjectPageView::Milestones => milestones::build_milestones(store).into_any(),
                ProjectPageView::Automations => automations::build_automations(store).into_any(),
                ProjectPageView::Design => design::build_design(store).into_any(),
            },
        ),
    ))
}

fn build_header(store: Store<WorkbenchStore>) -> impl IntoView {
    let page = store.project_page();
    let counted = signal(true);
    let spaced = signal(true);
    let tab = move |view: ProjectPageView, name: &'static str, count: Computed<usize>, target| {
        bind_target(
            segmented_option(move || {
                Arc::<str>::from(match count.get() {
                    count if count > 0 && counted.get() => format!("{name} {count}"),
                    _ => String::from(name),
                })
            })
            .selected(move || project_view(store) == view)
            .on(move |_: &SegmentedOptionChosen| show_project_view(store, view)),
            target,
        )
    };
    let tasks = computed(move || {
        let project = page.project_id().get();
        page.tasks().with(|tasks| {
            let own = tasks
                .iter()
                .filter(|task| task.project_id.as_str() == project && !task.archived);
            own.count()
        })
    });
    let milestones = computed(move || {
        let project = page.project_id().get();
        page.milestones().with(|milestones| {
            let open = milestones
                .iter()
                .filter(|one| one.project_id.as_str() == project && accepts_tasks(one));
            open.count()
        })
    });
    let automations = computed(move || count_automations(store));
    let assets = computed(move || count_assets(store));
    let compact = signal(false);
    let tabs = dynamic(
        move || counted.get(),
        move |counted| {
            let size = if *counted {
                ControlSize::Medium
            } else {
                ControlSize::Small
            };
            widget(
                SegmentedControl::new()
                    .chrome(SelectionChrome::Tabs)
                    .size(size)
                    .label("项目页"),
            )
            .children((
                tab(
                    ProjectPageView::Overview,
                    "总览",
                    computed(|| 0),
                    target_ids::OVERVIEW_TAB,
                ),
                tab(ProjectPageView::Tasks, "任务", tasks, target_ids::TASKS_TAB),
                tab(
                    ProjectPageView::Milestones,
                    "里程碑",
                    milestones,
                    target_ids::MILESTONES_TAB,
                ),
                tab(
                    ProjectPageView::Automations,
                    "自动化",
                    automations,
                    target_ids::AUTOMATIONS_TAB,
                ),
                tab(
                    ProjectPageView::Design,
                    "设计",
                    assets,
                    target_ids::DESIGN_TAB,
                ),
            ))
        },
    );
    let create = dynamic(
        move || (project_view(store), compact.get()),
        move |&(view, compact)| {
            let (label, target, message): (_, _, fn() -> ProjectPageMsg) = match view {
                ProjectPageView::Overview => return ().into_any(),
                ProjectPageView::Tasks => ("新建任务", target_ids::TASKS_NEW, || {
                    ProjectPageMsg::OpenNewTask
                }),
                ProjectPageView::Milestones => {
                    ("新建里程碑", target_ids::MILESTONES_NEW, || {
                        ProjectPageMsg::Milestone(MilestoneMsg::OpenNew)
                    })
                }
                ProjectPageView::Automations => {
                    ("新建自动化", target_ids::AUTOMATIONS_NEW, || {
                        ProjectPageMsg::Automation(AutomationMsg::OpenNew)
                    })
                }
                ProjectPageView::Design => {
                    return design::build_create(store, compact).into_any();
                }
            };
            if compact {
                let create = IconButton::tool(tabler::PLUS, label).with_tooltip(label);
                return bind_target(
                    widget(create).on_cx(move |_, _: &Activate, cx| send(cx, message())),
                    target,
                )
                .into_any();
            }
            bind_target(
                button(label)
                    .kind(ButtonKind::Primary)
                    .icon(tabler::PLUS)
                    .on_cx(move |_, _: &Activate, cx| send(cx, message())),
                target,
            )
            .into_any()
        },
    );
    widget(
        Stack::row(0.0)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .shrink(0.0)
            .with_layout(|layout| {
                layout.padding_top = Some(LengthSpec::Px(12.0));
                layout.padding_bottom = Some(LengthSpec::Px(10.0));
                layout.min_width = Some(LengthSpec::Px(0.0));
            }),
    )
    .on(move |size: &SizeChanged| {
        for (state, holds) in [
            (compact, size.width < LABELLED_MIN_WIDTH_PX),
            (counted, size.width >= COUNTED_MIN_WIDTH_PX),
            (spaced, size.width >= SPACED_MIN_WIDTH_PX),
        ] {
            if state.get_untracked() != holds {
                state.set(holds);
            }
        }
    })
    .bind(move |header| {
        let (gap, left, right) = if spaced.get() {
            (8.0, TABS_INSET_PX, list::EDGE_RIGHT_PX)
        } else {
            (0.0, 8.0, 4.0)
        };
        let layout = header.layout_mut();
        layout.gap = Some(LengthSpec::Px(gap));
        layout.padding_left = Some(LengthSpec::Px(left));
        layout.padding_right = Some(LengthSpec::Px(right));
    })
    .children((tabs, widget(Stack::spacer()), create))
}

/// Where what is being looked at is shown.
fn build_aside(narrow: Signal<bool>, detail: impl IntoView) -> impl IntoView {
    bind_target(
        widget(
            Stack::column(0.0)
                .border(SemanticColorRole::BorderSoft, 0.0)
                .with_layout(|layout| {
                    layout.height = Some(LengthSpec::Fill);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.min_height = Some(LengthSpec::Px(0.0));
                    layout.border_sides.left_width = Some(HAIRLINE);
                }),
        ),
        target_ids::TASK_DETAIL,
    )
    .bind(move |aside| {
        let layout = aside.layout_mut();
        let narrow = narrow.get();
        layout.width = Some(if narrow {
            LengthSpec::Fill
        } else {
            LengthSpec::Px(DETAIL_WIDTH_PX)
        });
        layout.flex_shrink = Some(if narrow { 1.0 } else { 0.0 });
    })
    .children(detail)
}

fn flag_glyph() -> impl IntoView {
    widget(
        IconGlyph::new(tabler::FLAG)
            .size(STATUS_ICON_PX)
            .role(SemanticColorRole::Muted)
            .decorative(),
    )
}

fn status_icon(status: ProductTaskStatus) -> (Icon, SemanticColorRole) {
    match status {
        ProductTaskStatus::Todo => (tabler::CIRCLE_DASHED, SemanticColorRole::Muted),
        ProductTaskStatus::InProgress => (tabler::CIRCLE_HALF_2, SemanticColorRole::Accent),
        ProductTaskStatus::Blocked => (tabler::CIRCLE_MINUS, SemanticColorRole::Warning),
        ProductTaskStatus::Done => (tabler::CIRCLE_CHECK, SemanticColorRole::Success),
        ProductTaskStatus::Cancelled => (tabler::CIRCLE_X, SemanticColorRole::Muted),
    }
}

fn status_glyph(status: ProductTaskStatus) -> impl IntoView {
    let (icon, role) = status_icon(status);
    widget(
        IconGlyph::new(icon)
            .size(STATUS_ICON_PX)
            .role(role)
            .decorative(),
    )
}

fn relative_time(at_ms: i64) -> String {
    const DAY_MS: i64 = 86_400_000;
    let now = now_ms();
    if (DAY_MS..2 * DAY_MS).contains(&(now - at_ms)) {
        return String::from("昨天");
    }
    format_relative_time_compact(at_ms, now)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

/// The conversations of a task, the most recent first.
fn conversations_of(store: Store<WorkbenchStore>, task_id: &str) -> Vec<ConversationRow> {
    let links = store.project_page().conversation_tasks().get();
    let mut rows: Vec<ConversationRow> = store.shell().conversations().with(|rows| {
        rows.iter()
            .filter(|row| links.get(&row.id).is_some_and(|task| task == task_id))
            .cloned()
            .collect()
    });
    rows.sort_by_key(|row| std::cmp::Reverse(row.updated_at_ms));
    rows
}

fn attention_of(store: Store<WorkbenchStore>, row: &ConversationRow) -> ConversationAttention {
    conversation_attention(store, &row.id, row.run_state)
}
