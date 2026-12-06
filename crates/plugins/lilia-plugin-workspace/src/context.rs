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
use crate::sandbox::{
    StaticWorkspaceResolver, WorkspaceEntryKind, WorkspaceError, WorkspaceResolver,
    WorkspaceSandbox,
};

/// Mutsuki context provider ID for workspace metadata and rules.
pub const CONTEXT_PROVIDER_ID: &str = "lilia.context.workspace";
/// Mutsuki plugin ID hosting the workspace context provider runner.
pub const CONTEXT_PLUGIN_ID: &str = "lilia.plugin.workspace.context";

const MAX_INLINE_SUMMARY_BYTES: usize = 32 * 1024;
const MAX_RULE_DIR_FILES: usize = 32;
const MAX_RULE_DIR_DEPTH: usize = 4;
const MAX_SCOPED_RULE_FILES: usize = 16;
const MAX_SCOPED_RULE_BYTES: usize = 1024;

/// Builds the Mutsuki `PluginBuilder` hosting the workspace context provider runner.
pub fn context_plugin(config: WorkspacePluginConfig) -> PluginBuilder {
    PluginBuilder::new(CONTEXT_PLUGIN_ID)
        .protocol::<AgentContextProviderCollectProtocol>()
        .runner(Box::new(WorkspaceContextRunner::new(config)))
}

/// Collects deterministic workspace [`ContextItemRef`] entries (top-level directory listing
/// as `Trailing` so file churn does not bust KV prefix caches, plus static global/project/scoped
/// rules as `Prefix`) with [`ContextProvenance`].
pub fn collect_context_items(
    sandbox: &WorkspaceSandbox,
    config: &WorkspacePluginConfig,
    source_version: &str,
) -> Result<Vec<ContextItemRef>, WorkspaceError> {
    let mut items = Vec::new();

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
    items.push(build_item(
        "workspace:tree",
        "workspace",
        tree_summary,
        ContextPriority::Normal,
        "workspace:tree",
        source_version,
        ContextInjectionPlacement::Trailing,
    ));

    let rules_limit = config
        .max_agents_excerpt_bytes
        .min(MAX_INLINE_SUMMARY_BYTES);

    // 1. Global `$LILIA_HOME/rules.md` (if present).
    if let Some(lilia_home) = resolve_lilia_home(config) {
        let global_rules = lilia_home.join("rules.md");
        if let Some((trimmed, truncated)) = read_external_rule_bounded(&global_rules, rules_limit)? {
            let summary = if truncated {
                format!("$LILIA_HOME/rules.md excerpt (truncated):\n{trimmed}")
            } else {
                format!("$LILIA_HOME/rules.md excerpt:\n{trimmed}")
            };
            items.push(build_item(
                "workspace:global_rules_md",
                "workspace_rules",
                summary,
                ContextPriority::High,
                "$LILIA_HOME/rules.md",
                source_version,
                ContextInjectionPlacement::Prefix,
            ));
        }
    }

    // 2. Root static rules files.
    for (rel_path, item_id) in [
        ("AGENTS.md", "workspace:agents_md"),
        ("CLAUDE.md", "workspace:claude_md"),
        (".lilia/rules.md", "workspace:lilia_rules_md"),
    ] {
        push_sandbox_rule_item(
            sandbox,
            rel_path,
            item_id,
            ContextPriority::High,
            rules_limit,
            source_version,
            &mut items,
        )?;
    }

    // 3. Modular workspace rule directories: `.claude/rules/*.md` and `.lilia/rules/*.md`.
    for (dir_rel, prefix) in [
        (".claude/rules", "workspace:claude_rules:"),
        (".lilia/rules", "workspace:lilia_rules:"),
    ] {
        let md_files = collect_markdown_rules_in_dir(sandbox, dir_rel, MAX_RULE_DIR_FILES)?;
        for rel_path in md_files {
            let item_id = format!("{prefix}{rel_path}");
            push_sandbox_rule_item(
                sandbox,
                &rel_path,
                &item_id,
                ContextPriority::High,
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
        let file_name = abs_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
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
                    items.push(build_item(
                        &format!("workspace:scoped_rules:{rel_path}"),
                        "workspace_rules",
                        summary,
                        ContextPriority::Normal,
                        &rel_path,
                        source_version,
                        ContextInjectionPlacement::Prefix,
                    ));
                    scoped_count += 1;
                }
            }
            Err(WorkspaceError::NotFound { .. } | WorkspaceError::NotAFile { .. }) => {}
            Err(err) => return Err(err),
        }
    }

    Ok(items)
}

fn push_sandbox_rule_item(
    sandbox: &WorkspaceSandbox,
    rel_path: &str,
    item_id: &str,
    priority: ContextPriority,
    rules_limit: usize,
    source_version: &str,
    items: &mut Vec<ContextItemRef>,
) -> Result<(), WorkspaceError> {
    match sandbox.read_text_bounded(rel_path, Some(rules_limit)) {
        Ok(read) => {
            let trimmed = read.content.trim();
            if !trimmed.is_empty() {
                let summary = if read.truncated {
                    format!("{rel_path} excerpt (truncated):\n{trimmed}")
                } else {
                    format!("{rel_path} excerpt:\n{trimmed}")
                };
                items.push(build_item(
                    item_id,
                    "workspace_rules",
                    summary,
                    priority,
                    rel_path,
                    source_version,
                    ContextInjectionPlacement::Prefix,
                ));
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

fn build_item(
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
            CONTEXT_PROVIDER_ID,
            CONTEXT_SOURCE_PROVIDER,
            source_id,
            source_version,
        ),
        required: false,
        placement,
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
        if task.protocol_id != AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL {
            return Err(unsupported_protocol(CONTEXT_PLUGIN_ID, task));
        }
        let request: ContextProviderRequest = task_payload(CONTEXT_PLUGIN_ID, task)?;
        if request.provider_id != CONTEXT_PROVIDER_ID {
            return Err(runtime_failure(
                CONTEXT_PLUGIN_ID,
                &task.task_id,
                AgentError::invalid_input(format!(
                    "context provider `{CONTEXT_PROVIDER_ID}` cannot serve `{}`",
                    request.provider_id
                )),
            ));
        }

        let sandbox = match self.resolver.resolve_workspace(Some(&request.session_id)) {
            Ok(sandbox) => sandbox,
            Err(WorkspaceError::Unbound) => {
                let summary = String::from("No workspace directory is bound to this task.");
                let output = ContextProviderResult {
                    provider_id: request.provider_id,
                    estimated_tokens: 10,
                    estimated_bytes: summary.len() as u64,
                    summary,
                    details: None,
                    priority: 0,
                    required: false,
                    placement: ContextInjectionPlacement::Prefix,
                };
                let output_value = serde_json::to_value(&output).map_err(|err| {
                    runtime_failure(
                        CONTEXT_PLUGIN_ID,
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
                    CONTEXT_PLUGIN_ID,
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
        let items =
            collect_context_items(&sandbox, &self.config, source_version).map_err(|err| {
                runtime_failure(
                    CONTEXT_PLUGIN_ID,
                    &task.task_id,
                    AgentError::new(err.code(), err.to_string()),
                )
            })?;

        let prefix_items: Vec<&ContextItemRef> = items
            .iter()
            .filter(|item| item.placement == ContextInjectionPlacement::Prefix)
            .collect();
        let trailing_items: Vec<&ContextItemRef> = items
            .iter()
            .filter(|item| item.placement == ContextInjectionPlacement::Trailing)
            .collect();
        let combined: Vec<&ContextItemRef> = prefix_items
            .iter()
            .chain(trailing_items.iter())
            .copied()
            .collect();
        let summary = combined
            .iter()
            .map(|item| item.summary.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let estimated_tokens = combined.iter().map(|item| item.estimated_tokens).sum();
        let placement = if prefix_items.is_empty() {
            ContextInjectionPlacement::Trailing
        } else {
            ContextInjectionPlacement::Prefix
        };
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
            placement,
        };
        let output_value = serde_json::to_value(&output).map_err(|err| {
            runtime_failure(
                CONTEXT_PLUGIN_ID,
                &task.task_id,
                AgentError::invalid_input(err.to_string()),
            )
        })?;
        let items_value = serde_json::json!({
            "provider_id": CONTEXT_PROVIDER_ID,
            "items": items,
        });

        let mut result = RunnerResult::completed(task.task_id.clone());
        result.output = Some(output_value.clone());
        result.events.push(DomainEvent {
            event_id: format!("{}:items", task.task_id),
            kind: "lilia.context.workspace.items".into(),
            payload: items_value,
        });
        result.events.push(DomainEvent {
            event_id: format!("{}:result", task.task_id),
            kind: "lilia.context.workspace.collected".into(),
            payload: output_value,
        });
        Ok(result)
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
