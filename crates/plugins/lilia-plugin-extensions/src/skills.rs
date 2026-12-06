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
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::ExtensionsError;

/// Mutsuki context provider ID injecting discovered Skills into Agent context.
pub const SKILLS_CONTEXT_PROVIDER_ID: &str = "lilia.context.skills";
/// Mutsuki plugin ID hosting the skills context provider runner.
pub const SKILLS_CONTEXT_PLUGIN_ID: &str = "lilia.plugin.extensions.skills.context";
/// Mutsuki plugin ID hosting the `skills.load` tool runner.
pub const SKILLS_PLUGIN_ID: &str = "lilia.plugin.skills";
/// Mutsuki runner ID for `skills.load`.
pub const SKILLS_TOOLS_RUNNER_ID: &str = "lilia.plugin.skills.tools.runner";
/// Mutsuki task protocol handled by the skills tool runner.
pub const SKILLS_TOOL_PROTOCOL: &str = "lilia.skills.tool/execute@1";
/// Tool name exposed by `lilia-plugin-extensions` for on-demand skill loading.
pub const SKILL_LOAD_TOOL_NAME: &str = "skills.load";
pub const SKILL_FILE_NAME: &str = "SKILL.md";
pub const DEFAULT_MAX_SKILLS_SUMMARY_BYTES: usize = 16 * 1024;
const MAX_DISCOVERY_DEPTH: usize = 4;

/// Origin scope for a discovered skill.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillScope {
    Global,
    Workspace,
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
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    pub body: String,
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
    /// `<workspace>/.lilia/skills/`, and `<workspace>/.agents/skills/`.
    ///
    /// Workspace skills override global skills with the same `name` (case-insensitive).
    pub fn discover(
        lilia_home: Option<&Path>,
        workspace_root: Option<&Path>,
    ) -> Result<Self, ExtensionsError> {
        let mut by_name: BTreeMap<String, SkillDescriptor> = BTreeMap::new();

        if let Some(home) = lilia_home {
            let global_root = home.join("skills");
            for skill in discover_under_root(&global_root, SkillScope::Global)? {
                by_name.insert(skill.name.to_ascii_lowercase(), skill);
            }
        }
        if let Some(workspace) = workspace_root {
            for rel_dir in [
                workspace.join(".claude").join("skills"),
                workspace.join(".lilia").join("skills"),
                workspace.join(".agents").join("skills"),
            ] {
                for skill in discover_under_root(&rel_dir, SkillScope::Workspace)? {
                    by_name.insert(skill.name.to_ascii_lowercase(), skill);
                }
            }
        }

        let mut skills: Vec<SkillDescriptor> = by_name.into_values().collect();
        skills.sort_by(|a, b| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        });
        Ok(Self { skills })
    }

    pub fn from_skills(mut skills: Vec<SkillDescriptor>) -> Self {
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
        let expanded_prompt = if rest.is_empty() {
            format!(
                "Apply skill `{}` ({}):\n\n{}",
                skill.name, skill.description, skill.body
            )
        } else {
            format!(
                "Apply skill `{}` ({}):\n\n{}\n\n---\nUser request:\n{}",
                skill.name, skill.description, skill.body, rest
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

    Ok(SkillDescriptor {
        name,
        description,
        slash_command,
        scope,
        path: path.to_path_buf(),
        allowed_tools,
        metadata: fields,
        body: body.trim().to_owned(),
    })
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
/// and returns its parsed [`SkillDescriptor`].
pub fn create_global_skill(
    lilia_home: &Path,
    name: &str,
    description: &str,
    body: &str,
) -> Result<SkillDescriptor, ExtensionsError> {
    let safe_name = validate_skill_name(name)?;
    let trimmed_body = body.trim();
    if trimmed_body.is_empty() {
        return Err(ExtensionsError::InvalidSkill {
            path: lilia_home
                .join("skills")
                .join(&safe_name)
                .join(SKILL_FILE_NAME),
            reason: "skill body must not be empty".into(),
        });
    }
    let desc_raw = description.trim();
    let desc = if desc_raw.is_empty() {
        safe_name.as_str()
    } else {
        desc_raw
    };
    let quoted_desc = serde_json::to_string(desc).unwrap_or_else(|_| format!("\"{safe_name}\""));
    let dir = lilia_home.join("skills").join(&safe_name);
    fs::create_dir_all(&dir)?;
    let skill_path = dir.join(SKILL_FILE_NAME);
    let content =
        format!("---\nname: {safe_name}\ndescription: {quoted_desc}\n---\n\n{trimmed_body}\n");
    fs::write(&skill_path, &content)?;
    parse_skill_markdown(&skill_path, &content, SkillScope::Global)
}

/// Deletes `$LILIA_HOME/skills/<name>` if it exists. Returns `true` if a skill directory was removed.
pub fn delete_global_skill(lilia_home: &Path, name: &str) -> Result<bool, ExtensionsError> {
    let safe_name = validate_skill_name(name)?;
    let dir = lilia_home.join("skills").join(&safe_name);
    if !dir.exists() {
        return Ok(false);
    }
    fs::remove_dir_all(&dir)?;
    Ok(true)
}

fn discover_under_root(
    root: &Path,
    scope: SkillScope,
) -> Result<Vec<SkillDescriptor>, ExtensionsError> {
    if !root.exists() || !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut skill_files = Vec::new();
    collect_skill_files(root, 0, &mut skill_files)?;
    skill_files.sort();

    let mut parsed = Vec::with_capacity(skill_files.len());
    for file_path in skill_files {
        let Ok(raw) = fs::read_to_string(&file_path) else {
            continue;
        };
        if let Ok(skill) = parse_skill_markdown(&file_path, &raw, scope) {
            parsed.push(skill);
        }
    }
    Ok(parsed)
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

        if matches!(val, "|" | ">" | "|-" | ">-") {
            let folded = val.starts_with('>');
            let mut block_lines = Vec::new();
            i += 1;
            while i < lines.len() {
                let next_line = lines[i];
                let next_indent = next_line.len() - next_line.trim_start_matches([' ', '\t']).len();
                if next_line.trim().is_empty() {
                    block_lines.push(String::new());
                    i += 1;
                    continue;
                }
                if next_indent <= indent {
                    break;
                }
                block_lines.push(next_line.trim().to_owned());
                i += 1;
            }
            let joined = if folded {
                block_lines.join(" ").trim().to_owned()
            } else {
                block_lines.join("\n").trim().to_owned()
            };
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

fn unquote_yaml_scalar(val: &str) -> String {
    let trimmed = val.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        let inner = &trimmed[1..trimmed.len() - 1];
        inner
            .replace("\\\"", "\"")
            .replace("\\n", "\n")
            .replace("\\\\", "\\")
    } else if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        trimmed[1..trimmed.len() - 1].replace("''", "'")
    } else {
        trimmed.to_owned()
    }
}

/// Configuration for the Mutsuki `lilia.context.skills` context provider plugin.
#[derive(Clone)]
pub struct SkillsContextConfig {
    pub lilia_home: Option<PathBuf>,
    pub workspace_root: Option<PathBuf>,
    pub max_summary_bytes: usize,
    resolver: Option<Arc<dyn WorkspaceResolver>>,
}

impl std::fmt::Debug for SkillsContextConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SkillsContextConfig")
            .field("lilia_home", &self.lilia_home)
            .field("workspace_root", &self.workspace_root)
            .field("max_summary_bytes", &self.max_summary_bytes)
            .field("has_resolver", &self.resolver.is_some())
            .finish()
    }
}

impl SkillsContextConfig {
    pub fn new(lilia_home: Option<PathBuf>, workspace_root: Option<PathBuf>) -> Self {
        Self {
            lilia_home,
            workspace_root,
            max_summary_bytes: DEFAULT_MAX_SKILLS_SUMMARY_BYTES,
            resolver: None,
        }
    }

    pub fn with_resolver(mut self, resolver: Arc<dyn WorkspaceResolver>) -> Self {
        self.resolver = Some(resolver);
        self
    }

    pub fn with_max_summary_bytes(mut self, max_summary_bytes: usize) -> Self {
        self.max_summary_bytes = max_summary_bytes;
        self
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

/// Builds the Mutsuki `PluginBuilder` hosting the `lilia.context.skills` context provider runner.
pub fn skills_context_plugin(config: SkillsContextConfig) -> PluginBuilder {
    PluginBuilder::new(SKILLS_CONTEXT_PLUGIN_ID)
        .protocol::<AgentContextProviderCollectProtocol>()
        .runner(Box::new(SkillsContextRunner::new(config)))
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
        let workspace_root = self
            .config
            .resolve_workspace_root(request.session_id.as_deref());
        let registry =
            SkillRegistry::discover(self.config.lilia_home.as_deref(), workspace_root.as_deref())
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
        let output = json!({
            "name": skill.name,
            "description": skill.description,
            "slash_command": skill.slash_command,
            "scope": skill.scope,
            "path": skill.path.to_string_lossy(),
            "allowed_tools": skill.allowed_tools,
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

/// Mutsuki [`Runner`] handling `AgentContextProviderCollectProtocol` for `lilia.context.skills`.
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
        if task.protocol_id != AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL {
            return Err(unsupported_protocol(SKILLS_CONTEXT_PLUGIN_ID, task));
        }
        let request: ContextProviderRequest = task_payload(SKILLS_CONTEXT_PLUGIN_ID, task)?;
        if request.provider_id != SKILLS_CONTEXT_PROVIDER_ID {
            return Err(runtime_failure(
                SKILLS_CONTEXT_PLUGIN_ID,
                &task.task_id,
                AgentError::invalid_input(format!(
                    "context provider `{SKILLS_CONTEXT_PROVIDER_ID}` cannot serve `{}`",
                    request.provider_id
                )),
            ));
        }

        let workspace_root = self
            .config
            .resolve_workspace_root(Some(&request.session_id));
        let registry =
            SkillRegistry::discover(self.config.lilia_home.as_deref(), workspace_root.as_deref())
                .map_err(|err| {
                runtime_failure(
                    SKILLS_CONTEXT_PLUGIN_ID,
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
        let items = collect_skill_context_items(
            &registry,
            &request.input,
            self.config.max_summary_bytes,
            source_version,
        );

        let summary = if items.is_empty() {
            "Skills: none discovered.".to_owned()
        } else {
            items
                .iter()
                .map(|item| item.summary.as_str())
                .collect::<Vec<_>>()
                .join("\n\n")
        };
        let estimated_bytes = summary.len() as u64;
        let estimated_tokens = if items.is_empty() {
            estimated_bytes.div_ceil(4).max(1)
        } else {
            items.iter().map(|item| item.estimated_tokens).sum()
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
            placement: ContextInjectionPlacement::Prefix,
        };
        let output_value = serde_json::to_value(&output).map_err(|err| {
            runtime_failure(
                SKILLS_CONTEXT_PLUGIN_ID,
                &task.task_id,
                AgentError::invalid_input(err.to_string()),
            )
        })?;
        let items_value = serde_json::json!({
            "provider_id": SKILLS_CONTEXT_PROVIDER_ID,
            "items": items,
        });

        let mut result = RunnerResult::completed(task.task_id.clone());
        result.output = Some(output_value.clone());
        result.events.push(DomainEvent {
            event_id: format!("{}:items", task.task_id),
            kind: "lilia.context.skills.items".into(),
            payload: items_value,
        });
        result.events.push(DomainEvent {
            event_id: format!("{}:result", task.task_id),
            kind: "lilia.context.skills.collected".into(),
            payload: output_value,
        });
        Ok(result)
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

/// Collects deterministic [`ContextItemRef`] items for `lilia.context.skills`.
pub fn collect_skill_context_items(
    registry: &SkillRegistry,
    input: &Value,
    max_summary_bytes: usize,
    source_version: &str,
) -> Vec<ContextItemRef> {
    let mut items = Vec::new();
    let catalog = registry.render_catalog_summary(max_summary_bytes);
    if !catalog.is_empty() {
        items.push(build_context_item(
            "skills:catalog",
            "skills",
            catalog,
            ContextPriority::Normal,
            "skills:catalog",
            source_version,
        ));
    }

    // Inject full body for explicitly requested active_skills or slash_command.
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
            let summary = format!(
                "Active skill `{}` ({}):\n{}",
                skill.name, skill.description, body
            );
            items.push(build_context_item(
                &format!("skills:active:{}", skill.name),
                "skills_active",
                summary,
                ContextPriority::High,
                &skill.path.to_string_lossy(),
                source_version,
            ));
        }
    }

    items
}

fn build_context_item(
    item_id: &str,
    category: &str,
    summary: String,
    priority: ContextPriority,
    source_id: &str,
    source_version: &str,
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
            SKILLS_CONTEXT_PROVIDER_ID,
            CONTEXT_SOURCE_PROVIDER,
            source_id,
            source_version,
        ),
        required: false,
        placement: ContextInjectionPlacement::Prefix,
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
}
