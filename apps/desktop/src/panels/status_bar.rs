use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StorePath, dynamic, status_badge, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, ControlSize, IconGlyph, LengthSpec,
    MenuItemMark, NodeStyle, PopoverPlacement, SemanticColorRole, Stack, StatusBar, StatusTone,
    Text,
};
use nana_ui::theme::{SpacingStep, TypeRole};

use crate::messages::ShellMsg;
use crate::store::{
    SettingsStoreStoreFields, ShellStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields,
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
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(ShellMsg::PickProjectFolder));
                    }),
                    target_ids::STATUS_PROJECT_OPEN,
                )
                .into_any();
            }

            let label_projects = projects.clone();
            let compute_label = move || {
                let active_id = shell.active_project_id().get();
                let git_is_repo = tools.git_is_repo().get();
                let git_branch = tools.git_branch().get();
                let current_name = label_projects
                    .iter()
                    .find(|project| project.id == active_id)
                    .map(|project| project.name.clone())
                    .unwrap_or_else(|| String::from("选择本地项目"));
                if !active_id.is_empty() && git_is_repo && !git_branch.trim().is_empty() {
                    format!("{current_name} · {}", git_branch.trim())
                } else {
                    current_name
                }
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
                .label(move || Arc::<str>::from(compute_label()))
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
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(ShellMsg::SelectProject(id.clone())));
                            }),
                            item_target,
                        ));
                    }
                    menu.add(bind_target(
                        widget(
                            ActionMenuItem::new("打开本地项目目录...")
                                .leading(tabler::FOLDER_PLUS),
                        )
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(ShellMsg::PickProjectFolder));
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
    .visible(move || {
        settings.total_tokens().get() > 0 || settings.cache_hit_label().get().trim() != "--"
    })
    .value(move || {
        format!(
            "缓存 {} · {} 词元",
            settings.cache_hit_label().get(),
            settings.total_tokens().get()
        )
    });

    widget(
        StatusBar::new()
            .label("工作区上下文状态")
            .chrome(false),
    )
    .children((left_group, widget(Stack::spacer()), telemetry_readout))
}
