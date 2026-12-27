use std::sync::Arc;

use lilia_contracts::{ProductTask, ProductTaskPriority, ProductTaskStatus};
use lilia_product::readiness;
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    Computed, El, EntityRef, IntoView, NodeRef, Store, StorePath, button, callout, computed,
    dynamic, each, empty_state, entity_ref, node_ref, on_mount, search_input, signal, status_badge,
    when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, ControlSize, JustifySpec, LengthSpec,
    ListItem, MenuItemMark, OverflowSpec, PopoverAlignment, PopoverPlacement, ScrollAnchor,
    ScrollAxes, ScrollView, SemanticColorRole, Stack, StatusTone, Text,
};
use nana_ui::theme::{RadiusTier, TextWeight, TypeRole};

use super::picker::{ChoiceList, build_picker, picker_popover};
use super::{attention_of, conversations_of, relative_time, send, status_glyph};
use crate::messages::{DesktopMessage, ProjectPageMsg};
use crate::panels::{centered_empty_slot, truncating_text};
use crate::store::{
    ConversationAttention, MilestoneChoice, PRIORITIES, ProjectPageStoreStoreFields, TagChoice,
    WorkbenchStore, WorkbenchStoreStoreFields, checked_criteria, deleted_with_edits, is_open,
    milestone_choices, priority_label, shortened, status_label, tag_choices, tags_of,
    waits_for_user,
};
use crate::target_ids::{self, bind_target};

pub(in crate::panels) const EDGE_LEFT_PX: f32 = 20.0;
const LIST_INSET_PX: f32 = 8.0;
pub(in crate::panels) const EDGE_RIGHT_PX: f32 = 16.0;
const SEARCH_WIDTH_PX: f32 = 280.0;
const ROW_HEIGHT_PX: f32 = 38.0;
pub(in crate::panels) const ROW_INSET_PX: f32 = 12.0;
const HEADING_HEIGHT_PX: f32 = 24.0;
const MENU_WIDTH_PX: f32 = 168.0;
const PRIORITY_COLUMN: f32 = 14.0;
const CRITERIA_COLUMN: f32 = 15.0;
const TIME_COLUMN: f32 = 15.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Group {
    Status(ProductTaskStatus),
    Archived,
}

const GROUPS: [Group; 6] = [
    Group::Status(ProductTaskStatus::InProgress),
    Group::Status(ProductTaskStatus::Blocked),
    Group::Status(ProductTaskStatus::Todo),
    Group::Status(ProductTaskStatus::Done),
    Group::Status(ProductTaskStatus::Cancelled),
    Group::Archived,
];

impl Group {
    fn holds(self, task: &ProductTask) -> bool {
        match self {
            Self::Status(status) => !task.archived && task.status == status,
            Self::Archived => task.archived,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Status(status) => status_label(status),
            Self::Archived => "已归档",
        }
    }
}

fn is_wanted(store: Store<WorkbenchStore>, task: &ProductTask) -> bool {
    let page = store.project_page();
    let search = page.search().get().trim().to_lowercase();
    let texts = || {
        let description = task.description.iter();
        std::iter::once(&task.title)
            .chain(description)
            .chain(&task.tags)
    };
    page.priority_filter()
        .get()
        .is_none_or(|p| p == task.priority)
        && page
            .tag_filter()
            .get()
            .is_none_or(|tag| task.tags.contains(&tag))
        && page.milestone_filter().get().is_none_or(|wanted| {
            let own = task.milestone_id.as_ref();
            own.is_some_and(|own| own.as_str() == wanted)
        })
        && (search.is_empty() || texts().any(|text| text.to_lowercase().contains(&search)))
}

/// Runs `read` on the tasks of the page, with deleted ones the user still has edits for.
fn with_listed<T>(store: Store<WorkbenchStore>, read: impl FnOnce(&[&ProductTask]) -> T) -> T {
    let deleted = deleted_with_edits(store);
    let project = store.project_page().project_id().get();
    store.project_page().tasks().with(|tasks| {
        let listed: Vec<&ProductTask> = tasks
            .iter()
            .chain(&deleted)
            .filter(|task| task.project_id.as_str() == project)
            .collect();
        read(&listed)
    })
}

pub(super) fn project_tags(store: Store<WorkbenchStore>) -> Vec<String> {
    let page = store.project_page();
    let project = page.project_id().get();
    page.tasks().with(|tasks| {
        tags_of(
            tasks
                .iter()
                .filter(|task| task.project_id.as_str() == project),
        )
    })
}

pub(super) fn build_list(store: Store<WorkbenchStore>) -> impl IntoView {
    let page = store.project_page();
    let project_tasks = computed(move || with_listed(store, |tasks| tasks.len()));
    let groups = computed(move || {
        with_listed(store, |tasks| {
            let mut wanted = tasks.to_vec();
            wanted.retain(|task| is_wanted(store, task));
            let used = |group: &Group| wanted.iter().any(|task| group.holds(task));
            GROUPS.into_iter().filter(used).collect::<Vec<_>>()
        })
    });
    let failed = move || {
        page.failed_projects()
            .with(|failed| failed.contains(&page.project_id().get()))
    };
    let state = move || match (
        failed(),
        page.loaded().get(),
        project_tasks.get(),
        groups.get().is_empty(),
    ) {
        (true, _, 0, _) => ListState::Failed,
        (_, false, ..) => ListState::Loading,
        (_, _, 0, _) => ListState::Empty,
        (_, _, _, true) => ListState::NothingFound,
        _ => ListState::Tasks,
    };

    let content = dynamic(state, move |state| match state {
        ListState::Tasks => build_rows(store, groups).into_any(),
        ListState::Loading => ().into_any(),
        ListState::Failed => tasks_failed("任务没有读取成功").into_any(),
        ListState::Empty => widget(centered_empty_slot())
            .children((
                build_damaged_note(store),
                empty_state("还没有任务").message(Some(Arc::from("新建任务，记下要做的事"))),
            ))
            .into_any(),
        ListState::NothingFound => widget(centered_empty_slot())
            .children(
                empty_state("没有符合条件的任务")
                    .message(Some(Arc::from("试试其他关键词，或清除筛选"))),
            )
            .into_any(),
    });

    (build_filters(store), content)
}

pub(super) fn tasks_failed(title: &'static str) -> impl IntoView {
    let reload = || ProjectPageMsg::Reload;
    load_failed(title, "重试", target_ids::TASKS_RETRY, reload)
}

pub(in crate::panels) fn load_failed<M: Into<DesktopMessage> + 'static>(
    title: &'static str,
    action: &'static str,
    retry: &'static str,
    message: fn() -> M,
) -> impl IntoView {
    widget(centered_empty_slot()).children(
        empty_state(title).action(bind_target(
            button(action)
                .kind(ButtonKind::Subtle)
                .on_cx(move |_, _: &Activate, cx| {
                    send(cx, message());
                }),
            retry,
        )),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListState {
    Loading,
    Failed,
    Empty,
    NothingFound,
    Tasks,
}

pub(super) fn build_damaged_note(store: Store<WorkbenchStore>) -> impl IntoView {
    let page = store.project_page();
    let count = move || {
        let project = page.project_id().get();
        page.unreadable()
            .with(|counts| counts.get(&project).copied())
    };
    when(
        move || count().is_some(),
        move || {
            callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, move || {
                format!(
                    "有 {} 个任务的内容已损坏，没有显示。",
                    count().unwrap_or_default()
                )
            })
        },
    )
}

fn build_rows(store: Store<WorkbenchStore>, groups: Computed<Vec<Group>>) -> impl IntoView {
    let page = store.project_page();
    let scroll = entity_ref::<ScrollView>();
    let start = page.list_start().get_untracked().map(Group::Status);
    let heading = node_ref();
    on_mount(move |cx| {
        if let (Some(scroll), Some(row)) = (scroll.get(), heading.get_untracked()) {
            let viewport_y = 0.0;
            let _ = cx.restore_scroll_anchor(scroll, ScrollAnchor { row, viewport_y });
        }
        if start.is_some() {
            page.list_start().set(None);
        }
    });
    scrolled_groups(
        "任务列表",
        Some(scroll),
        (
            build_damaged_note(store),
            each(
                groups,
                |group| *group,
                move |group| build_group(store, group, (start == Some(group)).then_some(heading)),
            ),
        ),
    )
}

pub(super) fn scrolled_groups(
    label: &'static str,
    scroll: Option<EntityRef<ScrollView>>,
    groups: impl IntoView,
) -> impl IntoView {
    scrolled(
        label,
        scroll,
        widget(
            Stack::column(10.0)
                .width(LengthSpec::Fill)
                .min_width(LengthSpec::Px(0.0))
                .with_layout(|layout| {
                    layout.padding_left = Some(LengthSpec::Px(LIST_INSET_PX));
                    layout.padding_right = Some(LengthSpec::Px(LIST_INSET_PX));
                    layout.padding_bottom = Some(LengthSpec::Px(EDGE_RIGHT_PX));
                }),
        )
        .children(groups),
    )
}

/// The part of the page below the tabs, which scrolls.
pub(in crate::panels) fn scrolled(
    label: &'static str,
    scroll: Option<EntityRef<ScrollView>>,
    content: impl IntoView,
) -> impl IntoView {
    let view = widget(
        ScrollView::new(ScrollAxes::Vertical)
            .label(label)
            .with_layout(|layout| {
                layout.width = Some(LengthSpec::Fill);
                layout.min_width = Some(LengthSpec::Px(0.0));
                layout.min_height = Some(LengthSpec::Px(0.0));
                layout.flex_grow = Some(1.0);
                layout.flex_shrink = Some(1.0);
            }),
    );
    match scroll {
        Some(scroll) => view.entity_ref(scroll),
        None => view,
    }
    .children(content)
}

fn filter_menu(name: &'static str, label: String) -> ActionMenu {
    ActionMenu::new()
        .picker_trigger(None, label.clone())
        .accessible_name(format!("按{name}筛选：{label}"))
        .trigger_kind(ButtonKind::Subtle)
        .placement(PopoverPlacement::Bottom)
        .alignment(PopoverAlignment::Start)
        .width(MENU_WIDTH_PX)
}

fn filter_item(
    label: impl Into<Arc<str>>,
    chosen: bool,
    choose: impl Fn() + Send + 'static,
) -> El<ActionMenuItem> {
    widget(ActionMenuItem::new(label))
        .bind(move |item| item.mark = MenuItemMark::Radio(chosen))
        .on(move |_: &Activate| choose())
}

fn build_milestone_filter(store: Store<WorkbenchStore>) -> impl IntoView {
    let page = store.project_page();
    let has_any = move || {
        let project = page.project_id().get();
        page.milestones()
            .with(|all| all.iter().any(|one| one.project_id.as_str() == project))
    };
    let label = computed(move || {
        let chosen = page.milestone_filter().get();
        let title = page.milestones().with(|all| {
            let one = all
                .iter()
                .find(|one| Some(one.id.as_str()) == chosen.as_deref())?;
            Some(shortened(&one.title))
        });
        title.map_or_else(
            || String::from("里程碑"),
            |title| format!("里程碑：{title}"),
        )
    });
    when(has_any, move || {
        let popover = picker_popover(PopoverAlignment::Start).trigger_picker(
            None,
            "里程碑",
            ButtonKind::Subtle,
        );
        build_picker(
            widget(popover).bind(move |popover| {
                let label = label.get();
                popover.accessible_name = format!("按里程碑筛选：{label}").into();
                popover.trigger = label.into();
            }),
            target_ids::TASKS_MILESTONE_FILTER,
            ChoiceList {
                label: "里程碑",
                search_label: "搜索里程碑",
                search_target: target_ids::MILESTONE_SEARCH,
                nothing: "没有里程碑",
                no_match: "没有符合条件的里程碑",
                choice_target: target_ids::tasks_milestone_filter_choice_target_id,
                choices: move |search: &str| {
                    let chosen = page.milestone_filter().get();
                    let project = page.project_id().get();
                    page.milestones().with(|all| {
                        let own = all.iter().filter(|one| one.project_id.as_str() == project);
                        milestone_choices("全部", own, chosen.as_deref(), search)
                    })
                },
                choose: move |choice: &MilestoneChoice| {
                    let id = choice.id.as_ref().map(|id| id.as_str().to_owned());
                    page.milestone_filter().set(id);
                },
            },
        )
    })
}

fn build_tag_filter(store: Store<WorkbenchStore>) -> impl IntoView {
    let page = store.project_page();
    let has_any = move || page.tag_filter().get().is_some() || !project_tags(store).is_empty();
    let label = move || match page.tag_filter().get() {
        Some(tag) => format!("标签：{}", shortened(&tag)),
        None => String::from("标签"),
    };
    when(has_any, move || {
        let popover = picker_popover(PopoverAlignment::Start).trigger_picker(
            None,
            "标签",
            ButtonKind::Subtle,
        );
        build_picker(
            widget(popover).bind(move |popover| {
                let label = label();
                popover.accessible_name = format!("按标签筛选：{label}").into();
                popover.trigger = label.into();
            }),
            target_ids::TASKS_TAG_FILTER,
            ChoiceList {
                label: "标签",
                search_label: "搜索标签",
                search_target: target_ids::TAG_SEARCH,
                nothing: "没有标签",
                no_match: "没有符合条件的标签",
                choice_target: target_ids::tasks_tag_filter_choice_target_id,
                choices: move |search: &str| {
                    let chosen = page.tag_filter().get();
                    tag_choices(project_tags(store), chosen.as_deref(), search)
                },
                choose: move |choice: &TagChoice| page.tag_filter().set(choice.tag.clone()),
            },
        )
    })
}

fn build_filters(store: Store<WorkbenchStore>) -> impl IntoView {
    let page = store.project_page();
    let query = signal(page.search().get_untracked());
    let priorities = dynamic(
        move || page.priority_filter().get(),
        move |chosen| {
            let chosen = *chosen;
            let label = match chosen {
                Some(priority) => format!("优先级：{}", priority_label(priority)),
                None => String::from("优先级"),
            };
            bind_target(
                widget(filter_menu("优先级", label)).with(move |menu| {
                    menu.add(filter_item("全部", chosen.is_none(), move || {
                        page.priority_filter().set(None)
                    }));
                    for priority in PRIORITIES {
                        menu.add(filter_item(
                            priority_label(priority),
                            chosen == Some(priority),
                            move || page.priority_filter().set(Some(priority)),
                        ));
                    }
                }),
                target_ids::TASKS_PRIORITY_FILTER,
            )
        },
    );
    widget(
        Stack::row(6.0)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .shrink(0.0)
            .with_layout(|layout| {
                layout.padding_right = Some(LengthSpec::Px(EDGE_RIGHT_PX));
                layout.padding_bottom = Some(LengthSpec::Px(10.0));
                layout.padding_left = Some(LengthSpec::Px(EDGE_LEFT_PX));
            }),
    )
    .children((
        bind_target(
            widget(
                Stack::row(0.0)
                    .grow(1.0)
                    .shrink(1.0)
                    .min_width(LengthSpec::Px(0.0))
                    .with_layout(|layout| {
                        layout.max_width = Some(LengthSpec::Px(SEARCH_WIDTH_PX));
                    }),
            ),
            target_ids::TASKS_SEARCH,
        )
        .children(
            search_input(query)
                .placeholder("搜索任务")
                .accessible_name("搜索任务")
                .clear_label("清空搜索")
                .size(ControlSize::Medium)
                .on_change(move |text| page.search().set(text)),
        ),
        priorities,
        build_tag_filter(store),
        build_milestone_filter(store),
    ))
}

pub(super) fn group_heading(text: impl Fn() -> String + Send + 'static) -> impl IntoView {
    widget(
        Stack::row(0.0)
            .align(AlignSpec::Center)
            .shrink(0.0)
            .with_layout(|layout| {
                layout.height = Some(LengthSpec::Px(HEADING_HEIGHT_PX));
                layout.padding_left = Some(LengthSpec::Px(ROW_INSET_PX));
            }),
    )
    .children(
        widget(
            Text::new("")
                .role(TypeRole::Hint)
                .weight(TextWeight::Medium)
                .color(SemanticColorRole::Muted)
                .nowrap(true),
        )
        .value(text),
    )
}

fn build_group(store: Store<WorkbenchStore>, group: Group, top: Option<NodeRef>) -> impl IntoView {
    let page = store.project_page();
    let rows = computed(move || {
        with_listed(store, |tasks| {
            let tasks = tasks
                .iter()
                .filter(|task| group.holds(task) && is_wanted(store, task));
            page.tasks()
                .with(|all| tasks.map(|task| TaskRow::of(task, all)).collect::<Vec<_>>())
        })
    });
    let content = widget(
        Stack::column(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    );
    match top {
        Some(top) => content.node_ref(top),
        None => content,
    }
    .children((
        group_heading(move || format!("{} · {}", group.label(), rows.with(Vec::len))),
        each(rows, Clone::clone, move |row| build_row(store, row)),
    ))
}

/// Puts tasks, given in the order of the store, in that of the list.
pub(super) fn sort_as_listed(tasks: &mut [&ProductTask]) {
    tasks.sort_by_key(|task| GROUPS.iter().position(|group| group.holds(task)));
}

/// What a row shows, so that a change elsewhere does not rebuild it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct TaskRow {
    id: String,
    title: String,
    status: ProductTaskStatus,
    priority: ProductTaskPriority,
    checked: usize,
    criteria: usize,
    updated_at: i64,
    /// How many tasks an unfinished one waits for.
    waiting: usize,
    /// It had to wait and can start.
    ready: bool,
}

impl TaskRow {
    fn of(task: &ProductTask, tasks: &[ProductTask]) -> Self {
        let readiness = readiness(task, tasks);
        Self {
            id: task.id.as_str().to_owned(),
            title: task.title.clone(),
            status: task.status,
            priority: task.priority,
            checked: checked_criteria(task),
            criteria: task.completion_criteria.len(),
            updated_at: task.updated_at,
            waiting: if is_open(task) {
                readiness.waiting_for.len()
            } else {
                0
            },
            ready: readiness.can_start && !task.depends_on.is_empty(),
        }
    }
}

fn cell(width: f32, text: String, bright: bool) -> impl IntoView {
    widget(
        Stack::row(0.0)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0))
            .shrink(0.0)
            .with_layout(|layout| {
                layout.width = Some(LengthSpec::Percent(width));
                layout.overflow_x = OverflowSpec::Hidden;
            }),
    )
    .children(widget(Text::new(text).nowrap(true).color(if bright {
        SemanticColorRole::Text
    } else {
        SemanticColorRole::Muted
    })))
}

fn build_row(store: Store<WorkbenchStore>, row: TaskRow) -> impl IntoView {
    let page = store.project_page();
    let target = target_ids::task_row_target_id(&row.id);
    let (selected_id, badge_id, id) = (row.id.clone(), row.id.clone(), row.id.clone());
    let urgent = matches!(
        row.priority,
        ProductTaskPriority::High | ProductTaskPriority::Urgent
    );
    let criteria = if row.criteria == 0 {
        String::new()
    } else {
        format!("{} / {}", row.checked, row.criteria)
    };
    let badge = dynamic(
        move || {
            let rows = conversations_of(store, &badge_id);
            let attention = rows.iter().map(|row| attention_of(store, row)).min();
            (waits_for_user(store, &badge_id), attention)
        },
        |(unsaved, attention)| match attention {
            _ if *unsaved => status_badge("未保存")
                .tone(StatusTone::Warning)
                .compact(true)
                .into_any(),
            Some(ConversationAttention::NeedsYou) => status_badge("等你处理")
                .tone(StatusTone::Warning)
                .compact(true)
                .into_any(),
            Some(ConversationAttention::Running) => status_badge("会话进行中")
                .tone(StatusTone::Info)
                .compact(true)
                .into_any(),
            _ => ().into_any(),
        },
    );
    let readiness = match (row.waiting, row.ready) {
        (0, false) => None,
        (0, true) => Some(status_badge("可以开始").tone(StatusTone::Info)),
        (count, _) => Some(status_badge(format!("等待 {count} 项")).tone(StatusTone::Neutral)),
    }
    .map(|badge| badge.compact(true));
    let updated_at = row.updated_at;
    let content = widget(
        Stack::row(0.0)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Stack::row(9.0)
                .align(AlignSpec::Center)
                .grow(1.0)
                .shrink(1.0)
                .width(LengthSpec::Px(0.0))
                .min_width(LengthSpec::Px(0.0))
                .with_layout(|layout| layout.padding_right = Some(LengthSpec::Px(8.0))),
        )
        .children((
            status_glyph(row.status),
            truncating_text(row.title.clone()),
            badge,
            readiness,
        )),
        cell(
            PRIORITY_COLUMN,
            priority_label(row.priority).to_owned(),
            urgent,
        ),
        cell(CRITERIA_COLUMN, criteria, false),
        widget(
            Stack::row(0.0)
                .align(AlignSpec::Center)
                .justify(JustifySpec::End)
                .shrink(0.0)
                .with_layout(|layout| layout.width = Some(LengthSpec::Percent(TIME_COLUMN))),
        )
        .children(widget(
            Text::new(relative_time(updated_at))
                .nowrap(true)
                .color(SemanticColorRole::Muted),
        )),
    ));
    let mut item = ListItem::new(row.title.clone());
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
    bind_target(
        widget(item)
            .content(content)
            .bind(move |item| item.selected = page.selected().get() == selected_id)
            .on(move |_: &Activate| page.selected().set(id.clone())),
        target,
    )
}
