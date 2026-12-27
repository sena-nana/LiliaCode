//! Results of the tools of a plugin, laid out by it as a card in the conversation or a panel beside
//! it. The name of the plugin is always there.

use std::sync::Arc;

use lilia_contracts::{ShownBlock, ShownCell, ShownResult, UiTone};
use lilia_harness::ActiveInterface;
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, IntoView, Store, StorePath, divider, dynamic, signal, status_badge, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, IconGlyph, LengthSpec, OverflowSpec, ScrollAxes,
    ScrollView, SemanticColorRole, Stack, StatusTone, Table, TableRow, Text,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, SpacingRole, SpacingStep, TextWeight, TypeRole};
use nana_ui_core::{FlexWrap, WhiteSpaceSpec};

use super::project_command::{monospace, wrapped};
use super::project_page::date_field::{clock_label, moment_label};
use super::{centered_empty_slot, horizontal_scroll_strip};
use crate::messages::{ConversationMsg, DesktopMessage, PluginMsg};
use crate::plugin_results::{OriginalResult, PanelLayout, PluginCard};
use crate::store::{
    PluginsStoreStoreFields, ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    current_unix_ms, local_date,
};
use crate::target_ids::{self, bind_target};
use crate::timeline::{TimelineEntryRow, TimelineEntryRowStoreFields};

const LABEL_WIDTH_PX: f32 = 72.0;
const ORIGINAL_MAX_HEIGHT_PX: f32 = 320.0;
/// A longer status is ordinary text.
const MAX_BADGE_CHARS: usize = 24;
/// Of a column of a table, in half-width characters.
const COLUMN_UNITS: std::ops::RangeInclusive<usize> = 4..=36;
const UNIT_PX: f32 = 8.0;
const CELL_PADDING: SpacingStep = SpacingStep::Sm;

fn joined() -> Stack {
    Stack::column(0.0)
        .width(LengthSpec::Fill)
        .min_width(LengthSpec::Px(0.0))
}

fn column(gap: SpacingStep) -> Stack {
    joined().gap_step(gap)
}

fn body_text(text: &str) -> Text {
    let mut text = wrapped(text, TypeRole::Body, SemanticColorRole::Text);
    text.style.layout_mut().white_space = WhiteSpaceSpec::PreWrap;
    text
}

fn hint(text: impl Into<String>) -> AnyView {
    widget(wrapped(text, TypeRole::Hint, SemanticColorRole::Muted)).into_any()
}

fn status(text: &str, tone: UiTone) -> AnyView {
    if text.chars().count() > MAX_BADGE_CHARS {
        return widget(body_text(text)).into_any();
    }
    let tone = match tone {
        UiTone::Normal => StatusTone::Info,
        UiTone::Success => StatusTone::Success,
        UiTone::Warning => StatusTone::Warning,
        UiTone::Failure => StatusTone::Danger,
    };
    status_badge(text.to_owned())
        .tone(tone)
        .compact(true)
        .into_any()
}

fn labelled(label: &str, value: AnyView) -> AnyView {
    let mut label = wrapped(label, TypeRole::Body, SemanticColorRole::Muted);
    label.style.layout_mut().width = Some(LengthSpec::Px(LABEL_WIDTH_PX));
    widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Sm)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            // Where there is hardly any room, the value goes below.
            .with_layout(|layout| layout.flex_wrap = FlexWrap::Wrap),
    )
    .children((
        widget(label).flex_shrink(0.0),
        widget(
            Stack::fill_row(0.0)
                .min_width(LengthSpec::Px(0.0))
                .shrink(1.0)
                .with_layout(|layout| {
                    layout.width = None;
                    layout.flex_basis = Some(LengthSpec::Px(LABEL_WIDTH_PX));
                }),
        )
        .children(value),
    ))
    .into_any()
}

fn not_shown(more: usize, what: &str) -> Option<AnyView> {
    (more > 0).then(|| hint(format!("还有 {more} {what}没有显示")))
}

/// How wide the values of a column are, in half-width characters.
fn units(text: &str) -> usize {
    text.chars()
        .take(*COLUMN_UNITS.end())
        .map(|ch| if ch.is_ascii() { 1 } else { 2 })
        .sum()
}

fn table(columns: &[String], rows: &[Vec<ShownCell>]) -> AnyView {
    let widths: Vec<f32> = columns
        .iter()
        .enumerate()
        .map(|(place, label)| {
            let values = rows.iter().filter_map(|row| row.get(place));
            let widest =
                values.map(|cell| units(&cell.text) + usize::from(cell.tone.is_some()) * 2);
            let units = widest.chain([units(label)]).max().unwrap_or_default();
            let units = units.clamp(*COLUMN_UNITS.start(), *COLUMN_UNITS.end());
            units as f32 * UNIT_PX + 2.0 * nana_ui::theme::space::SM
        })
        .collect();
    let row = |cells: Vec<AnyView>| {
        let cells = cells.into_iter().zip(&widths).map(|(cell, width)| {
            let width = *width;
            let frame = Stack::column(0.0)
                .padding_step(CELL_PADDING, CELL_PADDING)
                .align(AlignSpec::Start)
                .with_layout(|layout| {
                    layout.width = None;
                    layout.flex_basis = Some(LengthSpec::Px(width));
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.flex_grow = Some(width);
                    layout.flex_shrink = Some(0.0);
                });
            widget(frame).children(cell).into_any()
        });
        let line = Stack::row(0.0).width(LengthSpec::Fill);
        widget(TableRow::new().style(line.node_style().clone()))
            .children(cells.collect::<Vec<_>>())
            .into_any()
    };
    let header = row(columns.iter().map(|label| hint(label.clone())).collect());
    let lines = rows.iter().flat_map(|cells| {
        let cells = cells.iter().map(|cell| match cell.tone {
            Some(tone) => status(&cell.text, tone),
            None => widget(body_text(&cell.text)).into_any(),
        });
        [divider().into_any(), row(cells.collect())]
    });
    let least: f32 = widths.iter().sum();
    let frame = joined().with_layout(|layout| {
        layout.min_width = Some(LengthSpec::Px(least));
    });
    horizontal_scroll_strip_of(
        widget(Table::new().style(frame.node_style().clone()))
            .children((header, lines.collect::<Vec<_>>())),
    )
}

fn horizontal_scroll_strip_of(content: impl IntoView) -> AnyView {
    widget(horizontal_scroll_strip("表格"))
        .children(content)
        .into_any()
}

fn block(plugin_id: &str, block: &ShownBlock) -> AnyView {
    let under = |label: &Option<String>, content: Vec<AnyView>| {
        widget(column(SpacingStep::Xs))
            .children((label.clone().map(hint), content))
            .into_any()
    };
    match block {
        ShownBlock::Text(text) => widget(body_text(text)).into_any(),
        ShownBlock::Field { label, text } => labelled(label, widget(body_text(text)).into_any()),
        ShownBlock::Status { label, text, tone } => match label {
            Some(label) => labelled(label, status(text, *tone)),
            None => widget(Stack::row(0.0))
                .children(status(text, *tone))
                .into_any(),
        },
        ShownBlock::List { label, items, more } => {
            let mut lines: Vec<AnyView> = items
                .iter()
                .map(|item| {
                    let mark = Text::new("·")
                        .role(TypeRole::Body)
                        .color(SemanticColorRole::Muted);
                    widget(
                        Stack::row(0.0)
                            .gap_step(SpacingStep::Sm)
                            .width(LengthSpec::Fill),
                    )
                    .children((
                        widget(mark).flex_shrink(0.0),
                        widget(body_text(item))
                            .flex_shrink(1.0)
                            .min_width(LengthSpec::Px(0.0)),
                    ))
                    .into_any()
                })
                .collect();
            lines.extend(not_shown(*more, "项"));
            under(label, lines)
        }
        ShownBlock::Table {
            label,
            columns,
            rows,
            more,
        } => {
            let mut content = vec![table(columns, rows)];
            content.extend(not_shown(*more, "行"));
            under(label, content)
        }
        ShownBlock::Button { label, command } => {
            command_button(plugin_id, command, label.to_owned())
        }
    }
}

/// Puts the text of a command into the composer.
fn command_button(plugin_id: &str, command: &str, label: String) -> AnyView {
    let target = target_ids::plugin_command_target_id(plugin_id, command);
    let (plugin_id, command) = (plugin_id.to_owned(), command.to_owned());
    widget(Stack::row(0.0))
        .children(bind_target(
            widget(
                Button::new(label)
                    .kind(ButtonKind::Subtle)
                    .size(ControlSize::Small),
            )
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(PluginMsg::RunCommand {
                    plugin_id: plugin_id.clone(),
                    command: command.clone(),
                }));
            }),
            target,
        ))
        .into_any()
}

fn blocks(plugin_id: &str, shown: &ShownResult) -> Vec<AnyView> {
    let blocks = shown.blocks.iter().map(|it| block(plugin_id, it));
    let cut = shown.is_cut.then(|| hint("内容较长，只显示了一部分"));
    blocks.chain(cut).collect()
}

fn original(result: &OriginalResult) -> AnyView {
    let lines: Vec<AnyView> = result
        .lines
        .iter()
        .map(|line| {
            let mut line = monospace(line.clone());
            line.style.layout_mut().white_space = WhiteSpaceSpec::PreWrap;
            widget(line).into_any()
        })
        .collect();
    widget(column(SpacingStep::Xs))
        .children((
            widget(
                ScrollView::new(ScrollAxes::Vertical)
                    .label("原始结果")
                    .with_layout(|layout| {
                        layout.width = Some(LengthSpec::Fill);
                        layout.min_width = Some(LengthSpec::Px(0.0));
                        layout.max_height = Some(LengthSpec::Px(ORIGINAL_MAX_HEIGHT_PX));
                    }),
            )
            .children(widget(joined()).children(lines)),
            result.is_cut.then(|| hint("只显示了开头的部分")),
        ))
        .into_any()
}

/// Which plugin this is from.
fn from_plugin(name: &str) -> AnyView {
    let name = Text::new(name.to_owned())
        .role(TypeRole::Hint)
        .color(SemanticColorRole::Muted)
        .truncating();
    widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            IconGlyph::new(tabler::PUZZLE)
                .size_role(TypeRole::Hint)
                .role(SemanticColorRole::Muted)
                .decorative(),
        )
        .flex_shrink(0.0),
        widget(name).flex_shrink(1.0).min_width(LengthSpec::Px(0.0)),
    ))
    .into_any()
}

fn heading(title: &str) -> Text {
    wrapped(title, TypeRole::Body, SemanticColorRole::Text).weight(TextWeight::Semibold)
}

fn inset(gap: SpacingStep) -> Stack {
    column(gap).padding_step(SpacingStep::Md, SpacingStep::Md)
}

/// The card in place of the step `row`.
pub(super) fn build_plugin_card<P>(row: P, card: &Arc<PluginCard>) -> AnyView
where
    P: StorePath<Value = TimelineEntryRow> + TimelineEntryRowStoreFields,
{
    let id = row.id().get_untracked();
    let expand_target = target_ids::timeline_expand_target_id(&id);
    let panel_target = target_ids::plugin_card_panel_target_id(&id);
    let panel = card.panel.clone().map(|key| {
        bind_target(
            widget(
                Button::new("在右侧打开")
                    .kind(ButtonKind::Text)
                    .size(ControlSize::Small),
            )
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(PluginMsg::OpenPanel(key.clone())));
            }),
            panel_target,
        )
    });
    let toggle = bind_target(
        widget(
            Button::new("")
                .kind(ButtonKind::Ghost)
                .size(ControlSize::Small),
        )
        .label(move || match row.expanded().get() {
            true => String::from("收起原始结果"),
            false => String::from("查看原始结果"),
        })
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::TimelineToggleExpand(
                id.clone(),
            )));
        }),
        expand_target,
    );
    let shown = card.clone();
    let result = dynamic(
        move || row.expanded().get(),
        move |expanded| {
            expanded
                .then(|| widget(inset(SpacingStep::Xs)).children(original(&shown.original)))
                .into_any()
        },
    );
    let frame = joined();
    let style = frame
        .node_style()
        .surface(SemanticColorRole::Raised)
        .border(SemanticColorRole::BorderSoft, HAIRLINE)
        .radius(RadiusTier::Lg);
    let mut frame = frame.style(style);
    frame = frame.with_layout(|layout| {
        layout.overflow_x = OverflowSpec::Hidden;
    });
    let title = card.shown.title.as_deref();
    widget(joined().padding_xy(0.0, nana_ui::theme::space::XS))
        .children(
            widget(frame).children((
                widget(joined().padding_step(SpacingStep::Md, SpacingStep::Sm))
                    .children(from_plugin(&card.plugin_name)),
                divider(),
                widget(inset(SpacingStep::Sm)).children((
                    title.map(|title| widget(heading(title))),
                    blocks(&card.plugin_id, &card.shown),
                )),
                divider(),
                result,
                widget(
                    Stack::bar(0.0)
                        .gap_step(SpacingRole::Buttons)
                        .align(AlignSpec::Center)
                        .padding_step(SpacingStep::Xs, SpacingStep::Xs)
                        .with_layout(|layout| layout.flex_wrap = FlexWrap::Wrap),
                )
                .children((toggle, widget(Stack::spacer()), panel)),
            )),
        )
        .into_any()
}

fn time_label(at_ms: i64) -> String {
    let today = local_date(current_unix_ms());
    if local_date(at_ms) == today {
        clock_label(at_ms)
    } else {
        moment_label(at_ms, today)
    }
}

/// The right-hand panel of a plugin: the last result of its tool in the conversation.
pub fn build_plugin_panel(store: Store<WorkbenchStore>) -> impl IntoView {
    let plugins = store.plugins();
    dynamic(
        move || {
            let key = plugins.panel().get()?;
            let interfaces = plugins.interfaces().get();
            let (plugin, panel) = key.find(&interfaces)?;
            let commands: Vec<String> = panel.commands().map(str::to_owned).collect();
            Some((plugin.clone(), panel.title.clone(), commands))
        },
        move |shown| {
            let Some((plugin, title, commands)) = shown else {
                return ().into_any();
            };
            let head = widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .align(AlignSpec::Center)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(heading(title).role(TypeRole::Section))
                    .flex_shrink(1.0)
                    .min_width(LengthSpec::Px(0.0)),
                from_plugin(&plugin.name),
            ));
            widget(Stack::fill_column(0.0).min_height(LengthSpec::Px(0.0)))
                .children((
                    widget(
                        joined()
                            .padding_step(super::PANEL_INSET_X, SpacingStep::Sm)
                            .shrink(0.0),
                    )
                    .children(head),
                    panel_body(store, plugin.clone(), commands.clone()),
                ))
                .into_any()
        },
    )
}

fn panel_body(
    store: Store<WorkbenchStore>,
    plugin: ActiveInterface,
    commands: Vec<String>,
) -> impl IntoView {
    let plugins = store.plugins();
    let is_loading = move || store.shell().loading_selection().get().is_some();
    dynamic(
        move || (is_loading(), plugins.panel_result().get()),
        move |(is_loading, result)| {
            if *is_loading {
                return widget(centered_empty_slot())
                    .children(hint("正在读取…"))
                    .into_any();
            }
            let failed = result
                .failed_since
                .then(|| wrapped("上次没有成功", TypeRole::Hint, SemanticColorRole::Warning))
                .map(widget);
            let Some(last) = &result.last else {
                let buttons: Vec<AnyView> = commands
                    .iter()
                    .map(|command| command_button(&plugin.plugin_id, command, command.clone()))
                    .collect();
                return widget(centered_empty_slot())
                    .children((failed, hint_short("这个会话还没有相关结果"), buttons))
                    .into_any();
            };
            widget(
                ScrollView::new(ScrollAxes::Vertical)
                    .label("扩展面板")
                    .with_layout(|layout| {
                        layout.width = Some(LengthSpec::Fill);
                        layout.min_width = Some(LengthSpec::Px(0.0));
                        layout.min_height = Some(LengthSpec::Px(0.0));
                        layout.flex_grow = Some(1.0);
                        layout.flex_shrink = Some(1.0);
                        layout.allow_shrink = true;
                    }),
            )
            .children(
                widget(column(SpacingStep::Md).padding_step(super::PANEL_INSET_X, SpacingStep::Xs))
                    .children((
                        failed,
                        source_line(last),
                        panel_content(&plugin.plugin_id, last),
                    )),
            )
            .into_any()
        },
    )
}

/// In a slot that centres it.
fn hint_short(text: &'static str) -> AnyView {
    widget(
        Text::new(text)
            .role(TypeRole::Hint)
            .color(SemanticColorRole::Muted),
    )
    .into_any()
}

fn source_line(last: &Arc<PanelLayout>) -> AnyView {
    let from = match last.at_ms {
        Some(at_ms) => format!("结果来自 {}", time_label(at_ms)),
        None => String::from("最近一次结果"),
    };
    widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0))
            .with_layout(|layout| layout.flex_wrap = FlexWrap::Wrap),
    )
    .children((
        hint(from),
        widget(Stack::spacer()),
        bind_target(
            widget(
                Button::new("查看步骤")
                    .kind(ButtonKind::Subtle)
                    .size(ControlSize::Small),
            )
            .flex_shrink(0.0)
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(PluginMsg::ShowPanelStep));
            }),
            target_ids::PLUGIN_PANEL_STEP,
        ),
    ))
    .into_any()
}

fn panel_content(plugin_id: &str, last: &Arc<PanelLayout>) -> AnyView {
    if let Some(shown) = &last.shown {
        return widget(column(SpacingStep::Sm))
            .children(blocks(plugin_id, shown))
            .into_any();
    }
    let open = signal(false);
    let last = last.clone();
    widget(column(SpacingStep::Sm))
        .children((
            hint("这份结果无法显示"),
            widget(Stack::row(0.0)).children(bind_target(
                widget(
                    Button::new("")
                        .kind(ButtonKind::Subtle)
                        .size(ControlSize::Small),
                )
                .label(move || match open.get() {
                    true => String::from("收起原始结果"),
                    false => String::from("查看原始结果"),
                })
                .on_cx(move |_, _: &Activate, _| open.update(|open| *open = !*open)),
                target_ids::PLUGIN_PANEL_ORIGINAL,
            )),
            dynamic(
                move || open.get(),
                move |open| open.then(|| original(&last.original)).into_any(),
            ),
        ))
        .into_any()
}
