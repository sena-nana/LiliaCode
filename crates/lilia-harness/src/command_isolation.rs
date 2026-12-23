use std::path::{Path, PathBuf};
use std::sync::RwLock;

use lilia_plugin_terminal::{CommandIsolation, CommandIsolationSettings};
use serde::{Deserialize, Serialize};

use crate::HarnessError;

/// User choice of how far the agent's commands may reach.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandIsolationPrefs {
    pub enabled: bool,
    pub network_allowed: bool,
    pub writable_paths: Vec<PathBuf>,
}

pub(crate) struct CommandIsolationStore {
    path: PathBuf,
    hidden_paths: Vec<PathBuf>,
    prefs: RwLock<CommandIsolationPrefs>,
}

impl CommandIsolationStore {
    pub(crate) fn open(lilia_home: &Path) -> Result<Self, HarnessError> {
        let path = lilia_home.join("command_isolation.json");
        // An unreadable file must not silently turn a chosen isolation off.
        let prefs = if path.exists() {
            serde_json::from_str(&std::fs::read_to_string(&path)?)?
        } else {
            CommandIsolationPrefs::default()
        };
        Ok(Self {
            path,
            hidden_paths: ["config", "db", "remote", "browser-profile"]
                .iter()
                .map(|name| lilia_home.join(name))
                .collect(),
            prefs: RwLock::new(prefs),
        })
    }

    pub(crate) fn prefs(&self) -> CommandIsolationPrefs {
        self.prefs
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(crate) fn set(&self, prefs: CommandIsolationPrefs) -> Result<(), HarnessError> {
        if let Some(relative) = prefs.writable_paths.iter().find(|path| !path.is_absolute()) {
            return Err(HarnessError::Agent(format!(
                "可写目录必须是绝对路径：{}",
                relative.display()
            )));
        }
        let mut guard = self
            .prefs
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&self.path, serde_json::to_string_pretty(&prefs)?)?;
        *guard = prefs;
        Ok(())
    }

    pub(crate) fn effective(&self) -> CommandIsolation {
        let prefs = self.prefs();
        if !prefs.enabled {
            return CommandIsolation::Off;
        }
        CommandIsolation::On(CommandIsolationSettings {
            network_allowed: prefs.network_allowed,
            writable_paths: prefs.writable_paths,
            hidden_paths: self.hidden_paths.clone(),
        })
    }
}
