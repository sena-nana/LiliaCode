use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StorePath, dynamic, status_badge, text, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, ControlSize, ElevationRole,
    IconButton, JustifySpec, LengthSpec, MenuItemMark, PopoverPlacement, SemanticColorRole, Stack,
    StatusTone, Text,
};
use nana_ui::theme::{RadiusTier, TypeRole, space};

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
                    format!("{current_name} · {} ▾", git_branch.trim())
                } else {
                    format!("{current_name} ▾")
                };

            widget(
                ActionMenu::new()
                    .bare_trigger(true)
                    .placement(PopoverPlacement::Top)
                    .width(240.0),
            )
            .label(Arc::<str>::from(trigger_label))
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
                if state.trim().is_empty() {
                    Arc::from("远程已启用")
                } else {
                    Arc::from(format!("远程: {state}"))
                }
            })
            .tone(StatusTone::Success)
            .compact(true)
        },
    );

    let left_group = widget(
        Stack::row(space::XS)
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
        Stack::bar(space::XS)
            .align(AlignSpec::Center)
            .padding_xy(6.0, 0.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((left_group, widget(Stack::spacer()), telemetry_readout))
}

pub fn build_toast_overlay(store: Store<WorkbenchStore>) -> impl IntoView {
    widget(
        Stack::column(0.0)
            .align(AlignSpec::Center)
            .justify(JustifySpec::Start)
            .with_layout(|layout| {
                layout.set_absolute_fill();
                layout.padding_top = Some(LengthSpec::Px(52.0));
                layout.padding_left = Some(LengthSpec::Px(space::XXXL));
                layout.padding_right = Some(LengthSpec::Px(space::XXXL));
                layout.z_index = Some(100);
            }),
    )
    .children(when(
        move || store.toast_visible().get(),
        move || {
            dynamic(
                move || store.toast_tone().get(),
                move |tone| {
                    let (badge_tone, tone_label) = match tone.as_str() {
                        "success" => (StatusTone::Success, "完成"),
                        "warning" => (StatusTone::Warning, "注意"),
                        "danger" | "error" => (StatusTone::Danger, "错误"),
                        _ => (StatusTone::Info, "提示"),
                    };

                    widget(
                        Stack::row(space::SM)
                            .align(AlignSpec::Center)
                            .padding_xy(space::XXL, space::MD)
                            .surface(SemanticColorRole::Surface)
                            .border(SemanticColorRole::BorderSoft, 1.0)
                            .radius(RadiusTier::Md)
                            .elevation(ElevationRole::Overlay)
                            .max_width(440.0)
                            .hittable(),
                    )
                    .children((
                        status_badge(tone_label).tone(badge_tone).compact(true),
                        text(move || store.toast_message().get())
                            .foreground(Some(SemanticColorRole::Text))
                            .flex_shrink(1.0)
                            .min_width(LengthSpec::Px(0.0)),
                        widget(
                            IconButton::new(tabler::X, "关闭")
                                .kind(ButtonKind::Text)
                                .size(ControlSize::Small)
                                .with_tooltip("关闭"),
                        )
                        .flex_shrink(0.0)
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::DismissToast);
                        }),
                    ))
                },
            )
        },
    ))
}
