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

/// Builds the Mutsuki `PluginBuilder` hosting the workspace context provider runner.
pub fn context_plugin(config: WorkspacePluginConfig) -> PluginBuilder {
    PluginBuilder::new(CONTEXT_PLUGIN_ID)
        .protocol::<AgentContextProviderCollectProtocol>()
        .runner(Box::new(WorkspaceContextRunner::new(config)))
}

/// Collects deterministic workspace [`ContextItemRef`] entries (top-level directory listing
/// and `AGENTS.md` excerpt if present) with [`ContextProvenance`].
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
    ));

    let rules_limit = config
        .max_agents_excerpt_bytes
        .min(MAX_INLINE_SUMMARY_BYTES);
    for (rel_path, item_id) in [
        ("AGENTS.md", "workspace:agents_md"),
        ("CLAUDE.md", "workspace:claude_md"),
        (".lilia/rules.md", "workspace:lilia_rules_md"),
    ] {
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
                        ContextPriority::High,
                        rel_path,
                        source_version,
                    ));
                }
            }
            Err(WorkspaceError::NotFound { .. } | WorkspaceError::NotAFile { .. }) => {}
            Err(err) => return Err(err),
        }
    }

    Ok(items)
}

fn build_item(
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
            CONTEXT_PROVIDER_ID,
            CONTEXT_SOURCE_PROVIDER,
            source_id,
            source_version,
        ),
        required: false,
        placement: ContextInjectionPlacement::Prefix,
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

        let summary = items
            .iter()
            .map(|item| item.summary.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let estimated_tokens = items.iter().map(|item| item.estimated_tokens).sum();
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
            placement: ContextInjectionPlacement::Prefix,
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
