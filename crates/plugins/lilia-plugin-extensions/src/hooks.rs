use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use lilia_storage::{
    LiliaDataPaths, ProjectCommand, ProjectCommandDetail, ProjectCommandKind, ProjectConsent, Runs,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::ExtensionsError;
use crate::hook_remote::{
    DEFAULT_PROMPT_HOOK_TIMEOUT_MS, HookHandler, HookPromptEvaluator, execute_http_hook,
    execute_prompt_hook,
};

pub const HOOKS_CONFIG_FILE_NAME: &str = "hooks.json";
pub const DEFAULT_HOOK_TIMEOUT_MS: u64 = 10_000;
pub const MAX_HOOK_OUTPUT_BYTES: usize = 128 * 1024;
const CHILD_POLL_INTERVAL: Duration = Duration::from_millis(10);
const TIMEOUT_PIPE_DRAIN_GRACE: Duration = Duration::from_millis(200);

const SECRET_SUBSTRINGS: &[&str] = &[
    "API_KEY",
    "SECRET",
    "TOKEN",
    "PASSWORD",
    "CREDENTIAL",
    "PRIVATE_KEY",
    "COOKIE",
    "DATABASE_URL",
    "REDIS_URL",
    "SSH_AUTH_SOCK",
];
const SECRET_PREFIXES: &[&str] = &[
    "AWS_",
    "OPENAI_",
    "ANTHROPIC_",
    "DEEPSEEK_",
    "AZURE_",
    "GCP_",
    "GOOGLE_",
    "GH_",
    "GITHUB_",
    "NPM_CONFIG_",
    "GEMINI_",
    "OPENROUTER_",
    "HF_",
];

/// Lifecycle events intercepted by the LiliaCode Hooks engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HookEvent {
    #[serde(alias = "pre_tool_use")]
    PreToolUse,
    #[serde(alias = "post_tool_use")]
    PostToolUse,
    #[serde(alias = "post_tool_use_failure")]
    PostToolUseFailure,
    #[serde(alias = "session_start")]
    SessionStart,
    #[serde(alias = "turn_end")]
    TurnEnd,
    #[serde(alias = "user_prompt_submit")]
    UserPromptSubmit,
    #[serde(alias = "stop")]
    Stop,
    #[serde(alias = "subagent_start")]
    SubagentStart,
    #[serde(alias = "subagent_stop")]
    SubagentStop,
    #[serde(alias = "notification")]
    Notification,
    #[serde(alias = "pre_compact")]
    PreCompact,
    #[serde(alias = "permission_request")]
    PermissionRequest,
}

impl HookEvent {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::PostToolUseFailure => "PostToolUseFailure",
            Self::SessionStart => "SessionStart",
            Self::TurnEnd => "TurnEnd",
            Self::UserPromptSubmit => "UserPromptSubmit",
            Self::Stop => "Stop",
            Self::SubagentStart => "SubagentStart",
            Self::SubagentStop => "SubagentStop",
            Self::Notification => "Notification",
            Self::PreCompact => "PreCompact",
            Self::PermissionRequest => "PermissionRequest",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pretooluse" | "pre_tool_use" => Some(Self::PreToolUse),
            "posttooluse" | "post_tool_use" => Some(Self::PostToolUse),
            "posttoolusefailure" | "post_tool_use_failure" => Some(Self::PostToolUseFailure),
            "sessionstart" | "session_start" => Some(Self::SessionStart),
            "turnend" | "turn_end" => Some(Self::TurnEnd),
            "userpromptsubmit" | "user_prompt_submit" => Some(Self::UserPromptSubmit),
            "stop" => Some(Self::Stop),
            "subagentstart" | "subagent_start" => Some(Self::SubagentStart),
            "subagentstop" | "subagent_stop" => Some(Self::SubagentStop),
            "notification" => Some(Self::Notification),
            "precompact" | "pre_compact" => Some(Self::PreCompact),
            "permissionrequest" | "permission_request" => Some(Self::PermissionRequest),
            _ => None,
        }
    }
}

/// Origin scope for a lifecycle hook rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookScope {
    Global,
    Project,
}

/// Strategy used to match tool/event target names against a hook rule.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookMatcherKind {
    Exact,
    #[default]
    Glob,
    Regex,
}

/// A single configured lifecycle hook rule loaded from `hooks.json`.
///
/// `command` and `args` drive [`HookHandler::Command`]. For other handlers [`HookRule::normalized`]
/// fills `command` with the URL or prompt for display, and it is not persisted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "HookRuleWire", into = "HookRuleWire")]
pub struct HookRule {
    pub id: String,
    pub event: HookEvent,
    pub matcher: Option<String>,
    pub matcher_kind: HookMatcherKind,
    pub command: String,
    pub args: Vec<String>,
    pub timeout_ms: u64,
    pub enabled: bool,
    pub env: BTreeMap<String, String>,
    pub cwd: Option<PathBuf>,
    pub scope: HookScope,
    pub handler: HookHandler,
}

impl Default for HookRule {
    fn default() -> Self {
        Self {
            id: String::new(),
            event: HookEvent::PreToolUse,
            matcher: None,
            matcher_kind: HookMatcherKind::default(),
            command: String::new(),
            args: Vec::new(),
            timeout_ms: DEFAULT_HOOK_TIMEOUT_MS,
            enabled: true,
            env: BTreeMap::new(),
            cwd: None,
            scope: HookScope::Global,
            handler: HookHandler::Command,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum HookHandlerKind {
    #[default]
    Command,
    Http,
    Prompt,
}

impl HookHandlerKind {
    fn is_command(&self) -> bool {
        *self == Self::Command
    }

    const fn default_timeout_ms(self) -> u64 {
        match self {
            Self::Command | Self::Http => DEFAULT_HOOK_TIMEOUT_MS,
            Self::Prompt => DEFAULT_PROMPT_HOOK_TIMEOUT_MS,
        }
    }
}

/// Flat `hooks.json` form of [`HookRule`], with Claude Code's `type` and handler field names.
#[derive(Serialize, Deserialize)]
struct HookRuleWire {
    id: String,
    event: HookEvent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    matcher: Option<String>,
    #[serde(default)]
    matcher_kind: HookMatcherKind,
    #[serde(
        rename = "type",
        default,
        skip_serializing_if = "HookHandlerKind::is_command"
    )]
    kind: HookHandlerKind,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    headers: BTreeMap<String, String>,
    #[serde(
        rename = "allowedEnvVars",
        alias = "allowed_env_vars",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    allowed_env_vars: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cwd: Option<PathBuf>,
    #[serde(default = "default_global_scope", skip_serializing)]
    scope: HookScope,
}

impl From<HookRuleWire> for HookRule {
    fn from(wire: HookRuleWire) -> Self {
        let handler = match wire.kind {
            HookHandlerKind::Command => HookHandler::Command,
            HookHandlerKind::Http => HookHandler::Http {
                url: wire.url.unwrap_or_default(),
                headers: wire.headers,
                allowed_env_vars: wire.allowed_env_vars,
            },
            HookHandlerKind::Prompt => HookHandler::Prompt {
                prompt: wire.prompt.unwrap_or_default(),
                model: wire.model,
            },
        };
        Self {
            id: wire.id,
            event: wire.event,
            matcher: wire.matcher,
            matcher_kind: wire.matcher_kind,
            command: wire.command,
            args: wire.args,
            timeout_ms: wire
                .timeout_ms
                .unwrap_or_else(|| wire.kind.default_timeout_ms()),
            enabled: wire.enabled,
            env: wire.env,
            cwd: wire.cwd,
            scope: wire.scope,
            handler,
        }
    }
}

impl From<HookRule> for HookRuleWire {
    fn from(rule: HookRule) -> Self {
        let mut wire = Self {
            id: rule.id,
            event: rule.event,
            matcher: rule.matcher,
            matcher_kind: rule.matcher_kind,
            kind: HookHandlerKind::Command,
            command: String::new(),
            args: rule.args,
            url: None,
            headers: BTreeMap::new(),
            allowed_env_vars: Vec::new(),
            prompt: None,
            model: None,
            timeout_ms: Some(rule.timeout_ms),
            enabled: rule.enabled,
            env: rule.env,
            cwd: rule.cwd,
            scope: rule.scope,
        };
        match rule.handler {
            HookHandler::Command => wire.command = rule.command,
            HookHandler::Http {
                url,
                headers,
                allowed_env_vars,
            } => {
                wire.kind = HookHandlerKind::Http;
                wire.url = Some(url);
                wire.headers = headers;
                wire.allowed_env_vars = allowed_env_vars;
            }
            HookHandler::Prompt { prompt, model } => {
                wire.kind = HookHandlerKind::Prompt;
                wire.prompt = Some(prompt);
                wire.model = model;
            }
        }
        wire
    }
}

impl HookRule {
    /// What the user is asked about before a hook of a project runs.
    pub fn project_command(&self) -> Option<ProjectCommand> {
        if self.scope == HookScope::Global {
            return None;
        }
        let (kind, runs) = match &self.handler {
            HookHandler::Command => (
                json!("command"),
                Runs::Program {
                    directory: self.cwd.as_deref(),
                    env: &self.env,
                    program: &self.command,
                    args: &self.args,
                },
            ),
            HookHandler::Http {
                url,
                headers,
                allowed_env_vars,
            } => (
                json!({ "headers": headers, "allowed_env_vars": allowed_env_vars }),
                Runs::Address {
                    url,
                    headers: headers
                        .iter()
                        .map(|(name, value)| (name.as_str(), value.as_str()))
                        .collect(),
                    sign_in: None,
                },
            ),
            HookHandler::Prompt { prompt, model } => {
                (json!({ "model": model }), Runs::Prompt(prompt))
            }
        };
        let definition = json!({
            "id": self.id,
            "event": self.event,
            "matcher": self.matcher,
            "matcher_kind": self.matcher_kind,
            "handler": kind,
            "command": self.command,
            "args": self.args,
            "env": self.env,
            "cwd": self.cwd,
        });
        let mut command =
            ProjectCommand::new(ProjectCommandKind::Hook, &self.id, &runs, &definition);
        command.event = self.event.as_str().to_owned();
        command.matcher.clone_from(&self.matcher);
        if self.matcher.is_some() {
            command.details.extend(match self.matcher_kind {
                HookMatcherKind::Exact => Some(ProjectCommandDetail::Matching("exact")),
                HookMatcherKind::Glob => None,
                HookMatcherKind::Regex => Some(ProjectCommandDetail::Matching("regex")),
            });
        }
        match &self.handler {
            HookHandler::Http {
                allowed_env_vars, ..
            } if !allowed_env_vars.is_empty() => command
                .details
                .push(ProjectCommandDetail::Variables(allowed_env_vars.clone())),
            HookHandler::Prompt {
                model: Some(model), ..
            } => command
                .details
                .push(ProjectCommandDetail::Model(model.clone())),
            _ => {}
        }
        Some(command)
    }

    pub fn normalized(mut self) -> Result<Self, ExtensionsError> {
        self.id = self.id.trim().to_owned();
        if self.id.is_empty() {
            return Err(ExtensionsError::InvalidHookConfig(
                "hook `id` must not be empty".into(),
            ));
        }
        self.handler = self.handler.normalized(&self.id)?;
        if let Some(summary) = self.handler.summary() {
            self.command = summary.to_owned();
            self.args.clear();
        }
        self.command = self.command.trim().to_owned();
        if self.command.is_empty() || self.command.contains('\0') {
            return Err(ExtensionsError::InvalidHookConfig(format!(
                "hook `{}` requires a non-empty command",
                self.id
            )));
        }
        if self.timeout_ms == 0 {
            return Err(ExtensionsError::InvalidHookConfig(format!(
                "hook `{}` timeout_ms must be greater than zero",
                self.id
            )));
        }
        if let Some(raw_matcher) = self.matcher.as_mut() {
            *raw_matcher = raw_matcher.trim().to_owned();
            if raw_matcher.is_empty() {
                self.matcher = None;
            }
        }
        // Validate regex syntax eagerly so bad configs fail loud on load.
        let _ = compile_matcher(self.matcher.as_deref(), self.matcher_kind)?;
        Ok(self)
    }

    /// Returns `true` if this hook matches `target` (typically the tool name for tool events).
    pub fn matches(&self, target: Option<&str>) -> Result<bool, ExtensionsError> {
        let compiled = compile_matcher(self.matcher.as_deref(), self.matcher_kind)?;
        Ok(compiled.is_match(target))
    }
}

enum CompiledMatcher {
    Any,
    Exact(String),
    Glob(String),
    Regex(Regex),
}

impl CompiledMatcher {
    /// Rules written for `terminal.exec` also cover the tools that run commands as a long-lived
    /// process; otherwise those would slip past them.
    fn is_match(&self, target: Option<&str>) -> bool {
        self.is_literal_match(target)
            || (matches!(target, Some("terminal.start" | "terminal.write"))
                && self.is_literal_match(Some("terminal.exec")))
    }

    fn is_literal_match(&self, target: Option<&str>) -> bool {
        match self {
            Self::Any => true,
            Self::Exact(expected) => target.is_some_and(|t| t == expected),
            Self::Glob(pattern) => target.is_some_and(|t| glob_matches(pattern, t)),
            Self::Regex(regex) => target.is_some_and(|t| regex.is_match(t)),
        }
    }
}

fn compile_matcher(
    matcher: Option<&str>,
    kind: HookMatcherKind,
) -> Result<CompiledMatcher, ExtensionsError> {
    let Some(raw) = matcher else {
        return Ok(CompiledMatcher::Any);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "*" {
        return Ok(CompiledMatcher::Any);
    }
    if let Some(regex_body) = trimmed.strip_prefix("regex:") {
        let compiled = Regex::new(regex_body).map_err(|err| ExtensionsError::InvalidMatcher {
            pattern: trimmed.to_owned(),
            reason: err.to_string(),
        })?;
        return Ok(CompiledMatcher::Regex(compiled));
    }
    match kind {
        HookMatcherKind::Exact => Ok(CompiledMatcher::Exact(trimmed.to_owned())),
        HookMatcherKind::Glob => Ok(CompiledMatcher::Glob(trimmed.to_owned())),
        HookMatcherKind::Regex => {
            let compiled = Regex::new(trimmed).map_err(|err| ExtensionsError::InvalidMatcher {
                pattern: trimmed.to_owned(),
                reason: err.to_string(),
            })?;
            Ok(CompiledMatcher::Regex(compiled))
        }
    }
}

/// Simple `*` / `?` wildcard glob matching without backtracking blowup.
pub fn glob_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(star) = star_idx {
            pi = star + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct HooksConfigFile {
    #[serde(default)]
    hooks: Vec<HookRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    disabled_external_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    removed_external_ids: Vec<String>,
}

/// Manages `$LILIA_HOME/config/hooks.json` and `<workspace>/.lilia/hooks.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookConfigStore {
    lilia_home: PathBuf,
    workspace_root: Option<PathBuf>,
}

impl HookConfigStore {
    pub fn new(lilia_home: impl Into<PathBuf>, workspace_root: Option<PathBuf>) -> Self {
        Self {
            lilia_home: lilia_home.into(),
            workspace_root,
        }
    }

    pub fn from_data_paths(paths: &LiliaDataPaths, workspace_root: Option<PathBuf>) -> Self {
        Self::new(paths.home().to_path_buf(), workspace_root)
    }

    pub fn global_config_path(&self) -> PathBuf {
        self.lilia_home.join("config").join(HOOKS_CONFIG_FILE_NAME)
    }

    pub fn project_config_path(&self) -> Option<PathBuf> {
        self.workspace_root
            .as_ref()
            .map(|root| root.join(".lilia").join(HOOKS_CONFIG_FILE_NAME))
    }

    pub fn path_for_scope(&self, scope: HookScope) -> Result<PathBuf, ExtensionsError> {
        match scope {
            HookScope::Global => Ok(self.global_config_path()),
            HookScope::Project => self.project_config_path().ok_or_else(|| {
                ExtensionsError::InvalidHookConfig(
                    "project hooks scope requires an active workspace_root".into(),
                )
            }),
        }
    }

    pub fn load_scope(&self, scope: HookScope) -> Result<Vec<HookRule>, ExtensionsError> {
        let path = self.path_for_scope(scope)?;
        let file = read_hooks_file(&path)?;
        let disabled_ext: std::collections::BTreeSet<&str> = file
            .disabled_external_ids
            .iter()
            .map(String::as_str)
            .collect();
        let removed_ext: std::collections::BTreeSet<&str> = file
            .removed_external_ids
            .iter()
            .map(String::as_str)
            .collect();

        let mut by_id: BTreeMap<String, HookRule> = BTreeMap::new();
        let mut order: Vec<String> = Vec::new();
        let mut insert_rule = |mut rule: HookRule| -> Result<(), ExtensionsError> {
            rule.scope = scope;
            let normalized = rule.normalized()?;
            if !by_id.contains_key(&normalized.id) {
                order.push(normalized.id.clone());
            }
            by_id.insert(normalized.id.clone(), normalized);
            Ok(())
        };

        for claude_path in
            claude_settings_paths_for_scope(scope, &self.lilia_home, self.workspace_root.as_deref())
        {
            if claude_path.exists() {
                for mut rule in import_claude_settings_hooks(&claude_path, scope)? {
                    if removed_ext.contains(rule.id.as_str()) {
                        continue;
                    }
                    if disabled_ext.contains(rule.id.as_str()) {
                        rule.enabled = false;
                    }
                    insert_rule(rule)?;
                }
            }
        }

        for rule in file.hooks {
            insert_rule(rule)?;
        }

        Ok(order
            .into_iter()
            .filter_map(|id| by_id.remove(&id))
            .collect())
    }

    /// Merges global and project hooks; project hooks with the same `id` override global hooks.
    pub fn load_merged(&self) -> Result<Vec<HookRule>, ExtensionsError> {
        self.merge(|_| true)
    }

    /// Like [`Self::load_merged`], but a project hook that `consent` does not allow neither counts
    /// nor overrides anything.
    pub fn load_allowed(
        &self,
        consent: Option<&ProjectConsent>,
    ) -> Result<Vec<HookRule>, ExtensionsError> {
        self.merge(|rule| {
            rule.project_command()
                .is_some_and(|command| consent.is_some_and(|consent| consent.allows(&command)))
        })
    }

    /// The enabled project hooks that need consent.
    pub fn project_commands(&self) -> Result<Vec<ProjectCommand>, ExtensionsError> {
        if self.workspace_root.is_none() {
            return Ok(Vec::new());
        }
        Ok(self
            .load_scope(HookScope::Project)?
            .iter()
            .filter(|rule| rule.enabled)
            .filter_map(HookRule::project_command)
            .collect())
    }

    fn merge(&self, wanted: impl Fn(&HookRule) -> bool) -> Result<Vec<HookRule>, ExtensionsError> {
        let mut merged = self.load_scope(HookScope::Global)?;
        if self.project_config_path().is_some() {
            for project_rule in self.load_scope(HookScope::Project)? {
                if !wanted(&project_rule) {
                    continue;
                }
                if let Some(existing) = merged.iter_mut().find(|r| r.id == project_rule.id) {
                    *existing = project_rule;
                } else {
                    merged.push(project_rule);
                }
            }
        }
        Ok(merged)
    }

    pub fn upsert_hook(
        &self,
        scope: HookScope,
        mut rule: HookRule,
    ) -> Result<Vec<HookRule>, ExtensionsError> {
        rule.scope = scope;
        let rule = rule.normalized()?;
        let path = self.path_for_scope(scope)?;
        let mut file = read_hooks_file(&path)?;
        file.disabled_external_ids.retain(|id| id != &rule.id);
        file.removed_external_ids.retain(|id| id != &rule.id);
        if let Some(existing) = file.hooks.iter_mut().find(|r| r.id == rule.id) {
            *existing = rule;
        } else {
            file.hooks.push(rule);
        }
        write_hooks_file(&path, &file)?;
        self.load_merged()
    }

    /// Edits or creates a hook in `target_scope`, validating and persisting the new hook BEFORE
    /// removing any prior entry from `previous_scope` or `previous_id`.
    pub fn upsert_hook_with_previous_scope(
        &self,
        previous_scope: Option<HookScope>,
        previous_id: Option<&str>,
        target_scope: HookScope,
        rule: HookRule,
    ) -> Result<Vec<HookRule>, ExtensionsError> {
        let new_id = rule.id.trim().to_owned();
        self.upsert_hook(target_scope, rule)?;
        if let Some(old_scope) = previous_scope {
            let old_id = previous_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&new_id);
            if old_scope != target_scope || old_id != new_id {
                let _ = self.remove_hook(old_scope, old_id);
            }
        }
        self.load_merged()
    }

    /// Imports Claude Code hooks from `.claude/settings.json` into `scope`.
    pub fn import_claude_settings(
        &self,
        settings_path: &Path,
        scope: HookScope,
    ) -> Result<Vec<HookRule>, ExtensionsError> {
        let imported = import_claude_settings_hooks(settings_path, scope)?;
        for rule in &imported {
            self.upsert_hook(scope, rule.clone())?;
        }
        Ok(imported)
    }

    /// Explicitly imports Claude Code hooks from `~/.claude/settings{,.local}.json` into Global scope.
    pub fn import_user_claude_settings(&self) -> Result<Vec<HookRule>, ExtensionsError> {
        let mut imported = Vec::new();
        for claude_path in user_claude_settings_paths() {
            if claude_path.exists() {
                imported.extend(self.import_claude_settings(&claude_path, HookScope::Global)?);
            }
        }
        Ok(imported)
    }

    fn load_external_claude_hooks(
        &self,
        scope: HookScope,
    ) -> Result<Vec<HookRule>, ExtensionsError> {
        let mut out = Vec::new();
        for claude_path in
            claude_settings_paths_for_scope(scope, &self.lilia_home, self.workspace_root.as_deref())
        {
            if claude_path.exists() {
                out.extend(import_claude_settings_hooks(&claude_path, scope)?);
            }
        }
        Ok(out)
    }

    pub fn remove_hook(&self, scope: HookScope, id: &str) -> Result<bool, ExtensionsError> {
        let key = id.trim();
        let path = self.path_for_scope(scope)?;
        let mut file = read_hooks_file(&path)?;
        let before = file.hooks.len();
        file.hooks.retain(|r| r.id != key);
        let mut removed = file.hooks.len() < before;
        if !removed
            && self
                .load_external_claude_hooks(scope)?
                .iter()
                .any(|r| r.id == key)
            && !file.removed_external_ids.iter().any(|r| r == key)
        {
            file.removed_external_ids.push(key.to_owned());
            file.disabled_external_ids.retain(|r| r != key);
            removed = true;
        }
        if removed {
            write_hooks_file(&path, &file)?;
        }
        Ok(removed)
    }

    pub fn set_hook_enabled(
        &self,
        scope: HookScope,
        id: &str,
        enabled: bool,
    ) -> Result<HookRule, ExtensionsError> {
        let key = id.trim();
        let path = self.path_for_scope(scope)?;
        let mut file = read_hooks_file(&path)?;
        if let Some(target) = file.hooks.iter_mut().find(|r| r.id == key) {
            if target.enabled == enabled {
                target.scope = scope;
                return target.clone().normalized();
            }
            target.enabled = enabled;
            target.scope = scope;
            let updated = target.clone().normalized()?;
            write_hooks_file(&path, &file)?;
            return Ok(updated);
        }
        if let Some(mut ext_rule) = self
            .load_external_claude_hooks(scope)?
            .into_iter()
            .rfind(|r| r.id == key)
            && !file.removed_external_ids.iter().any(|r| r == key)
        {
            let was_enabled = !file.disabled_external_ids.iter().any(|r| r == key);
            file.disabled_external_ids.retain(|r| r != key);
            if !enabled {
                file.disabled_external_ids.push(key.to_owned());
            }
            ext_rule.enabled = enabled;
            ext_rule.scope = scope;
            let updated = ext_rule.normalized()?;
            if was_enabled != enabled {
                write_hooks_file(&path, &file)?;
            }
            return Ok(updated);
        }
        Err(ExtensionsError::InvalidHookConfig(format!(
            "hook `{key}` not found"
        )))
    }
}

/// JSON payload written to a hook command's stdin.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HookPayload {
    pub event: HookEvent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    #[serde(default)]
    pub metadata: Value,
}

/// Decision returned by a lifecycle hook script.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookDecisionKind {
    #[default]
    #[serde(alias = "approve")]
    Allow,
    #[serde(alias = "block")]
    Deny,
    Ask,
}

/// Raw JSON output emitted on stdout by a single hook script.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HookCommandDecision {
    #[serde(default)]
    pub decision: HookDecisionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub injected_message: Option<String>,
}

/// Execution telemetry and parsed decision for one hook invocation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SingleHookResult {
    pub hook_id: String,
    pub decision: HookDecisionKind,
    #[serde(default)]
    pub decision_explicit: bool,
    pub reason: Option<String>,
    pub modified_input: Option<Value>,
    pub injected_message: Option<String>,
    pub duration_ms: u64,
    pub stderr: String,
}

/// Combined outcome across all matching hooks for an event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HookExecutionOutcome {
    pub decision: HookDecisionKind,
    #[serde(default)]
    pub decision_explicit: bool,
    #[serde(default)]
    pub requires_approval: bool,
    pub reason: Option<String>,
    pub modified_input: Option<Value>,
    pub injected_messages: Vec<String>,
    pub hook_results: Vec<SingleHookResult>,
}

/// Result of dry-running (and optionally executing) a single [`HookRule`] against a sample payload.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HookDryRunResult {
    pub hook_id: String,
    pub valid: bool,
    pub enabled: bool,
    pub matched: bool,
    pub executed: bool,
    pub command_preview: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_cwd: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<HookDecisionKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub injected_message: Option<String>,
    pub duration_ms: u64,
    pub stderr: String,
}

/// Validates and evaluates a single hook against `payload`, executing it only when
/// `execute && valid && enabled && matched`.
pub fn test_hook_dry_run(
    rule: &HookRule,
    payload: &HookPayload,
    workspace_root: Option<&Path>,
    execute: bool,
) -> Result<HookDryRunResult, ExtensionsError> {
    test_hook_dry_run_with_evaluator(rule, payload, workspace_root, execute, None)
}

/// [`test_hook_dry_run`] with the evaluator needed to execute `prompt` hooks.
pub fn test_hook_dry_run_with_evaluator(
    rule: &HookRule,
    payload: &HookPayload,
    workspace_root: Option<&Path>,
    execute: bool,
    evaluator: Option<&HookPromptEvaluator>,
) -> Result<HookDryRunResult, ExtensionsError> {
    let normalized = rule.clone().normalized()?;
    let matched =
        normalized.event == payload.event && normalized.matches(payload.tool_name.as_deref())?;
    let effective_cwd = normalized
        .cwd
        .as_deref()
        .or(workspace_root)
        .filter(|p| p.is_dir())
        .map(Path::to_path_buf);
    let command_preview = if normalized.args.is_empty() {
        normalized.command.clone()
    } else {
        format!("{} {}", normalized.command, normalized.args.join(" "))
    };
    if !execute || !normalized.enabled || !matched {
        return Ok(HookDryRunResult {
            hook_id: normalized.id,
            valid: true,
            enabled: normalized.enabled,
            matched,
            executed: false,
            command_preview,
            effective_cwd,
            decision: None,
            reason: None,
            modified_input: None,
            injected_message: None,
            duration_ms: 0,
            stderr: String::new(),
        });
    }
    let single = execute_hook(&normalized, payload, workspace_root, evaluator)?;
    Ok(HookDryRunResult {
        hook_id: single.hook_id,
        valid: true,
        enabled: normalized.enabled,
        matched: true,
        executed: true,
        command_preview,
        effective_cwd,
        decision: Some(single.decision),
        reason: single.reason,
        modified_input: single.modified_input,
        injected_message: single.injected_message,
        duration_ms: single.duration_ms,
        stderr: single.stderr,
    })
}

/// Discovers and parses Claude Code `.claude/settings.json` `hooks` definitions into [`HookRule`] entries.
pub fn import_claude_settings_hooks(
    settings_path: &Path,
    scope: HookScope,
) -> Result<Vec<HookRule>, ExtensionsError> {
    if !settings_path.exists() {
        return Ok(Vec::new());
    }
    let raw = std::fs::read_to_string(settings_path)?;
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let parsed: Value = serde_json::from_str(&raw)?;
    let Some(hooks_obj) = parsed.get("hooks").and_then(Value::as_object) else {
        return Ok(Vec::new());
    };
    let mut rules = Vec::new();
    for (event_name, groups_val) in hooks_obj {
        let Some(event) = HookEvent::parse(event_name) else {
            continue;
        };
        let Some(groups) = groups_val.as_array() else {
            continue;
        };
        for (group_idx, group) in groups.iter().enumerate() {
            let matcher = group
                .get("matcher")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let matcher_kind = match matcher.as_deref() {
                Some(m) if is_claude_regex_matcher(m) => HookMatcherKind::Regex,
                _ => HookMatcherKind::Glob,
            };
            let id_prefix = if settings_path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("settings.local.json"))
            {
                "claude-local"
            } else {
                "claude"
            };
            let Some(entries) = group.get("hooks").and_then(Value::as_array) else {
                continue;
            };
            for (hook_idx, entry) in entries.iter().enumerate() {
                let kind = entry
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("command");
                let text = |key: &str| {
                    entry
                        .get(key)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                };
                let mut default_timeout_ms = DEFAULT_HOOK_TIMEOUT_MS;
                let (handler, command, args) = match kind {
                    "command" => {
                        let Some(raw_cmd) = text("command") else {
                            continue;
                        };
                        let (command, args) = split_claude_hook_command(raw_cmd);
                        (HookHandler::Command, command, args)
                    }
                    "http" => {
                        let Some(url) = text("url") else {
                            continue;
                        };
                        let handler = HookHandler::Http {
                            url: url.to_owned(),
                            headers: entry
                                .get("headers")
                                .and_then(Value::as_object)
                                .into_iter()
                                .flatten()
                                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                                .collect(),
                            allowed_env_vars: entry
                                .get("allowedEnvVars")
                                .and_then(Value::as_array)
                                .into_iter()
                                .flatten()
                                .filter_map(|v| v.as_str().map(str::to_owned))
                                .collect(),
                        };
                        (handler, String::new(), Vec::new())
                    }
                    "prompt" => {
                        let Some(prompt) = text("prompt") else {
                            continue;
                        };
                        default_timeout_ms = DEFAULT_PROMPT_HOOK_TIMEOUT_MS;
                        let handler = HookHandler::Prompt {
                            prompt: prompt.to_owned(),
                            model: text("model").map(str::to_owned),
                        };
                        (handler, String::new(), Vec::new())
                    }
                    _ => continue,
                };
                let timeout_ms = entry
                    .get("timeout_ms")
                    .and_then(Value::as_u64)
                    .or_else(|| {
                        entry
                            .get("timeout")
                            .and_then(Value::as_u64)
                            .map(|secs| secs.saturating_mul(1_000))
                    })
                    .unwrap_or(default_timeout_ms)
                    .max(1);
                let id = entry
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        format!(
                            "{id_prefix}-{}-{}-{}",
                            event.as_str().to_ascii_lowercase(),
                            group_idx,
                            hook_idx
                        )
                    });
                let rule = HookRule {
                    id,
                    event,
                    matcher: matcher.clone(),
                    matcher_kind,
                    command,
                    args,
                    timeout_ms,
                    enabled: true,
                    env: BTreeMap::new(),
                    cwd: None,
                    scope,
                    handler,
                };
                if let Ok(normalized) = rule.normalized() {
                    rules.push(normalized);
                }
            }
        }
    }
    Ok(rules)
}

fn is_claude_regex_matcher(m: &str) -> bool {
    let trimmed = m.trim();
    if trimmed.is_empty() || trimmed == "*" {
        return false;
    }
    let has_regex_syntax = trimmed.contains('|')
        || trimmed.contains('^')
        || trimmed.contains('$')
        || trimmed.contains(".*")
        || trimmed.contains(".+")
        || trimmed.contains('\\')
        || trimmed.contains('(')
        || trimmed.contains(')')
        || trimmed.contains('[')
        || trimmed.contains(']')
        || trimmed.contains('{')
        || trimmed.contains('}')
        || trimmed.contains('+');
    has_regex_syntax && Regex::new(trimmed).is_ok()
}

fn split_claude_hook_command(raw: &str) -> (String, Vec<String>) {
    let has_shell_meta = raw.contains('|')
        || raw.contains('&')
        || raw.contains(';')
        || raw.contains('>')
        || raw.contains('<')
        || raw.contains('$');
    if has_shell_meta {
        #[cfg(windows)]
        {
            return ("cmd".to_owned(), vec!["/C".to_owned(), raw.to_owned()]);
        }
        #[cfg(not(windows))]
        {
            return ("sh".to_owned(), vec!["-c".to_owned(), raw.to_owned()]);
        }
    }
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in raw.chars() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => current.push(c),
            (None, '"' | '\'') => quote = Some(ch),
            (None, c) if c.is_whitespace() => {
                if !current.is_empty() {
                    parts.push(std::mem::take(&mut current));
                }
            }
            (None, c) => current.push(c),
        }
    }
    if !current.is_empty() {
        parts.push(current);
    }
    if parts.is_empty() {
        (raw.to_owned(), Vec::new())
    } else {
        let cmd = parts.remove(0);
        (cmd, parts)
    }
}

/// Alias preserving the structured hook outcome contract name.
pub type HookRunOutcome = HookExecutionOutcome;

impl HookExecutionOutcome {
    pub fn allow_empty() -> Self {
        Self {
            decision: HookDecisionKind::Allow,
            decision_explicit: false,
            requires_approval: false,
            reason: None,
            modified_input: None,
            injected_messages: Vec::new(),
            hook_results: Vec::new(),
        }
    }

    pub fn requires_approval(&self) -> bool {
        self.requires_approval || self.decision == HookDecisionKind::Ask
    }

    pub fn to_structured_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({ "decision": "allow" }))
    }
}

type ScopedHookMessageMap = BTreeMap<(String, String), Vec<String>>;

/// Scope-isolated buffer for hook-injected messages (preventing PTC or subagent hook notices
/// from leaking across parent/child/anonymous sessions).
#[derive(Clone, Debug, Default)]
pub struct ScopedHookMessageBuffer {
    entries: Arc<Mutex<ScopedHookMessageMap>>,
}

impl ScopedHookMessageBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    fn normalize_key(scope_id: Option<&str>, session_id: Option<&str>) -> (String, String) {
        let scope = scope_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("root")
            .to_owned();
        let session = session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("__ephemeral")
            .to_owned();
        (scope, session)
    }

    pub fn push(&self, scope_id: Option<&str>, session_id: Option<&str>, messages: Vec<String>) {
        let non_empty: Vec<String> = messages
            .into_iter()
            .map(|m| m.trim().to_owned())
            .filter(|m| !m.is_empty())
            .collect();
        if non_empty.is_empty() {
            return;
        }
        let key = Self::normalize_key(scope_id, session_id);
        if let Ok(mut guard) = self.entries.lock() {
            guard.entry(key).or_default().extend(non_empty);
        }
    }

    pub fn drain(&self, scope_id: Option<&str>, session_id: Option<&str>) -> Vec<String> {
        let key = Self::normalize_key(scope_id, session_id);
        self.entries
            .lock()
            .ok()
            .and_then(|mut guard| guard.remove(&key))
            .unwrap_or_default()
    }

    pub fn clear_scope(&self, scope_id: &str) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.retain(|(scope, _), _| scope != scope_id.trim());
        }
    }
}

/// Gets the hook, the event and what runs the hook.
pub type HookObserver = Arc<dyn Fn(&HookRule, &HookPayload, &mut dyn FnMut()) + Send + Sync>;

/// Executes matching lifecycle hooks (commands, HTTP endpoints or model prompts) with JSON event
/// payloads, timeout enforcement, and structured JSON decision parsing.
#[derive(Clone)]
pub struct HookEngine {
    rules: Vec<HookRule>,
    workspace_root: Option<PathBuf>,
    prompt_evaluator: Option<HookPromptEvaluator>,
    observer: Option<HookObserver>,
}

impl std::fmt::Debug for HookEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookEngine")
            .field("rules", &self.rules)
            .field("workspace_root", &self.workspace_root)
            .field("has_prompt_evaluator", &self.prompt_evaluator.is_some())
            .finish()
    }
}

impl HookEngine {
    /// Without `consent` no project hook runs.
    pub fn from_store(
        store: &HookConfigStore,
        consent: Option<&ProjectConsent>,
    ) -> Result<Self, ExtensionsError> {
        let rules = store.load_allowed(consent)?;
        Ok(Self {
            rules,
            workspace_root: store.workspace_root.clone(),
            prompt_evaluator: None,
            observer: None,
        })
    }

    pub fn from_rules(
        rules: Vec<HookRule>,
        workspace_root: Option<PathBuf>,
    ) -> Result<Self, ExtensionsError> {
        let normalized = rules
            .into_iter()
            .map(HookRule::normalized)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            rules: normalized,
            workspace_root,
            prompt_evaluator: None,
            observer: None,
        })
    }

    /// `observer` runs every hook.
    pub fn with_observer(mut self, observer: HookObserver) -> Self {
        self.observer = Some(observer);
        self
    }

    /// Supplies the model callback for `prompt` hooks; without it they fail like a command that
    /// could not run.
    pub fn with_prompt_evaluator(mut self, evaluator: HookPromptEvaluator) -> Self {
        self.prompt_evaluator = Some(evaluator);
        self
    }

    pub fn rules(&self) -> &[HookRule] {
        &self.rules
    }

    pub fn run_pre_tool_use(
        &self,
        session_id: Option<&str>,
        turn_id: Option<&str>,
        tool_name: &str,
        tool_input: Value,
    ) -> Result<HookExecutionOutcome, ExtensionsError> {
        self.run_event(HookPayload {
            event: HookEvent::PreToolUse,
            session_id: session_id.map(str::to_owned),
            turn_id: turn_id.map(str::to_owned),
            tool_name: Some(tool_name.to_owned()),
            tool_input: Some(tool_input),
            tool_output: None,
            workspace_root: self
                .workspace_root
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            metadata: json!({}),
        })
    }

    /// Evaluates `PreToolUse` hooks while accounting for whether explicit approval has already
    /// been granted for this invocation (`HookDecisionKind::Ask` passes cleanly once approved).
    pub fn run_pre_tool_use_with_approval(
        &self,
        session_id: Option<&str>,
        turn_id: Option<&str>,
        tool_name: &str,
        tool_input: Value,
        already_approved: bool,
    ) -> Result<HookExecutionOutcome, ExtensionsError> {
        let mut outcome = self.run_pre_tool_use(session_id, turn_id, tool_name, tool_input)?;
        if outcome.decision == HookDecisionKind::Ask && already_approved {
            outcome.decision = HookDecisionKind::Allow;
            outcome.requires_approval = false;
        }
        Ok(outcome)
    }

    pub fn run_post_tool_use(
        &self,
        session_id: Option<&str>,
        turn_id: Option<&str>,
        tool_name: &str,
        tool_input: Value,
        tool_output: Value,
    ) -> Result<HookExecutionOutcome, ExtensionsError> {
        self.run_event(HookPayload {
            event: HookEvent::PostToolUse,
            session_id: session_id.map(str::to_owned),
            turn_id: turn_id.map(str::to_owned),
            tool_name: Some(tool_name.to_owned()),
            tool_input: Some(tool_input),
            tool_output: Some(tool_output),
            workspace_root: self
                .workspace_root
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            metadata: json!({}),
        })
    }

    pub fn run_post_tool_use_failure(
        &self,
        session_id: Option<&str>,
        turn_id: Option<&str>,
        tool_name: &str,
        tool_input: Value,
        error_code: &str,
        error_message: &str,
    ) -> Result<HookExecutionOutcome, ExtensionsError> {
        self.run_event(HookPayload {
            event: HookEvent::PostToolUseFailure,
            session_id: session_id.map(str::to_owned),
            turn_id: turn_id.map(str::to_owned),
            tool_name: Some(tool_name.to_owned()),
            tool_input: Some(tool_input),
            tool_output: Some(json!({
                "is_error": true,
                "code": error_code,
                "message": error_message,
            })),
            workspace_root: self
                .workspace_root
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            metadata: json!({
                "error_code": error_code,
                "error_message": error_message,
            }),
        })
    }

    pub fn run_session_start(
        &self,
        session_id: &str,
        metadata: Value,
    ) -> Result<HookExecutionOutcome, ExtensionsError> {
        self.run_event(HookPayload {
            event: HookEvent::SessionStart,
            session_id: Some(session_id.to_owned()),
            turn_id: None,
            tool_name: None,
            tool_input: None,
            tool_output: None,
            workspace_root: self
                .workspace_root
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            metadata,
        })
    }

    pub fn run_turn_end(
        &self,
        session_id: &str,
        turn_id: &str,
        metadata: Value,
    ) -> Result<HookExecutionOutcome, ExtensionsError> {
        self.run_event(HookPayload {
            event: HookEvent::TurnEnd,
            session_id: Some(session_id.to_owned()),
            turn_id: Some(turn_id.to_owned()),
            tool_name: None,
            tool_input: None,
            tool_output: None,
            workspace_root: self
                .workspace_root
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            metadata,
        })
    }

    pub fn run_lifecycle_event(
        &self,
        event: HookEvent,
        session_id: Option<&str>,
        turn_id: Option<&str>,
        tool_name: Option<&str>,
        metadata: Value,
    ) -> Result<HookExecutionOutcome, ExtensionsError> {
        self.run_event(HookPayload {
            event,
            session_id: session_id.map(str::to_owned),
            turn_id: turn_id.map(str::to_owned),
            tool_name: tool_name.map(str::to_owned),
            tool_input: None,
            tool_output: None,
            workspace_root: self
                .workspace_root
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            metadata,
        })
    }

    pub fn run_user_prompt_submit(
        &self,
        session_id: Option<&str>,
        turn_id: Option<&str>,
        prompt: &str,
    ) -> Result<HookExecutionOutcome, ExtensionsError> {
        self.run_lifecycle_event(
            HookEvent::UserPromptSubmit,
            session_id,
            turn_id,
            None,
            json!({ "prompt": prompt }),
        )
    }

    pub fn run_stop(
        &self,
        session_id: Option<&str>,
        turn_id: Option<&str>,
        metadata: Value,
    ) -> Result<HookExecutionOutcome, ExtensionsError> {
        self.run_lifecycle_event(HookEvent::Stop, session_id, turn_id, None, metadata)
    }

    pub fn run_subagent_start(
        &self,
        session_id: Option<&str>,
        subagent_id: &str,
        metadata: Value,
    ) -> Result<HookExecutionOutcome, ExtensionsError> {
        self.run_lifecycle_event(
            HookEvent::SubagentStart,
            session_id,
            None,
            Some(subagent_id),
            metadata,
        )
    }

    pub fn run_subagent_stop(
        &self,
        session_id: Option<&str>,
        subagent_id: &str,
        metadata: Value,
    ) -> Result<HookExecutionOutcome, ExtensionsError> {
        self.run_lifecycle_event(
            HookEvent::SubagentStop,
            session_id,
            None,
            Some(subagent_id),
            metadata,
        )
    }

    pub fn run_notification(
        &self,
        session_id: Option<&str>,
        message: &str,
    ) -> Result<HookExecutionOutcome, ExtensionsError> {
        self.run_lifecycle_event(
            HookEvent::Notification,
            session_id,
            None,
            None,
            json!({ "message": message }),
        )
    }

    pub fn run_pre_compact(
        &self,
        session_id: Option<&str>,
        metadata: Value,
    ) -> Result<HookExecutionOutcome, ExtensionsError> {
        self.run_lifecycle_event(HookEvent::PreCompact, session_id, None, None, metadata)
    }

    pub fn run_permission_request(
        &self,
        session_id: Option<&str>,
        turn_id: Option<&str>,
        tool_name: &str,
        tool_input: Value,
    ) -> Result<HookExecutionOutcome, ExtensionsError> {
        self.run_event(HookPayload {
            event: HookEvent::PermissionRequest,
            session_id: session_id.map(str::to_owned),
            turn_id: turn_id.map(str::to_owned),
            tool_name: Some(tool_name.to_owned()),
            tool_input: Some(tool_input),
            tool_output: None,
            workspace_root: self
                .workspace_root
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            metadata: json!({}),
        })
    }

    /// Runs all enabled hooks matching `payload.event` and `payload.tool_name` in deterministic order.
    pub fn run_event(
        &self,
        mut payload: HookPayload,
    ) -> Result<HookExecutionOutcome, ExtensionsError> {
        let mut outcome = HookExecutionOutcome::allow_empty();

        for rule in &self.rules {
            if !rule.enabled || rule.event != payload.event {
                continue;
            }
            if !rule.matches(payload.tool_name.as_deref())? {
                continue;
            }

            let execute = || {
                execute_hook(
                    rule,
                    &payload,
                    self.workspace_root.as_deref(),
                    self.prompt_evaluator.as_ref(),
                )
            };
            let single = match &self.observer {
                Some(observer) => {
                    let mut result = None;
                    observer(rule, &payload, &mut || result = Some(execute()));
                    result.unwrap_or_else(execute)
                }
                None => execute(),
            }?;
            if let Some(msg) = single
                .injected_message
                .as_ref()
                .filter(|m| !m.trim().is_empty())
            {
                outcome.injected_messages.push(msg.clone());
            }
            if let Some(modified) = single.modified_input.clone() {
                payload.tool_input = Some(modified.clone());
                outcome.modified_input = Some(modified);
            }

            let rule_id = rule.id.clone();
            let decision = single.decision;
            let reason = single.reason.clone();
            if single.decision_explicit {
                outcome.decision_explicit = true;
            }
            outcome.hook_results.push(single);

            match decision {
                HookDecisionKind::Deny => {
                    outcome.decision = HookDecisionKind::Deny;
                    outcome.requires_approval = false;
                    outcome.reason = reason;
                    return Ok(outcome);
                }
                HookDecisionKind::Ask => {
                    outcome.decision = HookDecisionKind::Ask;
                    outcome.requires_approval = true;
                    if let Some(r) = reason.filter(|r| !r.trim().is_empty()) {
                        outcome.reason = Some(r);
                    } else if outcome.reason.is_none() {
                        outcome.reason = Some(format!("hook `{rule_id}` requested approval"));
                    }
                }
                HookDecisionKind::Allow => {}
            }
        }

        Ok(outcome)
    }
}

/// Returns user-profile `~/.claude/settings.json` and `settings.local.json` paths for explicit import.
pub fn user_claude_settings_paths() -> Vec<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .map(|home| {
            vec![
                home.join(".claude").join("settings.json"),
                home.join(".claude").join("settings.local.json"),
            ]
        })
        .unwrap_or_default()
}

fn claude_settings_paths_for_scope(
    scope: HookScope,
    lilia_home: &Path,
    workspace_root: Option<&Path>,
) -> Vec<PathBuf> {
    match scope {
        HookScope::Project => workspace_root
            .map(|root| {
                vec![
                    root.join(".claude").join("settings.json"),
                    root.join(".claude").join("settings.local.json"),
                ]
            })
            .unwrap_or_default(),
        HookScope::Global => vec![
            lilia_home.join(".claude").join("settings.json"),
            lilia_home.join(".claude").join("settings.local.json"),
        ],
    }
}

fn execute_hook(
    rule: &HookRule,
    payload: &HookPayload,
    workspace_root: Option<&Path>,
    evaluator: Option<&HookPromptEvaluator>,
) -> Result<SingleHookResult, ExtensionsError> {
    match rule.handler {
        HookHandler::Command => execute_hook_command(rule, payload, workspace_root),
        HookHandler::Http { .. } => execute_http_hook(rule, payload),
        HookHandler::Prompt { .. } => execute_prompt_hook(rule, payload, evaluator),
    }
}

fn execute_hook_command(
    rule: &HookRule,
    payload: &HookPayload,
    workspace_root: Option<&Path>,
) -> Result<SingleHookResult, ExtensionsError> {
    let payload_bytes = serde_json::to_vec(payload)?;
    let env = filtered_hook_env(&rule.env);
    let effective_cwd = rule
        .cwd
        .as_deref()
        .or(workspace_root)
        .filter(|p| p.is_dir());
    let mut cmd = build_hook_command(&rule.command, &rule.args, effective_cwd, &env);
    HookProcessTreeGuard::configure_command(&mut cmd);
    cmd.env_clear()
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(cwd) = effective_cwd {
        cmd.current_dir(cwd);
    }

    let start = Instant::now();
    let deadline = start + Duration::from_millis(rule.timeout_ms);

    let mut child = cmd.spawn().map_err(|err| ExtensionsError::HookExecution {
        command: rule.command.clone(),
        message: format!("failed to spawn hook `{}`: {err}", rule.id),
    })?;
    let mut tree_guard = HookProcessTreeGuard::attach(&child);

    let remaining_budget = Arc::new(AtomicUsize::new(MAX_HOOK_OUTPUT_BYTES));
    let truncated = Arc::new(AtomicBool::new(false));
    let stdout_rx = spawn_pipe_reader(
        child.stdout.take(),
        Arc::clone(&remaining_budget),
        Arc::clone(&truncated),
    );
    let stderr_rx = spawn_pipe_reader(
        child.stderr.take(),
        Arc::clone(&remaining_budget),
        Arc::clone(&truncated),
    );

    // Write stdin asynchronously on a background thread AFTER pipe readers are active so large
    // payloads never deadlock on full OS pipe buffers or bypass `timeout_ms`.
    if let Some(mut stdin) = child.stdin.take() {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&payload_bytes);
            let _ = stdin.flush();
        });
    }

    let mut timed_out = false;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break Some(status),
            None => {
                let now = Instant::now();
                if now >= deadline {
                    timed_out = true;
                    tree_guard.terminate();
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(
                    deadline
                        .saturating_duration_since(now)
                        .min(CHILD_POLL_INTERVAL),
                );
            }
        }
    };

    if timed_out {
        let _ = stdout_rx.recv_timeout(TIMEOUT_PIPE_DRAIN_GRACE);
        let _ = stderr_rx.recv_timeout(TIMEOUT_PIPE_DRAIN_GRACE);
        return Err(ExtensionsError::HookTimeout {
            command: rule.command.clone(),
            timeout_ms: rule.timeout_ms,
        });
    }
    tree_guard.terminate();

    let stdout_bytes = stdout_rx.recv().unwrap_or_default();
    let stderr_bytes = stderr_rx.recv().unwrap_or_default();
    let stdout_text = String::from_utf8_lossy(&stdout_bytes).trim().to_owned();
    let stderr_text = String::from_utf8_lossy(&stderr_bytes).trim().to_owned();
    let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let exit_code = status.and_then(|s| s.code());

    let (parsed_decision, decision_explicit) = match exit_code {
        Some(0) => {
            if stdout_text.is_empty() {
                (HookCommandDecision::default(), false)
            } else {
                parse_hook_stdout_decision(&stdout_text).map_err(|err| {
                    ExtensionsError::HookExecution {
                        command: rule.command.clone(),
                        message: format!(
                            "hook `{}` returned invalid JSON decision: {err} (stdout={stdout_text})",
                            rule.id
                        ),
                    }
                })?
            }
        }
        Some(2) => {
            // Standard exit code 2 convention: explicit deny (either JSON or plain message).
            if let Ok((mut parsed, _)) = parse_hook_stdout_decision(&stdout_text) {
                if parsed.decision == HookDecisionKind::Allow {
                    parsed.decision = HookDecisionKind::Deny;
                }
                (parsed, true)
            } else {
                let reason = if !stderr_text.is_empty() {
                    stderr_text.clone()
                } else if !stdout_text.is_empty() {
                    stdout_text.clone()
                } else {
                    format!("hook `{}` blocked operation (exit code 2)", rule.id)
                };
                (
                    HookCommandDecision {
                        decision: HookDecisionKind::Deny,
                        reason: Some(reason),
                        modified_input: None,
                        injected_message: None,
                    },
                    true,
                )
            }
        }
        other => {
            return Err(ExtensionsError::HookExecution {
                command: rule.command.clone(),
                message: format!(
                    "hook `{}` exited with status {other:?}: {}",
                    rule.id,
                    if !stderr_text.is_empty() {
                        &stderr_text
                    } else {
                        &stdout_text
                    }
                ),
            });
        }
    };

    Ok(SingleHookResult {
        hook_id: rule.id.clone(),
        decision: parsed_decision.decision,
        decision_explicit,
        reason: parsed_decision.reason,
        modified_input: parsed_decision.modified_input,
        injected_message: parsed_decision.injected_message,
        duration_ms,
        stderr: stderr_text,
    })
}

pub(crate) fn parse_hook_stdout_decision(
    stdout_text: &str,
) -> Result<(HookCommandDecision, bool), serde_json::Error> {
    let val: Value = serde_json::from_str(stdout_text)?;
    let mut decision_struct: HookCommandDecision = serde_json::from_value(val.clone())?;
    let mut explicit = val.get("decision").is_some();

    if let Some(perm) = val
        .get("permissionDecision")
        .and_then(Value::as_str)
        .and_then(parse_hook_decision_str)
    {
        decision_struct.decision = perm;
        explicit = true;
    }
    if let Some(specific) = val.get("hookSpecificOutput").and_then(Value::as_object) {
        // `PermissionRequest` hooks may answer with an object that also holds the input and reason.
        let nested = specific.get("decision").and_then(Value::as_object);
        if let Some(perm) = specific
            .get("permissionDecision")
            .or_else(|| specific.get("decision"))
            .and_then(|decision| decision.get("behavior").unwrap_or(decision).as_str())
            .and_then(parse_hook_decision_str)
        {
            decision_struct.decision = perm;
            explicit = true;
        }
        if decision_struct.reason.is_none() {
            decision_struct.reason = specific
                .get("permissionDecisionReason")
                .or_else(|| specific.get("reason"))
                .or_else(|| nested?.get("message"))
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        if decision_struct.modified_input.is_none() {
            decision_struct.modified_input = specific
                .get("updatedInput")
                .or_else(|| specific.get("modified_input"))
                .or_else(|| nested?.get("updatedInput"))
                .cloned();
        }
        if decision_struct.injected_message.is_none() {
            decision_struct.injected_message = specific
                .get("additionalContext")
                .or_else(|| specific.get("injected_message"))
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
    }

    Ok((decision_struct, explicit))
}

fn parse_hook_decision_str(raw: &str) -> Option<HookDecisionKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "allow" | "approve" => Some(HookDecisionKind::Allow),
        "deny" | "block" => Some(HookDecisionKind::Deny),
        "ask" => Some(HookDecisionKind::Ask),
        _ => None,
    }
}

fn build_hook_command(
    command: &str,
    args: &[String],
    cwd: Option<&Path>,
    env: &BTreeMap<String, String>,
) -> Command {
    #[cfg(windows)]
    {
        if let Some(shim) = resolve_windows_cmd_shim(command, cwd, env) {
            let comspec = env
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("COMSPEC"))
                .map(|(_, v)| v.as_str())
                .filter(|v| !v.trim().is_empty())
                .unwrap_or("cmd.exe");
            let mut cmd = Command::new(comspec);
            cmd.arg("/C").arg(shim).args(args);
            return cmd;
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (cwd, env);
    }
    let mut cmd = Command::new(command);
    cmd.args(args);
    cmd
}

#[cfg(windows)]
fn clean_windows_cmd_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        raw.into_owned()
    };
    stripped.replace('/', "\\")
}

#[cfg(windows)]
fn resolve_windows_cmd_shim(
    command: &str,
    cwd: Option<&Path>,
    env: &BTreeMap<String, String>,
) -> Option<String> {
    let cmd_path = Path::new(command);
    if cmd_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
    {
        return Some(clean_windows_cmd_path(cmd_path));
    }
    if cmd_path.extension().is_some() {
        return None;
    }
    if cmd_path.components().count() > 1 {
        let base = if cmd_path.is_absolute() {
            cmd_path.to_path_buf()
        } else if let Some(dir) = cwd {
            dir.join(cmd_path)
        } else {
            cmd_path.to_path_buf()
        };
        for ext in ["exe", "com", "cmd", "bat"] {
            let mut candidate = base.as_os_str().to_os_string();
            candidate.push(".");
            candidate.push(ext);
            let candidate_path = PathBuf::from(candidate);
            if candidate_path.is_file() {
                if ext == "cmd" || ext == "bat" {
                    return Some(clean_windows_cmd_path(&candidate_path));
                }
                return None;
            }
        }
        return None;
    }
    let path_os = env
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
        .map(|(_, v)| std::ffi::OsString::from(v))
        .or_else(|| std::env::var_os("PATH"))?;
    for dir in std::env::split_paths(&path_os) {
        for ext in ["exe", "com", "cmd", "bat"] {
            let candidate = dir.join(format!("{command}.{ext}"));
            if candidate.is_file() {
                if ext == "cmd" || ext == "bat" {
                    return Some(clean_windows_cmd_path(&candidate));
                }
                return None;
            }
        }
    }
    None
}

struct HookProcessTreeGuard {
    #[cfg(windows)]
    job_handle: *mut core::ffi::c_void,
    #[cfg(unix)]
    pgid: i32,
    terminated: bool,
}

#[cfg(windows)]
unsafe impl Send for HookProcessTreeGuard {}

#[cfg(windows)]
mod win_job {
    use core::ffi::c_void;
    use std::io;
    use std::mem::{size_of, zeroed};
    use std::ptr::null_mut;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(lp_job_attributes: *mut c_void, lp_name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            h_job: *mut c_void,
            job_object_information_class: u32,
            lp_job_object_information: *const c_void,
            cb_job_object_information_length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(h_job: *mut c_void, h_process: *mut c_void) -> i32;
        fn TerminateJobObject(h_job: *mut c_void, u_exit_code: u32) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    pub fn create_kill_on_close_job() -> io::Result<*mut c_void> {
        let job = unsafe { CreateJobObjectW(null_mut(), null_mut()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut info: JobObjectExtendedLimitInformation = unsafe { zeroed() };
        info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = unsafe {
            SetInformationJobObject(
                job,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                (&info as *const JobObjectExtendedLimitInformation).cast::<c_void>(),
                size_of::<JobObjectExtendedLimitInformation>() as u32,
            )
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            unsafe {
                CloseHandle(job);
            }
            return Err(err);
        }
        Ok(job)
    }

    pub fn assign_process(job: *mut c_void, process_handle: *mut c_void) -> io::Result<()> {
        let ok = unsafe { AssignProcessToJobObject(job, process_handle) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn terminate_and_close(job: *mut c_void) {
        if !job.is_null() {
            unsafe {
                TerminateJobObject(job, 1);
                CloseHandle(job);
            }
        }
    }

    pub fn close_only(job: *mut c_void) {
        if !job.is_null() {
            unsafe {
                CloseHandle(job);
            }
        }
    }
}

impl HookProcessTreeGuard {
    fn configure_command(cmd: &mut Command) {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
    }

    fn attach(child: &Child) -> Self {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            let Ok(job_handle) = win_job::create_kill_on_close_job() else {
                return Self {
                    job_handle: std::ptr::null_mut(),
                    terminated: false,
                };
            };
            let process_handle = child.as_raw_handle().cast::<core::ffi::c_void>();
            if win_job::assign_process(job_handle, process_handle).is_err() {
                win_job::close_only(job_handle);
                return Self {
                    job_handle: std::ptr::null_mut(),
                    terminated: false,
                };
            }
            Self {
                job_handle,
                terminated: false,
            }
        }
        #[cfg(unix)]
        {
            Self {
                pgid: i32::try_from(child.id()).unwrap_or(0),
                terminated: false,
            }
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = child;
            Self { terminated: false }
        }
    }

    fn terminate(&mut self) {
        if self.terminated {
            return;
        }
        self.terminated = true;
        #[cfg(windows)]
        {
            let job = self.job_handle;
            self.job_handle = std::ptr::null_mut();
            win_job::terminate_and_close(job);
        }
        #[cfg(unix)]
        {
            if self.pgid > 1 {
                unsafe extern "C" {
                    fn kill(pid: i32, sig: i32) -> i32;
                }
                const SIGKILL: i32 = 9;
                unsafe {
                    kill(-self.pgid, SIGKILL);
                }
            }
        }
    }
}

impl Drop for HookProcessTreeGuard {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn filtered_hook_env(overrides: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for (k, v) in std::env::vars() {
        let upper = k.to_ascii_uppercase();
        if k.is_empty()
            || k.contains('=')
            || SECRET_SUBSTRINGS.iter().any(|s| upper.contains(s))
            || SECRET_PREFIXES.iter().any(|p| upper.starts_with(p))
        {
            continue;
        }
        env.insert(k, v);
    }
    for (k, v) in overrides {
        if !k.is_empty() && !k.contains('=') {
            env.insert(k.clone(), v.clone());
        }
    }
    env
}

fn spawn_pipe_reader<R: Read + Send + 'static>(
    pipe: Option<R>,
    remaining_budget: Arc<AtomicUsize>,
    truncated: Arc<AtomicBool>,
) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut captured = Vec::new();
        if let Some(mut reader) = pipe {
            let mut chunk = [0u8; 4096];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        let mut granted = 0;
                        let _ = remaining_budget.try_update(
                            Ordering::AcqRel,
                            Ordering::Acquire,
                            |avail| {
                                let take = avail.min(n);
                                granted = take;
                                Some(avail - take)
                            },
                        );
                        if granted > 0 {
                            captured.extend_from_slice(&chunk[..granted]);
                        }
                        if granted < n {
                            truncated.store(true, Ordering::Release);
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        }
        let _ = tx.send(captured);
    });
    rx
}

fn read_hooks_file(path: &Path) -> Result<HooksConfigFile, ExtensionsError> {
    if !path.exists() {
        return Ok(HooksConfigFile::default());
    }
    let raw = std::fs::read_to_string(path)?;
    if raw.trim().is_empty() {
        return Ok(HooksConfigFile::default());
    }
    Ok(serde_json::from_str(&raw)?)
}

fn write_hooks_file(path: &Path, file: &HooksConfigFile) -> Result<(), ExtensionsError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let encoded = serde_json::to_string_pretty(file)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, format!("{encoded}\n"))?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

const fn default_true() -> bool {
    true
}

const fn default_global_scope() -> HookScope {
    HookScope::Global
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nested_decision_object_is_read() {
        let (denied, explicit) = parse_hook_stdout_decision(
            r#"{"hookSpecificOutput":{"decision":{"behavior":"deny","message":"no"}}}"#,
        )
        .unwrap();
        assert_eq!(denied.decision, HookDecisionKind::Deny);
        assert_eq!(denied.reason.as_deref(), Some("no"));
        assert!(explicit);

        let (allowed, explicit) = parse_hook_stdout_decision(
            r#"{"hookSpecificOutput":{"decision":{"behavior":"allow","updatedInput":{"command":"ls"}}}}"#,
        )
        .unwrap();
        assert_eq!(allowed.decision, HookDecisionKind::Allow);
        assert_eq!(
            allowed.modified_input,
            Some(serde_json::json!({ "command": "ls" }))
        );
        assert!(explicit);
    }

    #[test]
    fn large_payload_hook_does_not_deadlock_stdin_and_respects_timeout() {
        let dir = tempfile::tempdir().expect("tempdir");
        let rule = HookRule {
            id: "no-stdin-drain".into(),
            event: HookEvent::PostToolUse,
            matcher: Some("*".into()),
            matcher_kind: HookMatcherKind::Glob,
            #[cfg(windows)]
            command: "powershell".into(),
            #[cfg(not(windows))]
            command: "sh".into(),
            #[cfg(windows)]
            args: vec![
                "-NoProfile".into(),
                "-Command".into(),
                "Write-Output '{\"decision\":\"allow\"}'".into(),
            ],
            #[cfg(not(windows))]
            args: vec!["-c".into(), "echo '{\"decision\":\"allow\"}'".into()],
            env: BTreeMap::new(),
            cwd: Some(dir.path().to_path_buf()),
            timeout_ms: 5_000,
            enabled: true,
            scope: HookScope::Global,
            ..HookRule::default()
        };
        let payload = HookPayload {
            event: HookEvent::PostToolUse,
            session_id: Some("sess-hook".into()),
            turn_id: Some("turn-1".into()),
            tool_name: Some("terminal.exec".into()),
            tool_input: None,
            tool_output: Some(serde_json::json!({ "output": "x".repeat(256 * 1024) })),
            workspace_root: None,
            metadata: Value::Null,
        };
        let res = execute_hook_command(&rule, &payload, Some(dir.path()))
            .expect("hook should complete without pipe deadlock");
        assert_eq!(res.decision, HookDecisionKind::Allow);
    }
}
