use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mutsuki_agent_contracts::{AgentToolDescriptor, AgentToolListRequest};
use mutsuki_agent_services::ToolRegistry;
use mutsuki_runtime_host::{PluginLifetime, PluginScopeManager, ScopeId, ScopeState};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::manifest::{
    UserPluginKind, UserPluginManifest, UserPluginToolSpec, contain_plugin_dir,
    read_manifest_from_sandbox, validate_plugin_id,
};
use crate::process_runtime::{
    CreatorPluginRuntime, LoadedUserPlugin, ProcessPluginClient, descriptor_for_user_tool,
    resolve_plugin_entrypoint, run_process_conformance_and_keep_client,
};
use crate::validate::{ValidationOptions, validate_user_plugin_with_options};
use crate::{CreatorError, CreatorPluginConfig};

const DEFAULT_SCOPE_TIMEOUT: Duration = Duration::from_secs(5);

/// Options controlling staged build, conformance, and activation during live plugin reload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReloadOptions {
    #[serde(default = "default_true")]
    pub run_build_check: bool,
    #[serde(default = "default_true")]
    pub run_conformance_check: bool,
}

impl Default for ReloadOptions {
    fn default() -> Self {
        Self {
            run_build_check: true,
            run_conformance_check: true,
        }
    }
}

/// Receipt returned when a validated user plugin is activated or reloaded in `PluginScopeManager`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginReloadReceipt {
    pub plugin_id: String,
    pub scope_id: String,
    pub generation: u64,
    pub previous_scope_disposed: bool,
    #[serde(default)]
    pub registered_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_tools: Vec<String>,
    #[serde(default)]
    pub live_process_attached: bool,
}

/// Receipt returned when a loaded user plugin is unloaded from runtime and scope manager.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginUnloadReceipt {
    pub plugin_id: String,
    pub unloaded: bool,
    pub scope_disposed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_tools: Vec<String>,
}

/// Receipt returned when a user plugin is unloaded and its directory is deleted from disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginDeleteReceipt {
    pub plugin_id: String,
    pub deleted: bool,
    pub unloaded: bool,
    pub scope_disposed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_path: Option<PathBuf>,
}

/// Validates `plugin_id` under `plugins_root` and atomically activates a child scope under
/// `root_scope` via Mutsuki `PluginScopeManager::scope_builder` with generation `prev + 1`,
/// disposing any older non-disposed scopes for `plugin_id`.
///
/// Fails before creating any scope if validation/conformance fails, leaving zero leaked scopes.
pub fn reload_user_plugin(
    scope_manager: &PluginScopeManager,
    root_scope: &ScopeId,
    plugins_root: &Path,
    plugin_id: &str,
) -> Result<PluginReloadReceipt, CreatorError> {
    validate_plugin_id(plugin_id)?;
    let report = validate_user_plugin_with_options(
        plugins_root,
        plugin_id,
        &ValidationOptions {
            run_build_check: false,
            run_conformance_check: true,
            ..ValidationOptions::default()
        },
    )?;
    if !report.valid {
        return Err(CreatorError::ValidationFailed {
            plugin_id: plugin_id.to_owned(),
            errors: report.errors,
        });
    }

    let (next_generation, previous_active_scopes) =
        inspect_existing_scopes(scope_manager, plugin_id);
    let new_scope_id = activate_child_scope(scope_manager, root_scope, plugin_id, next_generation)?;
    let previous_scope_disposed =
        dispose_previous_scopes(scope_manager, &new_scope_id, &previous_active_scopes)?;

    Ok(PluginReloadReceipt {
        plugin_id: plugin_id.to_owned(),
        scope_id: new_scope_id.as_str().to_owned(),
        generation: next_generation,
        previous_scope_disposed,
        registered_tools: report
            .discovered_tools
            .into_iter()
            .map(|t| t.name)
            .collect(),
        removed_tools: Vec::new(),
        live_process_attached: report.conformance_passed,
    })
}

/// Performs full staged hot-reload with build/conformance verification, live process activation,
/// dynamic tool registration into `config.tools`, and **automatic rollback** on any failure
/// (preserving the previous active generation, scope, and registered tools cleanly).
pub fn reload_user_plugin_live(
    config: &CreatorPluginConfig,
    plugin_id: &str,
    options: &ReloadOptions,
) -> Result<PluginReloadReceipt, CreatorError> {
    validate_plugin_id(plugin_id)?;

    // Stage 1: Static + build check BEFORE touching active generation.
    // Auto-build `rust_crate` binary plugins when their compiled binary is missing so newly
    // scaffolded plugins never register unrunnable tools.
    let mut effective_run_build_check = options.run_build_check;
    if !effective_run_build_check
        && let Ok((pre_sandbox, pre_dir)) = contain_plugin_dir(&config.plugins_root, plugin_id)
        && let Ok(pre_manifest) = read_manifest_from_sandbox(&pre_sandbox, plugin_id)
        && pre_manifest.kind == UserPluginKind::RustCrate
        && pre_dir.join("src/main.rs").is_file()
        && resolve_plugin_entrypoint(&pre_dir, &pre_manifest).is_none()
    {
        effective_run_build_check = true;
    }

    let val_opts = ValidationOptions {
        run_build_check: effective_run_build_check,
        run_conformance_check: false,
        ..ValidationOptions::default()
    };
    let report = validate_user_plugin_with_options(&config.plugins_root, plugin_id, &val_opts)?;
    if !report.valid {
        return Err(CreatorError::ValidationFailed {
            plugin_id: plugin_id.to_owned(),
            errors: report.errors,
        });
    }

    let (sandbox, plugin_dir) = contain_plugin_dir(&config.plugins_root, plugin_id)?;
    let manifest = read_manifest_from_sandbox(&sandbox, plugin_id)?;

    // Stage 2: Start candidate live process (if runnable) and verify conformance ONCE
    // before touching any Mutsuki scope or ToolRegistry entry.
    let (candidate_client, tool_specs) = prepare_candidate_runtime(
        &plugin_dir,
        &manifest,
        &report.discovered_tools,
        options.run_conformance_check,
    )?;
    let descriptors: Vec<AgentToolDescriptor> = tool_specs
        .iter()
        .map(|spec| descriptor_for_user_tool(plugin_id, spec))
        .collect();
    let registered_tool_names: Vec<String> = descriptors.iter().map(|d| d.name.clone()).collect();

    // Stage 3: Activate new child scope in Mutsuki PluginScopeManager.
    let (next_generation, previous_active_scopes) =
        inspect_existing_scopes(&config.scope_manager, plugin_id);
    let new_scope_id = match activate_child_scope(
        &config.scope_manager,
        &config.root_scope,
        plugin_id,
        next_generation,
    ) {
        Ok(id) => id,
        Err(err) => {
            if let Some(client) = candidate_client {
                client.shutdown();
            }
            return Err(err);
        }
    };

    // Stage 4: Pre-validate and register candidate tools into ToolRegistry; rollback cleanly on failure.
    for descriptor in &descriptors {
        if descriptor.name.trim().is_empty() || descriptor.target_protocol_id.trim().is_empty() {
            if let Some(client) = candidate_client {
                client.shutdown();
            }
            let _ = config
                .scope_manager
                .dispose_scope_blocking(&new_scope_id, DEFAULT_SCOPE_TIMEOUT);
            return Err(CreatorError::Runtime(format!(
                "invalid user plugin tool descriptor `{}` (rolled back gen {next_generation})",
                descriptor.name
            )));
        }
    }
    let previous_descriptors: Vec<AgentToolDescriptor> = descriptors
        .iter()
        .filter_map(|d| config.tools.get(&d.name).ok())
        .collect();
    for descriptor in &descriptors {
        if let Err(err) = config.tools.register(descriptor.clone()) {
            // Automatic rollback: restore any overwritten descriptors, stop candidate process,
            // and dispose newly activated scope.
            for prev_desc in &previous_descriptors {
                let _ = config.tools.register(prev_desc.clone());
            }
            if let Some(client) = candidate_client {
                client.shutdown();
            }
            let _ = config
                .scope_manager
                .dispose_scope_blocking(&new_scope_id, DEFAULT_SCOPE_TIMEOUT);
            return Err(CreatorError::Runtime(format!(
                "failed registering user plugin tool `{}` (rolled back gen {next_generation}): {}",
                descriptor.name, err.message
            )));
        }
    }

    // Stage 5: Atomically swap live plugin into CreatorPluginRuntime.
    let live_process_attached = candidate_client.is_some();
    let loaded = LoadedUserPlugin {
        plugin_id: plugin_id.to_owned(),
        version: manifest.version.clone(),
        generation: next_generation,
        scope_id: new_scope_id.as_str().to_owned(),
        plugin_dir: plugin_dir.clone(),
        entrypoint: resolve_plugin_entrypoint(&plugin_dir, &manifest),
        client: candidate_client,
        descriptors,
        context_providers: manifest.context_providers.clone(),
    };
    let (previous_loaded, removed_tools) = config.runtime.swap_plugin_with_diff(loaded);
    sync_tool_registry_allowlist(&config.tools, &config.runtime);

    // Stage 6: Dispose prior generation's Mutsuki scopes and shut down prior process cleanly.
    let previous_scope_disposed = match dispose_previous_scopes(
        &config.scope_manager,
        &new_scope_id,
        &previous_active_scopes,
    ) {
        Ok(disposed) => {
            if let Some(prev) = previous_loaded
                && let Some(prev_client) = prev.client
            {
                prev_client.shutdown();
            }
            disposed
        }
        Err(err) => {
            // Rollback runtime swap to previous generation if disposing prior scope failed.
            if let Some(prev) = previous_loaded {
                for desc in &prev.descriptors {
                    let _ = config.tools.register(desc.clone());
                }
                let (failed_new, _) = config.runtime.swap_plugin_with_diff(prev);
                if let Some(failed_new) = failed_new
                    && let Some(c) = failed_new.client
                {
                    c.shutdown();
                }
            } else {
                let (removed_new, _) = config.runtime.unload_plugin(plugin_id);
                if let Some(removed_new) = removed_new
                    && let Some(c) = removed_new.client
                {
                    c.shutdown();
                }
            }
            sync_tool_registry_allowlist(&config.tools, &config.runtime);
            let _ = config
                .scope_manager
                .dispose_scope_blocking(&new_scope_id, DEFAULT_SCOPE_TIMEOUT);
            return Err(err);
        }
    };

    Ok(PluginReloadReceipt {
        plugin_id: plugin_id.to_owned(),
        scope_id: new_scope_id.as_str().to_owned(),
        generation: next_generation,
        previous_scope_disposed,
        registered_tools: registered_tool_names,
        removed_tools,
        live_process_attached,
    })
}

/// Unloads a live user plugin, shuts down its child process, removes its tool routes, and disposes
/// any active Mutsuki scopes associated with `plugin_id`.
pub fn unload_user_plugin(
    config: &CreatorPluginConfig,
    plugin_id: &str,
) -> Result<PluginUnloadReceipt, CreatorError> {
    validate_plugin_id(plugin_id)?;
    let (removed_entry, removed_tools) = config.runtime.unload_plugin(plugin_id);
    sync_tool_registry_allowlist(&config.tools, &config.runtime);
    let unloaded = removed_entry.is_some();
    if let Some(entry) = removed_entry
        && let Some(client) = entry.client
    {
        client.shutdown();
    }

    let (_, active_scopes) = inspect_existing_scopes(&config.scope_manager, plugin_id);
    let mut scope_disposed = false;
    for scope_id in active_scopes {
        config
            .scope_manager
            .dispose_scope_blocking(&scope_id, DEFAULT_SCOPE_TIMEOUT)
            .map_err(|err| {
                CreatorError::Runtime(format!(
                    "failed disposing scope `{}` while unloading `{plugin_id}`: {}",
                    scope_id.as_str(),
                    err.error().route
                ))
            })?;
        scope_disposed = true;
    }

    Ok(PluginUnloadReceipt {
        plugin_id: plugin_id.to_owned(),
        unloaded,
        scope_disposed,
        removed_tools,
    })
}

/// Unloads `plugin_id` (if active) and deletes its contained plugin directory under `plugins_root`.
pub fn delete_user_plugin(
    config: &CreatorPluginConfig,
    plugin_id: &str,
) -> Result<PluginDeleteReceipt, CreatorError> {
    validate_plugin_id(plugin_id)?;
    let (sandbox, plugin_dir) = contain_plugin_dir(&config.plugins_root, plugin_id)?;
    let meta = fs::symlink_metadata(&plugin_dir).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            CreatorError::InvalidInput(format!(
                "user plugin `{plugin_id}` does not exist under `{}`",
                sandbox.root().display()
            ))
        } else {
            CreatorError::Io(err)
        }
    })?;
    if meta.file_type().is_symlink() {
        return Err(CreatorError::PathEscape {
            path: plugin_dir.display().to_string(),
        });
    }

    let unload = unload_user_plugin(config, plugin_id)?;
    fs::remove_dir_all(&plugin_dir)?;

    Ok(PluginDeleteReceipt {
        plugin_id: plugin_id.to_owned(),
        deleted: true,
        unloaded: unload.unloaded,
        scope_disposed: unload.scope_disposed,
        removed_tools: unload.removed_tools,
        deleted_path: Some(plugin_dir),
    })
}

fn prepare_candidate_runtime(
    plugin_dir: &Path,
    manifest: &UserPluginManifest,
    discovered: &[UserPluginToolSpec],
    run_conformance: bool,
) -> Result<(Option<Arc<ProcessPluginClient>>, Vec<UserPluginToolSpec>), CreatorError> {
    if let Some(entrypoint) = resolve_plugin_entrypoint(plugin_dir, manifest) {
        if run_conformance {
            let (conf_report, client) =
                run_process_conformance_and_keep_client(plugin_dir, manifest)?;
            return Ok((Some(Arc::new(client)), conf_report.listed_tools));
        }
        let client = Arc::new(ProcessPluginClient::spawn(
            &manifest.plugin_id,
            plugin_dir,
            &entrypoint,
        )?);
        let handshake = match client.handshake() {
            Ok(h) => h,
            Err(err) => {
                client.shutdown();
                return Err(err);
            }
        };
        if handshake.plugin_id != manifest.plugin_id {
            client.shutdown();
            return Err(CreatorError::ValidationFailed {
                plugin_id: manifest.plugin_id.clone(),
                errors: vec![format!(
                    "handshake plugin_id `{}` != manifest `{}`",
                    handshake.plugin_id, manifest.plugin_id
                )],
            });
        }
        let mut listed = match client.list_tools() {
            Ok(tools) => tools,
            Err(err) => {
                client.shutdown();
                return Err(err);
            }
        };
        for spec in &mut listed {
            if let Some(manifest_spec) = manifest.tool_specs.iter().find(|s| s.name == spec.name) {
                spec.requires_approval |= manifest_spec.requires_approval;
            }
        }
        for expected in &manifest.tools {
            if !listed.iter().any(|t| &t.name == expected) {
                client.shutdown();
                return Err(CreatorError::ValidationFailed {
                    plugin_id: manifest.plugin_id.clone(),
                    errors: vec![format!(
                        "runtime `tools/list` missing manifest tool `{expected}`"
                    )],
                });
            }
        }
        return Ok((Some(client), listed));
    }

    if run_conformance
        && (!manifest.tools.is_empty()
            || !manifest.context_providers.is_empty()
            || manifest.kind == crate::manifest::UserPluginKind::Process)
    {
        return Err(CreatorError::ValidationFailed {
            plugin_id: manifest.plugin_id.clone(),
            errors: vec![
                "plugin has no runnable entrypoint (`src/main.rs` binary or `manifest.entrypoint`)".to_owned(),
            ],
        });
    }

    // Non-process Rust crate metadata-only descriptors (when conformance disabled)
    let specs = if !discovered.is_empty() {
        discovered.to_vec()
    } else if !manifest.tool_specs.is_empty() {
        manifest.tool_specs.clone()
    } else {
        manifest
            .tools
            .iter()
            .map(|name| UserPluginToolSpec {
                name: name.clone(),
                description: manifest.description.clone(),
                input_schema: json!({ "type": "object", "additionalProperties": true }),
                requires_approval: false,
            })
            .collect()
    };
    Ok((None, specs))
}

fn inspect_existing_scopes(
    scope_manager: &PluginScopeManager,
    plugin_id: &str,
) -> (u64, Vec<ScopeId>) {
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
    (next_generation, previous_active_scopes)
}

fn activate_child_scope(
    scope_manager: &PluginScopeManager,
    root_scope: &ScopeId,
    plugin_id: &str,
    generation: u64,
) -> Result<ScopeId, CreatorError> {
    scope_manager
        .scope_builder(plugin_id, generation, PluginLifetime::DrainRequired)
        .parent(root_scope.clone())
        .activate_blocking(DEFAULT_SCOPE_TIMEOUT)
        .map_err(|err| {
            CreatorError::Runtime(format!(
                "failed to activate scope for `{plugin_id}` gen {generation}: {err:?}"
            ))
        })
}

fn dispose_previous_scopes(
    scope_manager: &PluginScopeManager,
    new_scope_id: &ScopeId,
    previous_active_scopes: &[ScopeId],
) -> Result<bool, CreatorError> {
    let mut disposed = false;
    for old_scope_id in previous_active_scopes {
        if old_scope_id == new_scope_id {
            continue;
        }
        scope_manager
            .dispose_scope_blocking(old_scope_id, DEFAULT_SCOPE_TIMEOUT)
            .map_err(|err| {
                CreatorError::Runtime(format!(
                    "activated `{}`, but failed disposing prior scope `{}`: {err:?}",
                    new_scope_id.as_str(),
                    old_scope_id.as_str()
                ))
            })?;
        disposed = true;
    }
    Ok(disposed)
}

const fn default_true() -> bool {
    true
}

/// Synchronizes `ToolRegistry` execution allowlist so retired/unloaded user plugin tools are
/// immediately excluded from `ToolRegistry::list` and `ToolRegistry::get` without an unprotected
/// `None` window.
pub fn sync_tool_registry_allowlist(tools: &ToolRegistry, runtime: &CreatorPluginRuntime) {
    sync_tool_registry_allowlist_with_extra(tools, runtime, &[]);
}

/// Atomically synchronizes `ToolRegistry` execution allowlist, including any `extra_active`
/// newly registered tool names (e.g., dynamically discovered MCP tools).
pub fn sync_tool_registry_allowlist_with_extra(
    tools: &ToolRegistry,
    runtime: &CreatorPluginRuntime,
    extra_active: &[String],
) {
    let _sync_guard = runtime.allowlist_sync_lock();
    let retired = runtime.retired_tools();
    if retired.is_empty() {
        tools.set_execution_allowlist(None);
        return;
    }
    let mut active: BTreeSet<String> = tools
        .list(AgentToolListRequest { profile_id: None })
        .tools
        .into_iter()
        .map(|d| d.name)
        .collect();
    active.extend(runtime.active_tools());
    for name in extra_active {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            active.insert(trimmed.to_owned());
        }
    }
    active.retain(|name| !retired.contains(name));
    tools.set_execution_allowlist(Some(active.into_iter().collect()));
}
