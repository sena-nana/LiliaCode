//! One automation: when it runs, and how its runs went.

use std::collections::BTreeMap;

use lilia_contracts::{WorkflowAction, WorkflowStep};
use lilia_harness::{AutomationSpec, RunView};
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    Computed, IntoView, Signal, Store, StorePath, button, computed, dynamic, each, signal, untrack,
    when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, LengthSpec, PopoverAlignment, PopoverPlacement,
    SemanticColorRole, Stack, Text,
};
use nana_ui::theme::{TextWeight, TypeRole};

use super::date_field::moment_label;
use super::parts::{
    column, detail_frame, detail_top, field_row, hint, link_row, row, section_heading, with_footer,
};
use super::run_detail::{build_footer, build_steps, glyph, is_open, started_text, state_role};
use super::send;
use super::steps::kind_icon;
use crate::messages::AutomationMsg;
use crate::panels::truncating_text;
use crate::store::{
    ArchivedPart, AutomationsStoreStoreFields, Homeless, ProjectPageStoreStoreFields, RunState,
    WorkbenchStore, WorkbenchStoreStoreFields, archived_part, automation_agent,
    automation_agent_problems, automation_permission, automation_steps, cents_text,
    find_automation, homeless, is_unfinished, last_run, run_label, run_state, show_automation,
    step_kind, step_title, today, trigger_text,
};
use crate::target_ids::{self, bind_target};

const STEP_ICON_PX: f32 = 16.0;
const CHEVRON_PX: f32 = 12.0;
const RUN_ROW_PX: f32 = 32.0;
const PROMPT_LINES: u16 = 4;
/// How many more runs are shown at a time.
const RUNS: usize = 20;

/// One mounted detail always shows the same automation.
#[derive(Clone, Copy)]
struct Shown {
    store: Store<WorkbenchStore>,
    automation: Computed<Option<AutomationSpec>>,
    /// The last run as long as something can be done about it.
    open: Computed<Option<RunView>>,
}

impl Shown {
    fn read<T: Default + 'static>(
        self,
        read: impl Fn(&AutomationSpec) -> T + Copy + Send + 'static,
    ) -> impl Fn() -> T + Copy + Send + 'static {
        let automation = self.automation;
        move || automation.with(|one| one.as_ref().map(read).unwrap_or_default())
    }
}

pub(super) fn build_automation(store: Store<WorkbenchStore>, id: &str) -> impl IntoView + use<> {
    let (own, running) = (id.to_owned(), id.to_owned());
    let shown = Shown {
        store,
        automation: computed(move || find_automation(store, &own)),
        open: computed(move || last_run(store, &running).filter(|run| is_open(store, run))),
    };
    let detail = detail_frame(
        "自动化详情",
        detail_top(build_run_now(shown, id), build_menu(shown, id), move |_| {
            show_automation(store, String::new())
        }),
        (
            build_title(shown),
            build_order(shown),
            build_fields(shown),
            build_runs(shown, id),
        ),
    );
    with_footer(detail, build_footer(store, shown.open))
}

fn build_title(shown: Shown) -> impl IntoView {
    let prompt = || {
        let mut prompt = Text::new("").color(SemanticColorRole::Muted);
        prompt.style.layout_mut().text_ext.line_clamp = Some(PROMPT_LINES);
        prompt
    };
    widget(column(6.0).with_layout(|layout| {
        layout.padding_top = Some(LengthSpec::Px(8.0));
    }))
    .children((
        widget(
            Text::new("")
                .role(TypeRole::Section)
                .weight(TextWeight::Semibold),
        )
        .value(shown.read(|one| one.name.clone())),
        when(
            move || !shown.read(sole_prompt)().is_empty(),
            move || widget(prompt()).value(shown.read(sole_prompt)),
        ),
    ))
}

/// What the automation does if it does only one thing.
fn sole_prompt(automation: &AutomationSpec) -> String {
    match automation_steps(automation).as_slice() {
        [
            WorkflowStep {
                action: WorkflowAction::Agent(agent),
                ..
            },
        ] => agent.prompt.clone(),
        _ => String::new(),
    }
}

/// What the automation does one after the other, if that is more than one thing.
fn build_order(shown: Shown) -> impl IntoView {
    let steps = computed(move || {
        shown.automation.with(|one| {
            let steps = one.as_ref().map(automation_steps).unwrap_or_default();
            let titles =
                (0..steps.len()).map(|at| (at, step_kind(&steps[at]), step_title(&steps, at)));
            titles.collect::<Vec<_>>()
        })
    });
    when(
        move || steps.with(Vec::len) > 1,
        move || {
            let list = each(steps, Clone::clone, |(at, kind, title)| {
                widget(row(8.0)).children((
                    widget(hint()).value(format!("{}", at + 1)),
                    glyph(kind_icon(kind), STEP_ICON_PX, SemanticColorRole::Muted),
                    truncating_text(title),
                ))
            })
            .container(widget(column(8.0)));
            widget(column(8.0)).children((section_heading(|| String::from("步骤")), list))
        },
    )
}

fn build_run_now(shown: Shown, id: &str) -> impl IntoView + use<> {
    let automations = shown.store.project_page().automations();
    let (own, id) = (id.to_owned(), id.to_owned());
    let is_busy = move || {
        let starting = automations.starting().with(|ids| ids.contains(&own));
        starting
            || shown
                .open
                .with(|run| run.as_ref().is_some_and(is_unfinished))
    };
    bind_target(
        button("立即运行")
            .kind(ButtonKind::Subtle)
            .icon(tabler::PLAYER_PLAY)
            .disabled(is_busy)
            .on_cx(move |_, _: &Activate, cx| send(cx, AutomationMsg::Run(id.clone()))),
        target_ids::AUTOMATION_RUN_NOW,
    )
}

fn build_menu(shown: Shown, id: &str) -> impl IntoView + use<> {
    let id = id.to_owned();
    let enabled = shown.read(|one| one.enabled);
    dynamic(enabled, move |&enabled| {
        let (edited, toggled, deleted) = (id.clone(), id.clone(), id.clone());
        bind_target(
            widget(
                ActionMenu::new()
                    .trigger_icon(tabler::DOTS, "更多操作")
                    .trigger_kind(ButtonKind::Ghost)
                    .compact_trigger(true)
                    .placement(PopoverPlacement::Bottom)
                    .alignment(PopoverAlignment::End),
            )
            .with(move |menu| {
                menu.add(bind_target(
                    widget(ActionMenuItem::new("编辑").leading(tabler::PENCIL)).on_cx(
                        move |_, _: &Activate, cx| {
                            send(cx, AutomationMsg::Edit(edited.clone()));
                        },
                    ),
                    target_ids::AUTOMATION_EDIT,
                ));
                let (label, icon) = if enabled {
                    ("停用", tabler::PLAYER_PAUSE)
                } else {
                    ("启用", tabler::PLAYER_PLAY)
                };
                menu.add(bind_target(
                    widget(ActionMenuItem::new(label).leading(icon)).on_cx(
                        move |_, _: &Activate, cx| {
                            let id = toggled.clone();
                            let enabled = !enabled;
                            send(cx, AutomationMsg::SetEnabled { id, enabled });
                        },
                    ),
                    target_ids::AUTOMATION_TOGGLE,
                ));
                menu.add(bind_target(
                    widget(
                        ActionMenuItem::new("删除")
                            .leading(tabler::TRASH)
                            .danger(true),
                    )
                    .on_cx(move |_, _: &Activate, cx| {
                        send(cx, AutomationMsg::Delete(deleted.clone()));
                    }),
                    target_ids::AUTOMATION_DELETE,
                ));
            }),
            target_ids::AUTOMATION_MENU,
        )
    })
}

fn value(text: impl Fn() -> String + Send + 'static) -> impl IntoView {
    widget(
        Stack::row(0.0)
            .grow(1.0)
            .shrink(1.0)
            .width(LengthSpec::Px(0.0))
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(
        widget(Text::new(""))
            .value(text)
            .flex_shrink(1.0)
            .min_width(LengthSpec::Px(0.0)),
    )
}

fn optional_field(
    label: &'static str,
    text: impl Fn() -> Option<String> + Copy + Send + 'static,
) -> impl IntoView {
    when(
        move || text().is_some(),
        move || field_row(label, value(move || text().unwrap_or_default())),
    )
}

fn build_fields(shown: Shown) -> impl IntoView {
    let store = shown.store;
    let next = move || {
        let next = shown.automation.with(|one| {
            let one = one.as_ref().filter(|one| one.enabled);
            one.and_then(|one| one.next_run_at_ms)
        })?;
        Some(moment_label(next as i64, today(store)))
    };
    let cost = move || {
        let cents = shown
            .automation
            .with(|one| one.as_ref().and_then(|one| one.cost_limit_cents))?;
        Some(format!("每次最多 ${}", cents_text(cents)))
    };
    let project = move || {
        let homeless = shown
            .automation
            .with(|one| one.as_ref().and_then(|one| homeless(store, one)))?;
        Some(String::from(match homeless {
            Homeless::Follows => "跟随当前项目，在所有项目中显示",
            Homeless::Deleted => "原来的项目已删除，请选择项目",
        }))
    };
    let state = move || {
        let enabled = shown
            .automation
            .with(|one| one.as_ref().is_some_and(|one| one.enabled));
        (!enabled).then(|| String::from("已停用"))
    };
    let missed = move || {
        shown.automation.with(|one| {
            let skips = one.as_ref().filter(|one| one.enabled && one.skip_missed);
            skips.map(|_| String::from("跳过，等下一次"))
        })
    };
    let conversation = move || {
        let automation = shown.automation.get()?;
        let said = match archived_part(store, &automation)? {
            ArchivedPart::Conversation => "会话已归档，取消归档后才能运行",
            ArchivedPart::Project => "会话所在的项目已归档，取消归档后才能运行",
        };
        Some(String::from(said))
    };
    let permission = move || {
        let automation = shown.automation.get()?;
        automation_permission(store, &automation)
    };
    let agent = move || {
        let automation = shown.automation.get()?;
        automation_agent(store, &automation)
    };
    let problems = computed(move || {
        let automation = shown.automation.get();
        automation.map_or_else(Vec::new, |one| automation_agent_problems(store, &one))
    });
    let problems = each(problems, Clone::clone, |problem: String| {
        widget(Text::new(problem).color(SemanticColorRole::Warning))
            .flex_shrink(1.0)
            .min_width(LengthSpec::Px(0.0))
    })
    .container(widget(column(2.0)));
    widget(column(0.0)).children((
        problems,
        optional_field("状态", state),
        field_row("运行时间", value(shown.read(trigger_text))),
        optional_field("下次运行", next),
        optional_field("错过时", missed),
        optional_field("会话", conversation),
        optional_field("代理", agent),
        optional_field("权限", permission),
        optional_field("费用上限", cost),
        optional_field("项目", project),
    ))
}

fn build_runs(shown: Shown, id: &str) -> impl IntoView + use<> {
    let id = id.to_owned();
    let runs = shown.store.project_page().automations().runs();
    let own = computed(move || {
        runs.with(|runs| {
            let own = runs
                .iter()
                .filter(|run| run.automation_id.as_deref() == Some(id.as_str()));
            own.map(|run| run.id.as_str().to_owned())
                .collect::<Vec<_>>()
        })
    });
    let shown_runs = signal(RUNS);
    let opened = signal(Opened::default());
    let ids =
        computed(move || own.with(|own| own.iter().take(shown_runs.get()).cloned().collect()));
    let list = each(
        ids,
        |id: &String| id.clone(),
        move |id| build_run(shown, id, own, opened),
    )
    .container(widget(column(2.0)));
    widget(column(6.0)).children((
        section_heading(|| String::from("运行记录")),
        when(
            move || own.with(Vec::is_empty),
            || widget(Text::new("还没有运行过").color(SemanticColorRole::Muted)),
        ),
        list,
        when(
            move || own.with(Vec::len) > shown_runs.get(),
            move || {
                widget(Stack::row(0.0)).children(bind_target(
                    button("显示更早的运行")
                        .kind(ButtonKind::Ghost)
                        .on(move |_: &Activate| shown_runs.set(shown_runs.get_untracked() + RUNS)),
                    target_ids::AUTOMATION_EARLIER_RUNS,
                ))
            },
        ),
    ))
}

/// Which runs show their steps.
#[derive(Clone, Default, PartialEq)]
struct Opened {
    /// What the user chose for a run.
    chosen: BTreeMap<String, bool>,
    /// The user closed the last run, so the next one stays closed as well.
    last_is_closed: bool,
}

fn build_run(
    shown: Shown,
    id: String,
    all: Computed<Vec<String>>,
    opened: Signal<Opened>,
) -> impl IntoView {
    let store = shown.store;
    let runs = store.project_page().automations().runs();
    let target = target_ids::automation_run_target_id(&id);
    let run = {
        let id = id.clone();
        computed(move || runs.with(|runs| runs.iter().find(|run| run.id.as_str() == id).cloned()))
    };
    let is_open = {
        let id = id.clone();
        computed(move || {
            let is_last = all.with(|all| all.first() == Some(&id));
            opened.with(|opened| {
                let chosen = opened.chosen.get(&id).copied();
                chosen.unwrap_or(is_last && !opened.last_is_closed)
            })
        })
    };
    let started = move || {
        run.with(|run| {
            run.as_ref()
                .map(|run| started_text(store, run))
                .unwrap_or_default()
        })
    };
    let state = computed(move || {
        run.with(|run| {
            run.as_ref()
                .map_or(RunState::Interrupted, |run| run_state(store, run))
        })
    });
    let label =
        computed(move || run.with(|run| run.as_ref().map_or("", |run| run_label(store, run))));
    let state_text = dynamic(
        move || (state.get(), label.get()),
        |&(state, label)| {
            let role = match state {
                RunState::Succeeded => SemanticColorRole::Muted,
                state => state_role(state),
            };
            widget(
                Text::new(label)
                    .role(TypeRole::Hint)
                    .color(role)
                    .nowrap(true),
            )
        },
    );
    let chevron = dynamic(
        move || is_open.get(),
        |&open| {
            let icon = if open {
                tabler::CHEVRON_DOWN
            } else {
                tabler::CHEVRON_RIGHT
            };
            glyph(icon, CHEVRON_PX, SemanticColorRole::Muted)
        },
    );
    let item = link_row(String::new(), RUN_ROW_PX, 6.0);
    let head = bind_target(
        widget(item)
            .bind(move |item| {
                let how = if is_open.get() { "收起" } else { "展开" };
                item.label = format!("{}，{}，{how}", started(), label.get());
            })
            .content(widget(row(6.0)).children((
                chevron,
                truncating_text(started),
                widget(Stack::spacer()),
                state_text,
            )))
            .on(move |_: &Activate| {
                let open = untrack(|| !is_open.get());
                let is_last = untrack(|| all.with(|all| all.first() == Some(&id)));
                opened.update(|opened| {
                    opened.chosen.insert(id.clone(), open);
                    if is_last {
                        opened.last_is_closed = !open;
                    }
                });
            }),
        target,
    );
    let body = when(
        move || is_open.get(),
        move || widget(column(0.0).padding_xy(6.0, 6.0)).children(build_steps(store, run)),
    );
    widget(column(0.0)).children((head, body))
}
