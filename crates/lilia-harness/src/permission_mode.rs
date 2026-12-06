use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use lilia_contracts::TaskId;
use mutsuki_agent_contracts::AgentPermissionMode;

use crate::HarnessError;

/// Durable per-task permission mode registry (`permission_modes.json`) plus in-memory
/// session-scoped tool allow-rules ("Allow for session").
pub struct PermissionModeRegistry {
    path: Option<PathBuf>,
    modes: Mutex<BTreeMap<String, AgentPermissionMode>>,
    session_allowed_tools: Mutex<HashMap<String, BTreeSet<String>>>,
}

impl Default for PermissionModeRegistry {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl PermissionModeRegistry {
    pub fn in_memory() -> Self {
        Self {
            path: None,
            modes: Mutex::new(BTreeMap::new()),
            session_allowed_tools: Mutex::new(HashMap::new()),
        }
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self, HarnessError> {
        let path = path.as_ref().to_path_buf();
        let initial = if path.exists() {
            let raw = std::fs::read_to_string(&path)?;
            serde_json::from_str::<BTreeMap<String, AgentPermissionMode>>(&raw).unwrap_or_default()
        } else {
            BTreeMap::new()
        };
        Ok(Self {
            path: Some(path),
            modes: Mutex::new(initial),
            session_allowed_tools: Mutex::new(HashMap::new()),
        })
    }

    pub fn mode_for(&self, task_id: &TaskId) -> Option<AgentPermissionMode> {
        self.modes
            .lock()
            .ok()
            .and_then(|guard| guard.get(task_id.as_str()).copied())
    }

    pub fn set_mode(
        &self,
        task_id: &TaskId,
        mode: AgentPermissionMode,
    ) -> Result<(), HarnessError> {
        let snapshot = {
            let mut guard = self.modes.lock().map_err(|_| {
                HarnessError::Runtime("permission mode registry mutex poisoned".into())
            })?;
            guard.insert(task_id.as_str().to_owned(), mode);
            guard.clone()
        };
        self.persist(&snapshot)
    }

    pub fn remove_task(&self, task_id: &TaskId) -> Result<(), HarnessError> {
        let snapshot = {
            let mut guard = self.modes.lock().map_err(|_| {
                HarnessError::Runtime("permission mode registry mutex poisoned".into())
            })?;
            guard.remove(task_id.as_str());
            guard.clone()
        };
        if let Ok(mut allowed) = self.session_allowed_tools.lock() {
            allowed.remove(task_id.as_str());
        }
        self.persist(&snapshot)
    }

    pub fn allow_tool_for_session(
        &self,
        task_id: &TaskId,
        tool_name: &str,
    ) -> Result<(), HarnessError> {
        let trimmed = tool_name.trim();
        if trimmed.is_empty() {
            return Err(HarnessError::Agent("tool name must not be empty".into()));
        }
        let mut guard = self
            .session_allowed_tools
            .lock()
            .map_err(|_| HarnessError::Runtime("session tool allow-list mutex poisoned".into()))?;
        guard
            .entry(task_id.as_str().to_owned())
            .or_default()
            .insert(trimmed.to_owned());
        Ok(())
    }

    pub fn is_tool_allowed_for_session(&self, task_id: &TaskId, tool_name: &str) -> bool {
        let trimmed = tool_name.trim();
        if trimmed.is_empty() {
            return false;
        }
        self.session_allowed_tools
            .lock()
            .ok()
            .and_then(|guard| guard.get(task_id.as_str()).map(|set| set.contains(trimmed)))
            .unwrap_or(false)
    }

    pub fn session_allowed_tools(&self, task_id: &TaskId) -> Vec<String> {
        self.session_allowed_tools
            .lock()
            .ok()
            .and_then(|guard| {
                guard
                    .get(task_id.as_str())
                    .map(|set| set.iter().cloned().collect())
            })
            .unwrap_or_default()
    }

    pub fn clear_session_allowed_tools(&self, task_id: &TaskId) -> Result<(), HarnessError> {
        let mut guard = self
            .session_allowed_tools
            .lock()
            .map_err(|_| HarnessError::Runtime("session tool allow-list mutex poisoned".into()))?;
        guard.remove(task_id.as_str());
        Ok(())
    }

    fn persist(
        &self,
        snapshot: &BTreeMap<String, AgentPermissionMode>,
    ) -> Result<(), HarnessError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let encoded = serde_json::to_string_pretty(snapshot)?;
        std::fs::write(path, encoded)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_mode_registry_persists_modes_and_scopes_session_allowlist() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = temp.path().join("permission_modes.json");
        let task_id = TaskId::new("task-perm-1").expect("task id");

        let registry = PermissionModeRegistry::open(&path).expect("open registry");
        assert_eq!(registry.mode_for(&task_id), None);

        registry
            .set_mode(&task_id, AgentPermissionMode::Full)
            .expect("set full");
        assert_eq!(registry.mode_for(&task_id), Some(AgentPermissionMode::Full));

        registry
            .allow_tool_for_session(&task_id, "terminal.exec")
            .expect("allow terminal.exec");
        registry
            .allow_tool_for_session(&task_id, "workspace.write_file")
            .expect("allow workspace.write_file");
        assert!(registry.is_tool_allowed_for_session(&task_id, "terminal.exec"));
        assert_eq!(
            registry.session_allowed_tools(&task_id),
            vec!["terminal.exec", "workspace.write_file"]
        );

        let reopened = PermissionModeRegistry::open(&path).expect("reopen registry");
        assert_eq!(reopened.mode_for(&task_id), Some(AgentPermissionMode::Full));
        // Session allow-list is intentionally session-scoped (in-memory only).
        assert!(reopened.session_allowed_tools(&task_id).is_empty());

        reopened.remove_task(&task_id).expect("remove task");
        assert_eq!(reopened.mode_for(&task_id), None);
    }
}
