use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, chord, empty_state, kbd, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, JustifySpec, LengthSpec, SemanticColorRole, Stack,
    Text,
};
use nana_ui::theme::{SpacingStep, TypeRole};

use crate::messages::{DesktopMessage, SettingsMsg, ShellMsg};
use crate::store::{
    ConversationStoreStoreFields, DetectedEnvProviderRowStoreFields, SettingsSection,
    SettingsStoreStoreFields, ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    mode_label_zh,
};
use crate::target_ids::{self, bind_target};

use super::active_project_name;

pub(super) fn build_welcome_header(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let conv = store.conversation();
    let settings = store.settings();

    let welcome_state = empty_state(move || {
        if let Some(project) = active_project_name(store) {
            Arc::<str>::from(format!("在 {project} 中开始新任务"))
        } else {
            Arc::<str>::from("今天想推进什么任务？")
        }
    })
    .message(move || {
        let active_profile = conv.active_profile_name().get();
        let mode = if active_profile.is_empty() {
            format!("{}模式", mode_label_zh(&conv.active_mode().get()))
        } else {
            format!("配置 {active_profile}")
        };
        if !shell.providers_initialized().get() {
            Some(Arc::<str>::from(format!("{mode} · 正在初始化模型服务...")))
        } else if !settings.provider_ready().get() {
            Some(Arc::<str>::from(format!(
                "{mode} · 请先配置模型服务后即可开始对话"
            )))
        } else if active_project_name(store).is_none() {
            Some(Arc::<str>::from(format!(
                "{mode} · 当前为无项目通用对话，也可随时打开本地项目文件夹"
            )))
        } else {
            Some(Arc::<str>::from(format!(
                "{mode} · 可直接输入需求，或使用下方快捷方式"
            )))
        }
    });

    let open_project_btn = when(
        move || active_project_name(store).is_none(),
        move || {
            bind_target(
                widget(
                    Button::new("打开项目文件夹")
                        .kind(ButtonKind::Subtle)
                        .size(ControlSize::Small)
                        .icon(tabler::FOLDER_PLUS),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(ShellMsg::PickProjectFolder));
                }),
                target_ids::WELCOME_OPEN_PROJECT,
            )
        },
    );

    let onboarding_cta = when(
        move || shell.providers_initialized().get() && !settings.provider_ready().get(),
        move || {
            bind_target(
                widget(
                    Button::new("配置模型服务")
                        .kind(ButtonKind::Primary)
                        .size(ControlSize::Small)
                        .icon(tabler::KEY),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        SettingsMsg::SelectSettingsSection(SettingsSection::Providers),
                    ));
                }),
                target_ids::WELCOME_CONFIGURE_PROVIDER,
            )
        },
    );

    let action_row = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .wrap(true)
            .justify(JustifySpec::Center),
    )
    .children((onboarding_cta, open_project_btn));

    let shortcut_hints = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Lg)
            .wrap(true)
            .align(AlignSpec::Center)
            .justify(JustifySpec::Center),
    )
    .children((
        hint_pair(kbd("@"), "引用文件"),
        hint_pair(kbd("/"), "斜杠命令"),
        hint_pair(chord("Ctrl+V"), "粘贴图片"),
    ));

    let env_import_row = when(
        move || {
            shell.providers_initialized().get()
                && !settings.provider_ready().get()
                && !settings.detected_env_providers().is_empty()
        },
        move || {
            let chips = settings
                .detected_env_providers()
                .keyed(|row| row.env_var.clone())
                .each(|row| {
                    let env_var = row.env_var().get_untracked();
                    let label = row.label().get_untracked();
                    let target = target_ids::welcome_env_import_target_id(&env_var);
                    bind_target(
                        widget(
                            Button::new(format!("一键导入 {label} ({env_var})"))
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small)
                                .icon(tabler::SPARKLES),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                SettingsMsg::ImportEnvProvider(env_var.clone()),
                            ));
                        }),
                        target,
                    )
                })
                .container(widget(
                    Stack::row(0.0)
                        .gap_step(SpacingStep::Xs)
                        .wrap(true)
                        .justify(JustifySpec::Center),
                ));
            widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Xs)
                    .align(AlignSpec::Center),
            )
            .children((
                widget(
                    Text::new("检测到环境变量中的模型服务，可一键导入：")
                        .role(TypeRole::Meta)
                        .color(SemanticColorRole::Muted),
                ),
                chips,
            ))
        },
    );

    bind_target(
        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Md)
                .align(AlignSpec::Center)
                .width(LengthSpec::Percent(100.0))
                .min_width(LengthSpec::Px(0.0)),
        ),
        target_ids::TIMELINE,
    )
    .children((welcome_state, action_row, shortcut_hints, env_import_row))
}

fn hint_pair(key_view: impl IntoView, label: &'static str) -> impl IntoView {
    widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center),
    )
    .children((
        key_view,
        widget(
            Text::new(label)
                .role(TypeRole::Meta)
                .color(SemanticColorRole::Muted),
        ),
    ))
}
