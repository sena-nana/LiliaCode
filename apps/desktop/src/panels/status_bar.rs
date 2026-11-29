use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StorePath, dynamic, status_badge, text, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, ElevationRole, IconButton, JustifySpec, LengthSpec,
    SemanticColorRole, Stack, StatusTone, Text,
};
use nana_ui::theme::{RadiusTier, TypeRole, space};

use crate::store::{
    WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab, effective_open_right_cards,
};
use crate::view::DesktopMessage;

pub fn build_composer_status_bar(store: Store<WorkbenchStore>) -> impl IntoView {
    let project_button = widget(
        Button::new("绑定本地项目")
            .kind(ButtonKind::Text)
            .size(ControlSize::Small)
            .icon(tabler::FOLDER_PLUS),
    )
    .label(move || {
        let project_id = store.active_project_id().get();
        if project_id.is_empty() {
            return String::from("绑定本地项目");
        }
        let project_name = store
            .projects()
            .get()
            .into_iter()
            .find(|project| project.id == project_id)
            .map(|project| project.name)
            .unwrap_or_else(|| String::from("当前项目"));
        if store.git_is_repo().get() {
            let branch = store.git_branch().get();
            let branch = branch.trim();
            if !branch.is_empty() {
                return format!("{project_name} · {branch}");
            }
        }
        project_name
    })
    .icon(move || {
        Some(if store.active_project_id().get().is_empty() {
            tabler::FOLDER_PLUS
        } else if store.git_is_repo().get() {
            tabler::GIT_BRANCH
        } else {
            tabler::FOLDER
        })
    })
    .on_cx(move |_, _: &Activate, cx| {
        let has_project = !store.active_project_id().get_untracked().is_empty();
        if has_project {
            cx.dispatch_program_all(DesktopMessage::OpenActivityDetail {
                tab: WorkbenchTab::Diff,
                focus_id: None,
            });
        } else {
            cx.dispatch_program_all(DesktopMessage::PickProjectFolder);
        }
    });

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
    .children((project_button, remote_indicator));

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

    let activity_trigger = widget(
        Button::new("活动面板")
            .kind(ButtonKind::Text)
            .size(ControlSize::Small)
            .icon(tabler::LAYOUT_SIDEBAR_RIGHT),
    )
    .label(move || {
        let count = effective_open_right_cards(store).len();
        if count > 1 {
            format!("{count} 张卡片")
        } else {
            String::from("活动面板")
        }
    })
    .kind(move || {
        if store.inspector_visible().get() && !store.active_tab().get().is_full_page() {
            ButtonKind::Selected
        } else {
            ButtonKind::Text
        }
    })
    .on_cx(|_, _: &Activate, cx| {
        cx.dispatch_program_all(DesktopMessage::ToggleInspector);
    });

    let right_group = widget(Stack::row(space::XS).align(AlignSpec::Center).shrink(0.0))
        .children((telemetry_readout, activity_trigger));

    widget(
        Stack::bar(space::XS)
            .align(AlignSpec::Center)
            .padding_xy(6.0, 0.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((left_group, widget(Stack::spacer()), right_group))
}

pub fn build_toast_overlay(store: Store<WorkbenchStore>) -> impl IntoView {
    widget(
        Stack::overlay_layer()
            .align(AlignSpec::End)
            .justify(JustifySpec::End)
            .padding_xy(space::XXXL, space::XXXL)
            .with_layout(|layout| {
                layout.z_index = Some(100);
            }),
    )
    .children(when(
        move || store.toast_visible().get(),
        move || {
            dynamic(
                move || store.toast_tone().get(),
                move |tone| {
                    let (border_role, badge_tone, tone_label) = match tone.as_str() {
                        "success" => (SemanticColorRole::Success, StatusTone::Success, "完成"),
                        "warning" => (SemanticColorRole::Warning, StatusTone::Warning, "注意"),
                        "danger" | "error" => {
                            (SemanticColorRole::Danger, StatusTone::Danger, "错误")
                        }
                        _ => (SemanticColorRole::Accent, StatusTone::Info, "提示"),
                    };

                    widget(
                        Stack::row(space::SM)
                            .align(AlignSpec::Center)
                            .padding_xy(space::XXXL, space::LG)
                            .surface(SemanticColorRole::Surface)
                            .border(border_role, 1.0)
                            .radius(RadiusTier::Md)
                            .elevation(ElevationRole::Overlay)
                            .max_width(420.0)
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
