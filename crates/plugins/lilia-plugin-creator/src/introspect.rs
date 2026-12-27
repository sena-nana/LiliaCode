use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use lilia_storage::{PluginConsent, PluginRecord};
use mutsuki_agent_contracts::AgentToolListRequest;
use mutsuki_runtime_host::ScopeState;
use serde::{Deserialize, Serialize};

use crate::manifest::{
    PluginContents, UserPluginManifest, UserPluginSummary, contain_plugin_dir, interface_choice,
    read_manifest_from_sandbox, validate_plugin_id,
};
use crate::validate::validate_user_plugin;
use crate::{CreatorError, CreatorPluginConfig};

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
pub fn list_user_plugins(
    plugins_root: &Path,
    record: &PluginRecord,
) -> Result<Vec<UserPluginSummary>, CreatorError> {
    if !plugins_root.exists() {
        let _ = record.keep_only(&BTreeSet::new());
        return Ok(Vec::new());
    }
    let canon_root =
        fs::canonicalize(plugins_root).map_err(|source| CreatorError::InvalidRoot {
            path: plugins_root.to_path_buf(),
            source,
        })?;
    if !canon_root.is_dir() {
        return Err(CreatorError::invalid_input(
            format!(
                "plugins root `{}` is not a directory",
                plugins_root.display()
            ),
            "扩展目录不是一个目录",
        ));
    }

    let mut entries = Vec::new();
    for entry in fs::read_dir(&canon_root)? {
        entries.push(entry?);
    }
    entries.sort_by_key(|entry| entry.file_name());
    // Another plugin may come to have the name of one whose directory was removed by hand.
    let present: BTreeSet<String> = entries
        .iter()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    let _ = record.keep_only(&present);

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
                shown_errors: vec![err.shown()],
                disabled: false,
                start: None,
                consent: PluginConsent::Missing,
                declined: false,
                contents: PluginContents::default(),
            });
            continue;
        }

        let disabled = record.is_disabled(&dir_name);
        // One that cannot be read does not hide the others.
        let (valid, errors, shown_errors) = match validate_user_plugin(&canon_root, &dir_name) {
            Ok(report) => (report.valid, report.errors, report.shown_errors),
            Err(err) => (false, vec![err.to_string()], vec![err.shown()]),
        };
        let (manifest, display_path) = match contain_plugin_dir(&canon_root, &dir_name) {
            Ok((sandbox, dir)) => (read_manifest_from_sandbox(&sandbox, &dir_name).ok(), dir),
            Err(_) => (None, entry_path),
        };
        let contents = manifest
            .as_ref()
            .map(|installed| installed.contents(record));
        let manifest = manifest.map(|installed| installed.manifest);
        let own = manifest.as_ref().filter(|it| it.plugin_id == dir_name);
        let start = own.map(UserPluginManifest::start);
        let consent = start.as_ref().map(|start| record.consent(start));
        let (name, version) = manifest
            .map(|it| (it.shown_name(), it.shown_version()))
            .unwrap_or_default();
        let declined = start
            .as_ref()
            .is_some_and(|start| record.is_declined(start, &version));

        summaries.push(UserPluginSummary {
            plugin_id: dir_name,
            name,
            version,
            path: display_path.display().to_string(),
            valid,
            errors,
            shown_errors,
            disabled,
            start,
            consent: consent.unwrap_or(PluginConsent::Missing),
            declined,
            contents: contents.unwrap_or_default(),
        });
    }

    Ok(summaries)
}

/// Inspects the live Mutsuki runtime state, registered tools, mounted context providers,
/// and the installed user plugins.
pub fn inspect_runtime(config: &CreatorPluginConfig) -> Result<RuntimeIntrospection, CreatorError> {
    let mut scopes: Vec<RuntimeScopeSummary> = config
        .scope_manager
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

    let mut registered_tools: Vec<String> = config
        .tools
        .list(AgentToolListRequest::default())
        .tools
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    registered_tools.sort();
    registered_tools.dedup();

    let providers_set: BTreeSet<String> =
        config.mounted_context_providers.iter().cloned().collect();
    let mounted_context_providers: Vec<String> = providers_set.into_iter().collect();

    let mut user_plugins = list_user_plugins(&config.plugins_root, &config.record)?;
    for loaded in config.runtime.loaded_plugins() {
        let is_listed = |plugin: &UserPluginSummary| plugin.plugin_id == loaded.plugin_id;
        if !user_plugins.iter().any(is_listed) {
            // It runs on, and the user can only stop what is shown.
            user_plugins.push(UserPluginSummary {
                name: loaded.plugin_id.clone(),
                version: String::new(),
                path: String::new(),
                valid: false,
                errors: vec!["the directory of the running plugin is gone".to_owned()],
                shown_errors: vec!["目录已被移走，程序仍在运行".to_owned()],
                disabled: false,
                start: None,
                consent: PluginConsent::Missing,
                declined: false,
                contents: PluginContents::default(),
                plugin_id: loaded.plugin_id,
            });
        }
    }
    for plugin in &mut user_plugins {
        // Before a change is allowed, it is the change that the user has to see.
        let loaded = config.runtime.loaded_contents(&plugin.plugin_id);
        plugin.contents.loaded = loaded.is_some();
        if plugin.consent != PluginConsent::Allowed {
            continue;
        }
        if let Some((tools, interface)) = loaded {
            let interface_choice =
                interface_choice(&config.record, &plugin.plugin_id, interface.as_ref());
            plugin.contents = PluginContents {
                tools,
                interface,
                interface_choice,
                ..std::mem::take(&mut plugin.contents)
            };
        }
    }

    Ok(RuntimeIntrospection {
        active_mode: config.current_active_mode(),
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
