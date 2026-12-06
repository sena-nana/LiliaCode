use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use lilia_contracts::TaskId;
use mutsuki_agent_contracts::AgentPermissionMode;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::HarnessError;

/// Product-level 4-state permission mode mapped onto Mutsuki's `AgentPermissionMode`
/// plus harness auto-approval and safety guard behavior.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiliaPermissionMode {
    #[default]
    Ask,
    #[serde(alias = "full", alias = "autoEdit")]
    AutoEdit,
    #[serde(alias = "bypassPermissions")]
    Bypass,
    #[serde(alias = "readonly", alias = "readOnly")]
    ReadOnly,
}

impl LiliaPermissionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::AutoEdit => "auto_edit",
            Self::Bypass => "bypass",
            Self::ReadOnly => "read_only",
        }
    }

    pub fn from_str_lossy(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "ask" => Some(Self::Ask),
            "auto_edit" | "autoedit" | "full" => Some(Self::AutoEdit),
            "bypass" | "bypass_permissions" | "bypasspermissions" => Some(Self::Bypass),
            "read_only" | "readonly" => Some(Self::ReadOnly),
            _ => None,
        }
    }

    pub fn as_agent_mode(self) -> AgentPermissionMode {
        match self {
            Self::Ask => AgentPermissionMode::Ask,
            Self::AutoEdit | Self::Bypass => AgentPermissionMode::Full,
            Self::ReadOnly => AgentPermissionMode::ReadOnly,
        }
    }

    pub fn from_agent_mode(mode: AgentPermissionMode) -> Self {
        match mode {
            AgentPermissionMode::Ask => Self::Ask,
            AgentPermissionMode::Full => Self::AutoEdit,
            AgentPermissionMode::ReadOnly => Self::ReadOnly,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionRuleAction {
    Allow,
    Deny,
    Ask,
}

fn default_rule_enabled() -> bool {
    true
}

/// Durable tool permission rule evaluated before interactive permission prompts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionRule {
    pub id: String,
    pub tool: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_glob: Option<String>,
    pub action: PermissionRuleAction,
    #[serde(default = "default_rule_enabled")]
    pub enabled: bool,
}

/// Durable per-task permission mode registry (`permission_modes.json`), durable rules
/// (`permission_rules.json`), plus in-memory session-scoped tool allow-rules ("Allow for session").
pub struct PermissionModeRegistry {
    path: Option<PathBuf>,
    rules_path: Option<PathBuf>,
    modes: Mutex<BTreeMap<String, LiliaPermissionMode>>,
    rules: Mutex<Vec<PermissionRule>>,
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
            rules_path: None,
            modes: Mutex::new(BTreeMap::new()),
            rules: Mutex::new(Vec::new()),
            session_allowed_tools: Mutex::new(HashMap::new()),
        }
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self, HarnessError> {
        let modes_path = path.as_ref().to_path_buf();
        let rules_path = modes_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("permission_rules.json");
        Self::open_with_rules(modes_path, rules_path)
    }

    pub fn open_with_rules(
        modes_path: impl AsRef<Path>,
        rules_path: impl AsRef<Path>,
    ) -> Result<Self, HarnessError> {
        let path = modes_path.as_ref().to_path_buf();
        let rules_path = rules_path.as_ref().to_path_buf();
        let initial = if path.exists() {
            let raw = std::fs::read_to_string(&path)?;
            serde_json::from_str::<BTreeMap<String, LiliaPermissionMode>>(&raw).unwrap_or_else(
                |_| {
                    serde_json::from_str::<BTreeMap<String, AgentPermissionMode>>(&raw)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|(k, v)| (k, LiliaPermissionMode::from_agent_mode(v)))
                        .collect()
                },
            )
        } else {
            BTreeMap::new()
        };
        let initial_rules = if rules_path.exists() {
            let raw = std::fs::read_to_string(&rules_path)?;
            serde_json::from_str::<Vec<PermissionRule>>(&raw).unwrap_or_default()
        } else {
            Vec::new()
        };
        Ok(Self {
            path: Some(path),
            rules_path: Some(rules_path),
            modes: Mutex::new(initial),
            rules: Mutex::new(initial_rules),
            session_allowed_tools: Mutex::new(HashMap::new()),
        })
    }

    pub fn mode_for(&self, task_id: &TaskId) -> Option<AgentPermissionMode> {
        self.lilia_mode_for(task_id)
            .map(LiliaPermissionMode::as_agent_mode)
    }

    pub fn lilia_mode_for(&self, task_id: &TaskId) -> Option<LiliaPermissionMode> {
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
        self.set_lilia_mode(task_id, LiliaPermissionMode::from_agent_mode(mode))
    }

    pub fn set_lilia_mode(
        &self,
        task_id: &TaskId,
        mode: LiliaPermissionMode,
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

    pub fn list_rules(&self) -> Vec<PermissionRule> {
        self.rules
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    pub fn upsert_rule(&self, mut rule: PermissionRule) -> Result<(), HarnessError> {
        rule.id = rule.id.trim().to_owned();
        rule.tool = rule.tool.trim().to_owned();
        if rule.id.is_empty() {
            return Err(HarnessError::Agent(
                "permission rule id must not be empty".into(),
            ));
        }
        if rule.tool.is_empty() {
            return Err(HarnessError::Agent(
                "permission rule tool must not be empty".into(),
            ));
        }
        rule.command_prefix = rule
            .command_prefix
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned);
        rule.path_glob = rule
            .path_glob
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned);

        let snapshot = {
            let mut guard = self
                .rules
                .lock()
                .map_err(|_| HarnessError::Runtime("permission rules mutex poisoned".into()))?;
            if let Some(existing) = guard.iter_mut().find(|item| item.id == rule.id) {
                *existing = rule;
            } else {
                guard.push(rule);
            }
            guard.clone()
        };
        self.persist_rules(&snapshot)
    }

    pub fn remove_rule(&self, rule_id: &str) -> Result<bool, HarnessError> {
        let target = rule_id.trim();
        let (removed, snapshot) = {
            let mut guard = self
                .rules
                .lock()
                .map_err(|_| HarnessError::Runtime("permission rules mutex poisoned".into()))?;
            let before = guard.len();
            guard.retain(|rule| rule.id != target);
            (guard.len() < before, guard.clone())
        };
        if removed {
            self.persist_rules(&snapshot)?;
        }
        Ok(removed)
    }

    pub fn evaluate_rule(
        &self,
        tool_name: &str,
        command: Option<&str>,
        path: Option<&str>,
    ) -> Option<PermissionRuleAction> {
        let rules = self.rules.lock().ok()?;
        let mut saw_ask = false;
        let mut saw_allow = false;
        for rule in rules.iter() {
            if !rule.enabled || !rule_matches(rule, tool_name, command, path) {
                continue;
            }
            match rule.action {
                PermissionRuleAction::Deny => return Some(PermissionRuleAction::Deny),
                PermissionRuleAction::Ask => saw_ask = true,
                PermissionRuleAction::Allow => saw_allow = true,
            }
        }
        if saw_ask {
            Some(PermissionRuleAction::Ask)
        } else if saw_allow {
            Some(PermissionRuleAction::Allow)
        } else {
            None
        }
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
        snapshot: &BTreeMap<String, LiliaPermissionMode>,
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

    fn persist_rules(&self, snapshot: &[PermissionRule]) -> Result<(), HarnessError> {
        let Some(path) = &self.rules_path else {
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

pub fn extract_command_and_path_from_args(args: &Value) -> (Option<String>, Option<String>) {
    let command = args
        .get("command")
        .or_else(|| args.get("cmd"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToOwned::to_owned);
    let path = args
        .get("path")
        .or_else(|| args.get("file_path"))
        .or_else(|| args.get("target_path"))
        .or_else(|| args.get("relative_path"))
        .or_else(|| args.get("cwd"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToOwned::to_owned);
    (command, path)
}

/// Returns `true` for routine workspace commands eligible for safe auto-approval in
/// `LiliaPermissionMode::Bypass`, while requiring explicit approval for destructive or
/// irreversible system/remote operations.
pub fn is_safe_bypass_command(command: &str) -> bool {
    let normalized = command
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    if normalized.is_empty() {
        return false;
    }
    const DANGEROUS_PATTERNS: &[&str] = &[
        "rm -rf /",
        "rm -rf ~",
        "rm -rf *",
        "del /f /s /q",
        "rmdir /s /q",
        "remove-item -recurse -force",
        "format ",
        "mkfs",
        "dd if=",
        "shutdown",
        "reboot",
        ":(){",
        "git push --force",
        "git push -f",
        "git reset --hard",
        "git clean -fd",
    ];
    !DANGEROUS_PATTERNS
        .iter()
        .any(|pattern| normalized.contains(pattern))
}

fn rule_matches(
    rule: &PermissionRule,
    tool_name: &str,
    command: Option<&str>,
    path: Option<&str>,
) -> bool {
    if !glob_matches(&rule.tool, tool_name.trim()) {
        return false;
    }
    if let Some(prefix) = rule.command_prefix.as_deref() {
        let Some(actual_cmd) = command.map(str::trim) else {
            return false;
        };
        let normalized_prefix = prefix.split_whitespace().collect::<Vec<_>>().join(" ");
        let normalized_cmd = actual_cmd.split_whitespace().collect::<Vec<_>>().join(" ");
        if !normalized_cmd
            .to_ascii_lowercase()
            .starts_with(&normalized_prefix.to_ascii_lowercase())
        {
            return false;
        }
    }
    if let Some(pattern) = rule.path_glob.as_deref() {
        let Some(actual_path) = path.map(str::trim) else {
            return false;
        };
        if !glob_matches(pattern, actual_path) {
            return false;
        }
    }
    true
}

pub fn glob_matches(pattern: &str, candidate: &str) -> bool {
    let norm_pattern = pattern.trim().replace('\\', "/").to_ascii_lowercase();
    let norm_candidate = candidate.trim().replace('\\', "/").to_ascii_lowercase();
    let norm_candidate = norm_candidate.strip_prefix("./").unwrap_or(&norm_candidate);
    if norm_pattern == "*" || norm_pattern == "**" {
        return true;
    }
    if let Some(rest) = norm_pattern.strip_prefix("**/")
        && glob_chars_match(
            &rest.chars().collect::<Vec<_>>(),
            &norm_candidate.chars().collect::<Vec<_>>(),
        )
    {
        return true;
    }
    let p_chars: Vec<char> = norm_pattern.chars().collect();
    let c_chars: Vec<char> = norm_candidate.chars().collect();
    glob_chars_match(&p_chars, &c_chars)
}

fn glob_chars_match(pattern: &[char], text: &[char]) -> bool {
    let mut pi = 0usize;
    let mut ti = 0usize;
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < text.len() {
        if pi < pattern.len() && (pattern[pi] == '?' || pattern[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pattern.len() && pattern[pi] == '*' {
            while pi < pattern.len() && pattern[pi] == '*' {
                pi += 1;
            }
            star_pi = Some(pi);
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            star_ti += 1;
            ti = star_ti;
            pi = sp;
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == '*' {
        pi += 1;
    }
    pi == pattern.len()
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

    #[test]
    fn permission_mode_registry_supports_four_modes_and_durable_rules() {
        let temp = tempfile::tempdir().expect("temp dir");
        let modes_path = temp.path().join("permission_modes.json");
        let rules_path = temp.path().join("permission_rules.json");
        let task_id = TaskId::new("task-perm-4mode").expect("task id");

        let registry =
            PermissionModeRegistry::open_with_rules(&modes_path, &rules_path).expect("open");
        registry
            .set_lilia_mode(&task_id, LiliaPermissionMode::Bypass)
            .expect("set bypass");
        assert_eq!(
            registry.lilia_mode_for(&task_id),
            Some(LiliaPermissionMode::Bypass)
        );
        assert_eq!(registry.mode_for(&task_id), Some(AgentPermissionMode::Full));

        registry
            .upsert_rule(PermissionRule {
                id: "allow-cargo".into(),
                tool: "terminal.exec".into(),
                command_prefix: Some("cargo test".into()),
                path_glob: None,
                action: PermissionRuleAction::Allow,
                enabled: true,
            })
            .expect("add allow rule");
        registry
            .upsert_rule(PermissionRule {
                id: "deny-env".into(),
                tool: "workspace.*".into(),
                command_prefix: None,
                path_glob: Some("**/.env*".into()),
                action: PermissionRuleAction::Deny,
                enabled: true,
            })
            .expect("add deny rule");

        let reopened =
            PermissionModeRegistry::open_with_rules(&modes_path, &rules_path).expect("reopen");
        assert_eq!(
            reopened.lilia_mode_for(&task_id),
            Some(LiliaPermissionMode::Bypass)
        );
        assert_eq!(
            reopened.evaluate_rule("terminal.exec", Some("cargo test --locked"), None),
            Some(PermissionRuleAction::Allow)
        );
        assert_eq!(
            reopened.evaluate_rule("terminal.exec", Some("git push --force"), None),
            None
        );
        assert_eq!(
            reopened.evaluate_rule("workspace.write_file", None, Some("apps/.env.local")),
            Some(PermissionRuleAction::Deny)
        );
        assert_eq!(
            reopened.evaluate_rule("workspace.write_file", None, Some(".env.local")),
            Some(PermissionRuleAction::Deny)
        );
        assert!(is_safe_bypass_command("cargo check --workspace"));
        assert!(!is_safe_bypass_command("rm -rf /"));
    }
}
