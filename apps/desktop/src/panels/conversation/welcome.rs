use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{IntoView, Store, StoreList, StorePath, when, widget};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, IconGlyph, JustifySpec, LengthSpec,
    SemanticColorRole, Stack, Text,
};
use nana_ui::theme::{RadiusTier, SpacingStep, TextWeight, TypeRole};

use crate::messages::{DesktopMessage, SettingsMsg};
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

    let badge_disc = widget(
        Stack::row(0.0)
            .align(AlignSpec::Center)
            .justify(JustifySpec::Center)
            .surface(SemanticColorRole::AccentSoft)
            .radius(RadiusTier::Full)
            .with_layout(|layout| {
                layout.width = Some(LengthSpec::Px(36.0));
                layout.height = Some(LengthSpec::Px(36.0));
                layout.min_width = Some(LengthSpec::Px(36.0));
                layout.min_height = Some(LengthSpec::Px(36.0));
                layout.flex_grow = Some(0.0);
                layout.flex_shrink = Some(0.0);
            }),
    )
    .children(widget(
        IconGlyph::new(tabler::SPARKLES)
            .size_role(TypeRole::Title)
            .role(SemanticColorRole::AccentOnSoft)
            .decorative(),
    ));

    let heading_title = widget(
        Text::new("")
            .role(TypeRole::Display)
            .weight(TextWeight::Semibold)
            .color(SemanticColorRole::Text),
    )
    .value(move || {
        if let Some(project) = active_project_name(store) {
            format!("在 {project} 中开始新任务")
        } else {
            String::from("今天想推进什么任务？")
        }
    });

    let heading_subtitle = when(
        move || !shell.providers_initialized().get() || !settings.provider_ready().get(),
        move || {
            widget(
                Text::new("")
                    .role(TypeRole::Body)
                    .color(SemanticColorRole::Muted)
                    .max_width(LengthSpec::Px(440.0)),
            )
            .value(move || {
                let active_profile = conv.active_profile_name().get();
                let mode = if active_profile.is_empty() {
                    format!("{}模式", mode_label_zh(&conv.active_mode().get()))
                } else {
                    format!("配置 {active_profile}")
                };
                if !shell.providers_initialized().get() {
                    format!("{mode} · 正在初始化模型服务...")
                } else {
                    format!("{mode} · 请先配置模型服务后即可开始对话")
                }
            })
        },
    );

    let welcome_state = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .max_width(520.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((badge_disc, heading_title, heading_subtitle));

    let onboarding_cta = when(
        move || shell.providers_initialized().get() && !settings.provider_ready().get(),
        move || {
            bind_target(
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
            )
        },
    );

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
    .children((welcome_state, onboarding_cta, env_import_row))
}
