use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, dynamic, status_badge, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, ControlSize, IconGlyph, LengthSpec,
    MenuItemMark, NodeStyle, PopoverPlacement, SemanticColorRole, Stack, StatusBar, StatusTone,
    Text,
};
use nana_ui::theme::{SpacingStep, TypeRole};

use crate::messages::{ConversationMsg, ShellMsg};
use crate::store::{
    ConversationStoreStoreFields, SettingsStoreStoreFields, ShellStoreStoreFields,
    ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::target_ids::{self, bind_target};

pub fn build_composer_status_bar(store: Store<WorkbenchStore>) -> impl IntoView {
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
                            .kind(ButtonKind::Text)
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
            let trigger_label_for_text = compute_label.clone();

            let mut trigger_text = Text::new("")
                .role(TypeRole::Hint)
                .color(SemanticColorRole::Muted)
                .truncating();
            {
                let layout = trigger_text.style.layout_mut();
                layout.min_width = Some(LengthSpec::Px(0.0));
                layout.flex_shrink = Some(1.0);
            }

            let trigger_view = widget(
                Stack::row(0.0)
                    .gap_step(SpacingStep::Xxs)
                    .align(AlignSpec::Center)
                    .shrink(1.0)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(trigger_text).value(trigger_label_for_text),
                widget(
                    IconGlyph::new(tabler::CHEVRON_DOWN)
                        .size_role(TypeRole::Hint)
                        .role(SemanticColorRole::Muted)
                        .decorative(),
                ),
            ));

            let mut trigger_style = NodeStyle::default();
            {
                let layout = trigger_style.layout_mut();
                layout.min_width = Some(LengthSpec::Px(0.0));
                layout.flex_shrink = Some(1.0);
            }

            bind_target(
                widget(
                    ActionMenu::new()
                        .bare_trigger(true)
                        .placement(PopoverPlacement::Top)
                        .trigger_style(trigger_style),
                )
                .label(move || Arc::<str>::from(format!("切换项目：{}", compute_label())))
                .trigger(trigger_view)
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
            status_badge(move || {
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
                    Arc::from(label)
                } else {
                    Arc::from(format!("远程：{label}"))
                }
            })
            .tone(move || match shell.remote_state_label().get().trim() {
                "error" | "failed" => StatusTone::Danger,
                "disabled" | "stopped" => StatusTone::Neutral,
                "starting" | "pairing" => StatusTone::Warning,
                "ready" | "idle" | "running" | "connected" | "" => StatusTone::Success,
                _ => StatusTone::Neutral,
            })
            .compact(true)
        },
    );

    let branch_button = when(
        move || {
            !shell.active_project_id().get().is_empty()
                && tools.git_is_repo().get()
                && !tools.git_branch().get().trim().is_empty()
        },
        move || {
            bind_target(
                widget(
                    Button::new("")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small)
                        .icon(tabler::GIT_BRANCH),
                )
                .flex_shrink(1.0)
                .min_width(LengthSpec::Px(0.0))
                .label(move || tools.git_branch().get().trim().to_owned())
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
        btn
    })
    .flex_shrink(1.0)
    .min_width(LengthSpec::Px(0.0))
    .visible(move || {
        settings.total_tokens().get() > 0
            || conv.telemetry_context_window().get() > 0
            || settings.cache_hit_label().get().trim() != "--"
            || conv.telemetry_cost_label().get() != "$0.00"
    })
    .disabled(move || {
        let active_task = shell.active_task_id().get();
        let generating = !active_task.is_empty()
            && conv
                .generating_task_ids()
                .get()
                .iter()
                .any(|id| id == &active_task);
        generating || conv.timeline_entries().is_empty()
    })
    .bind(move |btn| {
        let high = conv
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
        let used = conv.telemetry_context_used_tokens().get();
        let window = conv.telemetry_context_window().get();
        let pct = conv.telemetry_context_percent().get();
        let cache = settings.cache_hit_label().get();
        let cost = conv.telemetry_cost_label().get();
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

    widget(StatusBar::new().label("工作区上下文状态").chrome(false)).children((
        left_group,
        widget(Stack::spacer()),
        telemetry_readout,
    ))
}

fn format_compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{}k", (tokens + 500) / 1_000)
    } else {
        format!("{tokens}")
    }
}
