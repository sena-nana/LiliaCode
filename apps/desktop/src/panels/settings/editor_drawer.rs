use nana_ui::runtime::view::{IntoView, Store, StorePath, dynamic, widget};
use nana_ui::runtime::{LengthSpec, ScrollAxes, ScrollView, Stack};
use nana_ui::theme::SpacingStep;

use crate::store::{
    SettingsEditor, SettingsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
};

use super::{capabilities, memory_auto, providers};

pub(crate) fn editor_drawer_title(store: Store<WorkbenchStore>) -> String {
    let settings = store.settings();
    match settings.active_editor().get() {
        SettingsEditor::None => String::from("编辑配置"),
        SettingsEditor::Provider => {
            if settings.editing_provider_id().get().trim().is_empty() {
                String::from("新增模型服务")
            } else {
                String::from("编辑模型服务")
            }
        }
        SettingsEditor::Mcp => {
            if settings.draft_mcp_editing_name().get().trim().is_empty() {
                String::from("新增 MCP 服务")
            } else {
                String::from("编辑 MCP 服务")
            }
        }
        SettingsEditor::Skill => {
            if settings.draft_editing_skill_name().get().trim().is_empty() {
                String::from("新增技能")
            } else {
                String::from("编辑技能")
            }
        }
        SettingsEditor::Hook => {
            if settings.draft_editing_hook_id().get().trim().is_empty() {
                String::from("新增钩子规则")
            } else {
                String::from("编辑钩子规则")
            }
        }
        SettingsEditor::Profile => {
            if settings
                .draft_editing_profile_name()
                .get()
                .trim()
                .is_empty()
            {
                String::from("新增自定义配置")
            } else {
                String::from("编辑自定义配置")
            }
        }
        SettingsEditor::PermissionRule => {
            if settings
                .draft_editing_permission_rule_id()
                .get()
                .trim()
                .is_empty()
            {
                String::from("新增权限规则")
            } else {
                String::from("编辑权限规则")
            }
        }
        SettingsEditor::Memory => {
            if settings.draft_editing_memory_id().get().trim().is_empty() {
                String::from("新增长期记忆")
            } else {
                String::from("编辑长期记忆")
            }
        }
        SettingsEditor::Automation => {
            if settings
                .draft_editing_automation_id()
                .get()
                .trim()
                .is_empty()
            {
                String::from("新增定时任务")
            } else {
                String::from("编辑定时任务")
            }
        }
    }
}

pub(crate) fn build_settings_editor_body(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let content = dynamic(
        move || settings.active_editor().get(),
        move |editor| match editor {
            SettingsEditor::None => ().into_any(),
            SettingsEditor::Provider => providers::build_provider_editor_body(store),
            SettingsEditor::Mcp => capabilities::build_mcp_editor_body(store),
            SettingsEditor::Skill => capabilities::build_skill_editor_body(store),
            SettingsEditor::Hook => capabilities::build_hook_editor_body(store),
            SettingsEditor::Profile => providers::build_profile_editor_body(store),
            SettingsEditor::PermissionRule => providers::build_permission_rule_editor_body(store),
            SettingsEditor::Memory => memory_auto::build_memory_editor_body(store),
            SettingsEditor::Automation => memory_auto::build_automation_editor_body(store),
        },
    );
    widget(ScrollView::fill(ScrollAxes::Vertical).label("配置编辑表单")).children(
        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Lg)
                .padding_step(SpacingStep::Xxxl, SpacingStep::Lg)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children(content),
    )
}

pub(crate) fn build_settings_editor_footer(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    dynamic(
        move || settings.active_editor().get(),
        move |editor| match editor {
            SettingsEditor::None => ().into_any(),
            SettingsEditor::Provider => providers::build_provider_editor_footer(store),
            SettingsEditor::Mcp => capabilities::build_mcp_editor_footer(store),
            SettingsEditor::Skill => capabilities::build_skill_editor_footer(store),
            SettingsEditor::Hook => capabilities::build_hook_editor_footer(store),
            SettingsEditor::Profile => providers::build_profile_editor_footer(store),
            SettingsEditor::PermissionRule => providers::build_permission_rule_editor_footer(store),
            SettingsEditor::Memory => memory_auto::build_memory_editor_footer(store),
            SettingsEditor::Automation => memory_auto::build_automation_editor_footer(store),
        },
    )
}
