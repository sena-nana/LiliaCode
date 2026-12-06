mod appearance;
pub(crate) mod capabilities;
mod memory_auto;
mod providers;
mod system;

use std::sync::Arc;

use nana_ui::runtime::view::{
    El, IntoView, Store, StorePath, dynamic, empty_state, tag, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, JustifySpec, LengthSpec, SemanticColorRole,
    SettingsPage, Stack, Text,
};
use nana_ui::settings::{SettingsModel, SettingsState, SettingsTab, SettingsTabId};
use nana_ui::theme::{SpacingRole, SpacingStep, TextWeight, TypeRole, space};
use nana_ui::{ButtonKind, icons_tabler as tabler};

use crate::messages::{DesktopMessage, SettingsMsg};
use crate::panels::{CHAT_CONTENT_MAX_WIDTH, outlined_item_card};
use crate::store::{
    SettingsSection, SettingsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
};
use crate::target_ids::{self, bind_target};

const SETTINGS_SECTION_SPECS: &[(SettingsSection, &str)] = &[
    (SettingsSection::Appearance, "外观"),
    (SettingsSection::Providers, "模型服务"),
    (SettingsSection::WebSearch, "联网搜索"),
    (SettingsSection::Profiles, "自定义配置"),
    (SettingsSection::Mcp, "MCP 服务"),
    (SettingsSection::Skills, "技能管理"),
    (SettingsSection::Hooks, "生命周期钩子"),
    (SettingsSection::Extensions, "本地扩展"),
    (SettingsSection::Memories, "长期记忆"),
    (SettingsSection::Automations, "定时任务"),
    (SettingsSection::Remote, "远程控制"),
    (SettingsSection::DataImport, "旧数据导入"),
    (SettingsSection::Telemetry, "运行概览"),
];

pub(crate) fn settings_model() -> SettingsModel {
    let tabs = SETTINGS_SECTION_SPECS
        .iter()
        .map(|&(section, label)| {
            let icon = match section {
                SettingsSection::Appearance => tabler::PALETTE,
                SettingsSection::Providers => tabler::CPU,
                SettingsSection::WebSearch => tabler::WORLD,
                SettingsSection::Profiles => tabler::ADJUSTMENTS,
                SettingsSection::Mcp => tabler::PLUG,
                SettingsSection::Skills => tabler::SPARKLES,
                SettingsSection::Hooks => tabler::WEBHOOK,
                SettingsSection::Extensions => tabler::PACKAGE,
                SettingsSection::Memories => tabler::BRAIN,
                SettingsSection::Automations => tabler::CLOCK,
                SettingsSection::Remote => tabler::DEVICE_MOBILE,
                SettingsSection::DataImport => tabler::DATABASE,
                SettingsSection::Telemetry => tabler::ACTIVITY,
            };
            SettingsTab::new(section.as_str(), label).icon(icon)
        })
        .collect::<Vec<_>>();
    SettingsModel::new(SettingsSection::Appearance.as_str(), tabs)
        .expect("settings sections must produce a valid SettingsModel")
}

pub(crate) fn settings_state_for(section: SettingsSection) -> SettingsState {
    let model = settings_model();
    let mut state = SettingsState::new(&model);
    let _ = state.select(&model, &SettingsTabId::new(section.as_str()));
    state
}

pub(crate) fn settings_section_from_tab_id(tab: &SettingsTabId) -> Option<SettingsSection> {
    SETTINGS_SECTION_SPECS
        .iter()
        .find(|&&(section, _)| section.as_str() == tab.as_str())
        .map(|&(section, _)| section)
}

pub(super) fn settings_section_column() -> Stack {
    Stack::column(0.0)
        .gap_step(SpacingRole::GroupInPage)
        .min_width(LengthSpec::Px(0.0))
}

pub(super) fn section_heading(title: &'static str) -> impl IntoView {
    widget(Stack::row(0.0).with_layout(|layout| {
        layout.padding_left = Some(LengthSpec::Px(space::XS));
    }))
    .children(widget(
        Text::new(title)
            .role(TypeRole::Meta)
            .weight(TextWeight::Semibold)
            .color(SemanticColorRole::Muted),
    ))
}

pub(super) fn list_section_column() -> Stack {
    Stack::column(0.0)
        .gap_step(SpacingStep::Md)
        .min_width(LengthSpec::Px(0.0))
}

pub(super) fn settings_item_header() -> Stack {
    Stack::bar(0.0)
        .gap_step(SpacingStep::Xs)
        .wrap(true)
        .align(AlignSpec::Center)
        .min_width(LengthSpec::Px(0.0))
}

pub(super) fn settings_row_actions_bar() -> Stack {
    Stack::bar(0.0)
        .gap_step(SpacingRole::Buttons)
        .wrap(true)
        .min_width(LengthSpec::Px(0.0))
}

pub(super) fn settings_footer_bar() -> Stack {
    settings_row_actions_bar().justify(JustifySpec::End)
}

pub(super) fn settings_empty_card(
    is_empty: impl Fn() -> bool + Send + Sync + 'static,
    title: &'static str,
    message: &'static str,
) -> impl IntoView {
    when(is_empty, move || {
        widget(outlined_item_card(SpacingStep::Sm)).children(
            empty_state(title)
                .message(Some(Arc::from(message)))
                .compact(true),
        )
    })
}

pub(super) fn settings_form_footer(
    is_editing: bool,
    cancel_target: &'static str,
    cancel_msg: impl Fn() -> DesktopMessage + Send + Sync + 'static,
    save_target: &'static str,
    create_label: &'static str,
    disabled: impl Fn() -> bool + Send + Sync + 'static,
    save_msg: impl Fn() -> DesktopMessage + Send + Sync + 'static,
) -> impl IntoView {
    widget(settings_footer_bar()).children((
        is_editing.then(|| {
            bind_target(subtle_small_button("取消编辑"), cancel_target).on_cx(
                move |_, _: &Activate, cx| {
                    cx.dispatch_program_all(cancel_msg());
                },
            )
        }),
        bind_target(
            primary_small_button(if is_editing {
                "保存更改"
            } else {
                create_label
            }),
            save_target,
        )
        .disabled(disabled)
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(save_msg());
        }),
    ))
}

pub(super) fn small_button(label: impl Into<String>, kind: ButtonKind) -> El<Button> {
    widget(Button::new(label).kind(kind).size(ControlSize::Small))
}

pub(super) fn primary_small_button(label: impl Into<String>) -> El<Button> {
    small_button(label, ButtonKind::Primary)
}

pub(super) fn subtle_small_button(label: impl Into<String>) -> El<Button> {
    small_button(label, ButtonKind::Subtle)
}

pub(super) fn danger_small_button(label: impl Into<String>) -> El<Button> {
    small_button(label, ButtonKind::Danger)
}

pub(super) fn reactive_tag(value: impl Fn() -> String + Send + Sync + 'static) -> impl IntoView {
    dynamic(value, |text_val| tag(text_val.clone()))
}

pub(super) fn is_http_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.starts_with("http://") || trimmed.starts_with("https://")
}

pub(super) fn is_valid_plugin_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    (2..=48).contains(&trimmed.len())
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

pub(crate) fn scope_label_zh(scope: &str) -> &'static str {
    if scope.eq_ignore_ascii_case("project") {
        "当前项目"
    } else if scope.eq_ignore_ascii_case("task") {
        "任务"
    } else {
        "全局"
    }
}

pub fn build_settings_view(store: Store<WorkbenchStore>) -> impl IntoView {
    dynamic(
        move || store.settings().active_settings_section().get(),
        move |section| {
            let section_val = *section;
            let show_refresh = matches!(
                section_val,
                SettingsSection::Extensions
                    | SettingsSection::Telemetry
                    | SettingsSection::Mcp
                    | SettingsSection::Skills
                    | SettingsSection::Hooks
            );

            let refresh_bar = show_refresh.then(|| {
                widget(
                    Stack::bar(0.0)
                        .gap_step(SpacingRole::Buttons)
                        .justify(JustifySpec::End)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children(
                    bind_target(subtle_small_button("刷新状态"), target_ids::PLUGINS_REFRESH)
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::RefreshRuntime,
                            ));
                        }),
                )
            });

            let body_view = match section_val {
                SettingsSection::Appearance => appearance::build_appearance_card(store).into_any(),
                SettingsSection::Providers => providers::build_providers_card(store).into_any(),
                SettingsSection::WebSearch => providers::build_web_search_card(store).into_any(),
                SettingsSection::Profiles => {
                    providers::build_custom_profiles_card(store).into_any()
                }
                SettingsSection::Mcp => capabilities::build_mcp_management_card(store).into_any(),
                SettingsSection::Skills => {
                    capabilities::build_skills_management_card(store).into_any()
                }
                SettingsSection::Hooks => {
                    capabilities::build_hooks_management_card(store).into_any()
                }
                SettingsSection::Extensions => {
                    capabilities::build_extensions_management_view(store).into_any()
                }
                SettingsSection::Memories => memory_auto::build_memories_card(store).into_any(),
                SettingsSection::Automations => {
                    memory_auto::build_automations_card(store).into_any()
                }
                SettingsSection::DataImport => system::build_legacy_import_card(store).into_any(),
                SettingsSection::Remote => system::build_remote_card(store).into_any(),
                SettingsSection::Telemetry => system::build_telemetry_card(store).into_any(),
            };

            let content = widget(
                settings_section_column()
                    .width(LengthSpec::Percent(100.0))
                    .max_width(CHAT_CONTENT_MAX_WIDTH),
            )
            .children((refresh_bar, body_view));

            widget(SettingsPage::new(
                settings_model(),
                settings_state_for(section_val),
            ))
            .content(content)
        },
    )
}
