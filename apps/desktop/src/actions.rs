use lilia_harness::LiliaMode;
use nana_ui::runtime::{
    ActionDescriptor, ActionId, ActionRegistry, CONTEXT_MODAL, ContextPredicate,
};

use crate::store::WorkbenchTab;

pub const ACTION_MODE_STANDARD: &str = "mode.standard";
pub const ACTION_MODE_CODE: &str = "mode.code";
pub const ACTION_MODE_MINIMAL: &str = "mode.minimal";
pub const ACTION_MODE_CREATOR: &str = "mode.creator";
pub const ACTION_NEW_TASK: &str = "task.new";
pub const ACTION_TAB_CONVERSATION: &str = "tab.conversation";
pub const ACTION_TAB_DIFF: &str = "tab.diff";
pub const ACTION_TAB_FILES: &str = "tab.files";
pub const ACTION_TAB_TERMINAL: &str = "tab.terminal";
pub const ACTION_TAB_SUBAGENTS: &str = "tab.subagents";
pub const ACTION_TAB_BROWSER: &str = "tab.browser";
pub const ACTION_TAB_PLUGINS: &str = "tab.plugins";
pub const ACTION_TAB_SETTINGS: &str = "tab.settings";
pub const ACTION_REFRESH_DIFF: &str = "diff.refresh";

pub fn action_id_for_mode(mode: LiliaMode) -> &'static str {
    match mode {
        LiliaMode::Standard => ACTION_MODE_STANDARD,
        LiliaMode::Code => ACTION_MODE_CODE,
        LiliaMode::Minimal => ACTION_MODE_MINIMAL,
        LiliaMode::Creator => ACTION_MODE_CREATOR,
    }
}

pub fn mode_for_action_id(action: &ActionId) -> Option<LiliaMode> {
    match action.as_str() {
        ACTION_MODE_STANDARD => Some(LiliaMode::Standard),
        ACTION_MODE_CODE => Some(LiliaMode::Code),
        ACTION_MODE_MINIMAL => Some(LiliaMode::Minimal),
        ACTION_MODE_CREATOR => Some(LiliaMode::Creator),
        _ => None,
    }
}

pub fn action_id_for_tab(tab: WorkbenchTab) -> &'static str {
    match tab {
        WorkbenchTab::Conversation => ACTION_TAB_CONVERSATION,
        WorkbenchTab::Diff => ACTION_TAB_DIFF,
        WorkbenchTab::Files => ACTION_TAB_FILES,
        WorkbenchTab::Terminal => ACTION_TAB_TERMINAL,
        WorkbenchTab::Subagents => ACTION_TAB_SUBAGENTS,
        WorkbenchTab::Browser => ACTION_TAB_BROWSER,
        WorkbenchTab::Plugins => ACTION_TAB_PLUGINS,
        WorkbenchTab::Settings => ACTION_TAB_SETTINGS,
    }
}

pub fn tab_for_action_id(action: &ActionId) -> Option<WorkbenchTab> {
    match action.as_str() {
        ACTION_TAB_CONVERSATION => Some(WorkbenchTab::Conversation),
        ACTION_TAB_DIFF => Some(WorkbenchTab::Diff),
        ACTION_TAB_FILES => Some(WorkbenchTab::Files),
        ACTION_TAB_TERMINAL => Some(WorkbenchTab::Terminal),
        ACTION_TAB_SUBAGENTS => Some(WorkbenchTab::Subagents),
        ACTION_TAB_BROWSER => Some(WorkbenchTab::Browser),
        ACTION_TAB_PLUGINS => Some(WorkbenchTab::Plugins),
        ACTION_TAB_SETTINGS => Some(WorkbenchTab::Settings),
        _ => None,
    }
}

pub fn build_action_registry() -> ActionRegistry {
    let mut registry = ActionRegistry::new();
    for mode in LiliaMode::ALL {
        registry
            .register(
                ActionDescriptor::labeled(
                    action_id_for_mode(mode),
                    format!("Switch Mode: {}", mode.label()),
                )
                .category("Harness")
                .keywords(["mode", mode.as_str()])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
            )
            .expect("unique mode action id");
    }
    for tab in WorkbenchTab::ALL {
        registry
            .register(
                ActionDescriptor::labeled(
                    action_id_for_tab(tab),
                    format!("Show Tab: {}", tab.label()),
                )
                .category("Navigation")
                .keywords(["tab", tab.label()])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
            )
            .expect("unique tab action id");
    }
    registry
        .register(
            ActionDescriptor::labeled(ACTION_NEW_TASK, "New Task")
                .category("Tasks")
                .keywords(["task", "new"])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
        )
        .expect("unique task action id");
    registry
        .register(
            ActionDescriptor::labeled(ACTION_REFRESH_DIFF, "Refresh Diff")
                .category("Workspace")
                .keywords(["git", "diff", "refresh"])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
        )
        .expect("unique diff refresh action id");
    registry
}
