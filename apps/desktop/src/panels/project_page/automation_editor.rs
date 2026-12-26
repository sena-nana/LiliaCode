use std::sync::Arc;

use lilia_harness::AutomationSpec;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    El, EntityRef, IntoView, Store, StorePath, button, computed, dynamic, on_mount, select,
    text_input, untrack, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Dialog, DialogToggled, IconButton, LengthSpec,
    MenuItemMark, PopoverAlignment, SelectChanged, SelectOption, SemanticColorRole, Stack, Text,
    TextInput,
};
use nana_ui::{ButtonKind, DialogSize};

use super::date_field::{DateField, build_date_field, moment_label};
use super::milestone_dialogs::buttons;
use super::new_task::field;
use super::parts::{column, hint, row, section_heading};
use super::send;
use super::steps::{build_steps, choice, named};
use crate::messages::AutomationMsg;
use crate::panels::dialog_body;
use crate::store::{
    AutomationDraft, AutomationDraftStoreFields, AutomationsStoreStoreFields, Homeless,
    ProjectPageStoreStoreFields, Rhythm, ScheduleStoreFields, ShellStoreStoreFields, TimeUnit,
    WorkbenchStore, WorkbenchStoreStoreFields, changed_since_opened, find_automation, is_deleted,
    is_edited, local_date, open_run, parse_cost_limit_cents, permission_label,
    take_permission_of_conversation, today, weekday_label, weekdays_text,
};
use crate::target_ids::{self, bind_target};

const DIALOG_WIDTH_PX: f32 = 640.0;
const COLUMN_GAP_PX: f32 = 16.0;
const SHORT_INPUT_PX: f32 = 76.0;

fn half() -> Stack {
    Stack::column(0.0)
        .grow(1.0)
        .shrink(1.0)
        .width(LengthSpec::Px(0.0))
        .min_width(LengthSpec::Px(0.0))
}

fn beside(first: impl IntoView, second: impl IntoView) -> impl IntoView {
    widget(
        Stack::row(COLUMN_GAP_PX)
            .align(AlignSpec::Start)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(half()).children(first),
        widget(half()).children(second),
    ))
}

/// A narrow field that says itself whether what is in it can be used.
fn short_input(name: &'static str, is_valid: impl Fn() -> bool + Send + 'static) -> El<TextInput> {
    text_input()
        .label(name)
        .bind(move |input| input.invalid = !is_valid())
        .width(LengthSpec::Px(SHORT_INPUT_PX))
        .flex_shrink(0.0)
}

fn build_when(store: Store<WorkbenchStore>) -> impl IntoView {
    let schedule = store.project_page().automations().draft().schedule();
    let rhythm = schedule.rhythm();
    let time = move || {
        bind_target(
            short_input("时间", move || schedule.get().is_time_valid())
                .placeholder("9:00")
                .model(schedule.time()),
            target_ids::AUTOMATION_TIME,
        )
    };
    let details = dynamic(
        move || rhythm.get(),
        move |rhythm| match rhythm {
            Rhythm::Daily | Rhythm::Workdays | Rhythm::Weekly => time().into_any(),
            Rhythm::Monthly => (
                bind_target(
                    short_input("日期", move || schedule.get().is_month_day_valid())
                        .model(schedule.month_day())
                        .width(LengthSpec::Px(48.0)),
                    target_ids::AUTOMATION_MONTH_DAY,
                ),
                widget(Text::new("日").color(SemanticColorRole::Muted)),
                time(),
            )
                .into_any(),
            Rhythm::Every => (
                bind_target(
                    short_input("间隔", move || schedule.get().is_interval_valid())
                        .model(schedule.every())
                        .width(LengthSpec::Px(56.0)),
                    target_ids::AUTOMATION_EVERY,
                ),
                choice(
                    "间隔单位",
                    false,
                    target_ids::AUTOMATION_UNIT,
                    move || {
                        let units = [TimeUnit::Minutes, TimeUnit::Hours, TimeUnit::Days];
                        let mut units = named(units, TimeUnit::label);
                        if schedule.unit().get() == TimeUnit::Seconds {
                            let label = TimeUnit::Seconds.label().to_owned();
                            units.insert(0, (TimeUnit::Seconds, label));
                        }
                        units
                    },
                    move || schedule.unit().get(),
                    move |unit| schedule.unit().set(unit),
                ),
            )
                .into_any(),
            Rhythm::Once => (build_date(store), time()).into_any(),
            Rhythm::TaskReady | Rhythm::TaskDone | Rhythm::Custom => ().into_any(),
        },
    );
    let rule = when(
        move || rhythm.get() == Rhythm::Custom,
        move || {
            bind_target(
                text_input()
                    .label("自定义时间")
                    .placeholder("0 9 1 * *")
                    .model(schedule.rule())
                    .bind(move |input| {
                        let schedule = schedule.get();
                        input.invalid =
                            !schedule.rule.trim().is_empty() && !schedule.is_rule_valid();
                    }),
                target_ids::AUTOMATION_RULE,
            )
        },
    );
    widget(column(6.0)).children((
        widget(row(6.0)).children((
            choice(
                "运行周期",
                false,
                target_ids::AUTOMATION_RHYTHM,
                || named(Rhythm::ALL, Rhythm::label),
                move || rhythm.get(),
                move |chosen| rhythm.set(chosen),
            ),
            details,
        )),
        when(
            move || rhythm.get() == Rhythm::Weekly,
            move || widget(Stack::row(0.0)).children(build_weekdays(store)),
        ),
        rule,
        build_when_note(store),
    ))
}

fn build_date(store: Store<WorkbenchStore>) -> impl IntoView {
    let date = store.project_page().automations().draft().schedule().date();
    let today = computed(move || today(store));
    build_date_field(DateField {
        name: "日期",
        target: target_ids::AUTOMATION_DATE,
        value: computed(move || date.get()),
        range: move || (Some(untrack(|| today.get())), None),
        today,
        alignment: PopoverAlignment::End,
        editable: computed(|| true),
        choose: move |chosen| date.set(chosen),
    })
}

fn build_weekdays(store: Store<WorkbenchStore>) -> impl IntoView {
    let days = store
        .project_page()
        .automations()
        .draft()
        .schedule()
        .weekdays();
    let label = move || {
        let chosen = days.get();
        Arc::from(if chosen.is_empty() {
            String::from("选择星期")
        } else {
            weekdays_text(&chosen)
        })
    };
    bind_target(
        widget(
            ActionMenu::new()
                .picker_trigger(None, "选择星期")
                .trigger_kind(ButtonKind::Subtle),
        )
        .label(label)
        .with(move |menu| {
            for day in 1..=7 {
                menu.add(
                    widget(ActionMenuItem::new(weekday_label(day)).keep_open(true))
                        .bind(move |item| {
                            item.mark = MenuItemMark::Check(days.get().contains(&day))
                        })
                        .on(move |_: &Activate| {
                            days.update(|days| {
                                if !days.remove(&day) {
                                    days.insert(day);
                                }
                            });
                        }),
                );
            }
        }),
        target_ids::AUTOMATION_WEEKDAYS,
    )
}

/// An interval that only older versions could store.
fn is_too_often(automation: &AutomationSpec) -> bool {
    automation.cron_expr.is_none()
        && automation.once_at_ms.is_none()
        && automation.on_event.is_none()
        && automation.interval_secs < 60
}

/// When it runs first, or what is wrong with what was entered.
fn build_when_note(store: Store<WorkbenchStore>) -> impl IntoView {
    let draft = store.project_page().automations().draft();
    let note = move || {
        let schedule = draft.schedule().get();
        let is_custom = schedule.rhythm == Rhythm::Custom;
        if is_custom && schedule.rule.trim().is_empty() {
            return "依次填写分、时、日、月、星期，用空格分开，* 表示不限".to_owned();
        }
        if let Some(wrong) = schedule.problem() {
            return wrong.to_owned();
        }
        let saved = find_automation(store, &draft.id().get());
        let now = store.shell().now_unix_ms().get();
        let is_on = draft.with(|draft| draft.is_on(now as u64));
        if is_on && schedule.rhythm.event().is_some() {
            return String::from("对项目中的每个任务生效");
        }
        let same = saved
            .as_ref()
            .filter(|saved| AutomationDraft::of(saved).schedule == schedule);
        if same.is_some_and(is_too_often) {
            return String::from("原来的间隔不到 1 分钟，保存后改为 1 分钟");
        }
        let next = match (same, schedule.rhythm) {
            // A schedule that stays counts from the last run.
            (Some(saved), _) => saved.next_run_at_ms.map(|next| next as i64),
            (None, Rhythm::Every) if saved.is_none() => {
                return String::from("保存后马上运行第一次");
            }
            (None, _) => schedule.next_after(now),
        };
        let next = next.filter(|next| *next > now);
        if next.is_none() && schedule.rhythm == Rhythm::Once {
            return String::from("这个时间已经过去");
        }
        if !is_on {
            return String::from("已停用，启用后才会运行");
        }
        next.map_or_else(String::new, |next| {
            format!("下次运行：{}", moment_label(next, local_date(now)))
        })
    };
    let note = computed(note);
    when(
        move || note.with(|note| !note.is_empty()),
        move || widget(hint().nowrap(false)).value(move || note.get()),
    )
}

/// What the user has to know if the automation does not go on in its conversation.
fn new_conversation_text(store: Store<WorkbenchStore>, draft: &AutomationDraft) -> Option<String> {
    let saved = draft.opened_from.as_ref()?;
    let conversation = saved.conversation_id.as_deref()?;
    if !draft.shares_conversation {
        return None;
    }
    let taken = draft
        .conversation_permission
        .filter(|_| draft.took_permission)
        .map(|mode| format!("步骤的权限按原来的会话填为“{}”。", permission_label(mode)))
        .unwrap_or_default();
    if !draft.keeps_conversation() {
        return Some(format!(
            "保存后，每次运行都使用新的会话，不再接着原来的会话。{taken}"
        ));
    }
    let rows = store.shell().conversations();
    let is_there = rows.with(|rows| {
        let mut rows = rows.iter();
        rows.any(|row| row.id == conversation && row.project_id == draft.project_id)
    });
    let is_moved = saved.project_id.as_deref().unwrap_or_default() != draft.project_id;
    (is_moved && !is_there).then(|| format!("保存后使用新的会话，不再接着原来的会话。{taken}"))
}

fn build_project(store: Store<WorkbenchStore>) -> impl IntoView {
    let draft = store.project_page().automations().draft();
    let options = computed(move || {
        let chosen = draft.project_id().get();
        let archived = store.shell().archived_project_ids().get();
        let mut options: Vec<SelectOption> = store.shell().projects().with(|projects| {
            let open = projects
                .iter()
                .filter(|one| one.id == chosen || !archived.contains(&one.id));
            open.map(|one| SelectOption::new(one.id.clone(), one.name.clone()))
                .collect()
        });
        let saved = find_automation(store, &draft.id().get());
        let follows = saved.is_some_and(|saved| saved.project_id.is_none());
        if follows || chosen.is_empty() {
            options.insert(0, SelectOption::new("", Homeless::Follows.label()));
        } else if !options.iter().any(|one| *one.value == *chosen) {
            options.insert(0, SelectOption::new(chosen, Homeless::Deleted.label()));
        }
        options
    });
    bind_target(
        select()
            .label("项目")
            .bind(move |select| select.options = options.get())
            .value(move || Some(Arc::from(draft.project_id().get())))
            .on_cx(move |_, changed: &SelectChanged, cx| {
                draft.project_id().set(changed.value.to_string());
                send(cx, AutomationMsg::StepsChanged);
            }),
        target_ids::AUTOMATION_PROJECT,
    )
}

fn build_timezone(store: Store<WorkbenchStore>) -> impl IntoView {
    let schedule = store.project_page().automations().draft().schedule();
    let is_valid = move || schedule.get().is_timezone_valid();
    bind_target(
        text_input()
            .label("时区")
            .placeholder("与这台电脑相同")
            .model(schedule.timezone())
            .bind(move |input| input.invalid = !is_valid()),
        target_ids::AUTOMATION_TIMEZONE,
    )
}

/// What saving does after the automation was changed elsewhere. `conflict` says what does not go
/// together with that.
fn changed_text(conflict: Option<&str>) -> String {
    match conflict {
        Some(conflict) => {
            format!("{conflict}。你可以另存为新的自动化，或者重新载入并放弃你的改动。")
        }
        None => "这个自动化在别处修改过了。保存时以你改动的内容为准，其余保留别处的修改。".into(),
    }
}

pub fn build_automation_editor(
    store: Store<WorkbenchStore>,
    dialog_ref: EntityRef<Dialog>,
) -> impl IntoView {
    let automations = store.project_page().automations();
    let draft = automations.draft();
    let name = bind_target(
        text_input().label("名称").model(draft.name()),
        target_ids::AUTOMATION_NAME,
    );
    let cost_limit = bind_target(
        text_input()
            .label("单次运行费用上限（美元）")
            .placeholder("不限制")
            .model(draft.cost_limit())
            .bind(move |input| {
                input.invalid = parse_cost_limit_cents(&draft.cost_limit().get()).is_err();
            }),
        target_ids::AUTOMATION_COST_LIMIT,
    );
    let rhythm = draft.schedule().rhythm();
    let has_clock = move || rhythm.get().has_clock();
    let missed = when(
        move || rhythm.get().event().is_none(),
        move || {
            field(
                "错过的运行",
                choice(
                    "错过的运行",
                    false,
                    target_ids::AUTOMATION_MISSED,
                    || {
                        vec![
                            (false, String::from("打开后补一次")),
                            (true, String::from("跳过")),
                        ]
                    },
                    move || draft.skip_missed().get(),
                    move |skip| draft.skip_missed().set(skip),
                ),
            )
        },
    );
    let runs = move || {
        let id = draft.id().get();
        !id.is_empty() && open_run(store, &id).is_some()
    };
    let new_conversation =
        computed(move || draft.with(|draft| new_conversation_text(store, draft)));
    let new_conversation = when(
        move || new_conversation.with(Option::is_some),
        move || {
            bind_target(
                widget(hint().nowrap(false))
                    .value(move || new_conversation.get().unwrap_or_default()),
                target_ids::AUTOMATION_NEW_CONVERSATION,
            )
        },
    );
    let body = widget(column(16.0)).children((
        beside(
            field("名称", name),
            field("什么时候运行", build_when(store)),
        ),
        widget(column(6.0))
            .children((section_heading(|| String::from("步骤")), build_steps(store))),
        beside(
            field(
                "单次运行费用上限（美元）",
                (
                    cost_limit,
                    widget(hint().nowrap(false)).value("达到后暂停，由你决定继续或终止"),
                ),
            ),
            missed,
        ),
        beside(
            field("项目", build_project(store)),
            when(has_clock, move || field("时区", build_timezone(store))),
        ),
        when(runs, || {
            widget(hint().nowrap(false)).value("正在进行的运行不受这次修改影响。")
        }),
    ));
    let refusal = computed(move || {
        let draft = draft.get();
        let is_told = !draft.id.is_empty() || is_edited(&draft);
        draft.refusal().filter(|_| is_told)
    });
    let refusal = when(
        move || refusal.with(Option::is_some),
        move || {
            widget(hint().nowrap(false).color(SemanticColorRole::Warning))
                .value(move || refusal.get().unwrap_or_default())
        },
    );
    let is_gone =
        computed(move || draft.with(|draft| draft.saving.is_none() && is_deleted(store, draft)));
    let gone = when(
        move || is_gone.get(),
        move || {
            bind_target(
                widget(hint().nowrap(false).color(SemanticColorRole::Warning))
                    .value("这个自动化已在别处删除。你可以把这里的内容另存为新的自动化。"),
                target_ids::AUTOMATION_GONE,
            )
        },
    );
    let is_changed =
        computed(move || draft.with(|draft| changed_since_opened(store, draft).is_some()));
    let conflict = computed(move || {
        draft.with(|draft| {
            let saved = changed_since_opened(store, draft)?;
            draft.onto(&saved).err()
        })
    });
    let changed = when(
        move || is_changed.get(),
        move || {
            widget(row(8.0)).children((
                bind_target(
                    widget(hint().nowrap(false).color(SemanticColorRole::Warning))
                        .value(move || conflict.with(|conflict| changed_text(conflict.as_deref())))
                        .flex_shrink(1.0),
                    target_ids::AUTOMATION_CONFLICT,
                ),
                bind_target(
                    button("重新载入")
                        .kind(ButtonKind::Subtle)
                        .on(move |_: &Activate| {
                            let shown = draft.get_untracked();
                            if let Some(saved) = untrack(|| changed_since_opened(store, &shown)) {
                                draft.set(AutomationDraft::of(&saved));
                                automations.shown_first_at().set(None);
                            }
                        }),
                    target_ids::AUTOMATION_RELOAD,
                ),
            ))
        },
    );
    // A new automation does not go on in the conversation.
    let is_refused = dynamic(
        move || conflict.with(Option::is_some),
        move |_| on_mount(move |_| take_permission_of_conversation(store)),
    );
    let below =
        widget(column(8.0)).children((new_conversation, gone, changed, refusal, is_refused));
    bind_target(
        widget(Dialog::new("").size(DialogSize::capped(DIALOG_WIDTH_PX, 92.0)))
            .entity_ref(dialog_ref)
            .bind(move |dialog| {
                dialog.title = Arc::from(if draft.id().get().is_empty() {
                    "新建自动化"
                } else {
                    "编辑自动化"
                });
            })
            .open(move || automations.editor_open().get())
            .body(dialog_body("自动化", body, below))
            .close_action(
                widget(IconButton::tool(tabler::X, "关闭"))
                    .on_cx(|_, _: &Activate, cx| send(cx, AutomationMsg::HideEditor)),
            )
            .footer(buttons((
                bind_target(
                    button("取消")
                        .kind(ButtonKind::Ghost)
                        .on_cx(|_, _: &Activate, cx| send(cx, AutomationMsg::CancelEditor)),
                    target_ids::AUTOMATION_CANCEL,
                ),
                bind_target(
                    button("")
                        .label(move || {
                            let is_copy = draft.copy_of().with(Option::is_some)
                                || is_gone.get()
                                || conflict.with(Option::is_some);
                            String::from(if is_copy {
                                "另存为新自动化"
                            } else if is_changed.get() {
                                "仍然保存"
                            } else {
                                "保存"
                            })
                        })
                        .kind(ButtonKind::Primary)
                        .disabled(move || {
                            let draft = draft.get();
                            draft.saving.is_some() || draft.stored().is_none()
                        })
                        .on_cx(|_, _: &Activate, cx| send(cx, AutomationMsg::Save)),
                    target_ids::AUTOMATION_SAVE,
                ),
            )))
            .on_cx(move |_, toggled: &DialogToggled, cx| {
                if !toggled.open && automations.editor_open().get_untracked() {
                    send(cx, AutomationMsg::HideEditor);
                }
            }),
        target_ids::AUTOMATION_EDITOR,
    )
}
