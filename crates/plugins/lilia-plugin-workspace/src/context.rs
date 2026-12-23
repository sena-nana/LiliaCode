use mutsuki_agent_contracts::{
    AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL, AgentError, CONTEXT_SOURCE_PROVIDER,
    ContextInjectionPlacement, ContextItemRef, ContextPriority, ContextProvenance,
    ContextProviderRequest, ContextProviderResult,
};
use mutsuki_agent_sdk::{
    AgentContextProviderCollectProtocol, orchestration_runner, runtime_failure, task_payload,
    unsupported_protocol,
};
use mutsuki_runtime_contracts::{
    CompletionBatch, DomainEvent, RunnerContext, RunnerDescriptor, RunnerResult, Task, WorkBatch,
};
use mutsuki_runtime_sdk::{PluginBuilder, Runner, RuntimeResult, map_work_batch_entries};
use serde_json::Value;

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::WorkspacePluginConfig;
use crate::rule_imports::RuleImporter;
use crate::sandbox::{
    StaticWorkspaceResolver, WorkspaceEntryKind, WorkspaceError, WorkspaceResolver,
    WorkspaceSandbox,
};

/// Mutsuki context provider ID for static workspace metadata and rules.
pub const CONTEXT_PROVIDER_ID: &str = "lilia.context.workspace";
/// Mutsuki plugin ID hosting the static workspace rules context provider runner.
pub const CONTEXT_PLUGIN_ID: &str = "lilia.plugin.workspace.context";
/// Mutsuki context provider ID for volatile workspace top-level directory tree (`Trailing`).
pub const TREE_CONTEXT_PROVIDER_ID: &str = "lilia.context.workspace_tree";
/// Mutsuki plugin ID hosting the trailing workspace directory tree provider runner.
pub const TREE_CONTEXT_PLUGIN_ID: &str = "lilia.plugin.workspace.tree_context";

const MAX_INLINE_SUMMARY_BYTES: usize = 32 * 1024;
const MAX_RULE_DIR_FILES: usize = 32;
const MAX_RULE_DIR_DEPTH: usize = 4;
const MAX_SCOPED_RULE_FILES: usize = 16;
const MAX_SCOPED_RULE_BYTES: usize = 1024;

/// Builds the Mutsuki `PluginBuilder` hosting the static workspace rules context provider runner.
pub fn context_plugin(config: WorkspacePluginConfig) -> PluginBuilder {
    PluginBuilder::new(CONTEXT_PLUGIN_ID)
        .protocol::<AgentContextProviderCollectProtocol>()
        .runner(Box::new(WorkspaceContextRunner::new(config)))
}

/// Builds the Mutsuki `PluginBuilder` hosting the trailing workspace directory tree runner.
pub fn tree_context_plugin(config: WorkspacePluginConfig) -> PluginBuilder {
    PluginBuilder::new(TREE_CONTEXT_PLUGIN_ID)
        .protocol::<AgentContextProviderCollectProtocol>()
        .runner(Box::new(WorkspaceTreeContextRunner::new(config)))
}

/// Collects deterministic workspace [`ContextItemRef`] entries (top-level directory listing
/// as `Trailing` so file churn does not bust KV prefix caches, plus static global/project/scoped
/// rules as `Prefix`) with [`ContextProvenance`].
pub fn collect_context_items(
    sandbox: &WorkspaceSandbox,
    config: &WorkspacePluginConfig,
    source_version: &str,
) -> Result<Vec<ContextItemRef>, WorkspaceError> {
    let mut items = vec![collect_tree_context_item(sandbox, config, source_version)?];
    items.extend(collect_static_rules_context_items(
        sandbox,
        config,
        source_version,
    )?);
    Ok(items)
}

/// Collects only the volatile top-level workspace directory listing (`Trailing`), avoiding
/// recursive repository scans or static rule file reads.
pub fn collect_tree_context_item(
    sandbox: &WorkspaceSandbox,
    config: &WorkspacePluginConfig,
    source_version: &str,
) -> Result<ContextItemRef, WorkspaceError> {
    let listed = sandbox.list_dir(".", config.max_context_entries)?;
    let tree_summary = if listed.entries.is_empty() {
        "Workspace top-level directory is empty.".to_owned()
    } else {
        let mut lines = Vec::with_capacity(listed.entries.len() + 2);
        lines.push("Workspace top-level entries:".to_owned());
        for entry in &listed.entries {
            let suffix = match entry.kind {
                WorkspaceEntryKind::Dir => "/",
                WorkspaceEntryKind::File => "",
                WorkspaceEntryKind::Symlink => " (symlink)",
            };
            lines.push(format!("- {}{}", entry.name, suffix));
        }
        if listed.truncated {
            lines.push(format!(
                "... (showing first {} entries)",
                listed.entries.len()
            ));
        }
        lines.join("\n")
    };
    Ok(build_item(ContextItemSpec {
        provider_id: TREE_CONTEXT_PROVIDER_ID,
        item_id: "workspace:tree",
        category: "workspace",
        summary: tree_summary,
        priority: ContextPriority::Normal,
        source_id: "workspace:tree",
        source_version,
        placement: ContextInjectionPlacement::Trailing,
    }))
}

/// Collects only static rule files as `Prefix`, from lowest to highest precedence:
/// `~/.claude/CLAUDE.md`, `$LILIA_HOME/rules.md`, root `AGENTS.md` / `CLAUDE.md` / `CLAUDE.local.md`
/// / `.lilia/rules.md`, modular rule directories, and scoped `AGENTS.md` / `CLAUDE.md`.
pub fn collect_static_rules_context_items(
    sandbox: &WorkspaceSandbox,
    config: &WorkspacePluginConfig,
    source_version: &str,
) -> Result<Vec<ContextItemRef>, WorkspaceError> {
    let mut items = Vec::new();
    let rules_limit = config
        .max_agents_excerpt_bytes
        .min(MAX_INLINE_SUMMARY_BYTES);

    if let Some(item) = collect_user_claude_item(config, rules_limit, source_version)? {
        items.push(item);
    }

    // 1. Global `$LILIA_HOME/rules.md` (if present).
    if let Some(lilia_home) = resolve_lilia_home(config) {
        let global_rules = lilia_home.join("rules.md");
        if let Some((trimmed, truncated)) = read_external_rule_bounded(&global_rules, rules_limit)?
        {
            let summary = if truncated {
                format!("$LILIA_HOME/rules.md excerpt (truncated):\n{trimmed}")
            } else {
                format!("$LILIA_HOME/rules.md excerpt:\n{trimmed}")
            };
            items.push(build_item(ContextItemSpec {
                provider_id: CONTEXT_PROVIDER_ID,
                item_id: "workspace:global_rules_md",
                category: "workspace_rules",
                summary,
                priority: ContextPriority::High,
                source_id: "$LILIA_HOME/rules.md",
                source_version,
                placement: ContextInjectionPlacement::Prefix,
            }));
        }
    }

    // 2. Root static rules files.
    let root_files = [
        ("AGENTS.md", "workspace:agents_md"),
        ("CLAUDE.md", "workspace:claude_md"),
        ("CLAUDE.local.md", "workspace:claude_local_md"),
        (".lilia/rules.md", "workspace:lilia_rules_md"),
    ];
    let mut rule_dirs = Vec::new();
    for (dir_rel, prefix) in [
        (".claude/rules", "workspace:claude_rules:"),
        (".lilia/rules", "workspace:lilia_rules:"),
    ] {
        let files = collect_markdown_rules_in_dir(sandbox, dir_rel, MAX_RULE_DIR_FILES)?;
        rule_dirs.push((prefix, files));
    }
    let mut importer = RuleImporter::new(sandbox, config.user_home.as_deref());
    let directory_files = rule_dirs.iter().flat_map(|(_, files)| files);
    for path in root_files
        .iter()
        .map(|(path, _)| *path)
        .chain(directory_files.map(String::as_str))
    {
        importer.mark_loaded(path);
    }
    for (rel_path, item_id) in root_files {
        push_sandbox_rule_item(
            sandbox,
            rel_path,
            item_id,
            (rel_path != ".lilia/rules.md").then_some(&mut importer),
            rules_limit,
            source_version,
            &mut items,
        )?;
    }

    // 3. Modular workspace rule directories: `.claude/rules/*.md` and `.lilia/rules/*.md`.
    for (prefix, md_files) in rule_dirs {
        for rel_path in md_files {
            let item_id = format!("{prefix}{rel_path}");
            push_sandbox_rule_item(
                sandbox,
                &rel_path,
                &item_id,
                None,
                rules_limit,
                source_version,
                &mut items,
            )?;
        }
    }

    // 4. Scoped subdirectory `AGENTS.md` / `CLAUDE.md` hints.
    let scoped_limit = rules_limit.min(MAX_SCOPED_RULE_BYTES);
    let mut scoped_count = 0usize;
    for abs_path in sandbox.collect_workspace_files()? {
        let rel_path = sandbox.relative_path(&abs_path)?;
        if !rel_path.contains('/') {
            continue;
        }
        let file_name = abs_path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if file_name != "AGENTS.md" && file_name != "CLAUDE.md" {
            continue;
        }
        if scoped_count >= MAX_SCOPED_RULE_FILES {
            break;
        }
        match sandbox.read_text_bounded(&rel_path, Some(scoped_limit)) {
            Ok(read) => {
                let trimmed = read.content.trim();
                if !trimmed.is_empty() {
                    let summary = if read.truncated {
                        format!("Scoped rules hint (`{rel_path}`, truncated):\n{trimmed}")
                    } else {
                        format!("Scoped rules hint (`{rel_path}`):\n{trimmed}")
                    };
                    let scoped_id = format!("workspace:scoped_rules:{rel_path}");
                    items.push(build_item(ContextItemSpec {
                        provider_id: CONTEXT_PROVIDER_ID,
                        item_id: &scoped_id,
                        category: "workspace_rules",
                        summary,
                        priority: ContextPriority::Normal,
                        source_id: &rel_path,
                        source_version,
                        placement: ContextInjectionPlacement::Prefix,
                    }));
                    scoped_count += 1;
                }
            }
            Err(WorkspaceError::NotFound { .. } | WorkspaceError::NotAFile { .. }) => {}
            Err(err) => return Err(err),
        }
    }

    Ok(items)
}

/// Reads `<user_home>/.claude/CLAUDE.md`; its imports may reach anywhere inside the user profile.
fn collect_user_claude_item(
    config: &WorkspacePluginConfig,
    rules_limit: usize,
    source_version: &str,
) -> Result<Option<ContextItemRef>, WorkspaceError> {
    let Some(user_home) = config.user_home.as_deref() else {
        return Ok(None);
    };
    let path = user_home.join(".claude").join("CLAUDE.md");
    let Some((content, truncated)) = read_external_rule_bounded(&path, rules_limit)? else {
        return Ok(None);
    };
    let imports = WorkspaceSandbox::new(user_home)
        .map(|sandbox| {
            let mut importer = RuleImporter::new(&sandbox, Some(user_home));
            importer.mark_loaded(".claude/CLAUDE.md");
            importer.render_imports(Path::new(".claude"), &content, rules_limit)
        })
        .unwrap_or_default();
    let note = if truncated { " (truncated)" } else { "" };
    Ok(Some(build_item(ContextItemSpec {
        provider_id: CONTEXT_PROVIDER_ID,
        item_id: "workspace:user_claude_md",
        category: "workspace_rules",
        summary: format!("~/.claude/CLAUDE.md excerpt{note}:\n{content}{imports}"),
        priority: ContextPriority::Normal,
        source_id: "~/.claude/CLAUDE.md",
        source_version,
        placement: ContextInjectionPlacement::Prefix,
    })))
}

fn push_sandbox_rule_item(
    sandbox: &WorkspaceSandbox,
    rel_path: &str,
    item_id: &str,
    importer: Option<&mut RuleImporter<'_>>,
    rules_limit: usize,
    source_version: &str,
    items: &mut Vec<ContextItemRef>,
) -> Result<(), WorkspaceError> {
    match sandbox.read_text_bounded(rel_path, Some(rules_limit)) {
        Ok(read) => {
            let trimmed = read.content.trim();
            if !trimmed.is_empty() {
                let imports = importer.map_or_else(String::new, |importer| {
                    importer.render_imports(Path::new(""), trimmed, rules_limit)
                });
                let note = if read.truncated { " (truncated)" } else { "" };
                items.push(build_item(ContextItemSpec {
                    provider_id: CONTEXT_PROVIDER_ID,
                    item_id,
                    category: "workspace_rules",
                    summary: format!("{rel_path} excerpt{note}:\n{trimmed}{imports}"),
                    priority: ContextPriority::High,
                    source_id: rel_path,
                    source_version,
                    placement: ContextInjectionPlacement::Prefix,
                }));
            }
            Ok(())
        }
        Err(WorkspaceError::NotFound { .. } | WorkspaceError::NotAFile { .. }) => Ok(()),
        Err(err) => Err(err),
    }
}

fn collect_markdown_rules_in_dir(
    sandbox: &WorkspaceSandbox,
    dir_rel: &str,
    max_files: usize,
) -> Result<Vec<String>, WorkspaceError> {
    let mut collected = Vec::new();
    collect_markdown_rules_recursive(sandbox, dir_rel, 0, max_files, &mut collected)?;
    collected.sort();
    Ok(collected)
}

fn collect_markdown_rules_recursive(
    sandbox: &WorkspaceSandbox,
    dir_rel: &str,
    depth: usize,
    max_files: usize,
    collected: &mut Vec<String>,
) -> Result<(), WorkspaceError> {
    if depth >= MAX_RULE_DIR_DEPTH || collected.len() >= max_files {
        return Ok(());
    }
    let listed = match sandbox.list_dir(dir_rel, max_files.saturating_mul(4).max(16)) {
        Ok(res) => res,
        Err(
            WorkspaceError::NotFound { .. }
            | WorkspaceError::NotADirectory { .. }
            | WorkspaceError::PathEscape { .. },
        ) => return Ok(()),
        Err(err) => return Err(err),
    };
    for entry in listed.entries {
        if collected.len() >= max_files {
            break;
        }
        match entry.kind {
            WorkspaceEntryKind::File => {
                if Path::new(&entry.name)
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                {
                    collected.push(entry.path);
                }
            }
            WorkspaceEntryKind::Dir => {
                collect_markdown_rules_recursive(
                    sandbox,
                    &entry.path,
                    depth + 1,
                    max_files,
                    collected,
                )?;
            }
            WorkspaceEntryKind::Symlink => {}
        }
    }
    Ok(())
}

fn resolve_lilia_home(config: &WorkspacePluginConfig) -> Option<PathBuf> {
    if let Some(home) = &config.lilia_home {
        return Some(home.clone());
    }
    if let Some(env_home) = std::env::var_os("LILIA_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(env_home));
    }
    let user_home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))?;
    Some(PathBuf::from(user_home).join(".lilia"))
}

fn read_external_rule_bounded(
    path: &Path,
    limit: usize,
) -> Result<Option<(String, bool)>, WorkspaceError> {
    let Ok(meta) = std::fs::metadata(path) else {
        return Ok(None);
    };
    if !meta.is_file() || limit == 0 {
        return Ok(None);
    }
    let file = File::open(path)?;
    let mut bytes = Vec::with_capacity(limit.min(8192));
    file.take((limit as u64).saturating_add(1))
        .read_to_end(&mut bytes)?;
    let truncated = bytes.len() > limit;
    if truncated {
        bytes.truncate(limit);
        if let Err(err) = std::str::from_utf8(&bytes) {
            bytes.truncate(err.valid_up_to());
        }
    }
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok(None);
    };
    let trimmed = text.trim().to_owned();
    if trimmed.is_empty() {
        return Ok(None);
    }
    Ok(Some((trimmed, truncated)))
}

struct ContextItemSpec<'a> {
    provider_id: &'a str,
    item_id: &'a str,
    category: &'a str,
    summary: String,
    priority: ContextPriority,
    source_id: &'a str,
    source_version: &'a str,
    placement: ContextInjectionPlacement,
}

fn build_item(spec: ContextItemSpec<'_>) -> ContextItemRef {
    let estimated_bytes = spec.summary.len() as u64;
    let estimated_tokens = estimated_bytes.div_ceil(4).max(1);
    ContextItemRef {
        item_id: spec.item_id.to_owned(),
        category: spec.category.to_owned(),
        summary: spec.summary,
        details: None,
        priority: spec.priority,
        estimated_tokens,
        estimated_bytes,
        provenance: ContextProvenance::new(
            spec.provider_id,
            CONTEXT_SOURCE_PROVIDER,
            spec.source_id,
            spec.source_version,
        ),
        required: false,
        placement: spec.placement,
    }
}

/// Mutsuki [`Runner`] handling `AgentContextProviderCollectProtocol` for [`CONTEXT_PROVIDER_ID`].
pub struct WorkspaceContextRunner {
    descriptor: RunnerDescriptor,
    config: WorkspacePluginConfig,
    resolver: Arc<dyn WorkspaceResolver>,
}

impl WorkspaceContextRunner {
    /// Creates a workspace context runner bound to `config.workspace_root` or `config.resolver()`.
    pub fn new(config: WorkspacePluginConfig) -> Self {
        let resolver = config.resolver();
        Self::from_parts(config, resolver)
    }

    /// Creates a workspace context runner using an existing [`WorkspaceSandbox`].
    pub fn with_sandbox(sandbox: WorkspaceSandbox, config: WorkspacePluginConfig) -> Self {
        let resolver = Arc::new(StaticWorkspaceResolver::new(
            sandbox.root(),
            sandbox.max_read_bytes(),
        ));
        Self::from_parts(config, resolver)
    }

    fn from_parts(config: WorkspacePluginConfig, resolver: Arc<dyn WorkspaceResolver>) -> Self {
        // Runner ID matches CONTEXT_PROVIDER_ID so ContextBuilder targets it via runner_hint.
        let descriptor = orchestration_runner(CONTEXT_PROVIDER_ID, CONTEXT_PLUGIN_ID)
            .accepts::<AgentContextProviderCollectProtocol>()
            .build();
        Self {
            descriptor,
            config,
            resolver,
        }
    }

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        run_workspace_context_task(
            task,
            CONTEXT_PLUGIN_ID,
            CONTEXT_PROVIDER_ID,
            ContextInjectionPlacement::Prefix,
            &self.config,
            self.resolver.as_ref(),
        )
    }
}

impl Runner for WorkspaceContextRunner {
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

/// Mutsuki [`Runner`] handling `AgentContextProviderCollectProtocol` for [`TREE_CONTEXT_PROVIDER_ID`].
pub struct WorkspaceTreeContextRunner {
    descriptor: RunnerDescriptor,
    config: WorkspacePluginConfig,
    resolver: Arc<dyn WorkspaceResolver>,
}

impl WorkspaceTreeContextRunner {
    pub fn new(config: WorkspacePluginConfig) -> Self {
        let resolver = config.resolver();
        let descriptor = orchestration_runner(TREE_CONTEXT_PROVIDER_ID, TREE_CONTEXT_PLUGIN_ID)
            .accepts::<AgentContextProviderCollectProtocol>()
            .build();
        Self {
            descriptor,
            config,
            resolver,
        }
    }

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        run_workspace_context_task(
            task,
            TREE_CONTEXT_PLUGIN_ID,
            TREE_CONTEXT_PROVIDER_ID,
            ContextInjectionPlacement::Trailing,
            &self.config,
            self.resolver.as_ref(),
        )
    }
}

impl Runner for WorkspaceTreeContextRunner {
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

fn run_workspace_context_task(
    task: &Task,
    plugin_id: &'static str,
    expected_provider_id: &str,
    target_placement: ContextInjectionPlacement,
    config: &WorkspacePluginConfig,
    resolver: &dyn WorkspaceResolver,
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

    let sandbox = match resolver.resolve_workspace(Some(&request.session_id)) {
        Ok(sandbox) => sandbox,
        Err(WorkspaceError::Unbound) => {
            let summary = if target_placement == ContextInjectionPlacement::Trailing {
                String::from("No workspace directory is bound to this task.")
            } else {
                String::from("Workspace rules: no workspace directory is bound to this session.")
            };
            let output = ContextProviderResult {
                provider_id: request.provider_id,
                estimated_tokens: (summary.len() as u64).div_ceil(4).max(1),
                estimated_bytes: summary.len() as u64,
                summary,
                details: None,
                priority: 0,
                required: false,
                placement: target_placement,
            };
            let output_value = serde_json::to_value(&output).map_err(|err| {
                runtime_failure(
                    plugin_id,
                    &task.task_id,
                    AgentError::invalid_input(err.to_string()),
                )
            })?;
            let mut result = RunnerResult::completed(task.task_id.clone());
            result.output = Some(output_value);
            return Ok(result);
        }
        Err(err) => {
            return Err(runtime_failure(
                plugin_id,
                &task.task_id,
                AgentError::provider_unavailable(err.to_string()),
            ));
        }
    };

    let source_version = request
        .input
        .get("source_version")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("1");
    let filtered = match target_placement {
        ContextInjectionPlacement::Trailing => {
            vec![
                collect_tree_context_item(&sandbox, config, source_version).map_err(|err| {
                    runtime_failure(
                        plugin_id,
                        &task.task_id,
                        AgentError::new(err.code(), err.to_string()),
                    )
                })?,
            ]
        }
        ContextInjectionPlacement::Prefix => {
            collect_static_rules_context_items(&sandbox, config, source_version).map_err(|err| {
                runtime_failure(
                    plugin_id,
                    &task.task_id,
                    AgentError::new(err.code(), err.to_string()),
                )
            })?
        }
    };
    let mut summary = filtered
        .iter()
        .map(|item| item.summary.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut estimated_tokens: u64 = filtered.iter().map(|item| item.estimated_tokens).sum();
    if summary.trim().is_empty() && target_placement == ContextInjectionPlacement::Prefix {
        summary = format!("Workspace root: {}", sandbox.root().display());
        estimated_tokens = (summary.len() as u64).div_ceil(4).max(1);
    }
    let estimated_bytes = summary.len() as u64;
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

    let mut result = RunnerResult::completed(task.task_id.clone());
    result.output = Some(output_value.clone());
    let event_ns = if target_placement == ContextInjectionPlacement::Trailing {
        "lilia.context.workspace_tree"
    } else {
        "lilia.context.workspace"
    };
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
