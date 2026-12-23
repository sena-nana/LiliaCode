mod appearance;
pub(crate) mod capabilities;
mod editor_drawer;
mod memory_auto;
mod providers;
mod system;

pub(crate) use editor_drawer::{
    build_settings_editor_body, build_settings_editor_footer, editor_drawer_title,
};

use std::sync::Arc;

use nana_ui::runtime::view::{
    AnyView, El, IntoView, Store, StorePath, dynamic, empty_state, segmented_option, tag, when,
    widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, JustifySpec, LengthSpec, OverflowSpec,
    SegmentedOptionChosen, SemanticColorRole, SettingsPage, Stack, Text,
};
use nana_ui::settings::{SettingsModel, SettingsState, SettingsTab, SettingsTabId};
use nana_ui::theme::{SpacingRole, SpacingStep, TextWeight, TypeRole, space};
use nana_ui::{ButtonKind, icons_tabler as tabler};

use crate::messages::{DesktopMessage, SettingsMsg};
use crate::panels::{
    CHAT_CONTENT_MAX_WIDTH, horizontal_scroll_strip, single_line_segmented, surface_item_card,
};
use crate::store::{
    MemoryItemRow, SettingsEditor, SettingsSection, SettingsStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields,
};
use crate::target_ids::{self, bind_target};

const SETTINGS_SECTION_SPECS: &[(SettingsSection, &str)] = &[
    (SettingsSection::Appearance, "外观与通用"),
    (SettingsSection::Providers, "模型服务"),
    (SettingsSection::Permissions, "权限与安全"),
    (SettingsSection::Capabilities, "能力与扩展"),
    (SettingsSection::MemoryAutomations, "记忆与定时任务"),
    (SettingsSection::Remote, "远程控制"),
    (SettingsSection::Advanced, "高级与开发者"),
];

pub(crate) fn settings_model() -> SettingsModel {
    let tabs = SETTINGS_SECTION_SPECS
        .iter()
        .map(|&(section, label)| {
            let (icon, group) = match section {
                SettingsSection::Appearance => (tabler::PALETTE, "常规"),
                SettingsSection::Providers => (tabler::CPU, "模型与能力"),
                SettingsSection::Permissions => (tabler::SHIELD_CHECK, "模型与能力"),
                SettingsSection::Capabilities => (tabler::PLUG, "模型与能力"),
                SettingsSection::MemoryAutomations => (tabler::BRAIN, "模型与能力"),
                SettingsSection::Remote => (tabler::DEVICE_MOBILE, "系统与开发者"),
                SettingsSection::Advanced => (tabler::ADJUSTMENTS, "系统与开发者"),
            };
            SettingsTab::new(section.as_str(), label)
                .icon(icon)
                .group(group)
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
    .children(
        widget(
            Text::new(title)
                .role(TypeRole::Meta)
                .weight(TextWeight::Semibold)
                .color(SemanticColorRole::Muted)
                .truncating(),
        )
        .flex_shrink(1.0)
        .min_width(LengthSpec::Px(0.0)),
    )
}

pub(super) fn list_section_column() -> Stack {
    Stack::column(0.0)
        .gap_step(SpacingStep::Md)
        .min_width(LengthSpec::Px(0.0))
}

pub(super) fn drawer_form_section(title: Option<&'static str>, rows: Vec<AnyView>) -> AnyView {
    let body = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Md)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(rows);
    match title {
        Some(title) => widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Sm)
                .width(LengthSpec::Fill)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((section_heading(title), body))
        .into_any(),
        None => body.into_any(),
    }
}

pub(super) fn settings_item_header() -> Stack {
    Stack::bar(0.0)
        .gap_step(SpacingStep::Xs)
        .align(AlignSpec::Center)
        .min_width(LengthSpec::Px(0.0))
        .with_layout(|layout| {
            layout.overflow_x = OverflowSpec::Hidden;
        })
}

pub(super) fn settings_row_actions_bar() -> Stack {
    Stack::bar(0.0)
        .gap_step(SpacingRole::Buttons)
        .min_width(LengthSpec::Px(0.0))
        .with_layout(|layout| {
            layout.overflow_x = OverflowSpec::Hidden;
        })
}

pub(super) fn settings_footer_bar() -> Stack {
    settings_row_actions_bar().justify(JustifySpec::End)
}

pub(super) fn section_header_with_add(
    title: &'static str,
    add_label: &'static str,
    add_target: &'static str,
    editor: SettingsEditor,
) -> impl IntoView {
    widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        section_heading(title),
        widget(Stack::spacer()),
        bind_target(
            widget(
                Button::new(add_label)
                    .kind(ButtonKind::Primary)
                    .size(ControlSize::Small)
                    .icon(tabler::PLUS),
            )
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(SettingsMsg::OpenEditor(editor)));
            }),
            add_target,
        ),
    ))
}

pub(super) fn settings_empty_card(
    is_empty: impl Fn() -> bool + Send + Sync + 'static,
    title: &'static str,
    message: &'static str,
) -> impl IntoView {
    when(is_empty, move || {
        widget(surface_item_card(SpacingStep::Sm)).children(
            empty_state(title)
                .message(Some(Arc::from(message)))
                .compact(true),
        )
    })
}

pub(super) fn settings_empty_action_card(
    is_empty: impl Fn() -> bool + Send + Sync + 'static,
    title: &'static str,
    message: &'static str,
    _action_label: &'static str,
    _editor: SettingsEditor,
) -> impl IntoView {
    settings_empty_card(is_empty, title, message)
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

pub(super) fn ghost_small_button(label: impl Into<String>) -> El<Button> {
    small_button(label, ButtonKind::Ghost)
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
    // Recorded turns hold the older word.
    } else if ["conversation", "task"]
        .iter()
        .any(|word| scope.eq_ignore_ascii_case(word))
    {
        "任务"
    } else {
        "全局"
    }
}

/// Whether the memory list shows `row`. `project_memories` are those of the open project, or `None`
/// without one.
pub(crate) fn memory_matches_filter(
    row: &MemoryItemRow,
    scope_filter: &str,
    project_memories: Option<&[String]>,
    search: &str,
) -> bool {
    let in_scope = match scope_filter {
        "" | "all" => true,
        "project" => project_memories.is_some_and(|ids| ids.contains(&row.id)),
        scope => row.scope == scope,
    };
    let search = search.trim().to_ascii_lowercase();
    in_scope
        && [&row.title, &row.content, &row.tags_text]
            .iter()
            .any(|text| text.to_ascii_lowercase().contains(&search))
}

const PROVIDER_SETTINGS_MAX_WIDTH: f32 = 1080.0;

fn settings_content_max_width(section: SettingsSection) -> f32 {
    if section == SettingsSection::Providers {
        PROVIDER_SETTINGS_MAX_WIDTH
    } else {
        CHAT_CONTENT_MAX_WIDTH
    }
}

pub fn build_settings_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let initial_section = settings.active_settings_section().get_untracked();
    let page_content = dynamic(
        move || settings.active_settings_section().get(),
        move |section| {
            let section_val = *section;
            let make_refresh_btn = || {
                bind_target(subtle_small_button("刷新状态"), target_ids::PLUGINS_REFRESH)
                    .flex_shrink(0.0)
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            SettingsMsg::RefreshRuntime,
                        ));
                    })
            };

            let body_view = match section_val {
                SettingsSection::Appearance => appearance::build_appearance_card(store).into_any(),
                SettingsSection::Providers => providers::build_providers_card(store).into_any(),
                SettingsSection::Permissions => widget(settings_section_column())
                    .children((
                        providers::build_command_isolation_section(store),
                        providers::build_permission_rules_section(store),
                    ))
                    .into_any(),
                SettingsSection::Capabilities => {
                    let subtab_bar = single_line_segmented("能力与扩展子页面").children((
                        bind_target(
                            segmented_option("MCP 服务")
                                .selected(move || {
                                    let s = settings.capabilities_subtab().get();
                                    s.is_empty() || s == "mcp"
                                })
                                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        SettingsMsg::SetCapabilitiesSubtab("mcp"),
                                    ));
                                }),
                            target_ids::SETTINGS_CAPABILITIES_SUBTAB_MCP,
                        ),
                        bind_target(
                            segmented_option("技能管理")
                                .selected(move || settings.capabilities_subtab().get() == "skills")
                                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        SettingsMsg::SetCapabilitiesSubtab("skills"),
                                    ));
                                }),
                            target_ids::SETTINGS_CAPABILITIES_SUBTAB_SKILLS,
                        ),
                        bind_target(
                            segmented_option("联网搜索")
                                .selected(move || {
                                    settings.capabilities_subtab().get() == "web_search"
                                })
                                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        SettingsMsg::SetCapabilitiesSubtab("web_search"),
                                    ));
                                }),
                            target_ids::SETTINGS_CAPABILITIES_SUBTAB_WEB_SEARCH,
                        ),
                    ));
                    let header_row = widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingRole::Buttons)
                            .align(AlignSpec::Center)
                            .justify(JustifySpec::SpaceBetween)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((subtab_bar, make_refresh_btn()));
                    let sub_body = dynamic(
                        move || settings.capabilities_subtab().get(),
                        move |subtab| match subtab.as_str() {
                            "skills" => {
                                capabilities::build_skills_management_card(store).into_any()
                            }
                            "web_search" => providers::build_web_search_card(store).into_any(),
                            _ => capabilities::build_mcp_management_card(store).into_any(),
                        },
                    );
                    widget(settings_section_column())
                        .children((header_row, sub_body))
                        .into_any()
                }
                SettingsSection::MemoryAutomations => {
                    let subtab_bar = single_line_segmented("记忆与定时任务子页面").children((
                        bind_target(
                            segmented_option("长期记忆")
                                .selected(move || {
                                    let s = settings.memory_auto_subtab().get();
                                    s.is_empty() || s == "memories"
                                })
                                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        SettingsMsg::SetMemoryAutoSubtab("memories"),
                                    ));
                                }),
                            target_ids::SETTINGS_MEMORY_AUTO_SUBTAB_MEMORIES,
                        ),
                        bind_target(
                            segmented_option("定时任务")
                                .selected(move || {
                                    settings.memory_auto_subtab().get() == "automations"
                                })
                                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        SettingsMsg::SetMemoryAutoSubtab("automations"),
                                    ));
                                }),
                            target_ids::SETTINGS_MEMORY_AUTO_SUBTAB_AUTOMATIONS,
                        ),
                    ));
                    let sub_body = dynamic(
                        move || settings.memory_auto_subtab().get(),
                        move |subtab| match subtab.as_str() {
                            "automations" => memory_auto::build_automations_card(store).into_any(),
                            _ => memory_auto::build_memories_card(store).into_any(),
                        },
                    );
                    widget(settings_section_column())
                        .children((subtab_bar, sub_body))
                        .into_any()
                }
                SettingsSection::Remote => system::build_remote_card(store).into_any(),
                SettingsSection::Advanced => {
                    let subtab_bar = single_line_segmented("高级与开发者子页面").children((
                        bind_target(
                            segmented_option("自定义配置")
                                .selected(move || {
                                    let s = settings.advanced_subtab().get();
                                    s.is_empty() || s == "profiles"
                                })
                                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        SettingsMsg::SetAdvancedSubtab("profiles"),
                                    ));
                                }),
                            target_ids::SETTINGS_ADVANCED_SUBTAB_PROFILES,
                        ),
                        bind_target(
                            segmented_option("生命周期钩子")
                                .selected(move || settings.advanced_subtab().get() == "hooks")
                                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        SettingsMsg::SetAdvancedSubtab("hooks"),
                                    ));
                                }),
                            target_ids::SETTINGS_ADVANCED_SUBTAB_HOOKS,
                        ),
                        bind_target(
                            segmented_option("本地扩展")
                                .selected(move || settings.advanced_subtab().get() == "extensions")
                                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        SettingsMsg::SetAdvancedSubtab("extensions"),
                                    ));
                                }),
                            target_ids::SETTINGS_ADVANCED_SUBTAB_EXTENSIONS,
                        ),
                        bind_target(
                            segmented_option("运行概览")
                                .selected(move || settings.advanced_subtab().get() == "telemetry")
                                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        SettingsMsg::SetAdvancedSubtab("telemetry"),
                                    ));
                                }),
                            target_ids::SETTINGS_ADVANCED_SUBTAB_TELEMETRY,
                        ),
                        bind_target(
                            segmented_option("工作树")
                                .selected(move || settings.advanced_subtab().get() == "worktrees")
                                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        SettingsMsg::SetAdvancedSubtab("worktrees"),
                                    ));
                                }),
                            target_ids::SETTINGS_ADVANCED_SUBTAB_WORKTREES,
                        ),
                        bind_target(
                            segmented_option("旧数据导入")
                                .selected(move || settings.advanced_subtab().get() == "data_import")
                                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        SettingsMsg::SetAdvancedSubtab("data_import"),
                                    ));
                                }),
                            target_ids::SETTINGS_ADVANCED_SUBTAB_DATA_IMPORT,
                        ),
                    ));
                    let header_row = widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingRole::Buttons)
                            .align(AlignSpec::Center)
                            .justify(JustifySpec::SpaceBetween)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((subtab_bar, make_refresh_btn()));
                    let sub_body = dynamic(
                        move || settings.advanced_subtab().get(),
                        move |subtab| match subtab.as_str() {
                            "hooks" => capabilities::build_hooks_management_card(store).into_any(),
                            "extensions" => {
                                capabilities::build_extensions_management_view(store).into_any()
                            }
                            "telemetry" => system::build_telemetry_card(store).into_any(),
                            "worktrees" => system::build_worktrees_card(store).into_any(),
                            "data_import" => system::build_legacy_import_card(store).into_any(),
                            _ => providers::build_custom_profiles_card(store).into_any(),
                        },
                    );
                    widget(settings_section_column())
                        .children((header_row, sub_body))
                        .into_any()
                }
            };

            widget(
                settings_section_column()
                    .width(LengthSpec::Percent(100.0))
                    .max_width(settings_content_max_width(section_val)),
            )
            .children(body_view)
        },
    );

    widget(
        SettingsPage::new(settings_model(), settings_state_for(initial_section))
            .content_max_width(settings_content_max_width(initial_section)),
    )
    .bind(move |page| {
        let section = settings.active_settings_section().get();
        let next = settings_state_for(section);
        if page.state != next {
            page.state = next;
        }
        let width = Some(settings_content_max_width(section));
        if page.content_max_width != width {
            page.content_max_width = width;
        }
    })
    .content(page_content)
}
