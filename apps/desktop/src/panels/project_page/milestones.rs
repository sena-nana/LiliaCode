//! The milestones of a project, by status and in the order the user gives them.

use std::sync::Arc;

use lilia_contracts::{LocalDate, ProductMilestoneStatus};
use lilia_product::{MilestoneOverview, TaskCounts, accepts_tasks};
use nana_ui::runtime::view::{
    Computed, El, IntoView, Signal, Store, StorePath, computed, dynamic, each, empty_state, signal,
    status_badge, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, JustifySpec, LengthSpec, ListItem, OverflowSpec, Progress,
    ReorderDragPreview, ReorderItem, ReorderList, ReorderListEvent, SemanticColorRole, SizeChanged,
    Stack, StatusBadge, StatusTone, Text,
};
use nana_ui::theme::RadiusTier;
use nana_ui_core::FlexWrap;

use super::date_field::date_label;
use super::list::{ROW_INSET_PX, group_heading, scrolled_groups, tasks_failed};
use super::parts::row;
use super::{flag_glyph, send};
use crate::messages::MilestoneMsg;
use crate::panels::{centered_empty_slot, truncating_text};
use crate::store::{
    ProjectPageStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, listed_milestones,
    milestone_status_label, milestone_waits_for_user, overview_of, tasks_of, today,
};
use crate::target_ids::{self, bind_target};

const ROW_HEIGHT_PX: f32 = 44.0;
pub(super) const COMPLETABLE: &str = "任务都完成了";
const ROW_GAP_PX: f32 = 2.0;
const MARKS_HEIGHT_PX: f32 = 22.0;
const MARKS_GAP_PX: f32 = 6.0;
const BAR_WIDTH_PX: f32 = 110.0;
const BAR_GIRTH_PX: f32 = 5.0;
const COUNT_WIDTH_PX: f32 = 42.0;
const DATE_WIDTH_PX: f32 = 112.0;
/// Below this the bar gives its place to the title.
const BAR_MIN_WIDTH_PX: f32 = 620.0;

const STATUSES: [ProductMilestoneStatus; 4] = [
    ProductMilestoneStatus::Active,
    ProductMilestoneStatus::Planned,
    ProductMilestoneStatus::Completed,
    ProductMilestoneStatus::Cancelled,
];

pub(super) fn build_milestones(store: Store<WorkbenchStore>) -> impl IntoView {
    let page = store.project_page();
    let today = computed(move || today(store));
    let statuses = computed(move || {
        let listed = listed_milestones(store);
        let mut used = STATUSES.to_vec();
        used.retain(|status| listed.iter().any(|one| one.status == *status));
        used
    });
    let failed = move || {
        let project = page.project_id().get();
        page.failed_projects()
            .with(|failed| failed.contains(&project))
    };
    let tight = signal(false);
    let state = move || (statuses.with(Vec::is_empty), failed(), page.loaded().get());
    dynamic(state, move |state| match state {
        (false, ..) => scrolled_groups(
            "里程碑列表",
            None,
            each(
                statuses,
                |status| milestone_status_label(*status),
                move |status| build_group(store, status, today, tight),
            )
            .container(widget(Stack::column(10.0).width(LengthSpec::Fill)).on(
                move |size: &SizeChanged| {
                    let is_tight = size.width < BAR_MIN_WIDTH_PX;
                    if tight.get_untracked() != is_tight {
                        tight.set(is_tight);
                    }
                },
            )),
        )
        .into_any(),
        (_, true, _) => tasks_failed("里程碑没有读取成功").into_any(),
        (_, _, false) => ().into_any(),
        _ => widget(centered_empty_slot())
            .children(
                empty_state("还没有里程碑")
                    .message(Some(Arc::from("新建里程碑，把任务归到一个目标下"))),
            )
            .into_any(),
    })
}

fn build_group(
    store: Store<WorkbenchStore>,
    status: ProductMilestoneStatus,
    today: Computed<LocalDate>,
    tight: Signal<bool>,
) -> impl IntoView {
    let milestones = computed(move || {
        let mut listed = listed_milestones(store);
        listed.retain(|one| one.status == status);
        let shown = listed
            .into_iter()
            .map(|one| (one.id.as_str().to_owned(), one.title));
        shown.collect::<Vec<_>>()
    });
    let label = milestone_status_label(status);
    let list = widget(
        ReorderList::new([])
            .live_rows(true)
            .spacing(ROW_GAP_PX)
            .drag_preview(ReorderDragPreview::LiveGap)
            .label(label),
    )
    .bind(move |list| {
        list.items = milestones.with(|milestones| {
            let items = milestones.iter();
            items
                .map(|(id, title)| ReorderItem::new(id.as_str(), title.as_str()))
                .collect()
        });
    })
    .on_cx(move |_, event: &ReorderListEvent, cx| {
        if let ReorderListEvent::Reorder { source, before } = event {
            send(
                cx,
                MilestoneMsg::Move {
                    id: source.to_string(),
                    before: before.as_ref().map(ToString::to_string),
                },
            );
        }
    });
    let ids = computed(move || {
        milestones.with(|all| all.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>())
    });
    widget(
        Stack::column(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        group_heading(move || format!("{label} · {}", milestones.with(Vec::len))),
        each(ids, Clone::clone, move |id| {
            build_row(store, id, today, tight)
        })
        .container(list),
    ))
}

fn build_row(
    store: Store<WorkbenchStore>,
    id: String,
    today: Computed<LocalDate>,
    tight: Signal<bool>,
) -> impl IntoView {
    let page = store.project_page();
    let target = target_ids::milestone_row_target_id(&id);
    let shown = {
        let id = id.clone();
        computed(move || overview_of(store, &id, today.get()))
    };
    let all_cancelled = has_only_cancelled(store, id.clone(), shown);
    let unsaved = {
        let id = id.clone();
        when(
            move || milestone_waits_for_user(store, &id),
            || badge("未保存", StatusTone::Warning),
        )
    };
    let completable = when(
        move || shown.with(|shown| shown.as_ref().is_some_and(|one| one.can_complete)),
        || badge(COMPLETABLE, StatusTone::Info),
    );
    let title = move || {
        shown
            .with(|shown| {
                let shown = shown.as_ref();
                shown.map(|shown| shown.milestone.title.clone())
            })
            .unwrap_or_default()
    };
    let progress = dynamic(
        move || {
            let counts = shown.with(|shown| shown.as_ref().and_then(|one| one.progress.counts));
            (counts, tight.get(), all_cancelled.get())
        },
        |&(counts, tight, all_cancelled)| match counts {
            Some(counts) => (
                (!tight).then(|| widget(progress_bar(counts)).width(LengthSpec::Px(BAR_WIDTH_PX))),
                fixed(COUNT_WIDTH_PX, JustifySpec::Start, count_text(counts)),
            )
                .into_any(),
            None => {
                let width = if tight { 0.0 } else { BAR_WIDTH_PX + 8.0 };
                let text = no_tasks_text(all_cancelled);
                fixed(COUNT_WIDTH_PX + width, JustifySpec::Start, text.to_owned()).into_any()
            }
        },
    );
    let date = move || {
        let due = shown.with(|shown| shown.as_ref().and_then(|one| one.milestone.due_date));
        due.map_or_else(
            || String::from("未设日期"),
            |due| date_label(due, today.get()),
        )
    };
    let content = widget(row(8.0)).children((
        flag_glyph(),
        widget(
            Stack::row(6.0)
                .align(AlignSpec::Center)
                .grow(1.0)
                .shrink(1.0)
                .width(LengthSpec::Px(0.0))
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            truncating_text(title),
            unsaved,
            build_marks(shown, overdue_mark),
            giving_way((build_marks(shown, other_marks), completable)),
        )),
        progress,
        widget(
            Stack::row(0.0)
                .justify(JustifySpec::End)
                .shrink(0.0)
                .width(LengthSpec::Px(DATE_WIDTH_PX)),
        )
        .children(widget(muted()).value(date)),
    ));
    let mut item = ListItem::new("");
    item.auto_height = false;
    item.style.set_control_padding_x(None);
    item.style = item.style.clone().radius(RadiusTier::Md);
    let layout = item.style.layout_mut();
    layout.width = Some(LengthSpec::Fill);
    layout.height = Some(LengthSpec::Px(ROW_HEIGHT_PX));
    layout.min_height = Some(LengthSpec::Px(ROW_HEIGHT_PX));
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.padding_left = Some(LengthSpec::Px(ROW_INSET_PX));
    layout.padding_right = Some(LengthSpec::Px(ROW_INSET_PX));
    let selected_id = id.clone();
    bind_target(
        widget(item)
            .bind(move |item| {
                item.selected = page.selected_milestone().get() == selected_id;
                item.label = shown
                    .with(|shown| shown.as_ref().map(|shown| spoken(shown, today.get())))
                    .unwrap_or_default();
                if milestone_waits_for_user(store, &selected_id) {
                    item.label.push_str("，未保存");
                }
            })
            .content(content)
            .on(move |_: &Activate| page.selected_milestone().set(id.clone())),
        target,
    )
}

/// Whether the milestone has tasks and none of them counts.
pub(super) fn has_only_cancelled(
    store: Store<WorkbenchStore>,
    id: String,
    shown: Computed<Option<MilestoneOverview>>,
) -> Computed<bool> {
    let tasks = store.project_page().tasks();
    computed(move || {
        let counted = shown.with(|one| {
            one.as_ref()
                .is_some_and(|one| one.progress.counts.is_some())
        });
        !counted && tasks.with(|tasks| tasks_of(&id, tasks).next().is_some())
    })
}

pub(super) fn no_tasks_text(all_cancelled: bool) -> &'static str {
    if all_cancelled {
        "任务都已取消"
    } else {
        "还没有任务"
    }
}

fn muted() -> Text {
    Text::new("").nowrap(true).color(SemanticColorRole::Muted)
}

pub(super) fn fixed(width: f32, justify: JustifySpec, text: String) -> impl IntoView {
    widget(
        Stack::row(0.0)
            .justify(justify)
            .shrink(0.0)
            .width(LengthSpec::Px(width)),
    )
    .children(widget(muted()).value(text))
}

pub(super) fn count_text(counts: TaskCounts) -> String {
    format!("{} / {}", counts.done, counts.total)
}

pub(super) fn progress_bar(counts: TaskCounts) -> Progress {
    let bar = Progress::new(counts.done as f64, counts.total as f64)
        .thickness(BAR_GIRTH_PX)
        .track(SemanticColorRole::Border);
    if counts.done == counts.total {
        bar.fill(SemanticColorRole::Success)
    } else {
        bar.fill(SemanticColorRole::Accent)
    }
}

fn badge(label: impl Into<Arc<str>>, tone: StatusTone) -> El<StatusBadge> {
    status_badge(label.into()).tone(tone).compact(true)
}

type Mark = (String, StatusTone);

/// What needs the user's eye. A closed milestone has nothing of that.
pub(super) fn marks(shown: &MilestoneOverview) -> Vec<Mark> {
    let mut marks = overdue_mark(shown);
    marks.extend(other_marks(shown));
    marks
}

pub(super) fn overdue_mark(shown: &MilestoneOverview) -> Vec<Mark> {
    let days = shown
        .overdue_days
        .filter(|_| accepts_tasks(&shown.milestone));
    let mark = days.map(|days| (format!("已超期 {days} 天"), StatusTone::Warning));
    mark.into_iter().collect()
}

fn other_marks(shown: &MilestoneOverview) -> Vec<Mark> {
    if !accepts_tasks(&shown.milestone) {
        return Vec::new();
    }
    let progress = &shown.progress;
    let blocked = progress.blocked.len();
    let waiting = progress.waiting.len();
    let blocked = (blocked > 0).then(|| (format!("受阻 {blocked}"), StatusTone::Warning));
    let waiting = (waiting > 0).then(|| (format!("等待依赖 {waiting}"), StatusTone::Neutral));
    blocked.into_iter().chain(waiting).collect()
}

/// Badges that leave the row one by one when the title needs their room. What does not fit wraps
/// to a second line, out of sight; the empty first item lets the first badge do so as well.
fn giving_way(badges: impl IntoView) -> impl IntoView {
    let line = LengthSpec::Px(MARKS_HEIGHT_PX);
    widget(
        Stack::row(MARKS_GAP_PX)
            .align(AlignSpec::Center)
            .height(line)
            .min_width(LengthSpec::Px(0.0))
            .shrink(1000.0)
            .with_layout(|layout| {
                // The gap behind the empty item.
                layout.margin_left = Some(LengthSpec::Px(-MARKS_GAP_PX));
                layout.flex_wrap = FlexWrap::Wrap;
                layout.align_content = JustifySpec::Start;
                layout.overflow_x = OverflowSpec::Hidden;
                layout.overflow_y = OverflowSpec::Hidden;
            }),
    )
    .children((
        widget(Stack::row(0.0).width(LengthSpec::Px(0.0)).height(line)),
        badges,
    ))
}

pub(super) fn has_marks(shown: &MilestoneOverview) -> bool {
    !marks(shown).is_empty()
}

pub(super) fn build_marks(
    shown: Computed<Option<MilestoneOverview>>,
    marks: fn(&MilestoneOverview) -> Vec<Mark>,
) -> impl IntoView {
    dynamic(
        move || shown.with(|shown| shown.as_ref().map(marks).unwrap_or_default()),
        |marks| {
            let badges = marks
                .iter()
                .map(|(label, tone)| badge(label.as_str(), *tone));
            badges.collect::<Vec<_>>()
        },
    )
}

/// The row for a screen reader.
pub(super) fn spoken(shown: &MilestoneOverview, today: LocalDate) -> String {
    let mut parts = vec![shown.milestone.title.clone()];
    parts.extend(marks(shown).into_iter().map(|(label, _)| label));
    parts.extend(shown.can_complete.then(|| COMPLETABLE.to_owned()));
    parts.extend(
        shown
            .progress
            .counts
            .map(|counts| format!("完成 {}", count_text(counts))),
    );
    let due = shown.milestone.due_date;
    parts.extend(due.map(|due| format!("截止 {}", date_label(due, today))));
    parts.join("，")
}
