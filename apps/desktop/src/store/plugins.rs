//! What plugins add to a window, and what the user is asked about them.

use std::collections::{BTreeMap, BTreeSet};

use lilia_harness::{PluginConsent, PluginStart, PluginTool, UserPluginSummary};
use nana_ui::runtime::view::{Store, StorePath};

use super::{WorkbenchStore, WorkbenchStoreStoreFields};
use crate::plugin_results::{ActiveInterfaces, PanelKey, PanelResult};

/// A plugin that was found and that the user has not decided about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfferedPlugin {
    pub start: PluginStart,
    pub name: String,
    pub version: String,
    pub tools: Vec<PluginTool>,
    pub gives_context: bool,
    /// The user allowed something else before.
    pub changed: bool,
}

impl OfferedPlugin {
    pub fn from_summary(plugin: &UserPluginSummary) -> Option<Self> {
        let undecided = plugin.valid
            && plugin.consent != PluginConsent::Allowed
            && !plugin.disabled
            && !plugin.declined;
        undecided.then_some(Self {
            start: plugin.start.clone()?,
            name: plugin.name.clone(),
            version: plugin.version.clone(),
            tools: plugin.contents.tools.clone(),
            gives_context: plugin.contents.gives_context,
            changed: plugin.consent == PluginConsent::Changed,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginOffer {
    pub plugins: Vec<OfferedPlugin>,
    /// The ids of those that are to run. None is at first.
    pub ticked: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Store)]
pub struct PluginsStore {
    /// What the plugins that the user switched on add.
    pub interfaces: ActiveInterfaces,
    /// Whose interfaces are being switched on, or off. It waits for a plugin that is starting.
    pub switching: BTreeMap<String, bool>,
    pub offer: Option<PluginOffer>,
    /// The user is to be asked as soon as it does not get in the way.
    pub offer_is_due: bool,
    pub panel: Option<PanelKey>,
    pub panel_result: PanelResult,
}

/// Takes the question about new plugins back for now.
pub fn put_off_plugin_offer(store: Store<WorkbenchStore>) {
    let plugins = store.plugins();
    if plugins.offer().get_untracked().is_some() {
        plugins.offer_is_due().set(true);
        plugins.offer().set(None);
    }
}
