//! What the user may want to merge or put away, and the dialog that merges two memories.

use std::hash::{Hash, Hasher};

use lilia_contracts::{LocalDate, MemoryState, ProductMemory};
use lilia_product::{MEMORIES_COMPARED, MemoryChange};
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, Computed, EntityRef, IntoProp, IntoView, Store, StorePath, button, computed, dynamic,
    each, signal, text_area, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Dialog, DialogToggled, FlexWrap, IconButton, IconGlyph, JustifySpec,
    LengthSpec, ListItem, ListItemRole, PointerEventsSpec, SemanticColorRole, SizeChanged, Text,
    TextChanged,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, TextWeight, TypeRole};
use nana_ui::{ButtonKind, DialogSize};

use super::{LIST_INSET_PX, about_text};
use crate::messages::{DesktopMessage, MemoryMsg};
use crate::panels::project_page::date_field::date_label;
use crate::panels::project_page::list::{EDGE_RIGHT_PX, ROW_INSET_PX};
use crate::panels::project_page::new_task::field;
use crate::panels::project_page::parts::{column, hint, row};
use crate::panels::truncating_text;
use crate::store::{
    MEMORIES_AT_ONCE, MemoriesStoreStoreFields, MemoryMerging, Tidying, WorkbenchStore,
    WorkbenchStoreStoreFields, local_date, pair_key, row_of_memory, today, unlisted_merges,
};
use crate::target_ids::{self, bind_target, tidy_target_id};

/// Below this the two memories of a pair stand one above the other.
const SIDE_BY_SIDE_MIN_WIDTH_PX: f32 = 560.0;
const DIALOG_WIDTH_PX: f32 = 640.0;
const CHOICE_MIN_WIDTH_PX: f32 = 240.0;
const GROUP_GAP_PX: f32 = 18.0;

/// Memories are told apart by what is shown of them.
#[derive(Clone, PartialEq)]
struct Shown<const N: usize>([ProductMemory; N]);

impl<const N: usize> Eq for Shown<N> {}

impl<const N: usize> Hash for Shown<N> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        for memory in &self.0 {
            memory.id.hash(state);
            memory.revision.hash(state);
        }
    }
}

#[derive(Clone, Copy)]
struct Kind {
    name: &'static str,
    /// What the user can do about them.
    about: &'static str,
    can_merge: bool,
    of: fn(&Tidying) -> &Vec<[ProductMemory; 2]>,
}

const DUPLICATES: Kind = Kind {
    name: "可能重复",
    about: "内容相近，可以合并",
    can_merge: true,
    of: |tidying| &tidying.duplicates,
};
const CONFLICTS: Kind = Kind {
    name: "可能冲突",
    about: "说法可能相反，请确认保留哪一条",
    can_merge: false,
    of: |tidying| &tidying.conflicts,
};

pub(super) fn build_tidying(
    store: Store<WorkbenchStore>,
    tidying: Computed<Tidying>,
) -> impl IntoView {
    let memories = store.memories();
    let stacked = signal(true);
    let limit = computed(move || MEMORIES_AT_ONCE * (memories.more().get() + 1));
    let pairs = move |kind: Kind| build_pairs(store, tidying, limit, kind, move || stacked.get());
    let is_partial = move || {
        let pairs = memories.pairs();
        pairs.with(|pairs| pairs.as_ref().is_some_and(|pairs| pairs.is_partial))
    };
    let unlisted = computed(move || {
        let pairs = unlisted_merges(store).into_iter();
        pairs.map(Shown).collect::<Vec<_>>()
    });
    let unknown_since = computed(move || tidying.with(|tidying| tidying.unknown_since));
    let more = when(
        move || {
            tidying.with(|tidying| {
                let groups = [
                    tidying.duplicates.len(),
                    tidying.conflicts.len(),
                    tidying.unused.len(),
                ];
                groups.into_iter().any(|count| count > limit.get())
            })
        },
        move || {
            widget(row(0.0).justify(JustifySpec::Center)).children(bind_target(
                button("显示更多")
                    .kind(ButtonKind::Ghost)
                    .on(move |_: &Activate| memories.more().update(|more| *more += 1)),
                target_ids::MEMORIES_MORE,
            ))
        },
    );
    widget(column(GROUP_GAP_PX).with_layout(|layout| {
        layout.padding_top = Some(LengthSpec::Px(2.0));
        layout.padding_right = Some(LengthSpec::Px(LIST_INSET_PX + ROW_INSET_PX));
        layout.padding_bottom = Some(LengthSpec::Px(EDGE_RIGHT_PX));
        layout.padding_left = Some(LengthSpec::Px(LIST_INSET_PX + ROW_INSET_PX));
    }))
    .on(move |size: &SizeChanged| {
        let is_narrow = size.width < SIDE_BY_SIDE_MIN_WIDTH_PX;
        if stacked.get_untracked() != is_narrow {
            stacked.set(is_narrow);
        }
    })
    .children((
        build_merged(store),
        build_unlisted_merges(unlisted),
        when(
            move || memories.pairs().with(Option::is_none),
            || widget(hint()).value("正在检查…"),
        ),
        when(is_partial, || {
            widget(hint().nowrap(false)).value(format!(
                "只比较了最近更新的 {},000 条",
                MEMORIES_COMPARED / 1_000
            ))
        }),
        pairs(DUPLICATES),
        pairs(CONFLICTS),
        build_unused(store, tidying, limit),
        when(
            move || {
                memories.pairs().with(Option::is_some)
                    && tidying.with(|tidying| tidying.count() == 0)
                    && unlisted.with(Vec::is_empty)
            },
            || widget(Text::new("没有需要整理的记忆").color(SemanticColorRole::Muted)),
        ),
        when(
            move || unknown_since.get().is_some(),
            move || {
                widget(hint().nowrap(false)).value(move || {
                    let since = local_date(unknown_since.get().unwrap_or_default());
                    let since = date_label(since, today(store));
                    format!("从 {since}开始统计，满 90 天后才能判断哪些很久没用")
                })
            },
        ),
        more,
    ))
}

/// The last merge, which can be undone.
fn build_merged(store: Store<WorkbenchStore>) -> impl IntoView {
    let memories = store.memories();
    let is_there = move || {
        let kept = memories
            .merged()
            .with(|merged| Some(merged.as_ref()?.kept.clone()));
        let all = memories.all();
        kept.is_some_and(|kept| all.with(|all| all.iter().any(|one| one.id.as_str() == kept)))
    };
    when(is_there, move || {
        widget(
            row(8.0)
                .border(SemanticColorRole::BorderSoft, HAIRLINE)
                .surface(SemanticColorRole::Surface)
                .radius(RadiusTier::Md)
                .padding_xy(12.0, 6.0),
        )
        .children((
            widget(
                IconGlyph::new(tabler::CHECK)
                    .size_role(TypeRole::Body)
                    .role(SemanticColorRole::Success)
                    .decorative(),
            ),
            truncating_text("已合并，另一条已归档").flex_grow(1.0),
            bind_target(
                button("撤销合并")
                    .kind(ButtonKind::Subtle)
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(MemoryMsg::UndoMerge));
                    }),
                target_ids::MEMORY_UNDO_MERGE,
            ),
        ))
    })
}

/// What the user wrote for memories that cannot be reached any more in the list below.
fn build_unlisted_merges(unlisted: Computed<Vec<Shown<2>>>) -> impl IntoView {
    each(unlisted, Clone::clone, move |Shown(pair)| {
        let target = tidy_target_id(&pair_key(&pair), "merge");
        let ids = pair.each_ref().map(|one| one.id.as_str().to_owned());
        let [first, second] = pair.each_ref().map(|one| one.content.title.clone());
        widget(
            row(8.0)
                .border(SemanticColorRole::BorderSoft, HAIRLINE)
                .surface(SemanticColorRole::Surface)
                .radius(RadiusTier::Md)
                .padding_xy(12.0, 6.0),
        )
        .children((
            widget(column(2.0).width(LengthSpec::Px(0.0)).grow(1.0)).children((
                truncating_text("你写的合并内容还没保存"),
                widget(hint().truncating())
                    .min_width(LengthSpec::Px(0.0))
                    .value(format!("{first}、{second}")),
            )),
            decision("查看", ButtonKind::Subtle, target, move || {
                MemoryMsg::OpenMerge(ids.clone())
            }),
        ))
    })
    .container(widget(column(8.0)))
}

fn build_group(
    name: &'static str,
    about: &'static str,
    count: Computed<usize>,
    items: impl Fn() -> AnyView + Send + 'static,
) -> impl IntoView {
    when(
        move || count.get() > 0,
        move || {
            let heading = widget(row(12.0).with_layout(|layout| {
                layout.flex_wrap = FlexWrap::Wrap;
                layout.row_gap = Some(LengthSpec::Px(2.0));
            }))
            .children((
                widget(Text::new("").weight(TextWeight::Semibold).nowrap(true))
                    .value(move || format!("{name} · {}", count.get())),
                widget(hint()).value(about),
            ));
            widget(column(10.0)).children((heading, items()))
        },
    )
}

fn build_pairs(
    store: Store<WorkbenchStore>,
    tidying: Computed<Tidying>,
    limit: Computed<usize>,
    kind: Kind,
    stacked: impl Fn() -> bool + Clone + Send + 'static,
) -> impl IntoView {
    let count = computed(move || tidying.with(|tidying| (kind.of)(tidying).len()));
    build_group(kind.name, kind.about, count, move || {
        let shown = computed(move || {
            let limit = limit.get();
            let some = |tidying: &Tidying| {
                let pairs = (kind.of)(tidying).iter().take(limit);
                pairs.cloned().map(Shown).collect::<Vec<_>>()
            };
            tidying.with(some)
        });
        let stacked = stacked.clone();
        each(shown, Clone::clone, move |Shown(pair)| {
            build_pair(store, pair, kind.can_merge, stacked.clone())
        })
        .container(widget(column(14.0)))
        .into_any()
    })
}

fn decision(
    label: impl IntoProp<String>,
    kind: ButtonKind,
    target: String,
    message: impl Fn() -> MemoryMsg + Send + 'static,
) -> impl IntoView {
    bind_target(
        button(label).kind(kind).on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::from(message()));
        }),
        target,
    )
}

fn decide(
    key: &str,
    memory: &ProductMemory,
    change: MemoryChange,
) -> impl Fn() -> MemoryMsg + use<> {
    let (key, id) = (key.to_owned(), memory.id.as_str().to_owned());
    move || MemoryMsg::Tidy {
        key: key.clone(),
        id: id.clone(),
        change: change.clone(),
    }
}

const ARCHIVE: MemoryChange = MemoryChange::SetState(MemoryState::Archived);

fn build_pair(
    store: Store<WorkbenchStore>,
    pair: [ProductMemory; 2],
    can_merge: bool,
    stacked: impl Fn() -> bool + Clone + Send + 'static,
) -> impl IntoView {
    let key = pair_key(&pair);
    let today = computed(move || today(store));
    let ids = pair.each_ref().map(|one| one.id.as_str().to_owned());
    let archive = |at: usize, [beside, above]: [&'static str; 2]| {
        let stacked = stacked.clone();
        decision(
            move || if stacked() { above } else { beside }.to_owned(),
            ButtonKind::Subtle,
            tidy_target_id(&key, ["archive-first", "archive-second"][at]),
            decide(&key, &pair[at], ARCHIVE),
        )
    };
    let actions = (
        decision(
            "都保留",
            ButtonKind::Ghost,
            tidy_target_id(&key, "keep"),
            decide(
                &key,
                &pair[0],
                MemoryChange::KeepApart(vec![pair[1].id.clone()]),
            ),
        ),
        archive(0, ["归档左侧", "归档上面"]),
        archive(1, ["归档右侧", "归档下面"]),
        can_merge.then(|| {
            decision(
                "合并…",
                ButtonKind::Subtle,
                tidy_target_id(&key, "merge"),
                move || MemoryMsg::OpenMerge(ids.clone()),
            )
        }),
    );
    let cards = dynamic(stacked, move |stacked| {
        let card = |memory: &ProductMemory| {
            let card = column(2.0)
                .border(SemanticColorRole::BorderSoft, HAIRLINE)
                .surface(SemanticColorRole::Surface)
                .radius(RadiusTier::Md)
                .padding(12.0);
            let card = if *stacked {
                card
            } else {
                card.width(LengthSpec::Px(0.0)).grow(1.0).shrink(1.0)
            };
            widget(card).children(build_content(store, memory, today))
        };
        let both = if *stacked {
            column(8.0)
        } else {
            row(10.0).align(AlignSpec::Stretch)
        };
        widget(both).children(pair.each_ref().map(card).into_iter().collect::<Vec<_>>())
    });
    widget(column(8.0)).children((
        cards,
        widget(row(8.0).justify(JustifySpec::End).with_layout(|layout| {
            layout.flex_wrap = FlexWrap::Wrap;
            layout.row_gap = Some(LengthSpec::Px(6.0));
        }))
        .children(actions),
    ))
}

/// The whole of a memory, because the user has to compare it.
fn build_content(
    store: Store<WorkbenchStore>,
    memory: &ProductMemory,
    today: Computed<LocalDate>,
) -> impl IntoView + use<> {
    let shown = row_of_memory(store, memory);
    (
        widget(Text::new(shown.title.clone()).weight(TextWeight::Medium)).width(LengthSpec::Fill),
        widget(Text::new(memory.content.text.clone())).width(LengthSpec::Fill),
        widget(hint().truncating())
            .width(LengthSpec::Fill)
            .value(move || about_text(&shown, today.get())),
    )
}

fn build_unused(
    store: Store<WorkbenchStore>,
    tidying: Computed<Tidying>,
    limit: Computed<usize>,
) -> impl IntoView {
    let count = computed(move || tidying.with(|tidying| tidying.unused.len()));
    build_group(
        "很久没用",
        "90 天没有提供给代理",
        count,
        move || {
            let shown = computed(move || {
                let limit = limit.get();
                let some = |tidying: &Tidying| {
                    let unused = tidying.unused.iter().take(limit);
                    unused.cloned().map(|one| Shown([one])).collect::<Vec<_>>()
                };
                tidying.with(some)
            });
            each(shown, Clone::clone, move |Shown([memory])| {
                let key = memory.id.as_str();
                let today = computed(move || today(store));
                let row_shown = row_of_memory(store, &memory);
                widget(row(8.0)).children((
                    widget(column(1.0).width(LengthSpec::Px(0.0)).grow(1.0).shrink(1.0)).children(
                        (
                            truncating_text(row_shown.title.clone()),
                            widget(hint().truncating())
                                .width(LengthSpec::Fill)
                                .value(move || about_text(&row_shown, today.get())),
                        ),
                    ),
                    decision(
                        "保留",
                        ButtonKind::Ghost,
                        tidy_target_id(key, "keep"),
                        decide(key, &memory, MemoryChange::KeepUnused),
                    ),
                    decision(
                        "归档",
                        ButtonKind::Subtle,
                        tidy_target_id(key, "archive"),
                        decide(key, &memory, ARCHIVE),
                    ),
                ))
            })
            .container(widget(column(12.0)))
            .into_any()
        },
    )
}

pub fn build_merge_memories_dialog(
    store: Store<WorkbenchStore>,
    dialog_ref: EntityRef<Dialog>,
) -> impl IntoView {
    let memories = store.memories();
    let merging = memories.merging();
    let is_sent =
        move || merging.with(|merging| merging.as_ref().is_some_and(|merging| merging.sent));
    let pair = computed(move || {
        let pair = |merging: &MemoryMerging| Shown(merging.pair.clone());
        merging.with(|merging| merging.as_ref().map(pair))
    });
    let choices = dynamic(pair, move |pair| match pair {
        None => ().into_any(),
        Some(Shown(pair)) => widget(row(10.0).align(AlignSpec::Stretch).with_layout(|layout| {
            layout.flex_wrap = FlexWrap::Wrap;
            layout.row_gap = Some(LengthSpec::Px(8.0));
        }))
        .children((
            build_choice(store, 0, &pair[0]),
            build_choice(store, 1, &pair[1]),
        ))
        .into_any(),
    });
    let text = bind_target(
        text_area()
            .label("合并后的内容")
            .value(move || {
                let text = |merging: &MemoryMerging| merging.text.clone();
                merging.with(|merging| merging.as_ref().map(text).unwrap_or_default())
            })
            .bind(move |area| {
                area.auto_grow = Some((4, 12));
                area.read_only = is_sent();
            })
            .on(move |changed: &TextChanged| {
                let text = changed.value.to_string();
                merging.update(|merging| {
                    if let Some(merging) = merging {
                        merging.text = text;
                    }
                });
            }),
        target_ids::MEMORY_MERGE_TEXT,
    );
    let state = move || {
        let state = merging.with(|merging| {
            let merging = merging.as_ref()?;
            if merging.sent {
                return Some("正在合并…".to_owned());
            }
            let problem = merging.problem().map(str::to_owned);
            problem.or_else(|| merging.notice.clone())
        });
        state.unwrap_or_default()
    };
    let send = |message: fn() -> MemoryMsg| {
        move |cx: &mut nana_ui::runtime::ViewContext<'_, nana_ui::runtime::Button>| {
            cx.dispatch_program_all(DesktopMessage::from(message()));
        }
    };
    let (cancel, merge) = (send(|| MemoryMsg::CancelMerge), send(|| MemoryMsg::Merge));
    let footer = widget(row(8.0)).children((
        widget(hint().nowrap(false).color(SemanticColorRole::Warning))
            .width(LengthSpec::Px(0.0))
            .flex_grow(1.0)
            .value(state),
        bind_target(
            button("取消")
                .kind(ButtonKind::Ghost)
                .disabled(is_sent)
                .on_cx(move |_, _: &Activate, cx| cancel(cx)),
            target_ids::MEMORY_MERGE_CANCEL,
        ),
        bind_target(
            button("合并")
                .kind(ButtonKind::Primary)
                .disabled(move || {
                    let can_merge = |merging: &MemoryMerging| merging.can_merge();
                    !merging.with(|merging| merging.as_ref().is_some_and(can_merge))
                })
                .on_cx(move |_, _: &Activate, cx| merge(cx)),
            target_ids::MEMORY_MERGE_CONFIRM,
        ),
    ));
    bind_target(
        widget(Dialog::new("合并记忆").size(DialogSize::capped(DIALOG_WIDTH_PX, 92.0)))
            .entity_ref(dialog_ref)
            .open(move || memories.merging_open().get())
            .body(widget(column(14.0)).children((choices, field("合并后的内容", text))))
            .close_action(widget(IconButton::tool(tabler::X, "关闭")).on_cx(
                |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(MemoryMsg::HideMerge));
                },
            ))
            .footer(footer)
            .on_cx(move |_, toggled: &DialogToggled, cx| {
                if !toggled.open && memories.merging_open().get_untracked() {
                    cx.dispatch_program_all(DesktopMessage::from(MemoryMsg::HideMerge));
                }
            }),
        target_ids::MEMORY_MERGE_DIALOG,
    )
}

fn build_choice(
    store: Store<WorkbenchStore>,
    at: usize,
    memory: &ProductMemory,
) -> impl IntoView + use<> {
    let merging = store.memories().merging();
    let today = computed(move || today(store));
    let chosen =
        move || merging.with(|merging| merging.as_ref().is_some_and(|merging| merging.kept == at));
    let content = widget(column(2.0).padding(10.0).with_layout(|layout| {
        layout.pointer_events = Some(PointerEventsSpec::None);
    }))
    .children((
        build_content(store, memory, today),
        widget(row(8.0).with_layout(|layout| layout.padding_top = Some(LengthSpec::Px(6.0))))
            .children((
                widget(
                    IconGlyph::new(tabler::CIRCLE)
                        .size_role(TypeRole::Body)
                        .decorative(),
                )
                .bind(move |glyph| {
                    let (icon, role) = if chosen() {
                        (tabler::CIRCLE_DOT, SemanticColorRole::Accent)
                    } else {
                        (tabler::CIRCLE, SemanticColorRole::Muted)
                    };
                    *glyph = IconGlyph::new(icon)
                        .size_role(TypeRole::Body)
                        .role(role)
                        .decorative();
                }),
                widget(Text::new("保留这一条").nowrap(true)),
            )),
    ));
    let mut item = ListItem::new(format!("保留“{}”", memory.content.title))
        .role(ListItemRole::Button)
        .auto_height(true);
    item.style.set_radius(Some(RadiusTier::Md));
    let layout = item.style.layout_mut();
    layout.width = Some(LengthSpec::Px(CHOICE_MIN_WIDTH_PX));
    layout.flex_grow = Some(1.0);
    layout.border_width = Some(HAIRLINE);
    layout.align_items = AlignSpec::Start;
    bind_target(
        widget(item)
            .content(content)
            .bind(move |item| {
                item.selected = chosen();
                item.style.set_border(Some(if chosen() {
                    SemanticColorRole::Accent
                } else {
                    SemanticColorRole::Border
                }));
            })
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(MemoryMsg::KeepOfMerge(at)));
            }),
        target_ids::merge_choice_target_id(at),
    )
}
