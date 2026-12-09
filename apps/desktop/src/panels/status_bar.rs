use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, IntoView, Store, StoreList, StorePath, dynamic, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, ControlSize, JustifySpec, LengthSpec,
    MenuItemMark, NodeStyle, OverflowSpec, PopoverPlacement, SemanticColorRole, Stack, StatusBar,
    Text,
};
use nana_ui::theme::{RadiusTier, SpacingStep, TypeRole};

use crate::messages::{ConversationMsg, ShellMsg};
use crate::store::{
    ConversationStoreStoreFields, GitStoreStoreFields, LiveStreamStoreStoreFields,
    SettingsStoreStoreFields, ShellStoreStoreFields, TimelineStoreStoreFields,
    ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::target_ids::{self, bind_target};

pub fn build_composer_footer_bar(
    store: Store<WorkbenchStore>,
    trailing_pickers: AnyView,
) -> impl IntoView {
    let shell = store.shell();
    let tools = store.tools();
    let settings = store.settings();
    let project_control = dynamic(
        move || shell.projects().get(),
        move |projects| {
            if projects.is_empty() {
                return bind_target(
                    widget(
                        Button::new("绑定本地项目")
                            .kind(ButtonKind::Ghost)
                            .size(ControlSize::Small)
                            .icon(tabler::FOLDER_PLUS),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ShellMsg::PickProjectFolder,
                        ));
                    }),
                    target_ids::STATUS_PROJECT_OPEN,
                )
                .into_any();
            }

            let label_projects = projects.clone();
            let compute_label = move || {
                let active_id = shell.active_project_id().get();
                label_projects
                    .iter()
                    .find(|project| project.id == active_id)
                    .map(|project| project.name.clone())
                    .unwrap_or_else(|| String::from("选择本地项目"))
            };
            let trigger_label_for_menu = compute_label.clone();

            let mut trigger_style = NodeStyle {
                foreground: Some(SemanticColorRole::Muted),
                ..Default::default()
            };
            {
                let layout = trigger_style.layout_mut();
                layout.min_width = Some(LengthSpec::Px(0.0));
                layout.max_width = Some(LengthSpec::Px(220.0));
                layout.flex_shrink = Some(1.0);
            }

            bind_target(
                widget(
                    ActionMenu::new()
                        .picker_trigger(Some(tabler::FOLDER), "选择本地项目")
                        .trigger_kind(ButtonKind::Ghost)
                        .placement(PopoverPlacement::Top)
                        .trigger_style(trigger_style),
                )
                .label(move || Arc::<str>::from(trigger_label_for_menu()))
                .accessible_name(move || Arc::<str>::from(format!("切换项目：{}", compute_label())))
                .with(|menu| {
                    for project in projects {
                        let id = project.id.clone();
                        let active_check_id = id.clone();
                        let hint = nana_ui::path::display_path(&project.workspace_path, false);
                        let item_target = target_ids::status_project_item_target_id(&id);
                        menu.add(bind_target(
                            widget(
                                ActionMenuItem::new(project.name.clone())
                                    .leading(tabler::FOLDER)
                                    .hint(hint),
                            )
                            .bind(move |item| {
                                item.mark = MenuItemMark::Radio(
                                    shell.active_project_id().get() == active_check_id,
                                );
                            })
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ShellMsg::SelectProject(id.clone()),
                                ));
                            }),
                            item_target,
                        ));
                    }
                    menu.add(bind_target(
                        widget(
                            ActionMenuItem::new("打开本地项目目录...").leading(tabler::FOLDER_PLUS),
                        )
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ShellMsg::PickProjectFolder,
                            ));
                        }),
                        target_ids::STATUS_PROJECT_OPEN,
                    ));
                }),
                target_ids::STATUS_PROJECT_PICKER,
            )
            .into_any()
        },
    );

    let remote_indicator = when(
        move || shell.remote_host_enabled().get(),
        move || {
            let dot = dynamic(
                move || match shell.remote_state_label().get().trim() {
                    "error" | "failed" => SemanticColorRole::Danger,
                    "starting" | "pairing" => SemanticColorRole::Accent,
                    "connected" => SemanticColorRole::Success,
                    _ => SemanticColorRole::Muted,
                },
                |role| {
                    widget(
                        Stack::row(0.0)
                            .width(LengthSpec::Px(6.0))
                            .height(LengthSpec::Px(6.0))
                            .radius(RadiusTier::Full)
                            .shrink(0.0)
                            .surface(*role),
                    )
                },
            );
            let text = widget(
                Text::new("")
                    .role(TypeRole::Meta)
                    .color(SemanticColorRole::Muted)
                    .nowrap(true),
            )
            .flex_shrink(0.0)
            .value(move || {
                let state = shell.remote_state_label().get();
                let trimmed = state.trim();
                let label = match trimmed {
                    "" => "已启用",
                    "ready" | "idle" | "running" => "已就绪",
                    "starting" => "启动中",
                    "pairing" => "配对中",
                    "connected" => "已连接",
                    "disabled" | "stopped" => "已停用",
                    "error" | "failed" => "异常",
                    other => other,
                };
                if trimmed.is_empty() {
                    String::from(label)
                } else {
                    format!("远程 · {label}")
                }
            });
            widget(
                Stack::row(0.0)
                    .gap_step(SpacingStep::Xs)
                    .align(AlignSpec::Center)
                    .shrink(0.0),
            )
            .children((dot, text))
        },
    );

    let branch_button = when(
        move || {
            !shell.active_project_id().get().is_empty()
                && tools.git().git_is_repo().get()
                && !tools.git().git_branch().get().trim().is_empty()
        },
        move || {
            bind_target(
                widget({
                    let mut btn = Button::new("")
                        .kind(ButtonKind::Ghost)
                        .size(ControlSize::Small)
                        .icon(tabler::GIT_BRANCH);
                    btn.style.foreground = Some(SemanticColorRole::Muted);
                    btn.style.layout_mut().text_overflow_ellipsis = true;
                    btn
                })
                .flex_shrink(1.0)
                .min_width(LengthSpec::Px(0.0))
                .label(move || tools.git().git_branch().get().trim().to_owned())
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        ShellMsg::SelectTab(WorkbenchTab::Diff),
                    ));
                }),
                target_ids::STATUS_BRANCH_BUTTON,
            )
        },
    );

    let left_group = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((project_control, branch_button, remote_indicator));

    let conv = store.conversation();
    let telemetry_readout = widget({
        let mut btn = Button::new("")
            .kind(ButtonKind::Text)
            .size(ControlSize::Small)
            .icon(tabler::PACKAGE);
        btn.accessible_name = String::from("压缩当前会话上下文");
        btn.style.layout_mut().text_overflow_ellipsis = true;
        btn
    })
    .flex_shrink(1.0)
    .min_width(LengthSpec::Px(0.0))
    .visible(move || {
        settings.total_tokens().get() > 0
            || conv.timeline().telemetry_context_window().get() > 0
            || settings.cache_hit_label().get().trim() != "--"
            || conv.timeline().telemetry_cost_label().get() != "$0.00"
    })
    .disabled(move || {
        let active_task = shell.active_task_id().get();
        let generating = !active_task.is_empty()
            && conv
                .live()
                .generating_task_ids()
                .get()
                .iter()
                .any(|id| id == &active_task);
        generating || conv.timeline().timeline_entries().is_empty()
    })
    .bind(move |btn| {
        let high = conv
            .timeline()
            .telemetry_context_percent()
            .get()
            .is_some_and(|pct| pct >= 80);
        btn.style.foreground = Some(if high {
            SemanticColorRole::Warning
        } else {
            SemanticColorRole::Muted
        });
    })
    .label(move || {
        let used = conv.timeline().telemetry_context_used_tokens().get();
        let window = conv.timeline().telemetry_context_window().get();
        let pct = conv.timeline().telemetry_context_percent().get();
        let cache = settings.cache_hit_label().get();
        let cost = conv.timeline().telemetry_cost_label().get();
        let ctx_part = match (window > 0, pct) {
            (true, Some(p)) => format!(
                "上下文 {p}% ({}/{})",
                format_compact_tokens(used),
                format_compact_tokens(window)
            ),
            _ => {
                let total = settings.total_tokens().get();
                format!("{} 词元", format_compact_tokens(total))
            }
        };
        format!("{ctx_part} · 缓存 {cache} · {cost}")
    })
    .on_cx(|_, _: &Activate, cx| {
        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
            ConversationMsg::CompactActiveSession,
        ));
    });

    let right_group = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xxs)
            .align(AlignSpec::Center)
            .justify(JustifySpec::End)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((telemetry_readout, trailing_pickers));

    widget(StatusBar::new().label("工作区上下文状态").chrome(false)).children(
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingStep::Xs)
                .justify(JustifySpec::SpaceBetween)
                .align(AlignSpec::Center)
                .width(LengthSpec::Fill)
                .min_width(LengthSpec::Px(0.0))
                .with_layout(|layout| {
                    layout.overflow_x = OverflowSpec::Hidden;
                }),
        )
        .children((left_group, widget(Stack::spacer()), right_group)),
    )
}

pub(crate) fn format_compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{}k", (tokens + 500) / 1_000)
    } else {
        format!("{tokens}")
    }
}
