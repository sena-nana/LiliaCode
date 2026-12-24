//! What the settings show and change for the directory of one window.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use lilia_plugin_extensions::{
    HookConfigStore, HookDryRunResult, HookPayload, HookRule, HookScope,
    test_hook_dry_run_with_evaluator,
};
use lilia_plugin_mcp::{
    ClaudeImportOptions, ClaudeImportReport, KeyringCredentialResolver, McpConfigScope,
    McpCredentialResolver, McpError, McpServerConfig, McpServerStatus, McpTransportConfig,
    has_server_auth_token, new_credential_label,
};
use lilia_storage::{ProjectCommand, ProjectConsent};

use crate::HarnessError;
use crate::mcp_directories::{HeldServers, McpPlace, WindowWorkspace};
use crate::runtime::LiliaHarnessRuntime;

/// Whatever is enabled or set up here may run from then on. A definition that somebody else wrote
/// has to be the one that was `seen`, because an agent may have changed it in the meantime.
pub struct DirectorySettings<'a> {
    runtime: &'a LiliaHarnessRuntime,
    servers: HeldServers,
    hooks: HookConfigStore,
    directory: Option<PathBuf>,
    consent: Option<ProjectConsent>,
}

/// The user saw another definition of the hook `id` than the one that is there.
pub fn changed_hook(id: &str) -> HarnessError {
    HarnessError::Agent(format!("钩子 `{id}` 的配置刚刚有改动，请核对后再试"))
}

impl<'a> DirectorySettings<'a> {
    pub(crate) fn new(runtime: &'a LiliaHarnessRuntime, workspace: &WindowWorkspace) -> Self {
        let home = runtime.paths().home();
        let directory = workspace.directory.clone();
        Self {
            runtime,
            servers: runtime.engine().mcp().hold(McpPlace::of_window(workspace)),
            hooks: HookConfigStore::new(home, directory.clone()),
            directory,
            consent: workspace
                .project
                .as_ref()
                .map(|project| ProjectConsent::new(home, project)),
        }
    }

    pub fn list_mcp_servers(&self) -> Result<Vec<McpServerStatus>, HarnessError> {
        Ok(self.servers.manager.list_servers()?)
    }

    pub fn list_mcp_server_configs(&self) -> Result<Vec<McpServerConfig>, HarnessError> {
        Ok(self.servers.manager.load_shown_servers()?)
    }

    /// The stored credentials of `server`.
    pub fn credentials(&self, server: &McpServerConfig) -> impl McpCredentialResolver + use<> {
        self.servers
            .manager
            .config_store()
            .credential_space(server)
            .resolver(KeyringCredentialResolver)
    }

    pub fn has_auth_token(&self, server: &McpServerConfig) -> bool {
        let McpTransportConfig::Http {
            auth_credential_key: Some(label),
            ..
        } = &server.transport
        else {
            return false;
        };
        let store = self.servers.manager.config_store();
        has_server_auth_token(&store.credential_space(server).key(label))
    }

    /// Like [`Self::upsert_mcp_server`], in place of the server `previous`, whose credentials it
    /// takes over unless they would go somewhere else.
    pub fn replace_mcp_server(
        &self,
        previous: (McpConfigScope, &str),
        scope: McpConfigScope,
        mut cfg: McpServerConfig,
        auth_token: Option<&str>,
    ) -> Result<McpServerStatus, HarnessError> {
        let moves = previous != (scope, cfg.name.trim());
        let into_project = moves && scope == McpConfigScope::Project;
        if into_project && let Some(oauth) = &mut cfg.oauth {
            // The project has a name of its own for it.
            oauth.token_credential_key = None;
        }
        cfg.scope = scope;
        cfg = cfg.normalized()?;
        let store = self.servers.manager.config_store();
        if moves
            && store
                .load_scope(scope)?
                .iter()
                .any(|server| server.name == cfg.name)
        {
            let place = match scope {
                McpConfigScope::Global => "全局",
                McpConfigScope::Project => "当前项目",
            };
            return Err(HarnessError::Agent(format!(
                "{place}已经有名为 {} 的 MCP 服务，请换一个名称",
                cfg.name
            )));
        }
        let before = store
            .load_scope(previous.0)?
            .into_iter()
            .find(|server| server.name == previous.1)
            .ok_or_else(|| McpError::ServerNotFound(previous.1.to_owned()))?;
        // A program can only be given its credentials by importing it, so they stay with it.
        let same_receiver = matches!(cfg.transport, McpTransportConfig::Stdio { .. })
            && matches!(before.transport, McpTransportConfig::Stdio { .. })
            || cfg.destination() == before.destination();
        // Outside of the project, the names it chose could mean the credentials of others.
        let leaves_project =
            before.scope == McpConfigScope::Project && scope == McpConfigScope::Global;
        let token_label = |server: &McpServerConfig| {
            let oauth = server.oauth.as_ref()?;
            Some(oauth.token_credential_key.as_deref()?.trim().to_owned())
        };
        let mut labels = BTreeMap::new();
        for label in before.credential_labels() {
            let new = if leaves_project {
                new_credential_label(&cfg.name)?
            } else if into_project
                && token_label(&before).as_deref() == Some(label)
                && let Some(own) = token_label(&cfg)
            {
                own
            } else {
                label.to_owned()
            };
            labels.insert(label.to_owned(), new);
        }
        cfg.rename_credentials(|label| labels.get(label).map_or(label, String::as_str).to_owned());
        let stays_global = before.scope == McpConfigScope::Global && scope == before.scope;
        if same_receiver && !stays_global {
            let from = self.credentials(&before);
            let to = self.credentials(&cfg);
            for (old, new) in &labels {
                // A project does not get those of others along with the server.
                let own = before.scope == McpConfigScope::Project || old.starts_with("mcp.");
                // Only what is still there can be taken over.
                if own && let Ok(Some(secret)) = from.read_secret(old) {
                    to.store_secret(new, &secret)?;
                }
            }
        }
        let saved = self.save_mcp_server(cfg, auth_token)?;
        if moves {
            self.servers.manager.remove_server(previous.0, previous.1)?;
        }
        self.start_saved(&saved)
    }

    /// Stores optional HTTP auth token in OS keyring, persists MCP server config,
    /// best-effort connects when `cfg.enabled` is true, and syncs discovered tools into profiles.
    pub fn upsert_mcp_server(
        &self,
        scope: McpConfigScope,
        mut cfg: McpServerConfig,
        auth_token: Option<&str>,
    ) -> Result<McpServerStatus, HarnessError> {
        cfg.scope = scope;
        let saved = self.save_mcp_server(cfg, auth_token)?;
        self.start_saved(&saved)
    }

    fn save_mcp_server(
        &self,
        mut cfg: McpServerConfig,
        auth_token: Option<&str>,
    ) -> Result<McpServerConfig, HarnessError> {
        let manager = &self.servers.manager;
        let name = cfg.name.trim().to_owned();
        let secret = auth_token.map(str::trim).filter(|s| !s.is_empty());
        let mut token_label = None;
        if let McpTransportConfig::Http {
            auth_credential_key,
            ..
        } = &mut cfg.transport
        {
            if auth_credential_key.is_none()
                && let Ok(existing_list) = manager.config_store().load_scope(cfg.scope)
                && let Some(existing) = existing_list.into_iter().find(|s| s.name == name)
                && let McpTransportConfig::Http {
                    auth_credential_key: prev_key,
                    ..
                } = existing.transport
            {
                *auth_credential_key = prev_key;
            }
            if secret.is_some() {
                let key = auth_credential_key
                    .clone()
                    .filter(|k| !k.trim().is_empty())
                    .unwrap_or_else(|| format!("mcp.{name}"));
                token_label = Some(key.clone());
                *auth_credential_key = Some(key);
            }
        }
        let saved = cfg.normalized()?;
        if let (Some(label), Some(secret)) = (token_label, secret) {
            self.credentials(&saved).store_secret(&label, secret)?;
        }
        manager.upsert_server(saved.scope, saved.clone())?;
        manager.accept_saved(&saved)?;
        Ok(saved)
    }

    fn start_saved(&self, saved: &McpServerConfig) -> Result<McpServerStatus, HarnessError> {
        if saved.enabled {
            let _ = self.servers.manager.connect_server(&saved.name);
        }
        self.runtime.sync_mcp_tools_into_profiles()?;
        self.list_mcp_servers()?
            .into_iter()
            .find(|status| status.name == saved.name && status.scope == saved.scope)
            .ok_or_else(|| {
                HarnessError::Agent(format!(
                    "MCP server `{}` not found after upsert",
                    saved.name
                ))
            })
    }

    /// Uses the sign-in that was just stored for `server`, as `sign_in` left it.
    pub fn use_sign_in(&self, server: McpServerConfig) -> Result<McpServerStatus, HarnessError> {
        if server.scope == McpConfigScope::Global {
            return self.upsert_mcp_server(server.scope, server, None);
        }
        let manager = &self.servers.manager;
        manager.accept_server(
            server.scope,
            &server.name,
            server.project_command().as_ref(),
        )?;
        self.start_saved(&server)
    }

    pub fn remove_mcp_server(
        &self,
        scope: McpConfigScope,
        name: &str,
    ) -> Result<bool, HarnessError> {
        let removed = self.servers.manager.remove_server(scope, name)?;
        self.runtime.sync_mcp_tools_into_profiles()?;
        Ok(removed)
    }

    pub fn set_mcp_server_enabled(
        &self,
        scope: McpConfigScope,
        name: &str,
        enabled: bool,
        seen: Option<&ProjectCommand>,
    ) -> Result<McpServerConfig, HarnessError> {
        let manager = &self.servers.manager;
        if enabled {
            manager.accept_server(scope, name, seen)?;
        }
        let updated = manager.set_server_enabled(scope, name, enabled)?;
        if enabled {
            let _ = manager.connect_server(name.trim());
        }
        self.runtime.sync_mcp_tools_into_profiles()?;
        Ok(updated)
    }

    pub fn connect_mcp_server(
        &self,
        scope: McpConfigScope,
        name: &str,
        seen: Option<&ProjectCommand>,
    ) -> Result<McpServerStatus, HarnessError> {
        let manager = &self.servers.manager;
        manager.accept_server(scope, name, seen)?;
        let status = manager.connect_server(name)?;
        self.runtime.sync_mcp_tools_into_profiles()?;
        Ok(status)
    }

    pub fn disconnect_mcp_server(&self, name: &str) -> Result<(), HarnessError> {
        let _ = self.servers.manager.leave_off(name);
        self.runtime.sync_mcp_tools_into_profiles()?;
        Ok(())
    }

    /// Nobody has seen what is imported, so servers of a project start after the user allows them.
    pub fn import_claude_desktop_mcp_config(
        &self,
        path: &Path,
        scope: McpConfigScope,
    ) -> Result<(ClaudeImportReport, Vec<McpServerStatus>), HarnessError> {
        let manager = &self.servers.manager;
        let mut report = manager
            .config_store()
            .import_claude_desktop_config_with_options(
                path,
                scope,
                ClaudeImportOptions::default(),
                &KeyringCredentialResolver,
            )?;
        let mut connect_statuses = Vec::new();
        for server in &report.imported {
            if !server.enabled {
                continue;
            }
            match manager.connect_server(&server.name) {
                Ok(status) => connect_statuses.push(status),
                Err(err) => {
                    let status = self
                        .list_mcp_servers()
                        .unwrap_or_default()
                        .into_iter()
                        .find(|status| status.name == server.name && status.scope == scope);
                    match status {
                        Some(status) => connect_statuses.push(status),
                        None => report.warnings.push(format!(
                            "failed connecting imported MCP server `{}`: {err}",
                            server.name
                        )),
                    }
                }
            }
        }
        self.runtime.sync_mcp_tools_into_profiles()?;
        Ok((report, connect_statuses))
    }

    pub fn get_mcp_prompt(
        &self,
        server_name: &str,
        name: &str,
        arguments: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, HarnessError> {
        Ok(self
            .servers
            .manager
            .get_prompt(server_name, name, arguments)?)
    }

    /// The hooks that count, and those of the project that the user has not allowed.
    pub fn list_hooks(&self) -> Result<Vec<HookRule>, HarnessError> {
        let mut rules = self.hooks.load_allowed(self.consent.as_ref())?;
        if self.directory.is_some() {
            for rule in self.hooks.load_scope(HookScope::Project)? {
                if !rules.contains(&rule) {
                    rules.push(rule);
                }
            }
        }
        Ok(rules)
    }

    /// Whether `rule` may run. A hook that is enabled but not allowed stays off.
    pub fn hook_is_allowed(&self, rule: &HookRule) -> bool {
        self.allows(rule.project_command())
    }

    pub fn server_is_allowed(&self, server: &McpServerConfig) -> bool {
        self.allows(server.project_command())
    }

    fn allows(&self, command: Option<ProjectCommand>) -> bool {
        command.is_none_or(|command| {
            self.consent
                .as_ref()
                .is_some_and(|consent| consent.allows(&command))
        })
    }

    fn allow_hook(&self, rule: &HookRule) -> Result<(), HarnessError> {
        match (&self.consent, rule.project_command()) {
            (Some(consent), Some(command)) => consent
                .record([&command], true)
                .map_err(|err| HarnessError::Agent(format!("无法保存选择：{err}"))),
            _ => Ok(()),
        }
    }

    pub fn upsert_hook(
        &self,
        scope: HookScope,
        rule: HookRule,
    ) -> Result<Vec<HookRule>, HarnessError> {
        self.replace_hook(None, None, scope, rule)
    }

    /// Saves hooks nobody has seen, so those of a project run after the user allows them.
    pub fn add_hooks(&self, scope: HookScope, rules: Vec<HookRule>) -> Result<(), HarnessError> {
        for rule in rules {
            self.hooks.upsert_hook(scope, rule)?;
        }
        Ok(())
    }

    /// Like [`Self::upsert_hook`], in place of the hook `previous_id` of `previous_scope`.
    pub fn replace_hook(
        &self,
        previous_scope: Option<HookScope>,
        previous_id: Option<&str>,
        target_scope: HookScope,
        mut rule: HookRule,
    ) -> Result<Vec<HookRule>, HarnessError> {
        rule.scope = target_scope;
        let saved = rule.normalized()?;
        let rules = self.hooks.upsert_hook_with_previous_scope(
            previous_scope,
            previous_id,
            target_scope,
            saved.clone(),
        )?;
        self.allow_hook(&saved)?;
        Ok(rules)
    }

    pub fn remove_hook(&self, scope: HookScope, id: &str) -> Result<bool, HarnessError> {
        Ok(self.hooks.remove_hook(scope, id)?)
    }

    pub fn set_hook_enabled(
        &self,
        scope: HookScope,
        id: &str,
        enabled: bool,
        seen: Option<&ProjectCommand>,
    ) -> Result<HookRule, HarnessError> {
        if enabled {
            let rules = self.hooks.load_scope(scope)?;
            if let Some(rule) = rules.iter().find(|rule| rule.id == id.trim()) {
                if rule.project_command().as_ref() != seen {
                    return Err(changed_hook(id.trim()));
                }
                self.allow_hook(rule)?;
            }
        }
        Ok(self.hooks.set_hook_enabled(scope, id, enabled)?)
    }

    pub fn test_hook_dry_run(
        &self,
        rule: &HookRule,
        payload: &HookPayload,
        execute: bool,
    ) -> Result<HookDryRunResult, HarnessError> {
        Ok(test_hook_dry_run_with_evaluator(
            rule,
            payload,
            self.directory.as_deref(),
            execute,
            self.runtime.engine().hook_prompt_evaluator(),
        )?)
    }
}
