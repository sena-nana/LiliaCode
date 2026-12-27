//! What the agent is told in later conversations: a list and, beside it, the memory being looked
//! at.

mod detail;
mod upkeep;

use std::sync::Arc;

use lilia_contracts::LocalDate;
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    Computed, IntoView, Store, StorePath, button, computed, dynamic, each, empty_state,
    search_input, segmented_option, select, signal, status_badge, untrack, when, widget,
};
use nana_ui::runtime::{
    Activate, ControlSize, FlexWrap, JustifySpec, LengthSpec, ListItem, Popover, PopoverAlignment,
    PopoverPlacement, PopoverToggled, SegmentedOptionChosen, SelectChanged, SelectOption,
    SemanticColorRole, SizeChanged, Stack, StatusTone, Text,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, TextWeight, TypeRole};

use self::detail::build_memory;
pub use self::upkeep::build_merge_memories_dialog;
use self::upkeep::build_tidying;
use crate::messages::{DesktopMessage, MemoryMsg};
use crate::panels::left_rail::format_relative_time_compact;
use crate::panels::project_page::date_field::{date_label, day_label};
use crate::panels::project_page::list::{
    EDGE_LEFT_PX, EDGE_RIGHT_PX, ROW_INSET_PX, load_failed, scrolled,
};
use crate::panels::project_page::parts::{column, hint, row};
use crate::panels::{centered_empty_slot, single_line_segmented, truncating_text};
use crate::store::{
    MEMORIES_AT_ONCE, MEMORY_SOURCES, MemoriesStoreStoreFields, MemoryFilter, MemoryRow, MemoryTab,
    MemoryUsage, PlaceFilter, ShellStoreStoreFields, Tidying, UpdatedFilter, WorkbenchStore,
    WorkbenchStoreStoreFields, count_memories, listed_memories, listed_tidying, local_date,
    memory_source, today,
};
use crate::target_ids::{self, bind_target};

const DETAIL_WIDTH_PX: f32 = 420.0;
/// Below this the detail takes the place of the list.
const SIDE_BY_SIDE_MIN_WIDTH_PX: f32 = 760.0;
/// Below this the tabs are smaller and have no numbers.
const COUNTED_MIN_WIDTH_PX: f32 = 440.0;
const LIST_INSET_PX: f32 = EDGE_LEFT_PX - ROW_INSET_PX;
const FILTER_WIDTH_PX: f32 = 252.0;
const FILTER_ROW_PX: f32 = 34.0;
const ANY: &str = "all";

/// A part of the page that is as high as the page.
fn full_height(stack: Stack) -> Stack {
    stack.with_layout(|layout| {
        layout.height = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.min_height = Some(LengthSpec::Px(0.0));
    })
}

pub(super) fn build_memories(store: Store<WorkbenchStore>) -> impl IntoView {
    let memories = store.memories();
    let narrow = signal(false);
    let has_detail = move || !memories.selected().with(String::is_empty);
    bind_target(
        widget(full_height(
            Stack::row(0.0)
                .width(LengthSpec::Fill)
                .surface(SemanticColorRole::Background),
        ))
        .on(move |size: &SizeChanged| {
            let is_narrow = size.width < SIDE_BY_SIDE_MIN_WIDTH_PX;
            if narrow.get_untracked() != is_narrow {
                narrow.set(is_narrow);
            }
        }),
        target_ids::MEMORIES_PAGE,
    )
    .children((
        when(
            move || !(narrow.get() && has_detail()),
            move || build_side(store),
        ),
        when(has_detail, move || {
            let detail = dynamic(
                move || memories.selected().get(),
                move |key| build_memory(store, key),
            );
            bind_target(
                widget(
                    full_height(Stack::column(0.0))
                        .border(SemanticColorRole::BorderSoft, 0.0)
                        .with_layout(|layout| {
                            layout.border_sides.left_width = Some(HAIRLINE);
                        }),
                ),
                target_ids::MEMORY_DETAIL,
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
        }),
    ))
}

fn inset_row(gap: f32, top: f32) -> Stack {
    row(gap).shrink(0.0).with_layout(move |layout| {
        layout.padding_top = Some(LengthSpec::Px(top));
        layout.padding_right = Some(LengthSpec::Px(EDGE_RIGHT_PX));
        layout.padding_left = Some(LengthSpec::Px(EDGE_LEFT_PX));
    })
}

/// The list, and above it what it lists.
fn build_side(store: Store<WorkbenchStore>) -> impl IntoView {
    let memories = store.memories();
    let query = signal(memories.search().get_untracked());
    let header = widget(inset_row(8.0, 12.0)).children((
        widget(
            Text::new("记忆")
                .role(TypeRole::Section)
                .weight(TextWeight::Semibold)
                .nowrap(true),
        ),
        widget(Stack::spacer()),
        build_new(target_ids::MEMORIES_NEW),
    ));
    let search = bind_target(
        widget(row(0.0).grow(1.0).shrink(1.0).width(LengthSpec::Px(0.0))),
        target_ids::MEMORIES_SEARCH,
    )
    .children(
        search_input(query)
            .placeholder("搜索记忆")
            .accessible_name("搜索记忆")
            .clear_label("清空搜索")
            .size(ControlSize::Medium)
            .on_change(move |text| {
                memories.search().set(text);
                memories.more().set(0);
            }),
    );
    widget(
        full_height(Stack::column(0.0))
            .width(LengthSpec::Px(0.0))
            .grow(1.0)
            .shrink(1.0),
    )
    .children((
        header,
        widget(inset_row(8.0, 10.0)).children((search, build_filter(store))),
        build_tabs(store),
        build_list(store),
    ))
}

fn build_new(target: &'static str) -> impl IntoView {
    bind_target(
        button("新增记忆")
            .kind(ButtonKind::Primary)
            .icon(tabler::PLUS)
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(MemoryMsg::OpenNew));
            }),
        target,
    )
}

fn build_tabs(store: Store<WorkbenchStore>) -> impl IntoView {
    let memories = store.memories();
    let counted = signal(true);
    let tabs = MemoryTab::ALL.map(|tab| {
        let count = computed(move || count_memories(store, tab));
        bind_target(
            segmented_option(move || {
                Arc::<str>::from(match count.get() {
                    count if count > 0 && counted.get() => format!("{} {count}", tab.name()),
                    _ => String::from(tab.name()),
                })
            })
            .selected(move || memories.tab().get() == tab)
            .on(move |_: &SegmentedOptionChosen| {
                memories.tab().set(tab);
                memories.more().set(0);
            }),
            target_ids::memory_tab_target_id(&format!("{tab:?}")),
        )
    });
    widget(inset_row(0.0, 10.0).with_layout(|layout| {
        layout.padding_bottom = Some(LengthSpec::Px(12.0));
    }))
    .on(move |size: &SizeChanged| {
        let has_room = size.width >= COUNTED_MIN_WIDTH_PX;
        if counted.get_untracked() != has_room {
            counted.set(has_room);
        }
    })
    .children(single_line_segmented("记忆的状态").children(tabs.into_iter().collect::<Vec<_>>()))
}

/// Choices as the values and labels of a select, first the one that lets all through.
fn options<T>(
    choices: impl IntoIterator<Item = T>,
    named: impl Fn(&T) -> (String, String),
) -> Vec<SelectOption> {
    let all = std::iter::once(SelectOption::new(ANY, "全部"));
    let choices = choices.into_iter().map(|choice| {
        let (value, label) = named(&choice);
        SelectOption::new(value, label)
    });
    all.chain(choices).collect()
}

fn build_filter(store: Store<WorkbenchStore>) -> impl IntoView {
    let filter = store.memories().filter();
    let open = signal(false);
    let content = when(
        move || open.get(),
        move || {
            widget(column(0.0)).children((
                build_filter_row(
                    store,
                    "范围",
                    move || {
                        let projects = store.shell().projects().get();
                        let mut places = vec![PlaceFilter::Global];
                        places.extend(projects.into_iter().map(|one| PlaceFilter::Project(one.id)));
                        places.push(PlaceFilter::Conversations);
                        places
                    },
                    move |place| place_choice(store, place),
                    |filter| &mut filter.place,
                ),
                build_filter_row(
                    store,
                    "来源",
                    || MEMORY_SOURCES.to_vec(),
                    |source| (format!("{source:?}"), memory_source(*source).to_owned()),
                    |filter| &mut filter.source,
                ),
                build_filter_row(
                    store,
                    "更新时间",
                    || UpdatedFilter::ALL.to_vec(),
                    |updated| (format!("{updated:?}"), updated.name().to_owned()),
                    |filter| &mut filter.updated,
                ),
                build_filter_row(
                    store,
                    "使用",
                    || vec![true, false],
                    |provided| {
                        let name = if *provided {
                            "提供过"
                        } else {
                            "没有提供过"
                        };
                        (provided.to_string(), name.to_owned())
                    },
                    |filter| &mut filter.provided,
                ),
                widget(row(0.0).justify(JustifySpec::End)).children(bind_target(
                    button("清空筛选")
                        .kind(ButtonKind::Ghost)
                        .disabled(move || filter.with(|filter| filter.count() == 0))
                        .on(move |_: &Activate| clear_filter(store)),
                    target_ids::MEMORIES_FILTER_CLEAR,
                )),
            ))
        },
    );
    let popover = Popover::new()
        .placement(PopoverPlacement::Bottom)
        .alignment(PopoverAlignment::End)
        .width(FILTER_WIDTH_PX)
        .padding(12.0)
        .trigger_picker(None, "筛选", ButtonKind::Subtle);
    bind_target(
        widget(popover)
            .bind(move |popover| {
                popover.open = open.get();
                popover.trigger = match filter.with(MemoryFilter::count) {
                    0 => Arc::from("筛选"),
                    count => Arc::from(format!("筛选 {count}")),
                };
            })
            .on(move |toggled: &PopoverToggled| {
                if open.get_untracked() != toggled.open {
                    open.set(toggled.open);
                }
            })
            .children(content),
        target_ids::MEMORIES_FILTER,
    )
}

fn place_choice(store: Store<WorkbenchStore>, place: &PlaceFilter) -> (String, String) {
    match place {
        PlaceFilter::Global => ("global".to_owned(), "全局".to_owned()),
        PlaceFilter::Conversations => ("conversation".to_owned(), "会话".to_owned()),
        PlaceFilter::Project(id) => {
            let projects = store.shell().projects();
            let name = projects.with(|projects| {
                let own = projects.iter().find(|one| one.id == *id);
                own.map(|own| own.name.clone())
            });
            (format!("project:{id}"), name.unwrap_or_default())
        }
    }
}

fn clear_filter(store: Store<WorkbenchStore>) {
    store.memories().filter().set(MemoryFilter::default());
    store.memories().more().set(0);
}

fn build_filter_row<T: Clone + PartialEq + 'static>(
    store: Store<WorkbenchStore>,
    label: &'static str,
    choices: impl Fn() -> Vec<T> + Clone + Send + 'static,
    named: impl Fn(&T) -> (String, String) + Clone + Send + 'static,
    of: fn(&mut MemoryFilter) -> &mut Option<T>,
) -> impl IntoView {
    let filter = store.memories().filter();
    let (offered, shown) = (choices.clone(), named.clone());
    let value = {
        let named = named.clone();
        move || {
            let chosen = of(&mut filter.get()).clone();
            let value = chosen.map(|chosen| named(&chosen).0);
            Some(Arc::from(value.unwrap_or_else(|| ANY.to_owned())))
        }
    };
    widget(row(8.0).with_layout(|layout| {
        layout.min_height = Some(LengthSpec::Px(FILTER_ROW_PX));
    }))
    .children((
        widget(
            Text::new(label)
                .color(SemanticColorRole::Muted)
                .nowrap(true),
        ),
        widget(Stack::spacer()),
        bind_target(
            select()
                .label(format!("按{label}筛选"))
                .options(move || options(offered(), &shown))
                .value(value)
                .bind(|select| {
                    select.size = ControlSize::Small;
                    select.fit_options = true;
                })
                .on(move |changed: &SelectChanged| {
                    let chosen = choices()
                        .into_iter()
                        .find(|choice| named(choice).0 == *changed.value);
                    filter.update(|filter| *of(filter) = chosen);
                    store.memories().more().set(0);
                }),
            target_ids::memory_filter_target_id(label),
        ),
    ))
}

fn build_list(store: Store<WorkbenchStore>) -> impl IntoView {
    let memories = store.memories();
    let all = computed(move || listed_memories(store));
    #[derive(Clone, Copy, PartialEq)]
    enum Shown {
        Reading,
        Failed,
        NoMemories,
        NothingFound,
        NothingHere,
        Rows,
        Tidying,
    }
    let is_filtered = move || {
        !memories.search().with(|search| search.trim().is_empty())
            || memories.filter().with(|filter| filter.count() > 0)
    };
    let tidying = computed(move || match memories.tab().get() {
        MemoryTab::Tidy => listed_tidying(store),
        _ => Tidying::default(),
    });
    let is_tidying = move || {
        memories.tab().get() == MemoryTab::Tidy
            && memories.loaded().get()
            && !(is_filtered() && tidying.with(|tidying| tidying.count() == 0))
    };
    let shown = move || {
        if is_tidying() {
            Shown::Tidying
        } else if !all.with(Vec::is_empty) {
            Shown::Rows
        } else if !memories.loaded().get() {
            if memories.read_failed().get() {
                Shown::Failed
            } else {
                Shown::Reading
            }
        } else if is_filtered() {
            Shown::NothingFound
        } else if memories.all().with(Vec::is_empty) {
            Shown::NoMemories
        } else {
            Shown::NothingHere
        }
    };
    dynamic(shown, move |shown| match shown {
        Shown::Tidying => scrolled("待整理", None, build_tidying(store, tidying)).into_any(),
        Shown::Rows => scrolled("记忆", None, build_rows(store, all)).into_any(),
        Shown::Reading => widget(centered_empty_slot())
            .children(widget(
                Text::new("正在读取…").color(SemanticColorRole::Muted),
            ))
            .into_any(),
        Shown::Failed => load_failed(
            "记忆没有读取成功",
            "再试一次",
            target_ids::MEMORIES_RETRY,
            || MemoryMsg::Load,
        )
        .into_any(),
        Shown::NoMemories => widget(centered_empty_slot())
            .children(
                empty_state("还没有记忆")
                    .message(Some(Arc::from("可以告诉代理需要记住什么，也可以自己添加")))
                    .action(build_new(target_ids::MEMORIES_EMPTY_NEW)),
            )
            .into_any(),
        Shown::NothingFound => widget(centered_empty_slot())
            .children(empty_state("没有符合条件的记忆").action(when(
                move || memories.filter().with(|filter| filter.count() > 0),
                move || {
                    bind_target(
                        button("清空筛选")
                            .kind(ButtonKind::Subtle)
                            .on(move |_: &Activate| clear_filter(store)),
                        target_ids::MEMORIES_EMPTY_CLEAR,
                    )
                },
            )))
            .into_any(),
        Shown::NothingHere => widget(centered_empty_slot())
            .children(empty_state(match untrack(|| memories.tab().get()) {
                MemoryTab::Active | MemoryTab::Tidy => "没有有效的记忆",
                MemoryTab::Disabled => "没有已停用的记忆",
                MemoryTab::Archived => "没有已归档的记忆",
            }))
            .into_any(),
    })
}

fn build_rows(store: Store<WorkbenchStore>, all: Computed<Vec<MemoryRow>>) -> impl IntoView {
    let memories = store.memories();
    let limit = move || MEMORIES_AT_ONCE * (memories.more().get() + 1);
    let rows = computed(move || {
        let mut rows = all.get();
        rows.truncate(limit());
        rows
    });
    let today = computed(move || today(store));
    let list = each(rows, Clone::clone, move |row| build_row(store, row, today))
        .container(widget(column(2.0)));
    let more = when(
        move || all.with(Vec::len) > limit(),
        move || {
            widget(row(0.0).justify(JustifySpec::Center).padding_xy(0.0, 8.0)).children(
                bind_target(
                    button("显示更多")
                        .kind(ButtonKind::Ghost)
                        .on(move |_: &Activate| memories.more().update(|more| *more += 1)),
                    target_ids::MEMORIES_MORE,
                ),
            )
        },
    );
    widget(column(0.0).with_layout(|layout| {
        layout.padding_right = Some(LengthSpec::Px(LIST_INSET_PX));
        layout.padding_bottom = Some(LengthSpec::Px(EDGE_RIGHT_PX));
        layout.padding_left = Some(LengthSpec::Px(LIST_INSET_PX));
    }))
    .children((list, more))
}

/// Where a memory applies, where it came from and when it last changed.
fn about_text(shown: &MemoryRow, today: LocalDate) -> String {
    let mut parts = vec![shown.place.clone(), shown.source.to_owned()];
    parts.extend(shown.updated_at.map(|at| day_label(local_date(at), today)));
    parts.join(" · ")
}

/// How often a memory was provided, or since when that is counted.
fn usage_text(usage: MemoryUsage, now: i64, today: LocalDate) -> String {
    match usage {
        MemoryUsage::NotSince(since) => format!(
            "从 {}开始统计，还没有提供过",
            date_label(local_date(since), today)
        ),
        MemoryUsage::Provided { count, last: None } => format!("提供过 {count} 次"),
        MemoryUsage::Provided {
            count,
            last: Some(last),
        } => {
            let day = local_date(last);
            let when = match day.days_until(today) {
                0 => match format_relative_time_compact(last, now) {
                    now if now == "刚刚" => now,
                    ago => format!("{ago}前"),
                },
                1 => String::from("昨天"),
                days if (2..30).contains(&days) => format!("{days} 天前"),
                _ => date_label(day, today),
            };
            format!("提供过 {count} 次 · {when}")
        }
    }
}

fn build_row(
    store: Store<WorkbenchStore>,
    shown: MemoryRow,
    today: Computed<LocalDate>,
) -> impl IntoView {
    let memories = store.memories();
    let shown = Arc::new(shown);
    let MemoryRow {
        key,
        title,
        line,
        usage,
        always,
        unsaved,
        ..
    } = MemoryRow::clone(&shown);
    let about = {
        let shown = Arc::clone(&shown);
        move || about_text(&shown, today.get())
    };
    let used = move || {
        let now = store.shell().now_unix_ms().get();
        let text = usage.map(|usage| usage_text(usage, now, today.get()));
        text.unwrap_or_default()
    };
    let spoken = {
        let (about, title, line) = (about.clone(), title.clone(), line.clone());
        move || {
            let mut parts = vec![title.clone(), line.clone(), about(), used()];
            parts.extend(always.then(|| String::from("始终提供")));
            parts.extend(unsaved.then(|| String::from("未保存")));
            parts.retain(|part| !part.is_empty());
            parts.join("，")
        }
    };
    let badge = |label: &'static str, tone| status_badge(label).tone(tone).compact(true);
    let mut item = ListItem::new("");
    item.auto_height = false;
    item.style.set_control_padding_x(None);
    item.style = item.style.clone().radius(RadiusTier::Md);
    let layout = item.style.layout_mut();
    layout.width = Some(LengthSpec::Fill);
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.height = None;
    layout.padding_top = Some(LengthSpec::Px(6.0));
    layout.padding_right = Some(LengthSpec::Px(ROW_INSET_PX));
    layout.padding_bottom = Some(LengthSpec::Px(6.0));
    layout.padding_left = Some(LengthSpec::Px(ROW_INSET_PX));
    let content = widget(column(1.0)).children((
        widget(row(8.0)).children((
            truncating_text(title).flex_grow(1.0),
            unsaved.then(|| badge("未保存", StatusTone::Warning)),
            always.then(|| badge("始终提供", StatusTone::Info)),
        )),
        truncating_text(line).foreground(Some(SemanticColorRole::Muted)),
        widget(row(12.0).with_layout(|layout| {
            layout.flex_wrap = FlexWrap::Wrap;
            layout.row_gap = Some(LengthSpec::Px(1.0));
        }))
        .children((
            widget(hint().truncating())
                .flex_grow(1.0)
                .min_width(LengthSpec::Px(0.0))
                .value(about),
            widget(hint()).value(used),
        )),
    ));
    let (target, selected) = (target_ids::memory_row_target_id(&key), key.clone());
    bind_target(
        widget(item)
            .bind(move |item| {
                item.label = spoken();
                item.selected = memories.selected().get() == selected;
            })
            .content(content)
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(MemoryMsg::Open(key.clone())));
            }),
        target,
    )
}
