//! The automations of a project: what runs, what is on and what is off.

use std::sync::Arc;

use lilia_harness::{AutomationSpec, RunView};
use nana_ui::runtime::view::{
    Computed, El, IntoView, Store, StorePath, computed, dynamic, each, empty_state, status_badge,
    when, widget,
};
use nana_ui::runtime::{
    Activate, LengthSpec, ListItem, SemanticColorRole, Stack, StatusBadge, StatusTone, Text,
};
use nana_ui::theme::TypeRole;

use super::date_field::{clock_label, day_label};
use super::list::{ROW_INSET_PX, group_heading, load_failed, scrolled_groups};
use super::parts::{link_row, row};
use super::run_detail::{GAP, started_text};
use crate::messages::{AutomationMsg, ProjectPageMsg};
use crate::panels::{centered_empty_slot, truncating_text};
use crate::store::{
    AutomationGroup, AutomationsStoreStoreFields, ProjectPageStoreStoreFields, RunState,
    WorkbenchStore, WorkbenchStoreStoreFields, active_runs, automation_steps, find_automation,
    find_run, homeless, is_edited, last_run, listed_automations, local_date, run_label, run_state,
    show_automation, show_run, today, trigger_text,
};
use crate::target_ids::{self, bind_target};

const ROW_HEIGHT_PX: f32 = 54.0;
const ROW_GAP_PX: f32 = 2.0;

pub(super) const fn run_tone(state: RunState) -> StatusTone {
    match state {
        RunState::Running | RunState::Retries => StatusTone::Info,
        RunState::NeedsYou | RunState::Failed | RunState::Interrupted => StatusTone::Warning,
        RunState::Pending
        | RunState::Waits
        | RunState::Succeeded
        | RunState::Skipped
        | RunState::Stopped => StatusTone::Neutral,
    }
}

pub(super) fn build_automations(store: Store<WorkbenchStore>) -> impl IntoView {
    let automations = store.project_page().automations();
    let groups = computed(move || {
        let mut used = AutomationGroup::ALL.to_vec();
        used.retain(|group| !ids_in(store, *group).is_empty());
        used
    });
    let state = move || {
        (
            groups.with(Vec::is_empty),
            automations.failed().get(),
            automations.loaded().get(),
        )
    };
    dynamic(state, move |state| match state {
        (false, ..) => scrolled_groups(
            "自动化列表",
            None,
            each(
                groups,
                |group| *group,
                move |group| build_group(store, group),
            ),
        )
        .into_any(),
        (_, true, _) => load_failed(
            "自动化没有读取成功",
            "重试",
            target_ids::AUTOMATIONS_RETRY,
            || ProjectPageMsg::Automation(AutomationMsg::Reload),
        )
        .into_any(),
        (_, _, false) => ().into_any(),
        _ => widget(centered_empty_slot())
            .children(
                empty_state("还没有自动化")
                    .message(Some(Arc::from("新建自动化，让代理按时检查、整理或汇总"))),
            )
            .into_any(),
    })
}

/// The runs or automations of a group.
fn ids_in(store: Store<WorkbenchStore>, group: AutomationGroup) -> Vec<String> {
    if group == AutomationGroup::Active {
        let runs = active_runs(store).into_iter();
        return runs.map(|run| run.id.as_str().to_owned()).collect();
    }
    let listed = listed_automations(store).into_iter();
    listed
        .filter(|one| one.enabled == (group == AutomationGroup::Enabled))
        .map(|one| one.id)
        .collect()
}

fn build_group(store: Store<WorkbenchStore>, group: AutomationGroup) -> impl IntoView {
    let ids = computed(move || ids_in(store, group));
    let list = widget(
        Stack::column(ROW_GAP_PX)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    );
    widget(
        Stack::column(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        group_heading(move || format!("{} · {}", group.label(), ids.with(Vec::len))),
        each(ids, Clone::clone, move |id| match group {
            AutomationGroup::Active => build_run_row(store, id).into_any(),
            _ => build_row(store, id).into_any(),
        })
        .container(list),
    ))
}

/// How the automation went last, with the time for what is over.
fn last_result(store: Store<WorkbenchStore>, id: &str) -> (String, StatusTone) {
    let said = |run: &RunView| {
        let state = run_state(store, run);
        let at = run.finished_at.unwrap_or(run.started_at);
        let has_time = at > 0 && !state.is_open() && state != RunState::Interrupted;
        let today = today(store);
        let label = match local_date(at) {
            _ if !has_time => run_label(store, run).to_owned(),
            date if date == today => format!("{} {}", clock_label(at), state.label()),
            date => format!("{}{}", day_label(date, today), state.label()),
        };
        (label, run_tone(state))
    };
    last_run(store, id).map_or_else(
        || (String::from("还没有运行过"), StatusTone::Neutral),
        |run| said(&run),
    )
}

fn badge(label: impl Into<Arc<str>>, tone: StatusTone) -> El<StatusBadge> {
    status_badge(label.into()).tone(tone).compact(true)
}

/// When it runs and how much it does.
fn summary(automation: &AutomationSpec) -> String {
    let steps = automation_steps(automation).len();
    format!("{}{GAP}{steps} 个步骤", trigger_text(automation))
}

/// The name of something and below it what it is about.
fn two_lines(name: impl IntoView, about: impl Fn() -> String + Send + 'static) -> impl IntoView {
    widget(
        Stack::column(1.0)
            .grow(1.0)
            .shrink(1.0)
            .width(LengthSpec::Px(0.0))
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        name,
        widget(
            Text::new("")
                .role(TypeRole::Hint)
                .color(SemanticColorRole::Muted)
                .truncating(),
        )
        .flex_shrink(1.0)
        .min_width(LengthSpec::Px(0.0))
        .value(about),
    ))
}

fn row_item() -> ListItem {
    let mut item = link_row(String::new(), ROW_HEIGHT_PX, ROW_INSET_PX);
    item.role = ListItem::new("").role;
    item
}

fn build_run_row(store: Store<WorkbenchStore>, id: String) -> impl IntoView {
    let shown_run = store.project_page().automations().shown_run();
    let target = target_ids::run_row_target_id(&id);
    let run = {
        let id = id.clone();
        computed(move || find_run(store, &id))
    };
    let name = move || run.with(|run| run.as_ref().map(|run| run.name.clone()).unwrap_or_default());
    let about = move || {
        run.with(|run| match run.as_ref() {
            Some(RunView {
                task: Some(task), ..
            }) => format!("任务：{}", task.title),
            Some(run) => started_text(store, run),
            None => String::new(),
        })
    };
    let state = computed(move || {
        run.with(|run| {
            run.as_ref()
                .map(|run| (run_label(store, run), run_tone(run_state(store, run))))
        })
    });
    let content = widget(row(8.0)).children((
        two_lines(truncating_text(name), about),
        dynamic(
            move || state.get(),
            |state| state.map(|(label, tone)| badge(label, tone)),
        ),
    ));
    let selected_id = id.clone();
    bind_target(
        widget(row_item())
            .bind(move |item| {
                item.selected = shown_run.get() == selected_id;
                let state = state.get().map_or("", |(label, _)| label);
                item.label = format!("{}，{}，{state}", name(), about());
            })
            .content(content)
            .on(move |_: &Activate| show_run(store, id.clone())),
        target,
    )
}

fn build_row(store: Store<WorkbenchStore>, id: String) -> impl IntoView {
    let automations = store.project_page().automations();
    let target = target_ids::automation_row_target_id(&id);
    let shown: Computed<Option<AutomationSpec>> = {
        let id = id.clone();
        computed(move || find_automation(store, &id))
    };
    let name =
        move || shown.with(|one| one.as_ref().map(|one| one.name.clone()).unwrap_or_default());
    let trigger = move || shown.with(|one| one.as_ref().map(summary).unwrap_or_default());
    let mark = computed(move || {
        shown.with(|one| {
            let homeless = one.as_ref().and_then(|one| homeless(store, one));
            homeless.map(|homeless| homeless.label())
        })
    });
    let marked = dynamic(
        move || mark.get(),
        |mark| mark.map(|mark| badge(mark, StatusTone::Neutral)),
    );
    let unsaved = {
        let id = id.clone();
        when(
            move || {
                automations
                    .kept_drafts()
                    .with(|drafts| drafts.get(&id).is_some_and(is_edited))
            },
            || badge("未保存", StatusTone::Warning),
        )
    };
    let result = {
        let id = id.clone();
        computed(move || last_result(store, &id))
    };
    let content = widget(row(8.0)).children((
        two_lines(
            widget(row(6.0)).children((truncating_text(name), marked, unsaved)),
            trigger,
        ),
        dynamic(
            move || result.get(),
            |(label, tone)| match tone {
                StatusTone::Neutral => widget(
                    Text::new(label.as_str())
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Muted)
                        .nowrap(true),
                )
                .into_any(),
                tone => badge(label.as_str(), *tone).into_any(),
            },
        ),
    ));
    let selected_id = id.clone();
    bind_target(
        widget(row_item())
            .bind(move |item| {
                item.selected = automations.shown_run().with(String::is_empty)
                    && automations.selected().get() == selected_id;
                let mut parts = vec![name(), trigger()];
                parts.extend(mark.get().map(str::to_owned));
                parts.push(result.with(|(label, _)| label.clone()));
                item.label = parts.join("，");
            })
            .content(content)
            .on(move |_: &Activate| show_automation(store, id.clone())),
        target,
    )
}
