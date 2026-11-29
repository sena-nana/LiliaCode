use std::path::Path;
use std::time::Duration;

use mutsuki_runtime_host::{PluginLifetime, PluginScopeManager, ScopeId, ScopeState};
use serde::{Deserialize, Serialize};

use crate::CreatorError;
use crate::manifest::validate_plugin_id;
use crate::validate::validate_user_plugin;

const DEFAULT_SCOPE_TIMEOUT: Duration = Duration::from_secs(5);

/// Receipt returned when a validated user plugin is activated or reloaded in `PluginScopeManager`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginReloadReceipt {
    pub plugin_id: String,
    pub scope_id: String,
    pub generation: u64,
    pub previous_scope_disposed: bool,
}

/// Validates `plugin_id` under `plugins_root` and atomically activates a child scope under
/// `root_scope` via Mutsuki `PluginScopeManager::scope_builder` with generation `prev + 1`,
/// disposing any older non-disposed scopes for `plugin_id`.
///
/// Fails before creating any scope if validation fails, leaving zero leaked scopes.
pub fn reload_user_plugin(
    scope_manager: &PluginScopeManager,
    root_scope: &ScopeId,
    plugins_root: &Path,
    plugin_id: &str,
) -> Result<PluginReloadReceipt, CreatorError> {
    validate_plugin_id(plugin_id)?;
    let report = validate_user_plugin(plugins_root, plugin_id)?;
    if !report.valid {
        return Err(CreatorError::ValidationFailed {
            plugin_id: plugin_id.to_owned(),
            errors: report.errors,
        });
    }

    let snapshots = scope_manager.snapshots();
    let max_prev_generation = snapshots
        .iter()
        .filter(|snap| snap.plugin_id == plugin_id)
        .map(|snap| snap.plugin_generation)
        .max()
        .unwrap_or(0);
    let next_generation = max_prev_generation.saturating_add(1);

    let previous_active_scopes: Vec<ScopeId> = snapshots
        .into_iter()
        .filter(|snap| snap.plugin_id == plugin_id && snap.state != ScopeState::Disposed)
        .map(|snap| snap.scope_id)
        .collect();

    let new_scope_id = scope_manager
        .scope_builder(plugin_id, next_generation, PluginLifetime::DrainRequired)
        .parent(root_scope.clone())
        .activate_blocking(DEFAULT_SCOPE_TIMEOUT)
        .map_err(|err| {
            CreatorError::Runtime(format!(
                "failed to activate scope for `{plugin_id}` gen {next_generation}: {err:?}"
            ))
        })?;

    let mut previous_scope_disposed = false;
    for old_scope_id in previous_active_scopes {
        if old_scope_id == new_scope_id {
            continue;
        }
        scope_manager
            .dispose_scope_blocking(&old_scope_id, DEFAULT_SCOPE_TIMEOUT)
            .map_err(|err| {
                CreatorError::Runtime(format!(
                    "activated `{}` gen {next_generation}, but failed disposing prior scope `{}`: {err:?}",
                    new_scope_id.as_str(),
                    old_scope_id.as_str()
                ))
            })?;
        previous_scope_disposed = true;
    }

    Ok(PluginReloadReceipt {
        plugin_id: plugin_id.to_owned(),
        scope_id: new_scope_id.as_str().to_owned(),
        generation: next_generation,
        previous_scope_disposed,
    })
}
