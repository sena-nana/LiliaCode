use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{IntoView, Store, StoreList, StorePath, when, widget};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, JustifySpec, LengthSpec, SemanticColorRole, Stack,
    Text,
};
use nana_ui::theme::{SpacingStep, TextWeight, TypeRole};

use crate::messages::{DesktopMessage, SettingsMsg};
use crate::panels::horizontal_scroll_strip;
use crate::store::{
    DetectedEnvProviderRowStoreFields, SettingsSection, SettingsStoreStoreFields,
    ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
};
use crate::target_ids::{self, bind_target};

use super::usage::build_usage_card;

/// First screen of a blank session: where the work will happen, what blocks it, and the
/// usage card. The composer below stays the primary action.
pub(super) fn build_home(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let settings = store.settings();

    let headline = widget(
        Text::new("")
            .role(TypeRole::Heading)
            .weight(TextWeight::Semibold)
            .color(SemanticColorRole::Text)
            .truncating(),
    )
    .value(move || {
        let project_id = shell.active_project_id().get();
        shell
            .projects()
            .get()
            .into_iter()
            .find(|project| {
                project.id == project_id
                    && project.id != lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID
            })
            .map_or_else(
                || String::from("开始新的对话"),
                |project| format!("在 {} 中开始", project.name),
            )
    });

    let init_hint = when(
        move || !shell.providers_initialized().get(),
        move || {
            widget(
                Text::new("正在初始化模型服务...")
                    .role(TypeRole::Meta)
                    .color(SemanticColorRole::Muted)
                    .nowrap(true),
            )
        },
    );

    let onboarding_strip = when(
        move || shell.providers_initialized().get() && !settings.provider_ready().get(),
        move || {
            let configure_btn = bind_target(
                widget(
                    Button::new("配置模型服务")
                        .kind(ButtonKind::Subtle)
                        .size(ControlSize::Small)
                        .icon(tabler::KEY),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        SettingsMsg::SelectSettingsSection(SettingsSection::Providers),
                    ));
                }),
                target_ids::WELCOME_CONFIGURE_PROVIDER,
            );

            let env_chips = when(
                move || !settings.detected_env_providers().is_empty(),
                move || {
                    settings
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
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            SettingsMsg::ImportEnvProvider(env_var.clone()),
                                        ));
                                    },
                                ),
                                target,
                            )
                        })
                        .container(widget(
                            Stack::row(0.0)
                                .gap_step(SpacingStep::Xs)
                                .justify(JustifySpec::Start),
                        ))
                },
            );

            widget(horizontal_scroll_strip("快速配置操作")).children(
                widget(
                    Stack::row(0.0)
                        .gap_step(SpacingStep::Xs)
                        .align(AlignSpec::Center)
                        .justify(JustifySpec::Start),
                )
                .children((configure_btn, env_chips)),
            )
        },
    );

    bind_target(
        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Lg)
                .align(AlignSpec::Start)
                .width(LengthSpec::Percent(100.0))
                .min_width(LengthSpec::Px(0.0)),
        ),
        target_ids::TIMELINE,
    )
    .children((
        headline,
        init_hint,
        onboarding_strip,
        build_usage_card(store),
    ))
}
