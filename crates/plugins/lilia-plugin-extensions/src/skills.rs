use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lilia_plugin_workspace::WorkspaceResolver;
use mutsuki_agent_contracts::{
    AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL, AgentError, AgentToolDescriptor,
    AgentToolExecuteRequest, CONTEXT_SOURCE_PROVIDER, ContextInjectionPlacement, ContextItemRef,
    ContextPriority, ContextProvenance, ContextProviderRequest, ContextProviderResult,
    ToolSideEffect, ToolTargetPayloadMode,
};
use mutsuki_agent_sdk::{
    AgentContextProviderCollectProtocol, ToolBuilder, orchestration_runner, result_event,
    runtime_failure, task_payload, unsupported_protocol,
};
use mutsuki_runtime_contracts::{
    CompletionBatch, DomainEvent, RunnerContext, RunnerDescriptor, RunnerResult, Task, WorkBatch,
};
use mutsuki_runtime_sdk::{
    PluginBuilder, ProtocolSpec, Runner, RuntimeResult, SdkProtocol, map_work_batch_entries,
};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::ExtensionsError;

/// Mutsuki context provider ID injecting static Skills catalog into Agent context (`Prefix`).
pub const SKILLS_CONTEXT_PROVIDER_ID: &str = "lilia.context.skills";
/// Mutsuki plugin ID hosting the static skills catalog context provider runner.
pub const SKILLS_CONTEXT_PLUGIN_ID: &str = "lilia.plugin.extensions.skills.context";
/// Mutsuki context provider ID injecting turn-active skill bodies into Agent context (`Trailing`).
pub const SKILLS_ACTIVE_CONTEXT_PROVIDER_ID: &str = "lilia.context.skills_active";
/// Mutsuki plugin ID hosting the trailing active-skills context provider runner.
pub const SKILLS_ACTIVE_CONTEXT_PLUGIN_ID: &str = "lilia.plugin.extensions.skills_active.context";
/// Mutsuki plugin ID hosting the `skills.load` tool runner.
pub const SKILLS_PLUGIN_ID: &str = "lilia.plugin.skills";
/// Mutsuki runner ID for `skills.load`.
pub const SKILLS_TOOLS_RUNNER_ID: &str = "lilia.plugin.skills.tools.runner";
/// Mutsuki task protocol handled by the skills tool runner.
pub const SKILLS_TOOL_PROTOCOL: &str = "lilia.skills.tool/execute@1";
/// Tool name exposed by `lilia-plugin-extensions` for on-demand skill loading.
pub const SKILL_LOAD_TOOL_NAME: &str = "skills.load";
pub const SKILL_FILE_NAME: &str = "SKILL.md";
pub const SKILLS_CONFIG_FILE_NAME: &str = "skills.json";
pub const DEFAULT_MAX_SKILLS_SUMMARY_BYTES: usize = 16 * 1024;
const MAX_DISCOVERY_DEPTH: usize = 4;

/// Origin scope for a discovered skill.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillScope {
    Global,
    Workspace,
}

/// Non-fatal parse warning emitted when a `SKILL.md` file cannot be parsed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillParseWarning {
    pub path: PathBuf,
    pub scope: SkillScope,
    pub reason: String,
}

/// Persisted skill enable/disable settings at `$LILIA_HOME/config/skills.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillsConfig {
    #[serde(default)]
    pub disabled_skills: Vec<String>,
}

pub fn skills_config_path(lilia_home: &Path) -> PathBuf {
    lilia_home.join("config").join(SKILLS_CONFIG_FILE_NAME)
}

pub fn load_skills_config(lilia_home: &Path) -> Result<SkillsConfig, ExtensionsError> {
    let path = skills_config_path(lilia_home);
    if !path.exists() {
        return Ok(SkillsConfig::default());
    }
    let raw = fs::read_to_string(&path)?;
    if raw.trim().is_empty() {
        return Ok(SkillsConfig::default());
    }
    let mut cfg: SkillsConfig = serde_json::from_str(&raw)?;
    cfg.disabled_skills = normalize_disabled_list(cfg.disabled_skills);
    Ok(cfg)
}

pub fn save_skills_config(
    lilia_home: &Path,
    config: &SkillsConfig,
) -> Result<SkillsConfig, ExtensionsError> {
    let normalized = SkillsConfig {
        disabled_skills: normalize_disabled_list(config.disabled_skills.clone()),
    };
    let path = skills_config_path(lilia_home);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let encoded = serde_json::to_string_pretty(&normalized)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, format!("{encoded}\n"))?;
    fs::rename(&tmp, &path)?;
    Ok(normalized)
}

/// Enables or disables a skill by name in `$LILIA_HOME/config/skills.json`.
pub fn set_skill_enabled(
    lilia_home: &Path,
    name: &str,
    enabled: bool,
) -> Result<SkillsConfig, ExtensionsError> {
    let target = name.trim().trim_start_matches('/').to_ascii_lowercase();
    if target.is_empty() {
        return Err(ExtensionsError::InvalidSkill {
            path: skills_config_path(lilia_home),
            reason: "skill name must not be empty".into(),
        });
    }
    let mut cfg = load_skills_config(lilia_home)?;
    cfg.disabled_skills
        .retain(|item| !item.eq_ignore_ascii_case(&target));
    if !enabled {
        cfg.disabled_skills.push(target);
    }
    save_skills_config(lilia_home, &cfg)
}

pub fn is_skill_enabled(lilia_home: Option<&Path>, name: &str) -> Result<bool, ExtensionsError> {
    let Some(home) = lilia_home else {
        return Ok(true);
    };
    let target = name.trim().trim_start_matches('/');
    let cfg = load_skills_config(home)?;
    Ok(!cfg
        .disabled_skills
        .iter()
        .any(|d| d.eq_ignore_ascii_case(target)))
}

fn normalize_disabled_list(items: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        let cleaned = item.trim().trim_start_matches('/').to_ascii_lowercase();
        if !cleaned.is_empty() && seen.insert(cleaned.clone()) {
            out.push(cleaned);
        }
    }
    out
}

/// Effective `allowed-tools` policy computed across a set of active skills.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveSkillToolPolicy {
    pub restricted: bool,
    pub allowed_patterns: Vec<String>,
    pub restricting_skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_allowlists: Vec<Vec<String>>,
}

impl ActiveSkillToolPolicy {
    pub fn allows_tool(&self, tool_name: &str) -> bool {
        if !self.restricted {
            return true;
        }
        let target = tool_name.trim();
        if !self.tool_allowlists.is_empty() {
            return self.tool_allowlists.iter().all(|allowlist| {
                allowlist
                    .iter()
                    .any(|pattern| crate::hooks::glob_matches(pattern, target))
            });
        }
        self.allowed_patterns
            .iter()
            .any(|pattern| crate::hooks::glob_matches(pattern, target))
    }

    pub fn enforce_tool(&self, tool_name: &str) -> Result<(), ExtensionsError> {
        if self.allows_tool(tool_name) {
            return Ok(());
        }
        Err(ExtensionsError::SkillToolDenied {
            skill: self.restricting_skills.join(", "),
            tool: tool_name.to_owned(),
        })
    }
}

/// Directories searched for skills, from lowest to highest precedence for equal names.
#[derive(Clone, Copy, Debug, Default)]
pub struct SkillRoots<'a> {
    /// User profile directory holding `.claude/skills`; only read, never written.
    pub user_home: Option<&'a Path>,
    pub lilia_home: Option<&'a Path>,
    pub workspace_root: Option<&'a Path>,
}

impl SkillRoots<'_> {
    fn user_dir(&self) -> Option<PathBuf> {
        self.user_home
            .map(|home| home.join(".claude").join("skills"))
    }

    fn global_dir(&self) -> Option<PathBuf> {
        self.lilia_home.map(|home| home.join("skills"))
    }

    fn workspace_dirs(&self) -> Vec<PathBuf> {
        self.workspace_root
            .map(|root| {
                [".claude", ".lilia", ".agents"]
                    .map(|dir| root.join(dir).join("skills"))
                    .to_vec()
            })
            .unwrap_or_default()
    }
}

/// Combined skill discovery output including active registry, full list (including disabled), and parse warnings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SkillDiscoveryReport {
    pub registry: SkillRegistry,
    pub all_skills: Vec<SkillDescriptor>,
    pub warnings: Vec<SkillParseWarning>,
}

/// Parsed representation of a `SKILL.md` file (YAML frontmatter + Markdown body).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillDescriptor {
    pub name: String,
    pub description: String,
    pub slash_command: String,
    pub scope: SkillScope,
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scripts: Vec<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub body: String,
}

const fn default_true() -> bool {
    true
}

impl SkillDescriptor {
    /// Returns `true` when `tool_name` is permitted by this skill's `allowed-tools` policy.
    /// When `allowed_tools` is empty, no per-skill tool restriction applies.
    pub fn allows_tool(&self, tool_name: &str) -> bool {
        if self.allowed_tools.is_empty() {
            return true;
        }
        let target = tool_name.trim();
        self.allowed_tools
            .iter()
            .any(|pattern| crate::hooks::glob_matches(pattern, target))
    }

    /// Enforces this skill's `allowed-tools` frontmatter declaration against `tool_name`.
    pub fn enforce_tool(&self, tool_name: &str) -> Result<(), ExtensionsError> {
        if self.allows_tool(tool_name) {
            return Ok(());
        }
        Err(ExtensionsError::SkillToolDenied {
            skill: self.name.clone(),
            tool: tool_name.to_owned(),
        })
    }
}

/// Result of resolving a `/` slash command against the [`SkillRegistry`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlashSkillInvocation {
    pub skill: SkillDescriptor,
    pub arguments: String,
    pub expanded_prompt: String,
}

/// Discovered skill collection with `/` slash command lookup and context rendering.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SkillRegistry {
    skills: Vec<SkillDescriptor>,
}

impl SkillRegistry {
    /// Auto-discovers `SKILL.md` files under `$LILIA_HOME/skills/`, `<workspace>/.claude/skills/`,
    /// `<workspace>/.lilia/skills/`, and `<workspace>/.agents/skills/`, filtering out any skills
    /// disabled in `$LILIA_HOME/config/skills.json`.
    ///
    /// Workspace skills override global skills with the same `name` (case-insensitive).
    pub fn discover(
        lilia_home: Option<&Path>,
        workspace_root: Option<&Path>,
    ) -> Result<Self, ExtensionsError> {
        Ok(Self::discover_with_report(lilia_home, workspace_root)?.registry)
    }

    /// Discovers skills and returns both the active [`SkillRegistry`] and non-fatal parse warnings.
    pub fn discover_with_warnings(
        lilia_home: Option<&Path>,
        workspace_root: Option<&Path>,
    ) -> Result<(Self, Vec<SkillParseWarning>), ExtensionsError> {
        let report = Self::discover_with_report(lilia_home, workspace_root)?;
        Ok((report.registry, report.warnings))
    }

    /// Discovers all global and workspace skills, annotating disabled status and collecting parse warnings.
    pub fn discover_with_report(
        lilia_home: Option<&Path>,
        workspace_root: Option<&Path>,
    ) -> Result<SkillDiscoveryReport, ExtensionsError> {
        Self::discover_in(&SkillRoots {
            lilia_home,
            workspace_root,
            ..SkillRoots::default()
        })
    }

    /// [`Self::discover_with_report`] over explicit [`SkillRoots`], which may include the user's
    /// `~/.claude/skills`. Skills found there report [`SkillScope::Global`].
    pub fn discover_in(roots: &SkillRoots<'_>) -> Result<SkillDiscoveryReport, ExtensionsError> {
        let disabled: std::collections::BTreeSet<String> = match roots.lilia_home {
            Some(home) => load_skills_config(home)?
                .disabled_skills
                .into_iter()
                .map(|s| s.to_ascii_lowercase())
                .collect(),
            None => std::collections::BTreeSet::new(),
        };

        let mut by_name: BTreeMap<String, SkillDescriptor> = BTreeMap::new();
        let mut warnings = Vec::new();

        if let Some(user_root) = roots.user_dir() {
            // Not managed by Lilia, so an unreadable directory must not hide the other skills.
            match discover_under_root(&user_root, SkillScope::Global) {
                Ok((found, mut root_warnings)) => {
                    warnings.append(&mut root_warnings);
                    for skill in found {
                        by_name.insert(skill.name.to_ascii_lowercase(), skill);
                    }
                }
                Err(err) => warnings.push(SkillParseWarning {
                    path: user_root,
                    scope: SkillScope::Global,
                    reason: format!("failed to read skills directory: {err}"),
                }),
            }
        }
        let managed_roots = roots
            .global_dir()
            .map(|dir| (dir, SkillScope::Global))
            .into_iter()
            .chain(
                roots
                    .workspace_dirs()
                    .into_iter()
                    .map(|dir| (dir, SkillScope::Workspace)),
            );
        for (root, scope) in managed_roots {
            let (found, mut root_warnings) = discover_under_root(&root, scope)?;
            warnings.append(&mut root_warnings);
            for skill in found {
                by_name.insert(skill.name.to_ascii_lowercase(), skill);
            }
        }

        let mut all_skills: Vec<SkillDescriptor> = by_name
            .into_values()
            .map(|mut s| {
                let name_key = s.name.to_ascii_lowercase();
                let cmd_key = s
                    .slash_command
                    .trim()
                    .trim_start_matches('/')
                    .to_ascii_lowercase();
                if disabled.contains(&name_key) || (!cmd_key.is_empty() && disabled.contains(&cmd_key))
                {
                    s.enabled = false;
                }
                s
            })
            .collect();
        all_skills.sort_by(|a, b| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        });

        let active_skills: Vec<SkillDescriptor> =
            all_skills.iter().filter(|s| s.enabled).cloned().collect();
        Ok(SkillDiscoveryReport {
            registry: Self {
                skills: active_skills,
            },
            all_skills,
            warnings,
        })
    }

    pub fn from_skills(mut skills: Vec<SkillDescriptor>) -> Self {
        skills.retain(|s| s.enabled);
        skills.sort_by(|a, b| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        });
        Self { skills }
    }

    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }

    pub fn len(&self) -> usize {
        self.skills.len()
    }

    pub fn list(&self) -> &[SkillDescriptor] {
        &self.skills
    }

    pub fn get(&self, name: &str) -> Option<&SkillDescriptor> {
        let needle = name.trim().trim_start_matches('/').to_ascii_lowercase();
        if needle.is_empty() {
            return None;
        }
        self.skills.iter().find(|s| {
            s.name.eq_ignore_ascii_case(&needle)
                || s.slash_command
                    .trim_start_matches('/')
                    .eq_ignore_ascii_case(&needle)
        })
    }

    /// Checks whether `tool_name` is permitted when `skill_name` is active.
    pub fn enforce_tool_allowed(
        &self,
        skill_name: &str,
        tool_name: &str,
    ) -> Result<(), ExtensionsError> {
        let Some(skill) = self.get(skill_name) else {
            return Ok(());
        };
        skill.enforce_tool(tool_name)
    }

    /// Computes the effective `allowed-tools` runtime enforcement policy across all active skills.
    pub fn active_allowed_tools_policy(&self, active_skills: &[String]) -> ActiveSkillToolPolicy {
        let mut restricting_skills = Vec::new();
        let mut tool_allowlists: Vec<Vec<String>> = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for name in active_skills {
            let Some(skill) = self.get(name) else {
                continue;
            };
            if skill.allowed_tools.is_empty() {
                continue;
            }
            if !seen.insert(skill.name.to_ascii_lowercase()) {
                continue;
            }
            restricting_skills.push(skill.name.clone());
            tool_allowlists.push(skill.allowed_tools.clone());
        }
        if tool_allowlists.is_empty() {
            return ActiveSkillToolPolicy::default();
        }

        // Compute an order-independent summary of patterns that satisfy every active allowlist.
        let mut allowed_patterns = Vec::new();
        let mut seen_patterns = std::collections::BTreeSet::new();
        for allowlist in &tool_allowlists {
            for pat in allowlist {
                let covered_by_all = tool_allowlists.iter().all(|other| {
                    other
                        .iter()
                        .any(|candidate| candidate == pat || crate::hooks::glob_matches(candidate, pat))
                });
                if covered_by_all && seen_patterns.insert(pat.clone()) {
                    allowed_patterns.push(pat.clone());
                }
            }
        }
        allowed_patterns.sort();

        ActiveSkillToolPolicy {
            restricted: true,
            allowed_patterns,
            restricting_skills,
            tool_allowlists,
        }
    }

    /// Enforces the active skills' `allowed-tools` policy against `tool_name`.
    pub fn enforce_active_skills_tool(
        &self,
        active_skills: &[String],
        tool_name: &str,
    ) -> Result<(), ExtensionsError> {
        self.active_allowed_tools_policy(active_skills)
            .enforce_tool(tool_name)
    }

    /// Resolves a user prompt beginning with `/<skill-name> [arguments]`.
    pub fn resolve_slash_command(&self, input: &str) -> Option<SlashSkillInvocation> {
        let trimmed = input.trim_start();
        let after_slash = trimmed.strip_prefix('/')?;
        let (cmd_token, rest) = match after_slash.find(char::is_whitespace) {
            Some(idx) => (&after_slash[..idx], after_slash[idx..].trim()),
            None => (after_slash, ""),
        };
        if cmd_token.is_empty() {
            return None;
        }
        let skill = self.get(cmd_token)?.clone();
        let skill_dir = skill
            .path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (rendered_body, consumed_args) = expand_skill_placeholders(&skill.body, rest, &skill_dir);
        let expanded_prompt = if rest.is_empty() || consumed_args {
            format!(
                "Apply skill `{}` ({}):\n\n{}",
                skill.name, skill.description, rendered_body
            )
        } else {
            format!(
                "Apply skill `{}` ({}):\n\n{}\n\n---\nUser request:\n{}",
                skill.name, skill.description, rendered_body, rest
            )
        };
        Some(SlashSkillInvocation {
            skill,
            arguments: rest.to_owned(),
            expanded_prompt,
        })
    }

    /// Returns skills whose name or slash command matches a `/` prefix (for Composer autocomplete).
    pub fn autocomplete_slash(&self, prefix: &str) -> Vec<&SkillDescriptor> {
        let needle = prefix.trim().trim_start_matches('/').to_ascii_lowercase();
        if needle.is_empty() {
            return self.skills.iter().collect();
        }
        self.skills
            .iter()
            .filter(|skill| {
                skill.name.to_ascii_lowercase().contains(&needle)
                    || skill.slash_command.to_ascii_lowercase().contains(&needle)
                    || skill.description.to_ascii_lowercase().contains(&needle)
            })
            .collect()
    }

    /// Renders a compact, deterministic catalog summary bounded to `max_bytes`.
    pub fn render_catalog_summary(&self, max_bytes: usize) -> String {
        if self.skills.is_empty() {
            return String::new();
        }
        let mut out = String::from("Available skills (invoke with `/<name>`):\n");
        for skill in &self.skills {
            let scope_tag = match skill.scope {
                SkillScope::Global => "global",
                SkillScope::Workspace => "workspace",
            };
            let line = format!(
                "- {} (`{}` [{}]): {}\n",
                skill.slash_command, skill.name, scope_tag, skill.description
            );
            if out.len() + line.len() > max_bytes {
                out.push_str("... (additional skills truncated)\n");
                break;
            }
            out.push_str(&line);
        }
        out.trim_end().to_owned()
    }
}

/// Parses a single `SKILL.md` file with YAML frontmatter (`--- ... ---`) and markdown body.
pub fn parse_skill_markdown(
    path: &Path,
    raw: &str,
    scope: SkillScope,
) -> Result<SkillDescriptor, ExtensionsError> {
    let cleaned = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let normalized = cleaned.replace("\r\n", "\n");
    let trimmed_start = normalized.trim_start_matches('\n');
    let Some(after_open) = trimmed_start
        .strip_prefix("---\n")
        .or_else(|| trimmed_start.strip_prefix("--- \n"))
    else {
        return Err(ExtensionsError::InvalidSkill {
            path: path.to_path_buf(),
            reason: "SKILL.md must start with YAML frontmatter delimited by `---`".into(),
        });
    };

    let (frontmatter, body) =
        split_frontmatter(after_open).ok_or_else(|| ExtensionsError::InvalidSkill {
            path: path.to_path_buf(),
            reason: "unterminated YAML frontmatter (missing closing `---`)".into(),
        })?;

    let (mut fields, mut arrays) = parse_yaml_frontmatter_with_lists(frontmatter);
    let name = fields
        .remove("name")
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .or_else(|| {
            path.parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .ok_or_else(|| ExtensionsError::InvalidSkill {
            path: path.to_path_buf(),
            reason: "missing `name` in SKILL.md frontmatter".into(),
        })?;

    let description = fields
        .remove("description")
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| ExtensionsError::InvalidSkill {
            path: path.to_path_buf(),
            reason: format!("skill `{name}` is missing `description` in YAML frontmatter"),
        })?;

    let slash_command = fields
        .get("command")
        .or_else(|| fields.get("slash_command"))
        .map(|c| {
            let trimmed = c.trim();
            if trimmed.starts_with('/') {
                trimmed.to_owned()
            } else {
                format!("/{trimmed}")
            }
        })
        .unwrap_or_else(|| format!("/{name}"));

    let allowed_tools = extract_allowed_tools(&mut fields, &mut arrays);
    let scripts = discover_skill_scripts(path.parent());

    Ok(SkillDescriptor {
        name,
        description,
        slash_command,
        scope,
        path: path.to_path_buf(),
        allowed_tools,
        scripts,
        metadata: fields,
        enabled: true,
        body: body.trim().to_owned(),
    })
}

fn tokenize_skill_args(raw: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = raw.chars().peekable();
    let mut has_token = false;
    while let Some(ch) = chars.next() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            has_token = true;
        } else if in_double {
            if ch == '\\' {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            } else if ch == '"' {
                in_double = false;
            } else {
                current.push(ch);
            }
            has_token = true;
        } else if ch.is_whitespace() {
            if has_token {
                args.push(std::mem::take(&mut current));
                has_token = false;
            }
        } else if ch == '\'' {
            in_single = true;
            has_token = true;
        } else if ch == '"' {
            in_double = true;
            has_token = true;
        } else {
            current.push(ch);
            has_token = true;
        }
    }
    if has_token {
        args.push(current);
    }
    args
}

fn expand_skill_placeholders(body: &str, rest: &str, skill_dir: &str) -> (String, bool) {
    let positional = tokenize_skill_args(rest);
    let mut out = body.replace("${CLAUDE_SKILL_DIR}", skill_dir);
    let mut consumed = out.contains("$ARGUMENTS") || out.contains("${ARGUMENTS}");
    if out.contains("${ARGUMENTS}") {
        out = out.replace("${ARGUMENTS}", rest);
    }
    if out.contains("$ARGUMENTS") {
        out = out.replace("$ARGUMENTS", rest);
    }
    for idx in 1..=9usize {
        let placeholder = format!("${idx}");
        let braced = format!("${{{idx}}}");
        let val = positional.get(idx - 1).map(String::as_str).unwrap_or("");
        if out.contains(&braced) {
            consumed = true;
            out = out.replace(&braced, val);
        }
        if out.contains(&placeholder) {
            consumed = true;
            out = out.replace(&placeholder, val);
        }
    }
    (out, consumed)
}

fn discover_skill_scripts(skill_dir: Option<&Path>) -> Vec<String> {
    let Some(base) = skill_dir else {
        return Vec::new();
    };
    let scripts_root = base.join("scripts");
    if !scripts_root.is_dir() {
        return Vec::new();
    }
    let mut out = Vec::new();
    collect_skill_scripts_recursive(base, &scripts_root, 0, &mut out);
    out.sort();
    out
}

fn collect_skill_scripts_recursive(base: &Path, dir: &Path, depth: usize, out: &mut Vec<String>) {
    if depth > 3 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_skill_scripts_recursive(base, &path, depth + 1, out);
        } else if path.is_file()
            && let Ok(rel) = path.strip_prefix(base)
        {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

fn validate_skill_name(name: &str) -> Result<String, ExtensionsError> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || !trimmed
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
    {
        return Err(ExtensionsError::InvalidSkill {
            path: PathBuf::from(trimmed),
            reason: format!(
                "skill name `{trimmed}` must be non-empty and contain only ASCII letters, digits, `-`, or `_`"
            ),
        });
    }
    Ok(trimmed.to_owned())
}

/// Creates or updates a global `SKILL.md` under `$LILIA_HOME/skills/<name>/SKILL.md`
/// while preserving any existing extra YAML frontmatter keys (`allowed-tools`, `command`,
/// custom fields) and returns its parsed [`SkillDescriptor`].
pub fn create_global_skill(
    lilia_home: &Path,
    name: &str,
    description: &str,
    body: &str,
) -> Result<SkillDescriptor, ExtensionsError> {
    save_skill(
        Some(lilia_home),
        None,
        SkillScope::Global,
        name,
        description,
        body,
        None,
        None,
    )
}

/// Creates or updates a `SKILL.md` in the specified `scope`, preserving existing extra YAML
/// frontmatter keys (`allowed-tools`, `command`, custom fields) when updating an existing file.
#[allow(clippy::too_many_arguments)]
pub fn save_skill(
    lilia_home: Option<&Path>,
    workspace_root: Option<&Path>,
    scope: SkillScope,
    name: &str,
    description: &str,
    body: &str,
    allowed_tools_override: Option<&[String]>,
    extra_metadata_override: Option<&BTreeMap<String, String>>,
) -> Result<SkillDescriptor, ExtensionsError> {
    let safe_name = validate_skill_name(name)?;
    let dir = match scope {
        SkillScope::Global => {
            let root = lilia_home
                .map(|h| h.join("skills"))
                .ok_or_else(|| ExtensionsError::InvalidSkill {
                    path: PathBuf::from(&safe_name),
                    reason: "global skill scope requires lilia_home".into(),
                })?;
            root.join(&safe_name)
        }
        SkillScope::Workspace => {
            let workspace = workspace_root.ok_or_else(|| ExtensionsError::InvalidSkill {
                path: PathBuf::from(&safe_name),
                reason: "workspace skill scope requires workspace_root".into(),
            })?;
            // Preserve the actual active discovery directory (`.agents/skills` -> `.lilia/skills` -> `.claude/skills`)
            // so edits to an existing skill are never shadowed by a higher-precedence folder.
            [
                workspace.join(".agents").join("skills").join(&safe_name),
                workspace.join(".lilia").join("skills").join(&safe_name),
                workspace.join(".claude").join("skills").join(&safe_name),
            ]
            .into_iter()
            .find(|candidate| candidate.join(SKILL_FILE_NAME).exists())
            .unwrap_or_else(|| workspace.join(".lilia").join("skills").join(&safe_name))
        }
    };
    let skill_path = dir.join(SKILL_FILE_NAME);
    let trimmed_body = body.trim();
    if trimmed_body.is_empty() {
        return Err(ExtensionsError::InvalidSkill {
            path: skill_path,
            reason: "skill body must not be empty".into(),
        });
    }
    let desc_raw = description.trim();
    let desc = if desc_raw.is_empty() {
        safe_name.as_str()
    } else {
        desc_raw
    };

    let override_keys: std::collections::BTreeSet<String> = extra_metadata_override
        .map(|extra| {
            extra
                .keys()
                .map(|k| k.trim().to_owned())
                .filter(|k| !k.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let existing_extra_lines = if skill_path.exists() {
        fs::read_to_string(&skill_path)
            .ok()
            .map(|raw| {
                extract_preserved_frontmatter_lines(
                    &raw,
                    allowed_tools_override.is_some(),
                    &override_keys,
                )
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let quoted_desc = serde_json::to_string(desc).unwrap_or_else(|_| format!("\"{safe_name}\""));
    let mut fm_lines = vec![
        format!("name: {safe_name}"),
        format!("description: {quoted_desc}"),
    ];
    fm_lines.extend(existing_extra_lines);
    if let Some(tools) = allowed_tools_override
        && !tools.is_empty()
    {
        let encoded_tools = serde_json::to_string(tools).unwrap_or_else(|_| "[]".to_owned());
        fm_lines.push(format!("allowed-tools: {encoded_tools}"));
    }
    if let Some(extra) = extra_metadata_override {
        for (k, v) in extra {
            let key = k.trim();
            if key.is_empty()
                || matches!(
                    key,
                    "name" | "description" | "allowed-tools" | "allowed_tools"
                )
            {
                continue;
            }
            let serialized = format_yaml_scalar_value(v);
            fm_lines.push(format!("{key}: {serialized}"));
        }
    }

    fs::create_dir_all(&dir)?;
    let content = format!("---\n{}\n---\n\n{trimmed_body}\n", fm_lines.join("\n"));
    fs::write(&skill_path, &content)?;
    parse_skill_markdown(&skill_path, &content, scope)
}

fn format_yaml_scalar_value(raw: &str) -> String {
    let trimmed = raw.trim();
    let needs_quoting = trimmed.is_empty()
        || raw != trimmed
        || trimmed.contains([
            '\n', '\r', ':', '#', '"', '\'', '[', ']', '{', '}', '&', '*', '!', '|', '>', '%',
            '@', '`', ',', '\\',
        ])
        || trimmed.starts_with(['-', '?']);
    if needs_quoting {
        serde_json::to_string(raw).unwrap_or_else(|_| format!("\"{}\"", raw.replace('"', "\\\"")))
    } else {
        trimmed.to_owned()
    }
}

fn extract_preserved_frontmatter_lines(
    raw: &str,
    drop_allowed_tools: bool,
    override_keys: &std::collections::BTreeSet<String>,
) -> Vec<String> {
    let cleaned = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let normalized = cleaned.replace("\r\n", "\n");
    let trimmed_start = normalized.trim_start_matches('\n');
    let Some(after_open) = trimmed_start
        .strip_prefix("---\n")
        .or_else(|| trimmed_start.strip_prefix("--- \n"))
    else {
        return Vec::new();
    };
    let Some((frontmatter, _)) = split_frontmatter(after_open) else {
        return Vec::new();
    };
    let mut preserved = Vec::new();
    let mut skipping_key = false;
    let mut in_block_scalar = false;
    let mut block_parent_indent = 0usize;
    for line in frontmatter.lines() {
        let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
        let trimmed = line.trim();
        if in_block_scalar {
            if trimmed.is_empty() || indent > block_parent_indent {
                if !skipping_key {
                    preserved.push(line.to_owned());
                }
                continue;
            }
            in_block_scalar = false;
        }
        if indent == 0 && !trimmed.is_empty() && !trimmed.starts_with('#') {
            if let Some((key_raw, val_raw)) = trimmed.split_once(':') {
                let key = key_raw.trim();
                skipping_key = matches!(key, "name" | "description")
                    || (drop_allowed_tools && matches!(key, "allowed-tools" | "allowed_tools"))
                    || override_keys.contains(key);
                let val_trimmed = val_raw.trim();
                if is_yaml_block_scalar_header(val_trimmed) {
                    in_block_scalar = true;
                    block_parent_indent = indent;
                }
            } else {
                skipping_key = false;
            }
        }
        if !skipping_key && !trimmed.is_empty() {
            preserved.push(line.to_owned());
        }
    }
    while preserved.last().is_some_and(|l| l.trim().is_empty()) {
        preserved.pop();
    }
    preserved
}

/// Deletes `$LILIA_HOME/skills/<name>` if it exists. Returns `true` if a skill directory was removed.
pub fn delete_global_skill(lilia_home: &Path, name: &str) -> Result<bool, ExtensionsError> {
    delete_skill(Some(lilia_home), None, SkillScope::Global, name)
}

/// Scope-qualified skill deletion: deletes from global `$LILIA_HOME/skills/<name>` or
/// workspace `.lilia/skills`, `.claude/skills`, `.agents/skills` strictly matching `scope`.
pub fn delete_skill(
    lilia_home: Option<&Path>,
    workspace_root: Option<&Path>,
    scope: SkillScope,
    name: &str,
) -> Result<bool, ExtensionsError> {
    let safe_name = validate_skill_name(name)?;
    let mut candidate_dirs = Vec::new();
    match scope {
        SkillScope::Global => {
            let home = lilia_home.ok_or_else(|| ExtensionsError::InvalidSkill {
                path: PathBuf::from(&safe_name),
                reason: "global skill deletion requires lilia_home".into(),
            })?;
            candidate_dirs.push(home.join("skills").join(&safe_name));
        }
        SkillScope::Workspace => {
            let workspace = workspace_root.ok_or_else(|| ExtensionsError::InvalidSkill {
                path: PathBuf::from(&safe_name),
                reason: "workspace skill deletion requires workspace_root".into(),
            })?;
            candidate_dirs.push(workspace.join(".lilia").join("skills").join(&safe_name));
            candidate_dirs.push(workspace.join(".claude").join("skills").join(&safe_name));
            candidate_dirs.push(workspace.join(".agents").join("skills").join(&safe_name));
        }
    }
    let mut removed = false;
    for dir in candidate_dirs {
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
            removed = true;
        }
    }
    Ok(removed)
}

fn discover_under_root(
    root: &Path,
    scope: SkillScope,
) -> Result<(Vec<SkillDescriptor>, Vec<SkillParseWarning>), ExtensionsError> {
    if !root.exists() || !root.is_dir() {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut skill_files = Vec::new();
    collect_skill_files(root, 0, &mut skill_files)?;
    skill_files.sort();

    let mut parsed = Vec::with_capacity(skill_files.len());
    let mut warnings = Vec::new();
    for file_path in skill_files {
        let raw = match fs::read_to_string(&file_path) {
            Ok(raw) => raw,
            Err(err) => {
                warnings.push(SkillParseWarning {
                    path: file_path,
                    scope,
                    reason: format!("failed to read SKILL.md: {err}"),
                });
                continue;
            }
        };
        match parse_skill_markdown(&file_path, &raw, scope) {
            Ok(skill) => parsed.push(skill),
            Err(err) => warnings.push(SkillParseWarning {
                path: file_path,
                scope,
                reason: err.to_string(),
            }),
        }
    }
    Ok((parsed, warnings))
}

fn collect_skill_files(
    dir: &Path,
    depth: usize,
    out: &mut Vec<PathBuf>,
) -> Result<(), ExtensionsError> {
    if depth > MAX_DISCOVERY_DEPTH {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        let file_name = entry.file_name();
        let name_str = file_name.to_string_lossy();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            if matches!(name_str.as_ref(), ".git" | "target" | "node_modules") {
                continue;
            }
            collect_skill_files(&path, depth + 1, out)?;
        } else if file_type.is_file() && name_str == SKILL_FILE_NAME {
            out.push(path);
        }
    }
    Ok(())
}

fn split_frontmatter(after_open: &str) -> Option<(&str, &str)> {
    let mut offset = 0usize;
    for line in after_open.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed == "---" || trimmed == "..." {
            let fm = &after_open[..offset];
            let body = &after_open[offset + line.len()..];
            return Some((fm, body));
        }
        offset += line.len();
    }
    None
}

fn parse_yaml_frontmatter_with_lists(
    frontmatter: &str,
) -> (BTreeMap<String, String>, BTreeMap<String, Vec<String>>) {
    let mut map = BTreeMap::new();
    let mut lists: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let lines: Vec<&str> = frontmatter.lines().collect();
    let mut i = 0usize;
    let mut current_parent: Option<String> = None;

    while i < lines.len() {
        let raw_line = lines[i];
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        let indent = raw_line.len() - raw_line.trim_start_matches([' ', '\t']).len();
        if indent == 0 {
            current_parent = None;
        }

        let Some((key_raw, val_raw)) = trimmed.split_once(':') else {
            i += 1;
            continue;
        };
        let key = key_raw.trim();
        if key.is_empty() {
            i += 1;
            continue;
        }
        let val = val_raw.trim();
        let full_key = match &current_parent {
            Some(parent) if indent > 0 => format!("{parent}.{key}"),
            _ => key.to_owned(),
        };

        if val.is_empty() {
            // Check if subsequent indented lines form a YAML sequence (`- item`).
            let mut j = i + 1;
            let mut seq_items = Vec::new();
            let mut is_sequence = false;
            while j < lines.len() {
                let next_line = lines[j];
                let next_trimmed = next_line.trim();
                if next_trimmed.is_empty() || next_trimmed.starts_with('#') {
                    j += 1;
                    continue;
                }
                let next_indent = next_line.len() - next_line.trim_start_matches([' ', '\t']).len();
                if next_indent < indent {
                    break;
                }
                if let Some(after_dash) = next_trimmed.strip_prefix('-')
                    && (after_dash.is_empty() || after_dash.starts_with([' ', '\t']))
                {
                    is_sequence = true;
                    let item = unquote_yaml_scalar(after_dash.trim());
                    if !item.is_empty() {
                        seq_items.push(item);
                    }
                    j += 1;
                    continue;
                }
                break;
            }
            if is_sequence {
                if !seq_items.is_empty() {
                    map.insert(full_key.clone(), seq_items.join(", "));
                    lists.insert(full_key, seq_items);
                }
                i = j;
                continue;
            }

            if indent == 0 {
                current_parent = Some(key.to_owned());
            }
            i += 1;
            continue;
        }

        if val.starts_with('[') && val.ends_with(']') {
            let parsed = parse_inline_yaml_array(val);
            if !parsed.is_empty() {
                map.insert(full_key.clone(), parsed.join(", "));
                lists.insert(full_key, parsed);
            } else {
                map.insert(full_key, String::new());
            }
            i += 1;
            continue;
        }

        if is_yaml_block_scalar_header(val) {
            let folded = val.starts_with('>');
            let keep_trailing = val.contains('+');
            let strip_trailing = val.contains('-');
            let mut raw_block_lines: Vec<&str> = Vec::new();
            i += 1;
            let mut base_indent: Option<usize> = None;
            while i < lines.len() {
                let next_line = lines[i];
                if next_line.trim().is_empty() {
                    raw_block_lines.push("");
                    i += 1;
                    continue;
                }
                let next_indent = next_line.len() - next_line.trim_start_matches([' ', '\t']).len();
                if next_indent <= indent {
                    break;
                }
                if base_indent.is_none() {
                    base_indent = Some(next_indent);
                }
                raw_block_lines.push(next_line);
                i += 1;
            }
            let dedent = base_indent.unwrap_or(indent + 2);
            let block_lines: Vec<String> = raw_block_lines
                .into_iter()
                .map(|line| {
                    if line.trim().is_empty() {
                        String::new()
                    } else {
                        let leading = line.len() - line.trim_start_matches([' ', '\t']).len();
                        let strip = leading.min(dedent);
                        line[strip..].to_owned()
                    }
                })
                .collect();
            let mut joined = if folded {
                fold_yaml_block_lines(&block_lines)
            } else {
                block_lines.join("\n")
            };
            if keep_trailing && !joined.is_empty() {
                joined.push('\n');
            } else if strip_trailing {
                while joined.ends_with('\n') {
                    joined.pop();
                }
            }
            map.insert(full_key, joined);
            continue;
        }

        map.insert(full_key, unquote_yaml_scalar(val));
        i += 1;
    }

    (map, lists)
}

fn parse_inline_yaml_array(raw: &str) -> Vec<String> {
    let inner = raw
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or("");
    let mut items = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in inner.chars() {
        match (quote, ch) {
            (Some(q), c) if c == q => {
                quote = None;
                current.push(c);
            }
            (Some(_), c) => current.push(c),
            (None, '"' | '\'') => {
                quote = Some(ch);
                current.push(ch);
            }
            (None, ',') => {
                let item = unquote_yaml_scalar(current.trim());
                if !item.is_empty() {
                    items.push(item);
                }
                current.clear();
            }
            (None, c) => current.push(c),
        }
    }
    let tail = unquote_yaml_scalar(current.trim());
    if !tail.is_empty() {
        items.push(tail);
    }
    items
}

fn extract_allowed_tools(
    fields: &mut BTreeMap<String, String>,
    lists: &mut BTreeMap<String, Vec<String>>,
) -> Vec<String> {
    let mut raw_items = lists
        .remove("allowed-tools")
        .or_else(|| lists.remove("allowed_tools"))
        .unwrap_or_default();
    if raw_items.is_empty()
        && let Some(scalar) = fields
            .get("allowed-tools")
            .or_else(|| fields.get("allowed_tools"))
    {
        let trimmed = scalar.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            raw_items = parse_inline_yaml_array(trimmed);
        } else {
            raw_items = trimmed
                .split(',')
                .flat_map(|part| part.split_whitespace())
                .map(|part| unquote_yaml_scalar(part.trim()))
                .filter(|s| !s.is_empty())
                .collect();
        }
    }
    let mut deduped = Vec::new();
    for item in raw_items {
        let cleaned = item.trim().to_owned();
        if !cleaned.is_empty() && !deduped.contains(&cleaned) {
            deduped.push(cleaned);
        }
    }
    deduped
}

fn is_yaml_block_scalar_header(val: &str) -> bool {
    let trimmed = val.trim();
    if !trimmed.starts_with(['|', '>']) {
        return false;
    }
    trimmed[1..]
        .chars()
        .all(|c| matches!(c, '-' | '+' | '0'..='9'))
}

fn fold_yaml_block_lines(lines: &[String]) -> String {
    let mut out = String::new();
    let mut prev_was_blank = false;
    let mut prev_was_indented = false;
    for (idx, line) in lines.iter().enumerate() {
        if line.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            prev_was_blank = true;
            prev_was_indented = false;
            continue;
        }
        let is_indented = line.starts_with([' ', '\t']);
        if idx > 0 && !out.is_empty() {
            if prev_was_blank || prev_was_indented || is_indented {
                if !prev_was_blank {
                    out.push('\n');
                }
            } else {
                out.push(' ');
            }
        }
        out.push_str(line);
        prev_was_blank = false;
        prev_was_indented = is_indented;
    }
    out
}

fn unquote_yaml_scalar(val: &str) -> String {
    let trimmed = val.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        let inner = &trimmed[1..trimmed.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('/') => out.push('/'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(ch);
            }
        }
        out
    } else if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        trimmed[1..trimmed.len() - 1].replace("''", "'")
    } else {
        trimmed.to_owned()
    }
}

/// Callback invoked when `skills.load` loads a skill for a session (`session_id`, `skill`).
pub type SkillLoadedCallback = Arc<dyn Fn(Option<&str>, &SkillDescriptor) + Send + Sync>;
pub type ActiveSkillsResolver = Arc<dyn Fn(&str) -> Vec<String> + Send + Sync>;

/// Watches configured skill directories (`$LILIA_HOME/skills` and workspace skill roots)
/// and fires `on_change` whenever `SKILL.md` or `scripts/` files change on disk.
pub struct SkillDirectoryWatcher {
    _watcher: RecommendedWatcher,
}

impl SkillDirectoryWatcher {
    pub fn watch<F>(
        lilia_home: Option<&Path>,
        workspace_root: Option<&Path>,
        on_change: F,
    ) -> Result<Self, ExtensionsError>
    where
        F: Fn() + Send + Sync + 'static,
    {
        Self::watch_roots(
            &SkillRoots {
                lilia_home,
                workspace_root,
                ..SkillRoots::default()
            },
            on_change,
        )
    }

    pub fn watch_roots<F>(roots: &SkillRoots<'_>, on_change: F) -> Result<Self, ExtensionsError>
    where
        F: Fn() + Send + Sync + 'static,
    {
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(event) = res
                && matches!(
                    event.kind,
                    EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                )
            {
                on_change();
            }
        })
        .map_err(|err| ExtensionsError::InvalidSkill {
            path: PathBuf::from("skills"),
            reason: format!("failed initializing skill watcher: {err}"),
        })?;
        let directories = roots
            .user_dir()
            .into_iter()
            .chain(roots.global_dir())
            .chain(roots.workspace_dirs());
        for root in directories {
            if root.exists() {
                let _ = watcher.watch(&root, RecursiveMode::Recursive);
            }
        }
        Ok(Self { _watcher: watcher })
    }
}

/// Configuration for the Mutsuki `lilia.context.skills` context provider plugin.
#[derive(Clone)]
pub struct SkillsContextConfig {
    pub lilia_home: Option<PathBuf>,
    pub workspace_root: Option<PathBuf>,
    /// User profile directory whose `.claude/skills` joins discovery; unset means it is not read.
    pub user_home: Option<PathBuf>,
    pub max_summary_bytes: usize,
    resolver: Option<Arc<dyn WorkspaceResolver>>,
    on_skill_loaded: Option<SkillLoadedCallback>,
    active_skills_resolver: Option<ActiveSkillsResolver>,
}

impl std::fmt::Debug for SkillsContextConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SkillsContextConfig")
            .field("lilia_home", &self.lilia_home)
            .field("workspace_root", &self.workspace_root)
            .field("user_home", &self.user_home)
            .field("max_summary_bytes", &self.max_summary_bytes)
            .field("has_resolver", &self.resolver.is_some())
            .field("has_active_skills_resolver", &self.active_skills_resolver.is_some())
            .finish()
    }
}

impl SkillsContextConfig {
    pub fn new(lilia_home: Option<PathBuf>, workspace_root: Option<PathBuf>) -> Self {
        Self {
            lilia_home,
            workspace_root,
            user_home: None,
            max_summary_bytes: DEFAULT_MAX_SKILLS_SUMMARY_BYTES,
            resolver: None,
            on_skill_loaded: None,
            active_skills_resolver: None,
        }
    }

    pub fn with_user_home(mut self, user_home: impl Into<PathBuf>) -> Self {
        self.user_home = Some(user_home.into());
        self
    }

    pub fn with_resolver(mut self, resolver: Arc<dyn WorkspaceResolver>) -> Self {
        self.resolver = Some(resolver);
        self
    }

    pub fn with_on_skill_loaded(mut self, callback: SkillLoadedCallback) -> Self {
        self.on_skill_loaded = Some(callback);
        self
    }

    pub fn with_active_skills_resolver(mut self, resolver: ActiveSkillsResolver) -> Self {
        self.active_skills_resolver = Some(resolver);
        self
    }

    pub fn with_max_summary_bytes(mut self, max_summary_bytes: usize) -> Self {
        self.max_summary_bytes = max_summary_bytes;
        self
    }

    fn discover(&self, session_id: Option<&str>) -> Result<SkillRegistry, ExtensionsError> {
        let workspace_root = self.resolve_workspace_root(session_id);
        let report = SkillRegistry::discover_in(&SkillRoots {
            user_home: self.user_home.as_deref(),
            lilia_home: self.lilia_home.as_deref(),
            workspace_root: workspace_root.as_deref(),
        })?;
        Ok(report.registry)
    }

    fn resolve_workspace_root(&self, session_id: Option<&str>) -> Option<PathBuf> {
        if let Some(resolver) = &self.resolver
            && let Ok(sandbox) = resolver.resolve_workspace(session_id)
        {
            return Some(sandbox.root().to_path_buf());
        }
        self.workspace_root.clone()
    }
}

/// Builds the Mutsuki `PluginBuilder` hosting the static `lilia.context.skills` catalog runner.
pub fn skills_context_plugin(config: SkillsContextConfig) -> PluginBuilder {
    PluginBuilder::new(SKILLS_CONTEXT_PLUGIN_ID)
        .protocol::<AgentContextProviderCollectProtocol>()
        .runner(Box::new(SkillsContextRunner::new(config)))
}

/// Builds the Mutsuki `PluginBuilder` hosting the trailing `lilia.context.skills_active` runner.
pub fn skills_active_context_plugin(config: SkillsContextConfig) -> PluginBuilder {
    PluginBuilder::new(SKILLS_ACTIVE_CONTEXT_PLUGIN_ID)
        .protocol::<AgentContextProviderCollectProtocol>()
        .runner(Box::new(SkillsActiveContextRunner::new(config)))
}

/// Protocol marker for executing `skills.load`.
#[derive(Clone, Debug)]
pub struct SkillsToolProtocol;

impl SdkProtocol for SkillsToolProtocol {
    const PROTOCOL_ID: &'static str = SKILLS_TOOL_PROTOCOL;
}

impl ProtocolSpec for SkillsToolProtocol {}

/// Returns the Mutsuki tool descriptors exposed for Skills (`skills.load`).
pub fn skill_tool_descriptors() -> Vec<AgentToolDescriptor> {
    let mut descriptor = ToolBuilder::for_protocol::<SkillsToolProtocol>(
        SKILL_LOAD_TOOL_NAME,
        "Load the full SKILL.md instructions for a discovered global or workspace skill by name",
    )
    .input_schema(json!({
        "type": "object",
        "required": ["name"],
        "properties": {
            "name": { "type": "string", "description": "Skill name (with or without leading `/`)" }
        },
        "additionalProperties": false
    }))
    .side_effect(ToolSideEffect::None)
    .requires_approval(false)
    .build();
    descriptor.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;
    vec![descriptor]
}

/// Builds the Mutsuki `PluginBuilder` hosting the `skills.load` tool runner.
pub fn skills_tools_plugin(config: SkillsContextConfig) -> PluginBuilder {
    PluginBuilder::new(SKILLS_PLUGIN_ID)
        .protocol::<SkillsToolProtocol>()
        .runner(Box::new(SkillsToolRunner::new(config)))
}

/// Mutsuki [`Runner`] handling `SkillsToolProtocol` (`skills.load`).
pub struct SkillsToolRunner {
    descriptor: RunnerDescriptor,
    config: SkillsContextConfig,
}

impl SkillsToolRunner {
    pub fn new(config: SkillsContextConfig) -> Self {
        let descriptor = orchestration_runner(SKILLS_TOOLS_RUNNER_ID, SKILLS_PLUGIN_ID)
            .accepts::<SkillsToolProtocol>()
            .build();
        Self { descriptor, config }
    }

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        if task.protocol_id != SKILLS_TOOL_PROTOCOL {
            return Err(unsupported_protocol(SKILLS_PLUGIN_ID, task));
        }
        let request: AgentToolExecuteRequest = task_payload(SKILLS_PLUGIN_ID, task)?;
        if request.name != SKILL_LOAD_TOOL_NAME {
            return Err(runtime_failure(
                SKILLS_PLUGIN_ID,
                &task.task_id,
                AgentError::not_found(format!("unknown skills tool `{}`", request.name)),
            ));
        }
        let raw_name = request
            .input
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                runtime_failure(
                    SKILLS_PLUGIN_ID,
                    &task.task_id,
                    AgentError::invalid_input("`name` must be a non-empty string"),
                )
            })?;
        let lookup_name = raw_name.strip_prefix('/').unwrap_or(raw_name);
        let registry = self
            .config
            .discover(request.session_id.as_deref())
            .map_err(|err| {
                runtime_failure(
                    SKILLS_PLUGIN_ID,
                    &task.task_id,
                    AgentError::new(err.code(), err.to_string()),
                )
            })?;
        let skill = registry.get(lookup_name).ok_or_else(|| {
            runtime_failure(
                SKILLS_PLUGIN_ID,
                &task.task_id,
                AgentError::not_found(format!("skill `{lookup_name}` not found")),
            )
        })?;
        if let Some(requested_tool) = request
            .input
            .get("tool")
            .or_else(|| request.input.get("check_tool"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && let Err(err) = skill.enforce_tool(requested_tool)
        {
            return Err(runtime_failure(
                SKILLS_PLUGIN_ID,
                &task.task_id,
                AgentError::new("agent.permission.denied", err.to_string()),
            ));
        }
        if let Some(cb) = &self.config.on_skill_loaded {
            cb(request.session_id.as_deref(), skill);
        }
        let output = json!({
            "name": skill.name,
            "description": skill.description,
            "slash_command": skill.slash_command,
            "scope": skill.scope,
            "path": skill.path.to_string_lossy(),
            "allowed_tools": skill.allowed_tools,
            "scripts": skill.scripts,
            "metadata": skill.metadata,
            "body": skill.body,
        });
        result_event(task.task_id.clone(), "lilia.skills.tool.executed", output)
    }
}

impl Runner for SkillsToolRunner {
    fn descriptor(&self) -> &RunnerDescriptor {
        &self.descriptor
    }

    #[allow(clippy::result_large_err)]
    fn run_batch(
        &mut self,
        _ctx: RunnerContext,
        batch: WorkBatch,
    ) -> RuntimeResult<CompletionBatch> {
        map_work_batch_entries(&batch, |task| {
            self.run_task(task).map_err(|failure| *failure.0)
        })
    }
}

/// Mutsuki [`Runner`] handling `AgentContextProviderCollectProtocol` for `lilia.context.skills` (static catalog).
pub struct SkillsContextRunner {
    descriptor: RunnerDescriptor,
    config: SkillsContextConfig,
}

impl SkillsContextRunner {
    pub fn new(config: SkillsContextConfig) -> Self {
        let descriptor = orchestration_runner(SKILLS_CONTEXT_PROVIDER_ID, SKILLS_CONTEXT_PLUGIN_ID)
            .accepts::<AgentContextProviderCollectProtocol>()
            .build();
        Self { descriptor, config }
    }

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        run_skills_context_task(
            task,
            SKILLS_CONTEXT_PLUGIN_ID,
            SKILLS_CONTEXT_PROVIDER_ID,
            ContextInjectionPlacement::Prefix,
            &self.config,
        )
    }
}

impl Runner for SkillsContextRunner {
    fn descriptor(&self) -> &RunnerDescriptor {
        &self.descriptor
    }

    #[allow(clippy::result_large_err)]
    fn run_batch(
        &mut self,
        _ctx: RunnerContext,
        batch: WorkBatch,
    ) -> RuntimeResult<CompletionBatch> {
        map_work_batch_entries(&batch, |task| {
            self.run_task(task).map_err(|failure| *failure.0)
        })
    }
}

/// Mutsuki [`Runner`] handling `AgentContextProviderCollectProtocol` for `lilia.context.skills_active` (`Trailing`).
pub struct SkillsActiveContextRunner {
    descriptor: RunnerDescriptor,
    config: SkillsContextConfig,
}

impl SkillsActiveContextRunner {
    pub fn new(config: SkillsContextConfig) -> Self {
        let descriptor = orchestration_runner(
            SKILLS_ACTIVE_CONTEXT_PROVIDER_ID,
            SKILLS_ACTIVE_CONTEXT_PLUGIN_ID,
        )
        .accepts::<AgentContextProviderCollectProtocol>()
        .build();
        Self { descriptor, config }
    }

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        run_skills_context_task(
            task,
            SKILLS_ACTIVE_CONTEXT_PLUGIN_ID,
            SKILLS_ACTIVE_CONTEXT_PROVIDER_ID,
            ContextInjectionPlacement::Trailing,
            &self.config,
        )
    }
}

impl Runner for SkillsActiveContextRunner {
    fn descriptor(&self) -> &RunnerDescriptor {
        &self.descriptor
    }

    #[allow(clippy::result_large_err)]
    fn run_batch(
        &mut self,
        _ctx: RunnerContext,
        batch: WorkBatch,
    ) -> RuntimeResult<CompletionBatch> {
        map_work_batch_entries(&batch, |task| {
            self.run_task(task).map_err(|failure| *failure.0)
        })
    }
}

fn merge_resolved_active_skills(
    input: &Value,
    session_id: &str,
    resolver: Option<&ActiveSkillsResolver>,
) -> Value {
    let Some(resolve_fn) = resolver else {
        return input.clone();
    };
    let resolved = resolve_fn(session_id);
    if resolved.is_empty() {
        return input.clone();
    }
    let mut obj = match input.as_object() {
        Some(map) => map.clone(),
        None => serde_json::Map::new(),
    };
    let mut combined: Vec<Value> = obj
        .get("active_skills")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for name in resolved {
        if !combined
            .iter()
            .filter_map(Value::as_str)
            .any(|existing| existing.eq_ignore_ascii_case(&name))
        {
            combined.push(Value::String(name));
        }
    }
    obj.insert("active_skills".to_owned(), Value::Array(combined));
    Value::Object(obj)
}

fn run_skills_context_task(
    task: &Task,
    plugin_id: &'static str,
    expected_provider_id: &'static str,
    target_placement: ContextInjectionPlacement,
    config: &SkillsContextConfig,
) -> RuntimeResult<RunnerResult> {
    if task.protocol_id != AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL {
        return Err(unsupported_protocol(plugin_id, task));
    }
    let request: ContextProviderRequest = task_payload(plugin_id, task)?;
    if request.provider_id != expected_provider_id {
        return Err(runtime_failure(
            plugin_id,
            &task.task_id,
            AgentError::invalid_input(format!(
                "context provider `{expected_provider_id}` cannot serve `{}`",
                request.provider_id
            )),
        ));
    }

    let registry = config
        .discover(Some(&request.session_id))
        .map_err(|err| {
            runtime_failure(
                plugin_id,
                &task.task_id,
                AgentError::new(err.code(), err.to_string()),
            )
        })?;

    let source_version = request
        .input
        .get("source_version")
        .and_then(Value::as_str)
        .filter(|v| !v.trim().is_empty())
        .unwrap_or("1");
    let filtered = match target_placement {
        ContextInjectionPlacement::Prefix => {
            collect_skills_catalog_item(&registry, config.max_summary_bytes, source_version)
                .into_iter()
                .collect()
        }
        ContextInjectionPlacement::Trailing => {
            let effective_input = merge_resolved_active_skills(
                &request.input,
                &request.session_id,
                config.active_skills_resolver.as_ref(),
            );
            collect_active_skills_items(
                &registry,
                &effective_input,
                config.max_summary_bytes,
                source_version,
            )
        }
    };

    let summary = if filtered.is_empty() {
        if target_placement == ContextInjectionPlacement::Trailing {
            "Active skills: none.".to_owned()
        } else {
            "Skills: none discovered.".to_owned()
        }
    } else {
        filtered
            .iter()
            .map(|item| item.summary.as_str())
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    let estimated_bytes = summary.len() as u64;
    let estimated_tokens = if filtered.is_empty() {
        estimated_bytes.div_ceil(4).max(1)
    } else {
        filtered.iter().map(|item| item.estimated_tokens).sum()
    };
    let required = request
        .input
        .get("required")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let output = ContextProviderResult {
        provider_id: request.provider_id,
        summary,
        details: None,
        estimated_tokens,
        estimated_bytes,
        priority: 0,
        required,
        placement: target_placement,
    };
    let output_value = serde_json::to_value(&output).map_err(|err| {
        runtime_failure(
            plugin_id,
            &task.task_id,
            AgentError::invalid_input(err.to_string()),
        )
    })?;
    let items_value = serde_json::json!({
        "provider_id": expected_provider_id,
        "items": filtered,
    });
    let event_ns = if target_placement == ContextInjectionPlacement::Trailing {
        "lilia.context.skills_active"
    } else {
        "lilia.context.skills"
    };

    let mut result = RunnerResult::completed(task.task_id.clone());
    result.output = Some(output_value.clone());
    result.events.push(DomainEvent {
        event_id: format!("{}:items", task.task_id),
        kind: format!("{event_ns}.items"),
        payload: items_value,
    });
    result.events.push(DomainEvent {
        event_id: format!("{}:result", task.task_id),
        kind: format!("{event_ns}.collected"),
        payload: output_value,
    });
    Ok(result)
}

/// Renders only the static Skills catalog (`Prefix`) without expanding active skill bodies.
pub fn collect_skills_catalog_item(
    registry: &SkillRegistry,
    max_summary_bytes: usize,
    source_version: &str,
) -> Option<ContextItemRef> {
    let catalog = registry.render_catalog_summary(max_summary_bytes);
    if catalog.is_empty() {
        return None;
    }
    Some(build_context_item(
        SKILLS_CONTEXT_PROVIDER_ID,
        "skills:catalog",
        "skills",
        catalog,
        ContextPriority::Normal,
        "skills:catalog",
        source_version,
        ContextInjectionPlacement::Prefix,
    ))
}

/// Renders only turn-active full skill instructions (`Trailing`) from `active_skills` /
/// `slash_command`, leaving the static Prefix catalog untouched.
pub fn collect_active_skills_items(
    registry: &SkillRegistry,
    input: &Value,
    max_summary_bytes: usize,
    source_version: &str,
) -> Vec<ContextItemRef> {
    let mut items = Vec::new();
    let mut active_names: Vec<String> = Vec::new();
    if let Some(arr) = input.get("active_skills").and_then(Value::as_array) {
        for v in arr {
            if let Some(s) = v.as_str() {
                active_names.push(s.to_owned());
            }
        }
    }
    if let Some(slash) = input.get("slash_command").and_then(Value::as_str)
        && let Some(invocation) = registry.resolve_slash_command(slash)
    {
        active_names.push(invocation.skill.name);
    }

    let mut seen = std::collections::BTreeSet::new();
    for name in active_names {
        let key = name.trim().to_ascii_lowercase();
        if !seen.insert(key) {
            continue;
        }
        if let Some(skill) = registry.get(&name) {
            let body = truncate_utf8(&skill.body, max_summary_bytes);
            let scripts_note = if skill.scripts.is_empty() {
                String::new()
            } else {
                format!("\nAvailable scripts: {}", skill.scripts.join(", "))
            };
            let summary = format!(
                "Active skill `{}` ({}):{}\n{}",
                skill.name, skill.description, scripts_note, body
            );
            items.push(build_context_item(
                SKILLS_ACTIVE_CONTEXT_PROVIDER_ID,
                &format!("skills:active:{}", skill.name),
                "skills_active",
                summary,
                ContextPriority::High,
                &skill.path.to_string_lossy(),
                source_version,
                ContextInjectionPlacement::Trailing,
            ));
        }
    }

    items
}

/// Collects deterministic [`ContextItemRef`] items (`skills:catalog` as `Prefix`,
/// `skills:active:*` as `Trailing`).
pub fn collect_skill_context_items(
    registry: &SkillRegistry,
    input: &Value,
    max_summary_bytes: usize,
    source_version: &str,
) -> Vec<ContextItemRef> {
    let mut items = Vec::new();
    if let Some(catalog) = collect_skills_catalog_item(registry, max_summary_bytes, source_version) {
        items.push(catalog);
    }
    items.extend(collect_active_skills_items(
        registry,
        input,
        max_summary_bytes,
        source_version,
    ));
    items
}

#[allow(clippy::too_many_arguments)]
fn build_context_item(
    provider_id: &str,
    item_id: &str,
    category: &str,
    summary: String,
    priority: ContextPriority,
    source_id: &str,
    source_version: &str,
    placement: ContextInjectionPlacement,
) -> ContextItemRef {
    let estimated_bytes = summary.len() as u64;
    let estimated_tokens = estimated_bytes.div_ceil(4).max(1);
    ContextItemRef {
        item_id: item_id.to_owned(),
        category: category.to_owned(),
        summary,
        details: None,
        priority,
        estimated_tokens,
        estimated_bytes,
        provenance: ContextProvenance::new(
            provider_id,
            CONTEXT_SOURCE_PROVIDER,
            source_id,
            source_version,
        ),
        required: false,
        placement,
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_skill_file_does_not_abort_valid_skill_discovery() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        let bad_dir = home.join("skills").join("broken-skill");
        let good_dir = home.join("skills").join("good-skill");
        fs::create_dir_all(&bad_dir).unwrap();
        fs::create_dir_all(&good_dir).unwrap();

        fs::write(
            bad_dir.join(SKILL_FILE_NAME),
            "---\nname: [unterminated\n---\n",
        )
        .unwrap();
        fs::write(
            good_dir.join(SKILL_FILE_NAME),
            "---\nname: good-skill\ndescription: Valid skill\n---\nDo good work.\n",
        )
        .unwrap();

        let reg = SkillRegistry::discover(Some(&home), None)
            .expect("discovery should tolerate bad skill");
        assert_eq!(reg.skills.len(), 1);
        assert_eq!(reg.skills[0].name, "good-skill");
    }

    #[test]
    fn user_claude_skills_are_discovered_with_lowest_precedence_and_watched() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (user, lilia, workspace) = (
            dir.path().join("user"),
            dir.path().join("lilia"),
            dir.path().join("workspace"),
        );
        let write = |root: &Path, name: &str, origin: &str| {
            let skill = root.join("skills").join(name);
            fs::create_dir_all(&skill).unwrap();
            fs::write(
                skill.join(SKILL_FILE_NAME),
                format!("---\nname: {name}\ndescription: {origin}\n---\nBody.\n"),
            )
            .unwrap();
        };
        for name in ["only-user", "in-lilia", "in-workspace"] {
            write(&user.join(".claude"), name, "user");
        }
        write(&lilia, "in-lilia", "lilia");
        write(&workspace.join(".claude"), "in-workspace", "workspace");

        let roots = SkillRoots {
            user_home: Some(&user),
            lilia_home: Some(&lilia),
            workspace_root: Some(&workspace),
        };
        let registry = SkillRegistry::discover_in(&roots).unwrap().registry;
        let origin = |name: &str| registry.get(name).unwrap().description.clone();
        assert_eq!(origin("only-user"), "user");
        assert_eq!(origin("in-lilia"), "lilia");
        assert_eq!(origin("in-workspace"), "workspace");
        assert!(
            SkillRegistry::discover(Some(&lilia), Some(&workspace))
                .unwrap()
                .get("only-user")
                .is_none()
        );

        let (tx, rx) = std::sync::mpsc::channel();
        let _watcher = SkillDirectoryWatcher::watch_roots(&roots, move || {
            let _ = tx.send(());
        })
        .unwrap();
        write(&user.join(".claude"), "added-later", "user");
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .expect("change under the user skills directory is reported");
    }
}
