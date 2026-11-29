use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use mutsuki_agent_contracts::AgentToolListRequest;
use mutsuki_agent_services::ToolRegistry;
use mutsuki_runtime_host::{PluginScopeManager, ScopeState};
use serde::{Deserialize, Serialize};

use crate::CreatorError;
use crate::manifest::{
    UserPluginSummary, contain_plugin_dir, read_manifest_from_sandbox, validate_plugin_id,
};
use crate::validate::validate_user_plugin;

/// Summary of a live or disposed Mutsuki scope in `PluginScopeManager`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeScopeSummary {
    pub scope_id: String,
    pub plugin_id: String,
    pub generation: u64,
    pub state: String,
}

/// Complete runtime introspection snapshot covering Mutsuki scopes, registered tools,
/// mounted context providers, and discovered user plugins.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeIntrospection {
    pub active_mode: String,
    pub scopes: Vec<RuntimeScopeSummary>,
    pub registered_tools: Vec<String>,
    pub mounted_context_providers: Vec<String>,
    pub user_plugins: Vec<UserPluginSummary>,
}

/// Lists and validates all user plugin directories under `plugins_root` in deterministic order.
pub fn list_user_plugins(plugins_root: &Path) -> Result<Vec<UserPluginSummary>, CreatorError> {
    if !plugins_root.exists() {
        return Ok(Vec::new());
    }
    let canon_root =
        fs::canonicalize(plugins_root).map_err(|source| CreatorError::InvalidRoot {
            path: plugins_root.to_path_buf(),
            source,
        })?;
    if !canon_root.is_dir() {
        return Err(CreatorError::InvalidInput(format!(
            "plugins root `{}` is not a directory",
            plugins_root.display()
        )));
    }

    let mut entries = Vec::new();
    for entry in fs::read_dir(&canon_root)? {
        entries.push(entry?);
    }
    entries.sort_by_key(|entry| entry.file_name());

    let mut summaries = Vec::new();
    for entry in entries {
        let dir_name = entry.file_name().to_string_lossy().into_owned();
        let entry_path = entry.path();
        let file_type = entry.file_type()?;

        let is_dir = if file_type.is_symlink() {
            fs::canonicalize(&entry_path)
                .map(|target| target.is_dir() && target.starts_with(&canon_root))
                .unwrap_or(false)
        } else {
            file_type.is_dir()
        };
        if !is_dir {
            continue;
        }

        if let Err(err) = validate_plugin_id(&dir_name) {
            summaries.push(UserPluginSummary {
                plugin_id: dir_name,
                name: String::new(),
                version: String::new(),
                path: entry_path.display().to_string(),
                valid: false,
                errors: vec![err.to_string()],
            });
            continue;
        }

        let report = validate_user_plugin(&canon_root, &dir_name)?;
        let (name, version, display_path) = match contain_plugin_dir(&canon_root, &dir_name) {
            Ok((sandbox, dir)) => {
                let (name, version) = match read_manifest_from_sandbox(&sandbox, &dir_name) {
                    Ok(manifest) => (manifest.name, manifest.version),
                    Err(_) => (String::new(), String::new()),
                };
                (name, version, dir.display().to_string())
            }
            Err(_) => (
                String::new(),
                String::new(),
                entry_path.display().to_string(),
            ),
        };

        summaries.push(UserPluginSummary {
            plugin_id: dir_name,
            name,
            version,
            path: display_path,
            valid: report.valid,
            errors: report.errors,
        });
    }

    Ok(summaries)
}

/// Inspects the live Mutsuki runtime state, registered tools, mounted context providers,
/// and user plugins under `plugins_root`.
pub fn inspect_runtime(
    active_mode: &str,
    scope_manager: &PluginScopeManager,
    tools: &ToolRegistry,
    mounted_context_providers: &[String],
    plugins_root: &Path,
) -> Result<RuntimeIntrospection, CreatorError> {
    let mut scopes: Vec<RuntimeScopeSummary> = scope_manager
        .snapshots()
        .into_iter()
        .map(|snap| RuntimeScopeSummary {
            scope_id: snap.scope_id.as_str().to_owned(),
            plugin_id: snap.plugin_id,
            generation: snap.plugin_generation,
            state: scope_state_label(snap.state).to_owned(),
        })
        .collect();
    scopes.sort_by(|left, right| {
        left.plugin_id
            .cmp(&right.plugin_id)
            .then_with(|| left.generation.cmp(&right.generation))
            .then_with(|| left.scope_id.cmp(&right.scope_id))
    });

    let mut registered_tools: Vec<String> = tools
        .list(AgentToolListRequest::default())
        .tools
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    registered_tools.sort();
    registered_tools.dedup();

    let providers_set: BTreeSet<String> = mounted_context_providers.iter().cloned().collect();
    let mounted_context_providers: Vec<String> = providers_set.into_iter().collect();

    let user_plugins = list_user_plugins(plugins_root)?;

    Ok(RuntimeIntrospection {
        active_mode: active_mode.to_owned(),
        scopes,
        registered_tools,
        mounted_context_providers,
        user_plugins,
    })
}

pub(crate) fn scope_state_label(state: ScopeState) -> &'static str {
    match state {
        ScopeState::Created => "Created",
        ScopeState::Resolving => "Resolving",
        ScopeState::Activating => "Activating",
        ScopeState::Active => "Active",
        ScopeState::Suspending => "Suspending",
        ScopeState::Suspended => "Suspended",
        ScopeState::Draining => "Draining",
        ScopeState::Disposing => "Disposing",
        ScopeState::Disposed => "Disposed",
        ScopeState::FailedDirty => "FailedDirty",
    }
}
