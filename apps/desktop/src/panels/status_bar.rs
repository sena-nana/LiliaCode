use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StorePath, dynamic, status_badge, text, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, ControlSize, IconGlyph, LengthSpec,
    MenuItemMark, PopoverPlacement, SemanticColorRole, Stack, StatusBar, StatusTone, Text,
};
use nana_ui::theme::{SpacingStep, TypeRole};

use crate::store::{WorkbenchStore, WorkbenchStoreStoreFields};
use crate::view::DesktopMessage;

pub fn build_composer_status_bar(store: Store<WorkbenchStore>) -> impl IntoView {
    let project_control = dynamic(
        move || {
            (
                store.projects().get(),
                store.active_project_id().get(),
                store.git_is_repo().get(),
                store.git_branch().get(),
            )
        },
        move |(projects, active_id, git_is_repo, git_branch)| {
            if projects.is_empty() {
                return widget(
                    Button::new("绑定本地项目")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small)
                        .icon(tabler::FOLDER_PLUS),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::PickProjectFolder);
                })
                .into_any();
            }

            let current_name = projects
                .iter()
                .find(|project| project.id == *active_id)
                .map(|project| project.name.clone())
                .unwrap_or_else(|| String::from("选择本地项目"));
            let trigger_label =
                if !active_id.is_empty() && *git_is_repo && !git_branch.trim().is_empty() {
                    format!("{current_name} · {}", git_branch.trim())
                } else {
                    current_name
                };
            let trigger_view = widget(
                Stack::row(0.0)
                    .gap_step(SpacingStep::Xxs)
                    .align(AlignSpec::Center),
            )
            .children((
                text(trigger_label.clone()).foreground(Some(SemanticColorRole::Muted)),
                widget(
                    IconGlyph::new(tabler::CHEVRON_DOWN)
                        .size_role(TypeRole::Hint)
                        .role(SemanticColorRole::Muted)
                        .decorative(),
                ),
            ));

            widget(
                ActionMenu::new()
                    .bare_trigger(true)
                    .placement(PopoverPlacement::Top),
            )
            .label(Arc::<str>::from(trigger_label))
            .trigger(trigger_view)
            .with(|menu| {
                for project in projects {
                    let id = project.id.clone();
                    let is_active = *active_id == id;
                    let hint = project.workspace_path.clone();
                    menu.add(
                        widget(
                            ActionMenuItem::new(project.name.clone())
                                .leading(tabler::FOLDER)
                                .hint(hint),
                        )
                        .bind(move |item| {
                            item.mark = MenuItemMark::Radio(is_active);
                        })
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::SelectProject(id.clone()));
                        }),
                    );
                }
                menu.add(
                    widget(ActionMenuItem::new("打开本地项目目录...").leading(tabler::FOLDER_PLUS))
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::PickProjectFolder);
                        }),
                );
            })
            .into_any()
        },
    );

    let remote_indicator = when(
        move || store.remote_host_enabled().get(),
        move || {
            status_badge(move || {
                let state = store.remote_state_label().get();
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
            .tone(StatusTone::Success)
            .compact(true)
        },
    );

    let left_group = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((project_control, remote_indicator));

    let telemetry_readout = widget(
        Text::new("")
            .role(TypeRole::Hint)
            .color(SemanticColorRole::Muted),
    )
    .visible(move || store.total_tokens().get() > 0 || store.cache_hit_label().get().trim() != "--")
    .value(move || {
        format!(
            "缓存 {} · {} tok",
            store.cache_hit_label().get(),
            store.total_tokens().get()
        )
    });

    widget(
        StatusBar::new()
            .label("工作区上下文状态")
            .chrome(false),
    )
    .children((left_group, widget(Stack::spacer()), telemetry_readout))
}
