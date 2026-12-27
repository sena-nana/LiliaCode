use lilia_contracts::{PluginUi, UiRefusal};
use lilia_storage::InterfaceChoice;

use crate::manifest::interface_choice;
use crate::process_runtime::LoadedInterface;
use crate::{CreatorError, CreatorPluginConfig};

/// What a loaded plugin offers to add to the interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginInterface {
    pub plugin_id: String,
    pub name: String,
    pub ui: Result<PluginUi, UiRefusal>,
    pub choice: InterfaceChoice,
}

pub fn plugin_interfaces(config: &CreatorPluginConfig) -> Vec<PluginInterface> {
    let with_choice = |loaded: LoadedInterface| PluginInterface {
        choice: interface_choice(&config.record, &loaded.plugin_id, Some(&loaded.ui)),
        plugin_id: loaded.plugin_id,
        name: loaded.name,
        ui: loaded.ui,
    };
    config
        .runtime
        .interfaces()
        .into_iter()
        .map(with_choice)
        .collect()
}

/// An interface that the user switched on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveInterface {
    pub plugin_id: String,
    pub name: String,
    pub ui: PluginUi,
}

/// What the user switched on. Another plugin may have taken over a tool of the same name, whose
/// results are not laid out by this one.
pub fn active_interfaces(config: &CreatorPluginConfig) -> Vec<ActiveInterface> {
    let mut active = Vec::new();
    for PluginInterface {
        plugin_id,
        name,
        ui,
        choice,
    } in plugin_interfaces(config)
    {
        if let (Ok(mut ui), InterfaceChoice::On) = (ui, choice) {
            let own = |tool: &str| config.runtime.has_tool(&plugin_id, tool);
            ui.cards.retain(|card| own(&card.tool));
            ui.panels.retain(|panel| own(&panel.tool));
            active.push(ActiveInterface {
                plugin_id,
                name,
                ui,
            });
        }
    }
    active
}

/// Switches the interface of a plugin on as the user `seen` it, or off.
pub fn choose_plugin_interface(
    config: &CreatorPluginConfig,
    plugin_id: &str,
    seen: Option<&PluginUi>,
) -> Result<(), CreatorError> {
    let change = config.runtime.change_lock(plugin_id);
    let _changing = change.lock();
    if let Some(seen) = seen {
        let offered = config.runtime.interfaces();
        if !offered
            .iter()
            .any(|loaded| loaded.plugin_id == plugin_id && loaded.ui.as_ref() == Ok(seen))
        {
            return Err(CreatorError::invalid_input(
                format!(
                    "the interface of user plugin `{plugin_id}` has changed since it was shown"
                ),
                "界面在显示之后又有变化，请看过后再打开",
            ));
        }
    }
    Ok(config.record.choose_interface(plugin_id, seen)?)
}
