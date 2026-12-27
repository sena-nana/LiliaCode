//! A day the user picks from a calendar.

use lilia_contracts::LocalDate;
use nana_ui::ButtonKind;
use nana_ui::runtime::view::{
    Computed, IntoView, button, dynamic, entity_ref, on_mount, signal, untrack, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, DateChanged, DateCursorMoved, DatePicker, Entity, LengthSpec,
    Popover, PopoverAlignment, PopoverPlacement, PopoverToggled, SemanticColorRole, Stack, Text,
};
use nana_ui_core::CivilDate;

use super::parts::{CHIP_HEIGHT_PX, column};
use super::picker::Opened;
use crate::store::{local_date, local_time};
use crate::target_ids::{self, bind_target};

const PICKER_WIDTH_PX: f32 = 236.0;
/// A date this close is clear without its year.
const NEAR_DAYS: i64 = 180;

pub(super) fn civil(date: LocalDate) -> CivilDate {
    let start = LocalDate::from_unix_days(0).expect("the calendar has this day");
    CivilDate::from_days_since_epoch(start.days_until(date))
}

pub(in crate::panels) fn date_label(date: LocalDate, today: LocalDate) -> String {
    let (day, now) = (civil(date), civil(today));
    let short = format!("{} 月 {} 日", day.month(), day.day());
    if day.year() == now.year() || today.days_until(date).abs() <= NEAR_DAYS {
        short
    } else {
        format!("{} 年 {short}", day.year())
    }
}

/// The day and the time of day.
pub(in crate::panels) fn moment_label(at_ms: i64, today: LocalDate) -> String {
    let day = day_label(local_date(at_ms), today);
    format!("{day} {}", clock_label(at_ms))
}

pub(in crate::panels) fn day_label(date: LocalDate, today: LocalDate) -> String {
    match today.days_until(date) {
        0 => String::from("今天"),
        1 => String::from("明天"),
        -1 => String::from("昨天"),
        _ => date_label(date, today),
    }
}

pub(in crate::panels) fn clock_label(at_ms: i64) -> String {
    let (hour, minute) = local_time(at_ms);
    format!("{hour}:{minute:02}")
}

#[derive(Clone)]
pub(super) struct DateField<V, C> {
    pub name: &'static str,
    pub target: &'static str,
    pub value: Computed<Option<LocalDate>>,
    /// The first and the last day that can be chosen.
    pub range: V,
    pub today: Computed<LocalDate>,
    pub alignment: PopoverAlignment,
    pub editable: Computed<bool>,
    pub choose: C,
}

impl<V, C> DateField<V, C> {
    fn label(&self) -> impl Fn() -> String + Copy + Send + 'static + use<V, C> {
        let (name, value, today) = (self.name, self.value, self.today);
        move || match value.get() {
            Some(date) => date_label(date, today.get()),
            None => name.to_owned(),
        }
    }

    fn chip(&self) -> impl IntoView + use<V, C> {
        let value = self.value;
        widget(
            Stack::row(0.0)
                .align(AlignSpec::Center)
                .height(LengthSpec::Px(CHIP_HEIGHT_PX))
                .padding_xy(8.0, 0.0),
        )
        .children(widget(Text::new("").nowrap(true)).value(self.label()).bind(
            move |text| {
                text.style.set_foreground(Some(if value.get().is_some() {
                    SemanticColorRole::Text
                } else {
                    SemanticColorRole::Muted
                }));
            },
        ))
    }
}

pub(super) fn build_date_field<V, C>(field: DateField<V, C>) -> impl IntoView + use<V, C>
where
    V: Fn() -> (Option<LocalDate>, Option<LocalDate>) + Clone + Send + 'static,
    C: Fn(Option<LocalDate>) + Clone + Send + 'static,
{
    let editable = field.editable;
    dynamic(
        move || editable.get(),
        move |&editable| {
            if editable {
                build_button(field.clone()).into_any()
            } else {
                field.chip().into_any()
            }
        },
    )
}

fn build_button<V, C>(field: DateField<V, C>) -> impl IntoView + use<V, C>
where
    V: Fn() -> (Option<LocalDate>, Option<LocalDate>) + Clone + Send + 'static,
    C: Fn(Option<LocalDate>) + Clone + Send + 'static,
{
    let (label, chip) = (field.label(), field.chip());
    let DateField {
        name,
        target,
        value,
        range,
        today,
        alignment,
        choose,
        ..
    } = field;
    let opened = Opened::new();
    let open = opened.open;
    let content = when(
        move || open.get(),
        move || build_calendar(value, range.clone(), today, choose.clone(), opened),
    );
    let popover = Popover::new()
        .trigger(name)
        .trigger_kind(ButtonKind::Subtle)
        .compact_trigger(true)
        .placement(PopoverPlacement::Bottom)
        .alignment(alignment)
        .width(PICKER_WIDTH_PX)
        .padding(8.0);
    let popover = bind_target(
        widget(popover)
            .node_ref(opened.trigger)
            .bind(move |popover| {
                popover.open = open.get();
                popover.accessible_name = format!(
                    "{name}：{}",
                    match value.get() {
                        Some(_) => label(),
                        None => String::from("未设日期"),
                    }
                )
                .into();
            })
            .on(move |toggled: &PopoverToggled| {
                if open.get_untracked() != toggled.open {
                    open.set(toggled.open);
                }
            })
            .trigger(chip)
            .children(content),
        target,
    );
    (popover, opened.refocus())
}

fn build_calendar<V, C>(
    value: Computed<Option<LocalDate>>,
    range: V,
    today: Computed<LocalDate>,
    choose: C,
    opened: Opened,
) -> impl IntoView
where
    V: Fn() -> (Option<LocalDate>, Option<LocalDate>) + Clone + Send + 'static,
    C: Fn(Option<LocalDate>) + Clone + Send + 'static,
{
    let (first, last) = range();
    let chosen = untrack(|| value.get());
    let start = chosen.unwrap_or_else(|| {
        let day = first.unwrap_or_else(|| untrack(|| today.get()));
        last.map_or(day, |last| day.min(last))
    });
    let start = civil(start);
    let month = signal((start.year(), start.month(), None));
    let clear = {
        let choose = choose.clone();
        chosen.map(|_| {
            bind_target(
                button("清除日期")
                    .kind(ButtonKind::Ghost)
                    .on(move |_: &Activate| {
                        choose(None);
                        opened.close();
                    }),
                target_ids::DATE_CLEAR,
            )
        })
    };
    let calendar = dynamic(
        move || month.get(),
        move |&(year, number, moved)| {
            let shown = entity_ref::<DatePicker>();
            on_mount(move |cx| {
                let Some(picker) = shown.get() else {
                    return;
                };
                let _ = DatePicker::assemble(cx, picker);
                // The buttons are too narrow for two digits beside their own padding.
                let days = cx.read(picker, |picker| picker.slots().days.clone());
                for day in days.unwrap_or_default() {
                    let day = Entity::<Button>::from_stable_id(day);
                    let _ = cx.update_component(day, |day, _| {
                        day.style.set_control_padding_x(None);
                        let layout = day.style.layout_mut();
                        layout.padding_left = Some(LengthSpec::Px(0.0));
                        layout.padding_right = Some(LengthSpec::Px(0.0));
                    });
                }
                let target = cx.read(picker, |picker| match moved {
                    Some(true) => picker.slots().next,
                    Some(false) => picker.slots().previous,
                    None => {
                        let day = picker.grid().cells().position(|cell| cell.date == start);
                        day.filter(|_| picker.selectable(start))
                            .and_then(|day| picker.slots().days.get(day).copied())
                    }
                });
                if let Ok(Some(target)) = target
                    && let Some(document) = cx.world().document_of(target)
                {
                    let _ = cx.focus_node(document, target);
                }
            });
            let cursor = CivilDate::new(year, number, 1).unwrap_or(start);
            let choose = choose.clone();
            let picker = DatePicker::new(cursor)
                .value(chosen.map(civil))
                .range(first.map(civil), last.map(civil))
                .month_label(format!("{year} 年 {number} 月"));
            bind_target(
                widget(picker)
                    .entity_ref(shown)
                    // A new grid each time: the days of one keep the dates it began with.
                    .on(move |moved: &DateCursorMoved| {
                        let forward = (moved.year, moved.month) > (year, number);
                        month.set((moved.year, moved.month, Some(forward)));
                    })
                    .on(move |changed: &DateChanged| {
                        choose(LocalDate::from_unix_days(changed.date.days_since_epoch()).ok());
                        opened.close();
                    }),
                target_ids::DATE_PICKER,
            )
        },
    );
    widget(column(6.0)).children((calendar, clear))
}
