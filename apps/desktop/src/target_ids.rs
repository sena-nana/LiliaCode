use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use lilia_harness::LiliaMode;
use nana_ui::runtime::view::{El, node_ref, on_cleanup, on_mount, use_context};
use nana_ui::runtime::{ComponentView, StableNodeId, UiWorld};
use nana_ui::theme::ThemeAppearance;

use crate::store::WorkbenchTab;

pub const TAB_CONVERSATION: &str = "lilia.workbench.tab.conversation";
pub const TAB_DIFF: &str = "lilia.workbench.tab.diff";
pub const TAB_FILES: &str = "lilia.workbench.tab.files";
pub const TAB_TERMINAL: &str = "lilia.workbench.tab.terminal";
pub const TAB_SUBAGENTS: &str = "lilia.workbench.tab.subagents";
pub const TAB_BROWSER: &str = "lilia.workbench.tab.browser";
pub const TAB_SETTINGS: &str = "lilia.workbench.tab.settings";

pub const MODE_STANDARD: &str = "lilia.workbench.mode.standard";
pub const MODE_CODE: &str = "lilia.workbench.mode.code";
pub const MODE_MINIMAL: &str = "lilia.workbench.mode.minimal";
pub const MODE_CREATOR: &str = "lilia.workbench.mode.creator";

pub const THEME_LIGHT: &str = "lilia.workbench.theme.light";
pub const THEME_DARK: &str = "lilia.workbench.theme.dark";

pub const NEW_TASK: &str = "lilia.workbench.new-task";
pub const PROJECT_OPEN: &str = "lilia.workbench.open-project";
pub const PROJECT_PREFIX: &str = "lilia.project.";
pub const TASK_PREFIX: &str = "lilia.task.";

pub const COMPOSER_INPUT: &str = "lilia.task-session.composer.input";
pub const COMPOSER_SEND: &str = "lilia.task-session.composer.send";
pub const COMPOSER_STOP: &str = "lilia.task-session.composer.stop";
pub const COMPOSER_MODEL_MENU: &str = "lilia.task-session.composer.model-menu";
pub const TIMELINE: &str = "lilia.task-session.timeline";
pub const STREAMING_REPLY_ROW: &str = "lilia.task-session.streaming-reply";

pub const INSPECTOR: &str = "lilia.task-session.inspector";
pub const INSPECTOR_TOGGLE: &str = "lilia.task-session.inspector.toggle";

pub const DIFF_REFRESH: &str = "lilia.diff.refresh";
pub const FILES_REFRESH: &str = "lilia.files.refresh";
pub const TOAST_DISMISS: &str = "lilia.toast.dismiss";
pub const PLUGINS_REFRESH: &str = "lilia.plugins.refresh";
pub const PLUGINS_SCAFFOLD: &str = "lilia.plugins.scaffold";

pub const SETTINGS_PROVIDER_SAVE: &str = "lilia.settings.provider.save";
pub const SETTINGS_PROVIDER_API_KEY: &str = "lilia.settings.provider.api-key";
pub const SETTINGS_PROVIDER_TEST: &str = "lilia.settings.provider.test";
pub const SETTINGS_PRESET_OLLAMA: &str = "lilia.settings.provider.preset.ollama";
pub const SETTINGS_REMOTE_TOGGLE: &str = "lilia.settings.remote.toggle";
pub const SETTINGS_REMOTE_START_PAIRING: &str = "lilia.settings.remote.start-pairing";
pub const SETTINGS_REMOTE_CANCEL_PAIRING: &str = "lilia.settings.remote.cancel-pairing";
pub const SETTINGS_REMOTE_REVOKE_PREFIX: &str = "lilia.settings.remote.revoke.";

pub const BROWSER_TAKEOVER_PREFIX: &str = "lilia.browser.takeover.";
pub const BROWSER_RESUME_PREFIX: &str = "lilia.browser.resume.";
pub const BROWSER_CLOSE_PREFIX: &str = "lilia.browser.close.";

pub const APPROVAL_APPROVE_PREFIX: &str = "lilia.approval.approve.";
pub const APPROVAL_DENY_PREFIX: &str = "lilia.approval.deny.";

pub const CONFIRM_DIALOG_CONFIRM: &str = "lilia.confirm.confirm";
pub const CONFIRM_DIALOG_CANCEL: &str = "lilia.confirm.cancel";
pub const COMMAND_PALETTE: &str = "lilia.command-palette";

/// Maps semantic debug target IDs to currently mounted NanaUI `StableNodeId`s.
#[derive(Clone, Default)]
pub struct TargetRegistry {
    nodes: Arc<Mutex<HashMap<String, StableNodeId>>>,
}

impl TargetRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, id: &str, node: StableNodeId) {
        if let Ok(mut guard) = self.nodes.lock() {
            guard.insert(id.to_owned(), node);
        }
    }

    pub fn unregister(&self, id: &str, expected: StableNodeId) {
        if let Ok(mut guard) = self.nodes.lock()
            && guard.get(id) == Some(&expected)
        {
            guard.remove(id);
        }
    }

    pub fn node_id(&self, id: &str) -> Option<StableNodeId> {
        self.nodes.lock().ok()?.get(id).copied()
    }

    pub fn mounted_node_id(&self, world: &UiWorld, id: &str) -> Option<StableNodeId> {
        let node = self.node_id(id)?;
        is_node_visible_in_world(world, node).then_some(node)
    }

    pub fn mounted_targets(&self, world: &UiWorld) -> HashSet<String> {
        let Ok(guard) = self.nodes.lock() else {
            return HashSet::new();
        };
        guard
            .iter()
            .filter_map(|(id, &node)| is_node_visible_in_world(world, node).then(|| id.clone()))
            .collect()
    }
}

fn is_node_visible_in_world(world: &UiWorld, node: StableNodeId) -> bool {
    let mut cursor = Some(node);
    for _ in 0..64 {
        let Some(current) = cursor else {
            return true;
        };
        if !world.is_mounted(current)
            || world
                .node_style(current)
                .is_some_and(|style| style.layout.omits_box())
        {
            return false;
        }
        cursor = world.node(current).and_then(|entry| entry.parent);
    }
    true
}

/// Bind a mounted NanaUI element to a stable debug target ID when a `TargetRegistry` is active.
pub fn bind_target<C: ComponentView>(el: El<C>, target_id: &'static str) -> El<C> {
    let Some(registry) = use_context::<TargetRegistry>() else {
        return el;
    };
    let ref_node = node_ref();
    let mounted: Arc<Mutex<Option<StableNodeId>>> = Arc::new(Mutex::new(None));
    let mount_reg = registry.clone();
    let mount_slot = Arc::clone(&mounted);
    on_mount(move |_| {
        if let Some(id) = ref_node.get_untracked() {
            if let Ok(mut guard) = mount_slot.lock() {
                *guard = Some(id);
            }
            mount_reg.register(target_id, id);
        }
    });
    on_cleanup(move || {
        let id = mounted.lock().ok().and_then(|mut guard| guard.take());
        if let Some(id) = id {
            registry.unregister(target_id, id);
        }
    });
    el.node_ref(ref_node)
}

pub const fn tab_target_id(tab: WorkbenchTab) -> &'static str {
    match tab {
        WorkbenchTab::Conversation => TAB_CONVERSATION,
        WorkbenchTab::Diff => TAB_DIFF,
        WorkbenchTab::Files => TAB_FILES,
        WorkbenchTab::Terminal => TAB_TERMINAL,
        WorkbenchTab::Subagents => TAB_SUBAGENTS,
        WorkbenchTab::Browser => TAB_BROWSER,
        WorkbenchTab::Settings => TAB_SETTINGS,
    }
}

pub fn tab_for_target_id(target_id: &str) -> Option<WorkbenchTab> {
    match target_id {
        TAB_CONVERSATION => Some(WorkbenchTab::Conversation),
        TAB_DIFF => Some(WorkbenchTab::Diff),
        TAB_FILES => Some(WorkbenchTab::Files),
        TAB_TERMINAL => Some(WorkbenchTab::Terminal),
        TAB_SUBAGENTS => Some(WorkbenchTab::Subagents),
        TAB_BROWSER => Some(WorkbenchTab::Browser),
        TAB_SETTINGS => Some(WorkbenchTab::Settings),
        _ => None,
    }
}

pub const fn mode_target_id(mode: LiliaMode) -> &'static str {
    match mode {
        LiliaMode::Standard => MODE_STANDARD,
        LiliaMode::Code => MODE_CODE,
        LiliaMode::Minimal => MODE_MINIMAL,
        LiliaMode::Creator => MODE_CREATOR,
    }
}

pub fn mode_for_target_id(target_id: &str) -> Option<LiliaMode> {
    match target_id {
        MODE_STANDARD => Some(LiliaMode::Standard),
        MODE_CODE => Some(LiliaMode::Code),
        MODE_MINIMAL => Some(LiliaMode::Minimal),
        MODE_CREATOR => Some(LiliaMode::Creator),
        _ => None,
    }
}

pub const fn theme_target_id(appearance: ThemeAppearance) -> &'static str {
    match appearance {
        ThemeAppearance::Light => THEME_LIGHT,
        ThemeAppearance::Dark | ThemeAppearance::Custom => THEME_DARK,
    }
}

pub fn theme_for_target_id(target_id: &str) -> Option<ThemeAppearance> {
    match target_id {
        THEME_LIGHT => Some(ThemeAppearance::Light),
        THEME_DARK => Some(ThemeAppearance::Dark),
        _ => None,
    }
}

pub fn project_target_id(project_id: &str) -> String {
    format!("{PROJECT_PREFIX}{project_id}")
}

pub fn task_target_id(task_id: &str) -> String {
    format!("{TASK_PREFIX}{task_id}")
}

pub fn remote_revoke_target_id(device_id: &str) -> String {
    format!("{SETTINGS_REMOTE_REVOKE_PREFIX}{device_id}")
}

pub fn browser_takeover_target_id(tab_id: &str) -> String {
    format!("{BROWSER_TAKEOVER_PREFIX}{tab_id}")
}

pub fn browser_resume_target_id(tab_id: &str) -> String {
    format!("{BROWSER_RESUME_PREFIX}{tab_id}")
}

pub fn browser_close_target_id(tab_id: &str) -> String {
    format!("{BROWSER_CLOSE_PREFIX}{tab_id}")
}

pub fn approval_approve_target_id(action_id: &str) -> String {
    format!("{APPROVAL_APPROVE_PREFIX}{action_id}")
}

pub fn approval_deny_target_id(action_id: &str) -> String {
    format!("{APPROVAL_DENY_PREFIX}{action_id}")
}
