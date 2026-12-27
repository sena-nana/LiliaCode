//! What needs the user in a project, how far it is and what it used.

use std::sync::Arc;

use lilia_contracts::{LocalDate, ProductTaskStatus, TimelineStepKind};
use lilia_harness::{ConversationUsage, ProjectUsage, UsageRange};
use lilia_product::{
    Attention, AttentionReason, AttentionSubject, MilestoneOverview, ProjectOverview, StatusCounts,
};
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    Computed, IntoView, Store, StorePath, button, computed, dynamic, each, signal, use_context,
    when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, IconGlyph, JustifySpec, LengthSpec, ListItem,
    MenuItemMark, PopoverAlignment, PopoverPlacement, SemanticColorRole, SizeChanged, Stack, Text,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, TextWeight, TypeRole};
use nana_ui::{ButtonKind, Icon};

use super::date_field::date_label;
use super::list::{ROW_INSET_PX, build_damaged_note, load_failed, scrolled};
use super::milestones::{
    build_marks, count_text, fixed, has_only_cancelled, no_tasks_text, overdue_mark, progress_bar,
    spoken,
};
use super::parts::{column, hint, row};
use super::{flag_glyph, send, status_glyph};
use crate::messages::{DesktopMessage, MilestoneMsg, ProjectPageMsg, ShellMsg};
use crate::panels::left_rail::format_relative_time_compact;
use crate::panels::status_bar::format_compact_tokens;
use crate::panels::{nowrap_text, truncating_text};
use crate::store::{
    Answer, ProjectPageStoreStoreFields, ReadState, ShellStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, failure_text, format_cost, local_date, overview_inputs, shortened,
    status_label, today,
};
use crate::target_ids::{self, bind_target};
use crate::view::DesktopDispatcher;

const WIDTH_PX: f32 = 820.0;
const EDGE_PX: f32 = 16.0;
const SECTION_GAP_PX: f32 = 22.0;
const HEADING_HEIGHT_PX: f32 = 30.0;
const ATTENTION_HEIGHT_PX: f32 = 48.0;
const COUNT_HEIGHT_PX: f32 = 44.0;
const MILESTONE_HEIGHT_PX: f32 = 42.0;
const BAR_WIDTH_PX: f32 = 140.0;
const COUNT_TEXT_PX: f32 = 42.0;
const DATE_WIDTH_PX: f32 = 84.0;
const USAGE_HEIGHT_PX: f32 = 36.0;
const NUMBER_COLUMN: f32 = 20.0;
const NUMBER_MIN_PX: f32 = 96.0;
const RANGE_MENU_PX: f32 = 132.0;
/// Below this the counts take two lines and milestones go without a bar.
const ONE_LINE_MIN_PX: f32 = 600.0;
const DAY_MS: i64 = 86_400_000;

const RANGES: [UsageRange; 4] = [
    UsageRange::Today,
    UsageRange::Last7Days,
    UsageRange::Last30Days,
    UsageRange::All,
];

const fn range_label(range: UsageRange) -> &'static str {
    match range {
        UsageRange::Today => "今天",
        UsageRange::Last7Days => "近 7 天",
        UsageRange::Last30Days => "近 30 天",
        UsageRange::All => "全部",
    }
}

type Shown = Computed<Option<ProjectOverview>>;

pub(super) fn build_overview(store: Store<WorkbenchStore>) -> impl IntoView {
    let page = store.project_page();
    let dispatcher = use_context::<DesktopDispatcher>();
    let refresh = dynamic(
        move || overview_inputs(store),
        move |_| {
            if let Some(dispatcher) = &dispatcher {
                dispatcher.dispatch(ProjectPageMsg::RefreshOverview.into());
            }
        },
    );
    let state = move || {
        let project = page.project_id().get();
        page.overview()
            .with(|answer| Answer::state(answer.as_ref(), &project))
    };
    let content = dynamic(state, move |state| match state {
        ReadState::Reading => ().into_any(),
        ReadState::Failed => load_failed(
            "总览没有读取成功",
            "重试",
            target_ids::OVERVIEW_RETRY,
            || ProjectPageMsg::RefreshOverview,
        )
        .into_any(),
        ReadState::Known => build_sections(store).into_any(),
    });
    (refresh, content)
}

fn build_sections(store: Store<WorkbenchStore>) -> impl IntoView {
    let page = store.project_page();
    let shown: Shown = computed(move || {
        let project = page.project_id().get();
        page.overview().with(|answer| {
            let answer = answer.as_ref().filter(|answer| answer.of == project)?;
            answer.found.clone()
        })
    });
    let tight = signal(false);
    let tight_now = computed(move || tight.get());
    scrolled(
        "总览",
        None,
        widget(column(0.0).align(AlignSpec::Center)).children(
            widget(column(SECTION_GAP_PX).with_layout(|layout| {
                layout.max_width = Some(LengthSpec::Px(WIDTH_PX));
                layout.padding_top = Some(LengthSpec::Px(8.0));
                layout.padding_right = Some(LengthSpec::Px(EDGE_PX));
                layout.padding_bottom = Some(LengthSpec::Px(24.0));
                layout.padding_left = Some(LengthSpec::Px(EDGE_PX));
            }))
            .on(move |size: &SizeChanged| {
                let is_tight = size.width < ONE_LINE_MIN_PX;
                if tight.get_untracked() != is_tight {
                    tight.set(is_tight);
                }
            })
            .children((
                build_attention(store, shown),
                build_progress(store, shown, tight_now),
                build_usage(store),
            )),
        ),
    )
}

fn section(
    title: impl Fn() -> String + Send + 'static,
    trailing: impl IntoView,
    content: impl IntoView,
) -> impl IntoView {
    widget(column(0.0)).children((
        widget(inset(row(8.0)).with_layout(|layout| {
            layout.min_height = Some(LengthSpec::Px(HEADING_HEIGHT_PX));
        }))
        .children((
            widget(Text::new("").weight(TextWeight::Semibold).nowrap(true)).value(title),
            widget(Stack::spacer()),
            trailing,
        )),
        content,
    ))
}

fn inset(stack: Stack) -> Stack {
    stack.with_layout(|layout| {
        layout.padding_left = Some(LengthSpec::Px(ROW_INSET_PX));
        layout.padding_right = Some(LengthSpec::Px(ROW_INSET_PX));
    })
}

fn quiet_line(text: &'static str) -> impl IntoView {
    widget(inset(row(8.0)).padding_xy(ROW_INSET_PX, 6.0)).children(widget(
        Text::new(text).color(SemanticColorRole::Muted).nowrap(true),
    ))
}

/// A row that opens something.
fn link(height: f32) -> ListItem {
    let mut item = ListItem::new("");
    item.auto_height = false;
    item.style.set_control_padding_x(None);
    item.style = item.style.clone().radius(RadiusTier::Md);
    let layout = item.style.layout_mut();
    layout.width = Some(LengthSpec::Fill);
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.height = Some(LengthSpec::Px(height));
    layout.min_height = Some(LengthSpec::Px(height));
    layout.padding_left = Some(LengthSpec::Px(ROW_INSET_PX));
    layout.padding_right = Some(LengthSpec::Px(ROW_INSET_PX));
    item
}

fn build_attention(store: Store<WorkbenchStore>, shown: Shown) -> impl IntoView {
    let subjects = computed(move || {
        shown.with(|shown| {
            let attention = shown.iter().flat_map(|shown| &shown.attention);
            attention
                .map(|item| item.subject.clone())
                .collect::<Vec<_>>()
        })
    });
    let title = move || match subjects.with(Vec::len) {
        0 => String::from("需要处理"),
        count => format!("需要处理 · {count}"),
    };
    section(
        title,
        (),
        (
            when(
                move || subjects.with(Vec::is_empty),
                || quiet_line("没有需要处理的事"),
            ),
            each(subjects, Clone::clone, move |subject| {
                build_attention_row(store, shown, subject)
            }),
        ),
    )
}

fn build_attention_row(
    store: Store<WorkbenchStore>,
    shown: Shown,
    subject: AttentionSubject,
) -> impl IntoView {
    let target = match &subject {
        AttentionSubject::Conversation(id) => {
            target_ids::overview_attention_target_id("conversation", id.as_str())
        }
        AttentionSubject::Task(id) => target_ids::overview_attention_target_id("task", id.as_str()),
        AttentionSubject::Milestone(id) => {
            target_ids::overview_attention_target_id("milestone", id.as_str())
        }
        AttentionSubject::Run(id) => target_ids::overview_attention_target_id("run", id.as_str()),
    };
    let own = subject.clone();
    let item = computed(move || {
        shown.with(|shown| {
            let mut attention = shown.iter().flat_map(|shown| &shown.attention);
            attention.find(|item| item.subject == own).cloned()
        })
    });
    let title = move || item.with(|item| item.as_ref().map(|item| item.title.clone()));
    let reason = move || item.with(|item| item.as_ref().map(reason_text));
    let time = computed(move || {
        let now = store.shell().now_unix_ms().get();
        item.with(|item| {
            item.as_ref()
                .map(|item| time_text(item, now, today(store)))
                .unwrap_or_default()
        })
    });
    let glyph = dynamic(
        move || item.with(|item| item.as_ref().map(attention_icon)),
        |icon| {
            icon.map(|(icon, role)| widget(IconGlyph::new(icon).size(16.0).role(role).decorative()))
        },
    );
    let content = widget(row(10.0)).children((
        glyph,
        widget(
            Stack::column(1.0)
                .grow(1.0)
                .shrink(1.0)
                .width(LengthSpec::Px(0.0))
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            truncating_text(move || title().unwrap_or_default()),
            widget(hint().truncating())
                .flex_shrink(1.0)
                .min_width(LengthSpec::Px(0.0))
                .value(move || reason().unwrap_or_default()),
        )),
        widget(hint()).flex_shrink(0.0).value(move || time.get()),
        widget(
            IconGlyph::new(tabler::CHEVRON_RIGHT)
                .size(14.0)
                .role(SemanticColorRole::Muted)
                .decorative(),
        ),
    ));
    bind_target(
        widget(link(ATTENTION_HEIGHT_PX))
            .bind(move |row| {
                let parts = [title(), reason(), Some(time.get())];
                let parts = parts.into_iter().flatten().filter(|part| !part.is_empty());
                row.label = parts.collect::<Vec<_>>().join("，");
            })
            .content(content)
            .on_cx(move |_, _: &Activate, cx| send(cx, open_message(&subject))),
        target,
    )
}

fn open_message(subject: &AttentionSubject) -> DesktopMessage {
    match subject {
        AttentionSubject::Conversation(id) => {
            ShellMsg::SelectConversation(id.as_str().to_owned()).into()
        }
        AttentionSubject::Task(id) => ProjectPageMsg::OpenTask(id.as_str().to_owned()).into(),
        AttentionSubject::Milestone(id) => MilestoneMsg::Select(id.as_str().to_owned()).into(),
        AttentionSubject::Run(id) => ProjectPageMsg::OpenRun(id.as_str().to_owned()).into(),
    }
}

fn attention_icon(item: &Attention) -> (Icon, SemanticColorRole) {
    match item.reason {
        AttentionReason::Approval { .. }
        | AttentionReason::Question(_)
        | AttentionReason::Confirmation(_)
        | AttentionReason::UnclearResult
        | AttentionReason::TooManyRounds(_) => (tabler::MESSAGE, SemanticColorRole::Warning),
        AttentionReason::Failed(_)
        | AttentionReason::LimitReached
        | AttentionReason::Interrupted => (tabler::ALERT_TRIANGLE, SemanticColorRole::Danger),
        AttentionReason::Blocked(_) => (tabler::LIST, SemanticColorRole::Warning),
        AttentionReason::WaitsFor(_) => (tabler::LIST, SemanticColorRole::Muted),
        AttentionReason::Overdue { .. } => (tabler::FLAG, SemanticColorRole::Warning),
    }
}

fn reason_text(item: &Attention) -> String {
    let of = match item.subject {
        AttentionSubject::Run(_) => "流程",
        _ => "会话",
    };
    let with = |what: String, detail: &str| match detail.trim() {
        "" => what,
        detail => format!("{what}：{detail}"),
    };
    match &item.reason {
        AttentionReason::Approval { tool, text, more } => {
            let what = match more {
                0 => String::from("会话等你批准"),
                more => format!("会话等你批准 {} 项", more + 1),
            };
            let step = TimelineStepKind::from_tool(tool).label();
            with(what, &format!("{step} {text}"))
        }
        AttentionReason::Question(text) => with(String::from("会话等你回答"), text),
        AttentionReason::Confirmation(question) => with(String::from("流程等你确认"), question),
        AttentionReason::UnclearResult => String::from("流程等你处理：这一步没有给出明确的结论"),
        AttentionReason::TooManyRounds(found) => with(
            String::from("流程等你处理：多次修改后仍发现问题"),
            found.as_deref().unwrap_or_default(),
        ),
        AttentionReason::Failed(failure) => with(
            format!("{of}运行失败"),
            failure.as_ref().map_or("", failure_text),
        ),
        AttentionReason::LimitReached => format!("{of}已达到预算上限"),
        AttentionReason::Interrupted => format!("{of}运行时被中断"),
        AttentionReason::Blocked(why) => {
            with(String::from("任务受阻"), why.as_deref().unwrap_or_default())
        }
        AttentionReason::WaitsFor(tasks) => {
            let names: Vec<_> = tasks.iter().map(|task| shortened(&task.title)).collect();
            format!("等待 {} 个依赖：{}", tasks.len(), names.join("、"))
        }
        AttentionReason::Overdue {
            days, unfinished, ..
        } => {
            let left = match unfinished {
                0 => String::new(),
                left => format!("，还有 {left} 个任务没有完成"),
            };
            format!("里程碑已超期 {days} 天{left}")
        }
    }
}

fn time_text(item: &Attention, now: i64, today: LocalDate) -> String {
    if let AttentionReason::Overdue { due, .. } = item.reason {
        return date_label(due, today);
    }
    let Some(since) = item.since else {
        return String::new();
    };
    let is_recent = now - since < DAY_MS;
    if is_recent
        && matches!(
            item.subject,
            AttentionSubject::Conversation(_) | AttentionSubject::Run(_)
        )
    {
        let elapsed = format_relative_time_compact(since, now);
        return if elapsed.contains(' ') {
            format!("{elapsed}前")
        } else {
            elapsed
        };
    }
    let day = local_date(since);
    match day.days_until(today) {
        ..=0 => String::from("今天"),
        1 => String::from("昨天"),
        _ => date_label(day, today),
    }
}

fn build_progress(
    store: Store<WorkbenchStore>,
    shown: Shown,
    tight: Computed<bool>,
) -> impl IntoView {
    let counts = computed(move || {
        shown.with(|shown| shown.as_ref().map(|shown| shown.tasks).unwrap_or_default())
    });
    let milestones = computed(move || {
        shown.with(|shown| {
            let active = shown.iter().flat_map(|shown| &shown.active_milestones);
            active
                .map(|one| one.milestone.id.as_str().to_owned())
                .collect::<Vec<_>>()
        })
    });
    let count = |status| build_count(status, counts, tight);
    section(
        || String::from("进展"),
        (),
        widget(column(6.0)).children((
            build_damaged_note(store),
            widget(inset(row(10.0).wrap(true)).with_layout(|layout| {
                layout.padding_top = Some(LengthSpec::Px(4.0));
            }))
            .children((
                count(ProductTaskStatus::InProgress),
                count(ProductTaskStatus::Blocked),
                count(ProductTaskStatus::Todo),
                count(ProductTaskStatus::Done),
            )),
            widget(column(0.0)).children(each(milestones, Clone::clone, move |id| {
                build_milestone_row(store, shown, id, tight)
            })),
        )),
    )
}

fn count_of(counts: StatusCounts, status: ProductTaskStatus) -> usize {
    match status {
        ProductTaskStatus::Todo => counts.todo,
        ProductTaskStatus::InProgress => counts.in_progress,
        ProductTaskStatus::Blocked => counts.blocked,
        ProductTaskStatus::Done => counts.done,
        ProductTaskStatus::Cancelled => counts.cancelled,
    }
}

fn build_count(
    status: ProductTaskStatus,
    counts: Computed<StatusCounts>,
    tight: Computed<bool>,
) -> impl IntoView {
    let count = move || count_of(counts.get(), status);
    let label = status_label(status);
    let mut card = link(COUNT_HEIGHT_PX);
    card.style = card
        .style
        .clone()
        .surface(SemanticColorRole::Surface)
        .border(SemanticColorRole::BorderSoft, HAIRLINE)
        .radius(RadiusTier::Lg);
    let content = widget(row(8.0)).children((
        status_glyph(status),
        widget(
            Text::new(label)
                .color(SemanticColorRole::Muted)
                .nowrap(true),
        ),
        widget(Stack::spacer()),
        widget(
            Text::new("")
                .role(TypeRole::Section)
                .weight(TextWeight::Semibold)
                .nowrap(true),
        )
        .value(move || count().to_string()),
    ));
    bind_target(
        widget(card)
            .bind(move |card| {
                card.label = format!("{label}，{} 个任务", count());
                let layout = card.style.layout_mut();
                // Less than its part of the line, which the cards then fill evenly.
                let part = if tight.get() { 40.0 } else { 20.0 };
                layout.width = Some(LengthSpec::Percent(part));
                layout.flex_grow = Some(1.0);
                layout.flex_shrink = Some(1.0);
            })
            .content(content)
            .on_cx(move |_, _: &Activate, cx| send(cx, ProjectPageMsg::OpenStatus(status))),
        target_ids::overview_count_target_id(status),
    )
}

fn build_milestone_row(
    store: Store<WorkbenchStore>,
    shown: Shown,
    id: String,
    tight: Computed<bool>,
) -> impl IntoView {
    let target = target_ids::overview_milestone_target_id(&id);
    let own = id.clone();
    let one: Computed<Option<MilestoneOverview>> = computed(move || {
        shown.with(|shown| {
            let mut active = shown.iter().flat_map(|shown| &shown.active_milestones);
            active.find(|one| one.milestone.id.as_str() == own).cloned()
        })
    });
    let title = move || {
        one.with(|one| one.as_ref().map(|one| one.milestone.title.clone()))
            .unwrap_or_default()
    };
    let all_cancelled = has_only_cancelled(store, id.clone(), one);
    let progress = dynamic(
        move || {
            one.with(|one| {
                let counts = one.as_ref()?.progress.counts;
                Some((counts, all_cancelled.get()))
            })
        },
        move |&progress| match progress {
            Some((Some(counts), _)) => (
                when(
                    move || !tight.get(),
                    move || widget(progress_bar(counts)).width(LengthSpec::Px(BAR_WIDTH_PX)),
                ),
                fixed(COUNT_TEXT_PX, JustifySpec::Start, count_text(counts)),
            )
                .into_any(),
            Some((None, all_cancelled)) => {
                nowrap_text(no_tasks_text(all_cancelled).to_owned()).into_any()
            }
            None => ().into_any(),
        },
    );
    let date = move || {
        let due = one.with(|one| one.as_ref().and_then(|one| one.milestone.due_date));
        due.map_or_else(
            || String::from("未设日期"),
            |due| date_label(due, today(store)),
        )
    };
    let content = widget(row(10.0)).children((
        flag_glyph(),
        widget(
            Stack::row(6.0)
                .align(AlignSpec::Center)
                .grow(1.0)
                .shrink(1.0)
                .width(LengthSpec::Px(0.0))
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((truncating_text(title), build_marks(one, overdue_mark))),
        progress,
        widget(
            Stack::row(0.0)
                .justify(JustifySpec::End)
                .shrink(0.0)
                .width(LengthSpec::Px(DATE_WIDTH_PX)),
        )
        .children(widget(Text::new("").nowrap(true).color(SemanticColorRole::Muted)).value(date)),
    ));
    bind_target(
        widget(link(MILESTONE_HEIGHT_PX))
            .bind(move |row| {
                row.label = one
                    .with(|one| one.as_ref().map(|one| spoken(one, today(store))))
                    .unwrap_or_default();
            })
            .content(content)
            .on_cx(move |_, _: &Activate, cx| send(cx, MilestoneMsg::Select(id.clone()))),
        target,
    )
}

fn build_usage(store: Store<WorkbenchStore>) -> impl IntoView {
    let page = store.project_page();
    let wanted = computed(move || (page.project_id().get(), page.usage_range().get()));
    let usage: Computed<Option<ProjectUsage>> = computed(move || {
        let wanted = wanted.get();
        page.usage().with(|answer| {
            let answer = answer.as_ref().filter(|answer| answer.of == wanted)?;
            answer.found.clone()
        })
    });
    let state = move || {
        let wanted = wanted.get();
        let state = page
            .usage()
            .with(|answer| Answer::state(answer.as_ref(), &wanted));
        let is_empty = usage.with(|usage| {
            let usage = usage.as_ref();
            usage.is_none_or(|usage| usage.conversations.is_empty())
        });
        (state, is_empty)
    };
    let content = dynamic(state, move |state| match state {
        (ReadState::Reading, _) => quiet_line("正在读取…").into_any(),
        (ReadState::Failed, _) => build_usage_failed().into_any(),
        (ReadState::Known, true) => quiet_line("这段时间没有用量记录").into_any(),
        (ReadState::Known, false) => build_usage_table(usage).into_any(),
    });
    section(|| String::from("用量"), build_range_menu(store), content)
}

fn build_usage_failed() -> impl IntoView {
    widget(inset(row(8.0))).children((
        widget(
            Text::new("用量没有读取成功")
                .color(SemanticColorRole::Muted)
                .nowrap(true),
        ),
        bind_target(
            button("重试")
                .kind(ButtonKind::Subtle)
                .on_cx(|_, _: &Activate, cx| send(cx, ProjectPageMsg::RefreshOverview)),
            target_ids::OVERVIEW_USAGE_RETRY,
        ),
    ))
}

fn build_range_menu(store: Store<WorkbenchStore>) -> impl IntoView {
    let range = store.project_page().usage_range();
    let menu = ActionMenu::new()
        .picker_trigger(None, "用量的时间范围")
        .trigger_kind(ButtonKind::Subtle)
        .placement(PopoverPlacement::Bottom)
        .alignment(PopoverAlignment::End)
        .width(RANGE_MENU_PX);
    bind_target(
        widget(menu)
            .label(move || Arc::<str>::from(range_label(range.get())))
            .accessible_name(move || {
                Arc::<str>::from(format!("用量的时间范围：{}", range_label(range.get())))
            })
            .with(move |menu| {
                for choice in RANGES {
                    menu.add(
                        widget(ActionMenuItem::new(range_label(choice)))
                            .bind(move |item| {
                                item.mark = MenuItemMark::Radio(range.get() == choice)
                            })
                            .on_cx(move |_, _: &Activate, cx| {
                                send(cx, ProjectPageMsg::SetUsageRange(choice))
                            }),
                    );
                }
            }),
        target_ids::OVERVIEW_USAGE_RANGE,
    )
}

fn build_usage_table(usage: Computed<Option<ProjectUsage>>) -> impl IntoView {
    let ids = computed(move || {
        usage.with(|usage| {
            let rows = usage.iter().flat_map(|usage| &usage.conversations);
            rows.map(|used| used.conversation_id.as_str().to_owned())
                .collect::<Vec<_>>()
        })
    });
    let total = move || {
        usage.with(|usage| {
            usage
                .as_ref()
                .map(|usage| amounts(usage.tokens, usage.cost_usd, usage.incomplete > 0))
                .unwrap_or_default()
        })
    };
    let strong = || widget(Text::new("").weight(TextWeight::Semibold).nowrap(true));
    let head = |text: &'static str| widget(hint()).value(text.to_owned());
    widget(column(0.0)).children((
        widget(inset(row(0.0)).padding_xy(ROW_INSET_PX, 4.0)).children((
            head("会话"),
            widget(Stack::spacer()),
            number_cell(head("词元")),
            number_cell(head("费用")),
        )),
        each(ids, Clone::clone, move |id| build_usage_row(usage, id)),
        widget(
            inset(row(0.0))
                .border(SemanticColorRole::Border, 0.0)
                .with_layout(|layout| {
                    layout.min_height = Some(LengthSpec::Px(USAGE_HEIGHT_PX + 2.0));
                    layout.border_sides.top_width = Some(HAIRLINE);
                }),
        )
        .children((
            strong().value(String::from("合计")),
            widget(Stack::spacer()),
            number_cell(strong().value(move || total().0)),
            number_cell(strong().value(move || total().1)),
        )),
        dynamic(
            move || usage.with(|usage| usage.as_ref().and_then(usage_note)),
            |note| {
                note.clone().map(|note| {
                    widget(inset(row(0.0)).padding_xy(ROW_INSET_PX, 8.0)).children(widget(
                        Text::new(note)
                            .role(TypeRole::Hint)
                            .color(SemanticColorRole::Muted),
                    ))
                })
            },
        ),
    ))
}

fn number_cell(content: impl IntoView) -> impl IntoView {
    widget(
        Stack::row(0.0)
            .justify(JustifySpec::End)
            .shrink(0.0)
            .width(LengthSpec::Percent(NUMBER_COLUMN))
            .min_width(LengthSpec::Px(NUMBER_MIN_PX)),
    )
    .children(content)
}

fn build_usage_row(usage: Computed<Option<ProjectUsage>>, id: String) -> impl IntoView {
    let own = id.clone();
    let used: Computed<Option<ConversationUsage>> = computed(move || {
        usage.with(|usage| {
            let mut rows = usage.iter().flat_map(|usage| &usage.conversations);
            rows.find(|used| used.conversation_id.as_str() == own)
                .cloned()
        })
    });
    let title = move || {
        used.with(|used| used.as_ref().map(|used| used.title.clone()))
            .unwrap_or_default()
    };
    let shown = move || {
        used.with(|used| {
            used.as_ref()
                .map(|used| amounts(used.tokens, used.cost_usd, used.incomplete))
                .unwrap_or_default()
        })
    };
    let muted = || widget(Text::new("").color(SemanticColorRole::Muted).nowrap(true));
    let content = widget(row(0.0)).children((
        widget(
            Stack::row(0.0)
                .grow(1.0)
                .shrink(1.0)
                .width(LengthSpec::Px(0.0))
                .min_width(LengthSpec::Px(0.0)),
        )
        .children(truncating_text(title)),
        number_cell(muted().value(move || shown().0)),
        number_cell(muted().value(move || shown().1)),
    ));
    let target = target_ids::overview_usage_target_id(&id);
    bind_target(
        widget(link(USAGE_HEIGHT_PX))
            .bind(move |row| {
                let (tokens, cost) = shown();
                row.label = format!("{}，词元 {tokens}，费用 {cost}", title());
            })
            .content(content)
            .on_cx(move |_, _: &Activate, cx| send(cx, ShellMsg::SelectConversation(id.clone()))),
        target,
    )
}

/// Tokens and cost as the table shows them. What is missing is never shown as 0.
fn amounts(tokens: u64, cost: Option<f64>, incomplete: bool) -> (String, String) {
    if tokens == 0 && incomplete {
        return (String::from("没有记录"), String::from("没有记录"));
    }
    let at_least = |text: String| {
        if incomplete {
            format!("至少 {text}")
        } else {
            text
        }
    };
    (
        at_least(format_compact_tokens(tokens)),
        cost.map_or_else(
            || String::from("没有价格"),
            |cost| at_least(format_cost(cost)),
        ),
    )
}

fn usage_note(usage: &ProjectUsage) -> Option<String> {
    let unpriced = (usage.unpriced > 0 && usage.cost_usd.is_some())
        .then(|| format!("合计不含 {} 个没有价格的会话。", usage.unpriced));
    let incomplete =
        (usage.incomplete > 0).then(|| format!("{} 个会话的用量记录不完整。", usage.incomplete));
    let notes: Vec<String> = unpriced.into_iter().chain(incomplete).collect();
    (!notes.is_empty()).then(|| notes.join(""))
}
