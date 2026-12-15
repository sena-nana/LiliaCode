use std::sync::Arc;
use std::time::Duration;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, IntoProp, IntoView, Store, StoreList, StorePath, divider, dynamic, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, ControlSize, JustifySpec, LengthSpec,
    LineCap, MenuItemMark, NodePainter, NodeStyle, OverflowSpec, PaintColor, PaintContext,
    PaintPath, Painter, Popover, PopoverAlignment, PopoverPlacement, SemanticColorRole, Stack,
    StatusBar, StrokeStyle, Text,
};
use nana_ui::theme::{RadiusTier, SpacingStep, TextWeight, TypeRole};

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
                        .alignment(PopoverAlignment::Start)
                        .width(216.0)
                        .trigger_style(trigger_style),
                )
                .label(move || Arc::<str>::from(trigger_label_for_menu()))
                .accessible_name(move || Arc::<str>::from(format!("切换项目：{}", compute_label())))
                .with(|menu| {
                    for project in projects {
                        let id = project.id.clone();
                        let active_check_id = id.clone();
                        let item_target = target_ids::status_project_item_target_id(&id);
                        menu.add(bind_target(
                            widget(ActionMenuItem::new(project.name.clone()))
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
                    menu.add(divider());
                    menu.add(bind_target(
                        widget(ActionMenuItem::new("打开本地项目...").leading(tabler::FOLDER_PLUS))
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

    let context_ring = build_context_ring_popover(store);

    let right_group = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xxs)
            .align(AlignSpec::Center)
            .justify(JustifySpec::End)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((trailing_pickers, context_ring));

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

#[derive(Clone, Copy)]
struct ContextRingPainter {
    ratio: f32,
    tone: SemanticColorRole,
}

impl Painter for ContextRingPainter {
    fn paint(&self, cx: &mut PaintContext<'_>) {
        let [w, h] = cx.size();
        let cx_pt = w * 0.5;
        let cy_pt = h * 0.5;
        let radius = ((w.min(h) * 0.5) - 4.5).max(4.0);

        let mut track = PaintPath::new();
        track.arc(cx_pt, cy_pt, radius, 0.0, std::f32::consts::TAU);
        cx.stroke_path(
            &track,
            StrokeStyle::new(1.75),
            PaintColor::Role(SemanticColorRole::Border),
        );

        let ratio = self.ratio.clamp(0.0, 1.0);
        if ratio > 0.0 {
            let mut arc = PaintPath::new();
            arc.arc(
                cx_pt,
                cy_pt,
                radius,
                -std::f32::consts::FRAC_PI_2,
                std::f32::consts::TAU * ratio,
            );
            cx.stroke_path(
                &arc,
                StrokeStyle::new(1.85).cap(LineCap::Round),
                PaintColor::Role(self.tone),
            );
        }
    }

    fn paint_key(&self) -> u64 {
        let tone_tag: u64 = match self.tone {
            SemanticColorRole::Danger => 3,
            SemanticColorRole::Warning => 2,
            SemanticColorRole::Accent => 1,
            _ => 0,
        };
        (u64::from(self.ratio.to_bits()) << 4) | tone_tag
    }
}

fn context_ring_metrics(store: Store<WorkbenchStore>) -> (f32, SemanticColorRole) {
    let conv = store.conversation();
    let used = conv.timeline().telemetry_context_used_tokens().get();
    let window = conv.timeline().telemetry_context_window().get();
    let pct = conv.timeline().telemetry_context_percent().get();
    let ratio = match (window > 0, pct) {
        (true, Some(p)) => (p as f32 / 100.0).clamp(0.0, 1.0),
        (true, None) => (used as f32 / window as f32).clamp(0.0, 1.0),
        _ => 0.0,
    };
    let tone = match pct {
        Some(p) if p >= 95 => SemanticColorRole::Danger,
        Some(p) if p >= 80 => SemanticColorRole::Warning,
        _ => SemanticColorRole::Accent,
    };
    (ratio, tone)
}

fn telemetry_detail_row(label: &'static str, value: impl IntoProp<String>) -> impl IntoView {
    widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .justify(JustifySpec::SpaceBetween)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill),
    )
    .children((
        widget(
            Text::new(label)
                .role(TypeRole::Meta)
                .color(SemanticColorRole::Muted)
                .nowrap(true),
        )
        .flex_shrink(0.0),
        widget(
            Text::new("")
                .role(TypeRole::Meta)
                .color(SemanticColorRole::Text)
                .nowrap(true),
        )
        .flex_shrink(0.0)
        .value(value),
    ))
}

fn build_context_ring_popover(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let settings = store.settings();
    let conv = store.conversation();

    when(
        move || {
            settings.total_tokens().get() > 0
                || conv.timeline().telemetry_context_window().get() > 0
                || settings.cache_hit_label().get().trim() != "--"
                || conv.timeline().telemetry_cost_label().get() != "$0.00"
        },
        move || {
            let ring_trigger = widget(
                Stack::row(0.0)
                    .width(LengthSpec::Px(24.0))
                    .height(LengthSpec::Px(24.0))
                    .shrink(0.0),
            )
            .bind(move |stack| {
                let (ratio, tone) = context_ring_metrics(store);
                let mut style = stack.node_style();
                style.painter = Some(NodePainter::new(ContextRingPainter { ratio, tone }));
                *stack = stack.clone().style(style);
            });

            let header = widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .justify(JustifySpec::SpaceBetween)
                    .align(AlignSpec::Center)
                    .width(LengthSpec::Fill),
            )
            .children((
                widget(
                    Text::new("上下文窗口")
                        .role(TypeRole::Hint)
                        .weight(TextWeight::Semibold)
                        .color(SemanticColorRole::Text)
                        .nowrap(true),
                )
                .flex_shrink(0.0),
                widget(
                    Text::new("")
                        .role(TypeRole::Hint)
                        .weight(TextWeight::Semibold)
                        .nowrap(true),
                )
                .flex_shrink(0.0)
                .bind(move |text| {
                    let pct = conv.timeline().telemetry_context_percent().get();
                    text.style.foreground = Some(match pct {
                        Some(p) if p >= 95 => SemanticColorRole::Danger,
                        Some(p) if p >= 80 => SemanticColorRole::Warning,
                        _ => SemanticColorRole::Muted,
                    });
                })
                .value(move || {
                    match conv.timeline().telemetry_context_percent().get() {
                        Some(p) => format!("{p}%"),
                        None => String::from("--"),
                    }
                }),
            ));

            let tokens_row = telemetry_detail_row("已用词元", move || {
                let used = conv.timeline().telemetry_context_used_tokens().get();
                let window = conv.timeline().telemetry_context_window().get();
                if window > 0 {
                    format!(
                        "{} / {}",
                        format_compact_tokens(used),
                        format_compact_tokens(window)
                    )
                } else {
                    format_compact_tokens(settings.total_tokens().get())
                }
            });

            let auto_compact_row = telemetry_detail_row("自动压缩", move || {
                let threshold = conv.timeline().telemetry_auto_compact_threshold().get();
                let window = conv.timeline().telemetry_context_window().get();
                if threshold > 0 && window > 0 {
                    let pct = ((threshold as f64 / window as f64) * 100.0)
                        .round()
                        .clamp(1.0, 99.0) as u64;
                    format!("{} ({pct}%)", format_compact_tokens(threshold))
                } else {
                    String::from("--")
                }
            });

            let cache_row =
                telemetry_detail_row("提示缓存", move || settings.cache_hit_label().get());

            let cost_row = telemetry_detail_row("会话费用", move || {
                conv.timeline().telemetry_cost_label().get()
            });

            let compact_item = bind_target(
                widget(ActionMenuItem::new("压缩上下文").leading(tabler::PACKAGE))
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
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ConversationMsg::CompactActiveSession,
                        ));
                    }),
                target_ids::COMPOSER_COMPACT,
            );

            let panel_body = widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Xs)
                    .width(LengthSpec::Fill),
            )
            .children((
                header,
                tokens_row,
                auto_compact_row,
                cache_row,
                cost_row,
                divider(),
                compact_item,
            ));

            bind_target(
                widget(
                    Popover::new()
                        .trigger("上下文占用")
                        .bare_trigger(true)
                        .compact_trigger(true)
                        .placement(PopoverPlacement::Top)
                        .alignment(PopoverAlignment::End)
                        .width(228.0)
                        .padding(12.0)
                        .hover_open_delay(Some(Duration::from_millis(260)))
                        .hover_close_delay(Duration::from_millis(220)),
                )
                .bind(move |popover| {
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
                        _ => format!(
                            "{} 词元",
                            format_compact_tokens(settings.total_tokens().get())
                        ),
                    };
                    popover.accessible_name =
                        Arc::<str>::from(format!("{ctx_part} · 缓存 {cache} · {cost}"));
                })
                .trigger(ring_trigger)
                .children(panel_body),
                target_ids::STATUS_CONTEXT_RING,
            )
        },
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
