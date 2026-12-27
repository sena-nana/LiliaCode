//! The local extensions: what each brings, what it may do, and the form for a new one.

use std::sync::Arc;

use lilia_contracts::{PluginUi, UiPart, UiProblem, UiProblemReason, UiRefusal};
use lilia_harness::{InterfaceChoice, PluginConsent, PluginContents};
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, IntoView, SettingsRowElExt, Signal, Store, StoreList, StorePath, callout, dynamic,
    group_row_on_line, inline_expansion, segmented_option, settings_group, settings_row, signal,
    status_badge, switch, text_input, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, JustifySpec, LengthSpec, SegmentedOptionChosen, SemanticColorRole, Stack,
    StatusTone, Text, ToggleChanged,
};
use nana_ui::theme::{SpacingStep, TypeRole};

use crate::messages::{DesktopMessage, PendingConfirmAction, PluginMsg, SettingsMsg, ShellMsg};
use crate::panels::project_command::{monospace, wrapped};
use crate::panels::{single_line_segmented, surface_item_card, tool_consent, truncating_text};
use crate::store::{
    PluginsStoreStoreFields, SettingsStoreStoreFields, UserPluginRow, UserPluginRowStoreFields,
    WorkbenchStore, WorkbenchStoreStoreFields,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};

use super::{
    danger_small_button, is_valid_plugin_id, list_section_column, primary_small_button,
    reactive_tag, section_heading, settings_empty_card, settings_footer_bar, settings_item_header,
    settings_row_actions_bar, settings_section_column, subtle_small_button,
};

/// Keeps the descriptions of tools below each other.
const TOOL_NAME_WIDTH_PX: f32 = 150.0;
const PART_WIDTH_PX: f32 = 48.0;

pub(super) fn build_extensions_management_view(store: Store<WorkbenchStore>) -> impl IntoView {
    widget(settings_section_column()).children((installed(store), scaffold_form(store)))
}

fn scaffold_form(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let kind_pills = bind_target(
        single_line_segmented("运行方式").children((
            segmented_option("独立进程")
                .selected(move || settings.draft_plugin_kind().get() != "rust_crate")
                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(SettingsMsg::SetDraftPluginKind(
                        "process",
                    )));
                }),
            segmented_option("原生模块")
                .selected(move || settings.draft_plugin_kind().get() == "rust_crate")
                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(SettingsMsg::SetDraftPluginKind(
                        "rust_crate",
                    )));
                }),
        )),
        target_ids::PLUGINS_KIND,
    );

    settings_group(
        Some(String::from("创建本地扩展")),
        vec![
            group_row_on_line(
                settings_row("扩展标识")
                    .hint("2~48 个字符，支持小写字母、数字、连字符和下划线")
                    .stacked(true)
                    .error(move || {
                        let raw = settings.draft_plugin_id().get();
                        let trimmed = raw.trim();
                        (!trimmed.is_empty() && !is_valid_plugin_id(trimmed))
                            .then(|| Arc::from("扩展标识需为 2~48 位小写字母、数字、- 或 _"))
                    })
                    .control(bind_target(
                        text_input()
                            .placeholder("如 my-custom-tool")
                            .model(settings.draft_plugin_id())
                            .bind(move |inp| {
                                let raw = settings.draft_plugin_id().get();
                                let trimmed = raw.trim();
                                inp.invalid = !trimmed.is_empty() && !is_valid_plugin_id(trimmed);
                            }),
                        target_ids::PLUGINS_ID,
                    )),
            ),
            group_row_on_line(
                settings_row("扩展名称").stacked(true).control(bind_target(
                    text_input()
                        .placeholder("扩展显示名称")
                        .model(settings.draft_plugin_name()),
                    target_ids::PLUGINS_NAME,
                )),
            ),
            group_row_on_line(
                settings_row("扩展描述（可选）")
                    .stacked(true)
                    .control(bind_target(
                        text_input()
                            .placeholder("简要描述该扩展提供的能力")
                            .model(settings.draft_plugin_description()),
                        target_ids::PLUGINS_DESCRIPTION,
                    )),
            ),
            group_row_on_line(settings_row("运行方式").control(kind_pills)),
        ],
    )
    .footer(
        widget(settings_footer_bar()).children(
            bind_target(
                primary_small_button("创建扩展模板"),
                target_ids::PLUGINS_SCAFFOLD,
            )
            .disabled(move || {
                !is_valid_plugin_id(&settings.draft_plugin_id().get())
                    || settings.draft_plugin_name().get().trim().is_empty()
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(SettingsMsg::ScaffoldPlugin));
            }),
        ),
    )
}

fn installed(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    widget(list_section_column()).children((
        section_heading("已安装的本地扩展"),
        when(
            move || settings.user_plugins_unread().get(),
            || {
                callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, || {
                    String::from("扩展没有读取成功")
                })
                .trailing(
                    bind_target(subtle_small_button("再试一次"), target_ids::PLUGINS_RETRY).on_cx(
                        |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                SettingsMsg::RefreshRuntime,
                            ));
                        },
                    ),
                )
            },
        ),
        settings_empty_card(
            move || settings.user_plugins().is_empty() && !settings.user_plugins_unread().get(),
            "暂无本地扩展",
            "可在下方创建扩展模板，或在主目录扩展目录下放置合规扩展包。",
        ),
        settings
            .user_plugins()
            .keyed(|plugin| plugin.plugin_id.clone())
            .each(move |plugin| plugin_card(store, plugin)),
    ))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PluginState {
    Invalid,
    AwaitsConsent,
    Stopped,
    Ready,
}

impl PluginState {
    fn of(plugin: &UserPluginRow) -> Self {
        if !plugin.valid {
            Self::Invalid
        } else if plugin.start.is_some() && plugin.consent != PluginConsent::Allowed {
            Self::AwaitsConsent
        } else if plugin.disabled {
            Self::Stopped
        } else {
            Self::Ready
        }
    }

    fn badge(self) -> (&'static str, StatusTone) {
        match self {
            Self::Invalid => ("校验未通过", StatusTone::Danger),
            Self::AwaitsConsent => ("未允许", StatusTone::Warning),
            Self::Stopped => ("已停用", StatusTone::Neutral),
            Self::Ready => ("已就绪", StatusTone::Success),
        }
    }
}

/// Which parts of a card are open.
#[derive(Clone, Copy)]
struct Opened {
    contents: Signal<bool>,
    permissions: Signal<bool>,
    problems: Signal<bool>,
}

fn plugin_card<P>(store: Store<WorkbenchStore>, plugin: P) -> impl IntoView
where
    P: StorePath<Value = UserPluginRow> + UserPluginRowStoreFields + Sync,
{
    let state = move || PluginState::of(&plugin.get());
    let opened = Opened {
        contents: signal(false),
        permissions: signal(false),
        problems: signal(false),
    };
    let mut path = monospace(String::new());
    path = path.truncating();
    let id = plugin.plugin_id().get_untracked();
    widget(surface_item_card(SpacingStep::Sm)).children((
        widget(settings_item_header()).children((
            truncating_text(plugin.name()).foreground(Some(SemanticColorRole::Text)),
            widget(path)
                // The name keeps its place longer.
                .flex_shrink(1000.0)
                .min_width(LengthSpec::Px(0.0))
                .value(move || nana_ui::path::display_path(plugin.path().get(), false)),
            widget(Stack::spacer()),
            reactive_tag(move || format!("v{}", plugin.version().get())),
            status_badge(move || Arc::from(state().badge().0))
                .tone(move || state().badge().1)
                .compact(true),
        )),
        when(
            move || {
                state() == PluginState::AwaitsConsent
                    && plugin.consent().get() == PluginConsent::Changed
            },
            || {
                callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, || {
                    String::from("启动命令或不询问的工具有变化，需要重新允许")
                })
                .quiet()
            },
        ),
        when(
            move || !plugin.errors_summary().get().trim().is_empty(),
            move || {
                callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, move || {
                    plugin.errors_summary().get()
                })
                .quiet()
            },
        ),
        dynamic(
            move || {
                let command = plugin.start().get().map(|start| start.command);
                let consent = plugin.consent().get();
                (
                    plugin.valid().get(),
                    consent,
                    command,
                    plugin.contents().get(),
                )
            },
            {
                let id = id.clone();
                move |(valid, _, command, contents): &(bool, _, Option<String>, _)| {
                    let command = command.as_deref();
                    valid
                        .then(|| described(store, plugin, &id, command, contents, opened))
                        .into_any()
                }
            },
        ),
        dynamic(
            move || {
                let is_there = !plugin.path().get().is_empty();
                (state(), plugin.contents().get().loaded, is_there)
            },
            move |(state, is_loaded, is_there)| actions(plugin, &id, *state, *is_loaded, *is_there),
        ),
    ))
}

fn column(gap: SpacingStep) -> Stack {
    Stack::column(0.0)
        .gap_step(gap)
        .width(LengthSpec::Fill)
        .min_width(LengthSpec::Px(0.0))
}

fn described<P>(
    store: Store<WorkbenchStore>,
    plugin: P,
    plugin_id: &str,
    command: Option<&str>,
    contents: &PluginContents,
    opened: Opened,
) -> AnyView
where
    P: StorePath<Value = UserPluginRow> + UserPluginRowStoreFields + Sync,
{
    let is_allowed = plugin.consent().get_untracked() == PluginConsent::Allowed;
    let is_on = move || plugin.contents().get().interface_choice == InterfaceChoice::On;
    widget(column(SpacingStep::Xs))
        .children((
            contents_row(contents, opened.contents),
            permissions_row(command, contents, is_allowed, opened.permissions),
            interface_part(
                store,
                plugin_id,
                contents,
                is_allowed,
                is_on,
                opened.problems,
            ),
        ))
        .into_any()
}

fn expandable(
    label: String,
    color: SemanticColorRole,
    open: Signal<bool>,
    content: impl IntoView,
) -> AnyView {
    inline_expansion(label, open, content)
        .label_style(move |label| label.role(TypeRole::Hint).color(color))
        .on_toggle(move |next| open.set(next))
        .into_any()
}

fn contents_row(contents: &PluginContents, open: Signal<bool>) -> AnyView {
    let none = PluginUi::default();
    let ui = match &contents.interface {
        Some(Ok(ui)) => ui,
        _ => &none,
    };
    let counts = [
        (contents.tools.len(), "工具"),
        (ui.commands.len(), "命令"),
        (ui.cards.len(), "卡片"),
        (ui.panels.len(), "面板"),
    ];
    let counts = counts.iter().filter(|(count, _)| *count > 0);
    let counts: Vec<String> = counts
        .map(|(count, what)| format!("{count} 个{what}"))
        .collect();
    if counts.is_empty() {
        return ().into_any();
    }
    let names = |names: Vec<&str>| names.join("、");
    let parts = [
        (
            "工具",
            names(contents.tools.iter().map(|it| it.name.as_str()).collect()),
        ),
        (
            "命令",
            names(ui.commands.iter().map(|it| it.name.as_str()).collect()),
        ),
        (
            "卡片",
            names(ui.cards.iter().map(|it| it.tool.as_str()).collect()),
        ),
        (
            "面板",
            names(ui.panels.iter().map(|it| it.title.as_str()).collect()),
        ),
    ];
    let parts: Vec<AnyView> = parts
        .into_iter()
        .filter(|(_, names)| !names.is_empty())
        .map(|(part, names)| {
            let mut part = wrapped(part, TypeRole::Hint, SemanticColorRole::Muted);
            part.style.layout_mut().width = Some(LengthSpec::Px(PART_WIDTH_PX));
            widget(Stack::row(0.0).width(LengthSpec::Fill))
                .children((
                    widget(part).flex_shrink(0.0),
                    widget(wrapped(names, TypeRole::Hint, SemanticColorRole::Text))
                        .flex_shrink(1.0)
                        .min_width(LengthSpec::Px(0.0)),
                ))
                .into_any()
        })
        .collect();
    expandable(
        format!("提供的内容：{}", counts.join(" · ")),
        SemanticColorRole::Muted,
        open,
        widget(column(SpacingStep::Xs)).children(parts),
    )
}

fn permissions_row(
    command: Option<&str>,
    contents: &PluginContents,
    is_allowed: bool,
    open: Signal<bool>,
) -> AnyView {
    let unasked = contents.tools.iter().filter(|tool| !tool.asks).count();
    let (summary, color) = match unasked {
        0 => (String::from("使用前询问"), SemanticColorRole::Muted),
        count => (
            format!("{count} 个工具使用时不询问"),
            SemanticColorRole::Warning,
        ),
    };
    let tools: Vec<AnyView> = contents
        .tools
        .iter()
        .map(|tool| {
            let mut name = monospace(tool.name.clone()).color(SemanticColorRole::Text);
            name.style.layout_mut().width = Some(LengthSpec::Px(TOOL_NAME_WIDTH_PX));
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .align(AlignSpec::Center)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(name).flex_shrink(0.0),
                truncating_text(tool.description.clone())
                    .foreground(Some(SemanticColorRole::Muted)),
                widget(Stack::spacer()),
                tool_consent(tool.asks),
            ))
            .into_any()
        })
        .collect();
    let mut notes = Vec::new();
    if contents.gives_context {
        notes.push("会向代理提供背景信息");
    }
    if command.is_some() {
        notes.push("程序以你的用户权限运行，没有隔离；之后修改它的文件不会再询问");
    }
    let notes = (!notes.is_empty()).then(|| {
        let notes = notes.join(" · ");
        widget(wrapped(notes, TypeRole::Hint, SemanticColorRole::Text))
    });
    let command: Vec<AnyView> = command
        .into_iter()
        .flat_map(|command| command.split('\n'))
        .map(|line| widget(monospace(line.to_owned())).into_any())
        .collect();
    let label = format!("权限：{summary}");
    let content = widget(column(SpacingStep::Xs));
    if !is_allowed {
        // What is to be allowed is not hidden behind a click.
        let label = widget(wrapped(label, TypeRole::Hint, color));
        return content.children((label, tools, command, notes)).into_any();
    }
    expandable(
        label,
        color,
        open,
        content.children((tools, command, notes)),
    )
}

fn interface_part(
    store: Store<WorkbenchStore>,
    plugin_id: &str,
    contents: &PluginContents,
    is_allowed: bool,
    is_on: impl Fn() -> bool + Copy + Send + 'static,
    open: Signal<bool>,
) -> AnyView {
    let note = |text: &'static str| {
        widget(wrapped(text, TypeRole::Hint, SemanticColorRole::Warning)).into_any()
    };
    let ui = match &contents.interface {
        None => return ().into_any(),
        Some(Err(UiRefusal::UnsupportedVersion(_))) => {
            return note("界面需要更新的 LiliaCode，工具仍可使用");
        }
        Some(Err(_)) => return note("界面内容无法读取，工具仍可使用"),
        Some(Ok(ui)) => ui,
    };
    let problems = (!ui.problems.is_empty()).then(|| {
        let problems = ui.problems.iter().map(problem_text);
        let problems: Vec<AnyView> = problems
            .map(|text| widget(wrapped(text, TypeRole::Hint, SemanticColorRole::Muted)).into_any())
            .collect();
        expandable(
            format!("有 {} 项界面内容没有启用", ui.problems.len()),
            SemanticColorRole::Warning,
            open,
            widget(column(SpacingStep::Xs)).children(problems),
        )
    });
    let id = plugin_id.to_owned();
    let choice = (contents.loaded && is_allowed && !ui.is_empty()).then(|| {
        let label = Text::new("在会话中显示它的界面").role(TypeRole::Body);
        let target = format!("{}{id}", target_ids::PLUGINS_INTERFACE_PREFIX);
        let switching = store.plugins().switching();
        let wanted = {
            let id = id.clone();
            move || switching.with(|switching| switching.get(&id).copied())
        };
        let is_wanted = wanted.clone();
        let is_changing = wanted.clone();
        let changing = when(
            move || wanted().is_some(),
            || {
                widget(
                    Text::new("正在切换…")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Muted),
                )
            },
        );
        let toggle = switch("")
            .checked(move || is_wanted().unwrap_or_else(is_on))
            .disabled(move || is_changing().is_some())
            .on_cx(move |_, toggled: &ToggleChanged, cx| {
                if toggled.checked != is_on() {
                    cx.dispatch_program_all(DesktopMessage::from(PluginMsg::ShowInterface {
                        plugin_id: id.clone(),
                        shown: toggled.checked,
                    }));
                }
            });
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingStep::Sm)
                .align(AlignSpec::Center),
        )
        .children((
            widget(label),
            widget(Stack::spacer()),
            changing,
            bind_target_dynamic(toggle, target),
        ))
    });
    let changed =
        (contents.interface_choice == InterfaceChoice::Changed).then(|| note("界面有变化，已关闭"));
    widget(column(SpacingStep::Xs))
        .children((problems, choice, changed))
        .into_any()
}

fn problem_text(problem: &UiProblem) -> String {
    let part = match problem.part {
        UiPart::Command => "命令",
        UiPart::Card => "卡片",
        UiPart::Panel => "面板",
        UiPart::Other => "内容",
    };
    let reason = match &problem.reason {
        UiProblemReason::Malformed(_) if problem.part == UiPart::Other => "这个版本不认识",
        UiProblemReason::Malformed(_) => "写法不正确",
        UiProblemReason::Text => "有文字为空、过长或不能使用",
        UiProblemReason::TooMany => "超过数量上限",
        UiProblemReason::Duplicate => "与另一项重复",
        UiProblemReason::UnknownTool => "用到的工具不属于这个扩展",
        UiProblemReason::UnknownCommand => "用到的命令不属于这个扩展",
        UiProblemReason::BuiltInCommand => "扩展的编号与内置命令相同",
        UiProblemReason::PromptStart => "文字不能以 / 或 {{输入}} 开头",
    };
    match problem.name.as_str() {
        "" => format!("{part}：{reason}"),
        name => format!("{part}“{name}”：{reason}"),
    }
}

fn actions<P>(plugin: P, id: &str, state: PluginState, is_loaded: bool, is_there: bool) -> AnyView
where
    P: StorePath<Value = UserPluginRow> + UserPluginRowStoreFields + Sync,
{
    let action = |label: &str, prefix: &str, message: fn(String) -> SettingsMsg| {
        let of_plugin = id.to_owned();
        bind_target_dynamic(subtle_small_button(label), format!("{prefix}{id}"))
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(message(of_plugin.clone())));
            })
            .into_any()
    };
    let validate = || {
        action(
            "校验",
            target_ids::PLUGINS_VALIDATE_PREFIX,
            SettingsMsg::ValidatePlugin,
        )
    };
    let start = |label| {
        action(
            label,
            target_ids::PLUGINS_RELOAD_PREFIX,
            SettingsMsg::ReloadPlugin,
        )
    };
    let stop = || {
        action(
            "停用",
            target_ids::PLUGINS_UNLOAD_PREFIX,
            SettingsMsg::UnloadPlugin,
        )
    };
    let mut buttons = match state {
        PluginState::Invalid => vec![validate()],
        PluginState::AwaitsConsent => vec![
            bind_target_dynamic(
                primary_small_button("允许运行"),
                format!("{}{id}", target_ids::PLUGINS_ALLOW_PREFIX),
            )
            .on_cx(move |_, _: &Activate, cx| {
                if let Some(seen) = plugin.start().get_untracked() {
                    cx.dispatch_program_all(DesktopMessage::from(SettingsMsg::AllowPlugin(seen)));
                }
            })
            .into_any(),
        ],
        PluginState::Stopped => vec![start("启用")],
        PluginState::Ready => vec![validate(), start("热重载"), stop()],
    };
    if is_loaded && state != PluginState::Ready {
        // The version from before the change goes on.
        buttons.push(stop());
    }
    if is_there {
        let of_plugin = id.to_owned();
        buttons.push(
            bind_target_dynamic(
                danger_small_button("删除"),
                format!("{}{id}", target_ids::PLUGINS_DELETE_PREFIX),
            )
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::RequestConfirm(
                    PendingConfirmAction::DeleteUserPlugin(of_plugin.clone()),
                )));
            })
            .into_any(),
        );
    }
    let bar = settings_row_actions_bar();
    let bar = match state {
        PluginState::AwaitsConsent | PluginState::Stopped => bar.justify(JustifySpec::End),
        PluginState::Invalid | PluginState::Ready => bar,
    };
    widget(bar).children(buttons).into_any()
}
