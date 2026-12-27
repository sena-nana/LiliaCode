//! The versions of a principle, a diagram or a memory, and what changed since the chosen one.

use lilia_contracts::LocalDate;
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    Computed, IntoView, StorePath, button, callout, computed, dynamic, each, node_ref, on_mount,
    signal, status_badge, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, LengthSpec, ListItem, SemanticColorMix, SemanticColorRole, SizeChanged,
    Stack, StatusTone, Text,
};
use nana_ui::theme::RadiusTier;

use super::date_field::{day_label, moment_label};
use super::parts::{
    bring_into_view, column, detail_frame, focus_on_mount, footer, hint, name, row,
    section_heading, with_footer,
};
use super::send;
use crate::messages::DesktopMessage;
use crate::store::{Version, VersionHistory, local_date};
use crate::target_ids::{self, bind_target};

const ROW_HEIGHT_PX: f32 = 44.0;
const ROW_INSET_PX: f32 = 10.0;
const BOX_TINT: f32 = 0.14;

/// What a version says otherwise than the current one.
#[derive(Clone, PartialEq)]
pub(in crate::panels) struct FieldChange {
    pub field: &'static str,
    /// What the current version says.
    pub before: String,
    pub after: String,
}

/// What differs between the things that have versions.
pub(in crate::panels) struct Kind<V> {
    /// "这条原则"
    pub this: &'static str,
    /// Who wrote a version, and when.
    pub written: fn(&V, &str) -> String,
    /// What the second version says otherwise than the first.
    pub changes: fn(&V, &V) -> Vec<FieldChange>,
    pub read: fn() -> DesktopMessage,
    pub close: fn() -> DesktopMessage,
    pub restore: fn(String) -> DesktopMessage,
}

pub(in crate::panels) struct History<P, V: 'static> {
    pub shown: P,
    pub kind: Kind<V>,
    /// The version that holds now.
    pub current: Computed<Option<V>>,
    pub today: Computed<LocalDate>,
}

impl<V> Clone for Kind<V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<V> Copy for Kind<V> {}

impl<P: Copy, V> Clone for History<P, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<P: Copy, V> Copy for History<P, V> {}

impl<V: Version, P: StorePath<Value = Option<VersionHistory<V>>>> History<P, V> {
    fn read<T: Default>(self, read: impl FnOnce(&VersionHistory<V>) -> T) -> T {
        let history = self.shown;
        history.with(|history| history.as_ref().map(read).unwrap_or_default())
    }

    fn update(self, change: impl FnOnce(&mut VersionHistory<V>)) {
        self.shown.update(|history| {
            if let Some(history) = history {
                change(history);
            }
        });
    }

    fn changes(self) -> Vec<FieldChange> {
        let chosen = self.read(|history| history.chosen.clone());
        match (self.current.get(), chosen) {
            (Some(current), Some(chosen)) => (self.kind.changes)(&current, &chosen),
            _ => Vec::new(),
        }
    }
}

pub(in crate::panels) fn build_history<V, P>(
    history: History<P, V>,
    top: impl IntoView,
    title: impl Fn() -> String + Send + 'static,
) -> impl IntoView
where
    V: Version,
    P: StorePath<Value = Option<VersionHistory<V>>>,
{
    with_footer(
        detail_frame(
            "版本历史",
            top,
            (name(title), build_versions(history), build_changes(history)),
        ),
        build_footer(history),
    )
}

fn build_versions<V, P>(history: History<P, V>) -> impl IntoView
where
    V: Version,
    P: StorePath<Value = Option<VersionHistory<V>>>,
{
    let versions = computed(move || history.read(|history| history.versions.clone()));
    let rows = each(versions, V::number, move |version| {
        build_version(history, version)
    });
    #[derive(Clone, Copy, PartialEq)]
    enum Below {
        Nothing,
        Reading,
        Failed,
        Older,
    }
    let below = move || {
        history.read(|history| {
            Some(if history.read_failed {
                Below::Failed
            } else if history.reading && history.versions.is_empty() {
                Below::Reading
            } else if history.has_older {
                Below::Older
            } else {
                Below::Nothing
            })
        })
    };
    let read = history.kind.read;
    let below = dynamic(below, move |below| match below {
        None | Some(Below::Nothing) => ().into_any(),
        Some(Below::Reading) => widget(hint()).value("正在读取…").into_any(),
        Some(Below::Failed) => widget(row(8.0))
            .children((
                widget(hint()).value("版本历史没有读取成功"),
                widget(Stack::spacer()),
                bind_target(
                    button("再试一次")
                        .kind(ButtonKind::Subtle)
                        .on_cx(move |_, _: &Activate, cx| send(cx, read())),
                    target_ids::VERSIONS_RETRY,
                ),
            ))
            .into_any(),
        Some(Below::Older) => widget(Stack::row(0.0))
            .children(bind_target(
                button("更早的版本")
                    .kind(ButtonKind::Ghost)
                    .disabled(move || history.read(|history| history.reading))
                    .on_cx(move |_, _: &Activate, cx| send(cx, read())),
                target_ids::VERSIONS_OLDER,
            ))
            .into_any(),
    });
    widget(column(4.0)).children((
        rows.container(widget(column(2.0).with_layout(|layout| {
            // The text of the rows stands below the title.
            layout.margin_left = Some(LengthSpec::Px(-ROW_INSET_PX));
            layout.margin_right = Some(LengthSpec::Px(-ROW_INSET_PX));
            layout.width = None;
        }))),
        below,
    ))
}

fn build_version<V, P>(history: History<P, V>, version: V) -> impl IntoView
where
    V: Version,
    P: StorePath<Value = Option<VersionHistory<V>>>,
{
    let number = version.number();
    let restored = version.restored_from();
    let is_current = move || {
        let current = history.current;
        current.with(|current| current.as_ref().is_some_and(|one| one.number() == number))
    };
    let when_written = {
        let version = version.clone();
        move || {
            let today = history.today.get();
            let day = local_date(version.created_at());
            let is_recent = (-1..=0).contains(&today.days_until(day));
            let when = if is_recent {
                moment_label(version.created_at(), today)
            } else {
                day_label(day, today)
            };
            (history.kind.written)(&version, &when)
        }
    };
    let restored = restored.map(|from| format!("恢复自版本 {from}"));
    let spoken = {
        let (when_written, restored) = (when_written.clone(), restored.clone());
        move || {
            let mut parts = vec![format!("版本 {number}"), when_written()];
            parts.extend(restored.clone());
            parts.extend(is_current().then(|| String::from("当前")));
            parts.join("，")
        }
    };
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
    let content = widget(row(8.0)).children((
        widget(
            Stack::column(0.0)
                .grow(1.0)
                .shrink(1.0)
                .width(LengthSpec::Px(0.0))
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            widget(Text::new(format!("版本 {number}")).nowrap(true)),
            widget(hint()).value(when_written),
        )),
        restored.map(|restored| widget(hint()).value(restored)),
        when(is_current, || {
            status_badge("当前").tone(StatusTone::Info).compact(true)
        }),
    ));
    let node = node_ref();
    let takes_focus =
        history.read(|history| history.takes_focus && history.compared_with == number);
    if takes_focus {
        history.update(|history| history.takes_focus = false);
        focus_on_mount(node);
    }
    bind_target(
        widget(item)
            .bind(move |item| {
                item.label = spoken();
                item.selected = history.read(|history| {
                    let chosen = history.chosen.as_ref();
                    chosen.is_some_and(|chosen| chosen.number() == number)
                });
            })
            .content(content)
            .on(move |_: &Activate| {
                history.update(|history| {
                    if !history.restoring {
                        history.chosen = Some(version.clone());
                        history.moved_on = None;
                        history.restore_failed = false;
                    }
                });
            }),
        target_ids::version_target_id(number),
    )
    .node_ref(node)
}

fn build_changes<V, P>(history: History<P, V>) -> impl IntoView
where
    V: Version,
    P: StorePath<Value = Option<VersionHistory<V>>>,
{
    let shown = move || {
        let chosen = history.read(|history| history.chosen.as_ref().map(V::number));
        let current = history
            .current
            .with(|current| current.as_ref().map(V::number));
        Some((current?, chosen?, history.changes()))
    };
    dynamic(shown, move |shown| {
        let Some((current, chosen, changes)) = shown.clone() else {
            return ().into_any();
        };
        let mut changes = changes
            .into_iter()
            .map(|change| build_change(change, current, chosen));
        let first = changes.next();
        let none = first
            .is_none()
            .then(|| widget(Text::new("没有不同").color(SemanticColorRole::Muted)));
        let moved_on = when(
            move || history.read(|history| history.moved_on.is_some()),
            move || {
                callout(
                    tabler::ALERT_TRIANGLE,
                    StatusTone::Warning,
                    format!("{}刚有新的修改，请再看一次", history.kind.this),
                )
            },
        );
        let start = node_ref();
        let placed = signal(false);
        let show = dynamic(
            move || placed.get(),
            move |placed| {
                if *placed {
                    on_mount(move |cx| {
                        if let Some(start) = start.get_untracked() {
                            bring_into_view(cx, start);
                        }
                    });
                }
            },
        );
        widget(column(8.0))
            .children((
                // With a long list this comes below what is in view.
                widget(column(8.0))
                    .node_ref(start)
                    .on(move |_: &SizeChanged| {
                        if !placed.get_untracked() {
                            placed.set(true);
                        }
                    })
                    .children((
                        section_heading(|| String::from("与当前版本的不同")),
                        moved_on,
                        none,
                        first,
                        show,
                    )),
                changes.collect::<Vec<_>>(),
            ))
            .into_any()
    })
}

fn build_change(change: FieldChange, current: u32, chosen: u32) -> impl IntoView {
    widget(column(8.0)).children((
        widget(hint()).value(change.field),
        text_box(current, change.before, SemanticColorRole::Danger),
        text_box(chosen, change.after, SemanticColorRole::Success),
    ))
}

fn text_box(number: u32, text: String, role: SemanticColorRole) -> impl IntoView {
    let text = if text.is_empty() {
        String::from("（没有内容）")
    } else {
        text
    };
    let tint = SemanticColorMix::new(role, SemanticColorRole::Background, BOX_TINT);
    widget(
        column(2.0)
            .surface_mix(tint)
            .radius(RadiusTier::Md)
            .padding_xy(10.0, 8.0),
    )
    .children((
        widget(hint().color(role)).value(format!("版本 {number}")),
        widget(Text::new(text))
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    ))
}

fn build_footer<V, P>(history: History<P, V>) -> impl IntoView
where
    V: Version,
    P: StorePath<Value = Option<VersionHistory<V>>>,
{
    let can_restore = computed(move || !history.changes().is_empty());
    let state = move || {
        if history.read(|history| history.restoring) {
            String::from("正在恢复…")
        } else if history.read(|history| history.restore_failed) {
            String::from("没有恢复成功")
        } else if can_restore.get() {
            let current = history.current;
            let number = current.with(|current| current.as_ref().map(V::number));
            format!("恢复后成为版本 {}", number.unwrap_or_default() + 1)
        } else {
            String::new()
        }
    };
    let Kind { close, restore, .. } = history.kind;
    let label = move || {
        String::from(if history.read(|history| history.restore_failed) {
            "再试一次"
        } else {
            "恢复这个版本"
        })
    };
    widget(footer(Stack::row(8.0).align(AlignSpec::Center))).children((
        widget(hint()).value(state),
        widget(Stack::spacer()),
        bind_target(
            button("返回")
                .kind(ButtonKind::Ghost)
                .on_cx(move |_, _: &Activate, cx| send(cx, close())),
            target_ids::VERSIONS_BACK,
        ),
        bind_target(
            button(label)
                .kind(ButtonKind::Primary)
                .disabled(move || !can_restore.get() || history.read(|history| history.restoring))
                .on_cx(move |_, _: &Activate, cx| {
                    send(cx, restore(history.read(|history| history.id.clone())));
                }),
            target_ids::VERSIONS_RESTORE,
        ),
    ))
}
