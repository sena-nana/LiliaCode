use std::fs::{self, File};
use std::io::Read;
use std::sync::Arc;

use lilia_plugin_workspace::{
    StaticWorkspaceResolver, WorkspaceError, WorkspaceResolver, WorkspaceSandbox, hold_file_changes,
};
use mutsuki_agent_contracts::{
    AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL, AgentError, AgentPermissionMode, AgentResult,
    AgentToolDescriptor, AgentToolExecuteRequest, CONTEXT_SOURCE_PROVIDER,
    ContextInjectionPlacement, ContextItemRef, ContextPriority, ContextProvenance,
    ContextProviderRequest, ContextProviderResult, PermissionDecisionKind, ToolSideEffect,
    ToolTargetPayloadMode,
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
use serde_json::{Map, Value, json};

use crate::git::{git_diff_bounded, git_status_detailed, git_worktree_list};
use crate::index::index_symbols_bounded;
use crate::{CodingError, CodingPluginConfig};

/// Mutsuki plugin ID for LiliaCode coding tools.
pub const PLUGIN_ID: &str = "lilia.plugin.coding";
/// Mutsuki runner ID for LiliaCode coding tools.
pub const TOOLS_RUNNER_ID: &str = "lilia.plugin.coding.tools.runner";
/// Mutsuki task protocol handled by the coding tools runner.
pub const CODING_TOOL_PROTOCOL: &str = "lilia.coding.tool/execute@1";
/// Mutsuki plugin ID hosting the coding git context provider runner.
pub const CONTEXT_PLUGIN_ID: &str = "lilia.plugin.coding.context";
/// Mutsuki context provider ID for coding/git metadata.
pub const CONTEXT_PROVIDER_ID: &str = "lilia.context.coding";

const MAX_CONTEXT_PATHS_PER_BUCKET: usize = 15;
/// Maximum file size allowed for `coding.apply_patch` (2 MiB).
pub const MAX_PATCH_FILE_BYTES: usize = 2 * 1024 * 1024;

/// Protocol marker for executing coding/git/patch tools.
#[derive(Clone, Debug)]
pub struct CodingToolProtocol;

impl SdkProtocol for CodingToolProtocol {
    const PROTOCOL_ID: &'static str = CODING_TOOL_PROTOCOL;
}

impl ProtocolSpec for CodingToolProtocol {}

/// Exact search/replace edit operation for `coding.apply_patch`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchEdit {
    pub search: String,
    pub replace: String,
}

/// Result of applying exact search/replace edits atomically inside [`WorkspaceSandbox`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchApplyResult {
    pub path: String,
    pub edits_applied: usize,
    pub bytes_written: usize,
}

/// Returns the Mutsuki tool descriptors exposed by `lilia-plugin-coding`.
pub fn tool_descriptors() -> Vec<AgentToolDescriptor> {
    vec![
        routed_tool(
            "coding.git_status",
            "Inspect git branch, staged, unstaged, and untracked files inside the workspace",
            ToolSideEffect::WorkspaceRead,
            false,
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "coding.git_diff",
            "Inspect bounded unified diff against HEAD (or staged/unstaged changes) in the workspace",
            ToolSideEffect::WorkspaceRead,
            false,
            json!({
                "type": "object",
                "properties": {
                    "max_bytes": { "type": "integer", "minimum": 1 }
                },
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "coding.git_worktree_list",
            "List git worktrees associated with the workspace repository",
            ToolSideEffect::WorkspaceRead,
            false,
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "coding.code_index",
            "Index multi-language symbols (Rust, TypeScript/TSX, JavaScript/JSX, Python, Go via tree-sitter AST, plus Markdown and TOML) inside the workspace; prefer over brute-force text search for locating symbol definitions",
            ToolSideEffect::WorkspaceRead,
            false,
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "path_prefix": { "type": "string" },
                    "max_results": { "type": "integer", "minimum": 1 }
                },
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "coding.lsp_diagnostics",
            "Query Language Server Protocol diagnostics for a workspace file (or all open workspace files)",
            ToolSideEffect::WorkspaceRead,
            false,
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" }
                },
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "coding.lsp_definition",
            "Resolve LSP go-to-definition locations for a symbol at 0-based (line, character)",
            ToolSideEffect::WorkspaceRead,
            false,
            json!({
                "type": "object",
                "required": ["path", "line", "character"],
                "properties": {
                    "path": { "type": "string" },
                    "line": { "type": "integer", "minimum": 0 },
                    "character": { "type": "integer", "minimum": 0 }
                },
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "coding.lsp_references",
            "Find LSP symbol references at 0-based (line, character)",
            ToolSideEffect::WorkspaceRead,
            false,
            json!({
                "type": "object",
                "required": ["path", "line", "character"],
                "properties": {
                    "path": { "type": "string" },
                    "line": { "type": "integer", "minimum": 0 },
                    "character": { "type": "integer", "minimum": 0 },
                    "include_declaration": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "coding.lsp_hover",
            "Inspect LSP hover documentation and type information at 0-based (line, character)",
            ToolSideEffect::WorkspaceRead,
            false,
            json!({
                "type": "object",
                "required": ["path", "line", "character"],
                "properties": {
                    "path": { "type": "string" },
                    "line": { "type": "integer", "minimum": 0 },
                    "character": { "type": "integer", "minimum": 0 }
                },
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "coding.apply_patch",
            "Atomically apply one or more exact search/replace edits to a workspace file after reading target lines (requires approval); prefer for multi-hunk edits",
            ToolSideEffect::WorkspaceWrite,
            true,
            json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string" },
                    "edits": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "required": ["search", "replace"],
                            "properties": {
                                "search": { "type": "string" },
                                "replace": { "type": "string" }
                            },
                            "additionalProperties": false
                        }
                    },
                    "search": { "type": "string" },
                    "replace": { "type": "string" }
                },
                "additionalProperties": false
            }),
        ),
    ]
}

fn routed_tool(
    name: &str,
    description: &str,
    side_effect: ToolSideEffect,
    requires_approval: bool,
    input_schema: Value,
) -> AgentToolDescriptor {
    let mut descriptor = ToolBuilder::for_protocol::<CodingToolProtocol>(name, description)
        .input_schema(input_schema)
        .side_effect(side_effect)
        .requires_approval(requires_approval)
        .build();
    descriptor.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;
    descriptor
}

/// Builds the Mutsuki `PluginBuilder` hosting the coding tools runner.
pub fn tools_plugin(config: CodingPluginConfig) -> PluginBuilder {
    PluginBuilder::new(PLUGIN_ID)
        .protocol::<CodingToolProtocol>()
        .runner(Box::new(CodingToolRunner::new(config)))
}

/// Builds the Mutsuki `PluginBuilder` hosting the coding git context provider runner.
pub fn context_plugin(config: CodingPluginConfig) -> PluginBuilder {
    PluginBuilder::new(CONTEXT_PLUGIN_ID)
        .protocol::<AgentContextProviderCollectProtocol>()
        .runner(Box::new(CodingContextRunner::new(config)))
}

/// Mutsuki [`Runner`] executing `coding.*` tool requests inside a [`WorkspaceSandbox`].
#[derive(Clone)]
pub struct CodingToolRunner {
    descriptor: RunnerDescriptor,
    config: CodingPluginConfig,
    resolver: Arc<dyn WorkspaceResolver>,
}

impl CodingToolRunner {
    /// Creates a coding tool runner bound to `config.workspace_root` or `config.resolver()`.
    pub fn new(config: CodingPluginConfig) -> Self {
        let resolver = config.resolver();
        Self::from_parts(config, resolver)
    }

    /// Creates a coding tool runner using an already initialized [`WorkspaceSandbox`].
    pub fn with_sandbox(sandbox: WorkspaceSandbox, config: CodingPluginConfig) -> Self {
        let resolver = Arc::new(StaticWorkspaceResolver::new(
            sandbox.root(),
            sandbox.max_read_bytes(),
        ));
        Self::from_parts(config, resolver)
    }

    fn from_parts(config: CodingPluginConfig, resolver: Arc<dyn WorkspaceResolver>) -> Self {
        let descriptor = orchestration_runner(TOOLS_RUNNER_ID, PLUGIN_ID)
            .accepts::<CodingToolProtocol>()
            .build();
        Self {
            descriptor,
            config,
            resolver,
        }
    }

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        if task.protocol_id != CODING_TOOL_PROTOCOL {
            return Err(unsupported_protocol(PLUGIN_ID, task));
        }
        let request: AgentToolExecuteRequest = task_payload(PLUGIN_ID, task)?;
        let sandbox = self
            .resolver
            .resolve_workspace(request.session_id.as_deref())
            .map_err(|err| {
                runtime_failure(
                    PLUGIN_ID,
                    &task.task_id,
                    AgentError::provider_unavailable(err.to_string()),
                )
            })?;
        let output = execute_tool_request(&sandbox, &self.config, &request)
            .map_err(|err| runtime_failure(PLUGIN_ID, &task.task_id, err))?;
        result_event(task.task_id.clone(), "lilia.coding.tool.executed", output)
    }
}

impl Runner for CodingToolRunner {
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

/// Executes a single [`AgentToolExecuteRequest`] against `sandbox` and `config`.
pub fn execute_tool_request(
    sandbox: &WorkspaceSandbox,
    config: &CodingPluginConfig,
    request: &AgentToolExecuteRequest,
) -> AgentResult<Value> {
    let input = request
        .input
        .as_object()
        .ok_or_else(|| AgentError::invalid_input("tool input must be a JSON object"))?;

    match request.name.as_str() {
        "coding.git_status" => {
            let status = git_status_detailed(sandbox).map_err(coding_to_agent_error)?;
            serialize_tool_output(status)
        }
        "coding.git_diff" => {
            let max_bytes = optional_positive_usize(input, "max_bytes")?
                .unwrap_or(config.max_diff_bytes)
                .min(config.max_diff_bytes);
            let diff = git_diff_bounded(sandbox, max_bytes).map_err(coding_to_agent_error)?;
            serialize_tool_output(diff)
        }
        "coding.git_worktree_list" => {
            let worktrees = git_worktree_list(sandbox).map_err(coding_to_agent_error)?;
            serialize_tool_output(json!({ "worktrees": worktrees }))
        }
        "coding.code_index" => {
            let query = optional_string(input, "query")?;
            let path_prefix = optional_string(input, "path_prefix")?;
            let max_results = optional_positive_usize(input, "max_results")?
                .unwrap_or(config.max_index_results)
                .min(config.max_index_results);
            let indexed = index_symbols_bounded(
                sandbox,
                query.as_deref(),
                path_prefix.as_deref(),
                max_results,
                config.max_index_file_bytes,
            )
            .map_err(coding_to_agent_error)?;
            serialize_tool_output(indexed)
        }
        "coding.lsp_diagnostics" => {
            let path = optional_string(input, "path")?;
            let diagnostics = config
                .lsp_manager()
                .diagnostics(sandbox, path.as_deref())
                .map_err(coding_to_agent_error)?;
            serialize_tool_output(json!({ "files": diagnostics }))
        }
        "coding.lsp_definition" => {
            let path = required_non_empty_string(input, "path")?;
            let line = required_u32(input, "line")?;
            let character = required_u32(input, "character")?;
            let locations = config
                .lsp_manager()
                .definition(sandbox, &path, None, line, character)
                .map_err(coding_to_agent_error)?;
            serialize_tool_output(json!({ "locations": locations }))
        }
        "coding.lsp_references" => {
            let path = required_non_empty_string(input, "path")?;
            let line = required_u32(input, "line")?;
            let character = required_u32(input, "character")?;
            let include_declaration = optional_bool(input, "include_declaration")?.unwrap_or(true);
            let locations = config
                .lsp_manager()
                .references(sandbox, &path, None, line, character, include_declaration)
                .map_err(coding_to_agent_error)?;
            serialize_tool_output(json!({ "locations": locations }))
        }
        "coding.lsp_hover" => {
            let path = required_non_empty_string(input, "path")?;
            let line = required_u32(input, "line")?;
            let character = required_u32(input, "character")?;
            let hover = config
                .lsp_manager()
                .hover(sandbox, &path, None, line, character)
                .map_err(coding_to_agent_error)?;
            serialize_tool_output(json!({ "hover": hover }))
        }
        "coding.apply_patch" => {
            validate_write_approval(request)?;
            let path = required_non_empty_string(input, "path")?;
            let edits = parse_patch_edits(input)?;
            let applied =
                apply_patch_edits(sandbox, &path, &edits).map_err(coding_to_agent_error)?;
            let lsp_manager = config.lsp_manager();
            if lsp_manager.has_active_client_for_path(sandbox, &applied.path) {
                let _ = lsp_manager.notify_document_saved(sandbox, &applied.path);
            }
            serialize_tool_output(applied)
        }
        other => Err(AgentError::not_found(format!(
            "unknown coding tool `{other}`"
        ))),
    }
}

/// Applies exact search/replace `edits` sequentially in memory and atomically writes `path`.
pub fn apply_patch_edits(
    sandbox: &WorkspaceSandbox,
    path: &str,
    edits: &[PatchEdit],
) -> Result<PatchApplyResult, CodingError> {
    if edits.is_empty() {
        return Err(CodingError::InvalidPatch {
            path: path.to_owned(),
            reason: "at least one search/replace edit is required".into(),
        });
    }

    let _changes = hold_file_changes();
    let max_patch_bytes = sandbox.max_read_bytes().max(MAX_PATCH_FILE_BYTES);
    let resolved = sandbox.resolve_existing(path)?;
    let metadata = fs::metadata(&resolved)?;
    if !metadata.is_file() {
        return Err(WorkspaceError::NotAFile {
            path: path.to_owned(),
        }
        .into());
    }
    let rel_path = sandbox.relative_path(&resolved)?;
    let mut raw_bytes = Vec::with_capacity(
        max_patch_bytes.min(usize::try_from(metadata.len()).unwrap_or(max_patch_bytes)),
    );
    File::open(&resolved)?
        .take((max_patch_bytes as u64).saturating_add(1))
        .read_to_end(&mut raw_bytes)?;
    if raw_bytes.len() > max_patch_bytes {
        return Err(CodingError::InvalidPatch {
            path: rel_path,
            reason: format!(
                "file exceeds maximum patch size ({max_patch_bytes} bytes); refusing partial patch"
            ),
        });
    }
    let mut content = String::from_utf8(raw_bytes).map_err(|_| {
        WorkspaceError::InvalidInput(format!("file `{rel_path}` is not valid UTF-8 text"))
    })?;
    for (idx, edit) in edits.iter().enumerate() {
        if edit.search.is_empty() {
            return Err(CodingError::InvalidPatch {
                path: rel_path,
                reason: format!("edit #{idx} search string must not be empty"),
            });
        }
        let mut matches = content.match_indices(&edit.search);
        let Some((start, matched)) = matches.next() else {
            return Err(CodingError::InvalidPatch {
                path: rel_path,
                reason: format!("edit #{idx} search text not found"),
            });
        };
        if matches.next().is_some() {
            return Err(CodingError::InvalidPatch {
                path: rel_path,
                reason: format!(
                    "edit #{idx} search text matched multiple locations; provide more context"
                ),
            });
        }
        let end = start + matched.len();
        content.replace_range(start..end, &edit.replace);
    }

    let written = sandbox.write_atomic(&rel_path, content.as_bytes())?;
    Ok(PatchApplyResult {
        path: written.path,
        edits_applied: edits.len(),
        bytes_written: written.bytes_written,
    })
}

/// Collects deterministic git status context items when `sandbox.root()` is inside a git repository.
pub fn collect_context_items(
    sandbox: &WorkspaceSandbox,
    source_version: &str,
) -> Result<Vec<ContextItemRef>, CodingError> {
    let status = git_status_detailed(sandbox)?;
    if !status.is_git_repo {
        return Ok(Vec::new());
    }

    let branch_label = status.branch.as_deref().unwrap_or("(detached HEAD)");
    let mut lines = vec![
        "Git repository status:".to_owned(),
        format!("- branch: {branch_label}"),
    ];
    if status.ahead > 0 || status.behind > 0 {
        lines.push(format!(
            "- tracking: ahead {}, behind {}",
            status.ahead, status.behind
        ));
    }
    lines.push(format!("- staged: {}", status.staged.len()));
    lines.push(format!("- unstaged: {}", status.unstaged.len()));
    lines.push(format!("- untracked: {}", status.untracked.len()));
    if !status.unmerged.is_empty() {
        lines.push(format!("- unmerged: {}", status.unmerged.len()));
    }
    append_bucket_paths(&mut lines, "staged files", &status.staged);
    append_bucket_paths(&mut lines, "unstaged files", &status.unstaged);
    append_bucket_paths(&mut lines, "untracked files", &status.untracked);
    let unmerged_paths: Vec<String> = status
        .unmerged
        .iter()
        .map(|entry| format!("{} ({})", entry.path, entry.status))
        .collect();
    append_bucket_paths(&mut lines, "unmerged conflicts", &unmerged_paths);

    let summary = lines.join("\n");
    let estimated_bytes = summary.len() as u64;
    let estimated_tokens = estimated_bytes.div_ceil(4).max(1);

    Ok(vec![ContextItemRef {
        item_id: "coding:git_status".to_owned(),
        category: "coding_git".to_owned(),
        summary,
        details: None,
        priority: ContextPriority::Normal,
        estimated_tokens,
        estimated_bytes,
        provenance: ContextProvenance::new(
            CONTEXT_PROVIDER_ID,
            CONTEXT_SOURCE_PROVIDER,
            "coding:git_status",
            source_version,
        ),
        required: false,
        placement: ContextInjectionPlacement::Trailing,
    }])
}

fn append_bucket_paths(lines: &mut Vec<String>, label: &str, paths: &[String]) {
    if paths.is_empty() {
        return;
    }
    let shown: Vec<&str> = paths
        .iter()
        .take(MAX_CONTEXT_PATHS_PER_BUCKET)
        .map(String::as_str)
        .collect();
    let extra = paths.len().saturating_sub(shown.len());
    if extra > 0 {
        lines.push(format!("- {label}: {} (+{extra} more)", shown.join(", ")));
    } else {
        lines.push(format!("- {label}: {}", shown.join(", ")));
    }
}

/// Mutsuki [`Runner`] handling `AgentContextProviderCollectProtocol` for [`CONTEXT_PROVIDER_ID`].
#[derive(Clone)]
pub struct CodingContextRunner {
    descriptor: RunnerDescriptor,
    resolver: Arc<dyn WorkspaceResolver>,
}

impl CodingContextRunner {
    /// Creates a coding context runner bound to `config.workspace_root` or `config.resolver()`.
    pub fn new(config: CodingPluginConfig) -> Self {
        Self::from_resolver(config.resolver())
    }

    /// Creates a coding context runner using an existing [`WorkspaceSandbox`].
    pub fn with_sandbox(sandbox: WorkspaceSandbox) -> Self {
        let resolver = Arc::new(StaticWorkspaceResolver::new(
            sandbox.root(),
            sandbox.max_read_bytes(),
        ));
        Self::from_resolver(resolver)
    }

    fn from_resolver(resolver: Arc<dyn WorkspaceResolver>) -> Self {
        let descriptor = orchestration_runner(CONTEXT_PROVIDER_ID, CONTEXT_PLUGIN_ID)
            .accepts::<AgentContextProviderCollectProtocol>()
            .build();
        Self {
            descriptor,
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
                let summary = String::from(
                    "Git status unavailable: no workspace directory is bound to this task.",
                );
                let output = ContextProviderResult {
                    provider_id: request.provider_id,
                    estimated_tokens: 14,
                    estimated_bytes: summary.len() as u64,
                    summary,
                    details: None,
                    priority: 0,
                    required: false,
                    placement: ContextInjectionPlacement::Trailing,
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
        let items = collect_context_items(&sandbox, source_version).map_err(|err| {
            runtime_failure(CONTEXT_PLUGIN_ID, &task.task_id, coding_to_agent_error(err))
        })?;

        let summary = if items.is_empty() {
            "Git repository: not detected in workspace.".to_owned()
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
            placement: ContextInjectionPlacement::Trailing,
        };
        let output_value = serde_json::to_value(&output).map_err(|err| {
            runtime_failure(
                CONTEXT_PLUGIN_ID,
                &task.task_id,
                AgentError::invalid_input(err.to_string()),
            )
        })?;
        let items_value = json!({
            "provider_id": CONTEXT_PROVIDER_ID,
            "items": items,
        });

        let mut result = RunnerResult::completed(task.task_id.clone());
        result.output = Some(output_value.clone());
        result.events.push(DomainEvent {
            event_id: format!("{}:items", task.task_id),
            kind: "lilia.context.coding.items".into(),
            payload: items_value,
        });
        result.events.push(DomainEvent {
            event_id: format!("{}:result", task.task_id),
            kind: "lilia.context.coding.collected".into(),
            payload: output_value,
        });
        Ok(result)
    }
}

impl Runner for CodingContextRunner {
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

fn validate_write_approval(execution: &AgentToolExecuteRequest) -> AgentResult<()> {
    if execution.permission_mode == AgentPermissionMode::ReadOnly {
        return Err(AgentError::new(
            "agent.permission.read_only",
            format!("tool `{}` is blocked by read-only policy", execution.name),
        ));
    }
    let approval = execution.approval.as_ref().ok_or_else(|| {
        AgentError::new(
            "agent.approval_required",
            format!("tool `{}` requires explicit approval", execution.name),
        )
    })?;
    let req = &approval.request;
    let dec = &approval.decision;
    if dec.decision != PermissionDecisionKind::Approved {
        return Err(AgentError::new(
            "agent.permission.denied",
            format!(
                "tool `{}` approval decision is `{:?}`, expected Approved",
                execution.name, dec.decision
            ),
        ));
    }
    if req.session_id.trim().is_empty() || req.action_id.trim().is_empty() {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            "approval request must specify non-empty session_id and action_id",
        ));
    }
    if req.tool != execution.name || req.side_effect != ToolSideEffect::WorkspaceWrite {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            "approval request does not match coding.apply_patch",
        ));
    }
    let Some(call_id) = execution.call_id.as_deref() else {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            "tool call_id is required to bind approval decision",
        ));
    };
    if call_id.trim().is_empty() || req.action_id != call_id {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            "approval action_id does not match tool call_id",
        ));
    }
    if let Some(session_id) = execution.session_id.as_deref()
        && (session_id.trim().is_empty() || req.session_id != session_id)
    {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            "approval session_id does not match tool session_id",
        ));
    }
    if dec.session_id != req.session_id
        || dec.turn_id != req.turn_id
        || dec.action_id != req.action_id
        || dec.version != req.version
    {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            "approval decision must bind session, turn, action, and version",
        ));
    }
    Ok(())
}

fn parse_patch_edits(input: &Map<String, Value>) -> AgentResult<Vec<PatchEdit>> {
    if let Some(edits_val) = input.get("edits") {
        let array = edits_val
            .as_array()
            .ok_or_else(|| AgentError::invalid_input("tool input `edits` must be an array"))?;
        if array.is_empty() {
            return Err(AgentError::invalid_input(
                "tool input `edits` must not be empty",
            ));
        }
        let mut edits = Vec::with_capacity(array.len());
        for (idx, item) in array.iter().enumerate() {
            let obj = item.as_object().ok_or_else(|| {
                AgentError::invalid_input(format!("tool input `edits[{idx}]` must be an object"))
            })?;
            let search = required_string_allow_empty(obj, "search")?;
            let replace = required_string_allow_empty(obj, "replace")?;
            edits.push(PatchEdit { search, replace });
        }
        return Ok(edits);
    }

    let search = required_string_allow_empty(input, "search")?;
    let replace = required_string_allow_empty(input, "replace")?;
    Ok(vec![PatchEdit { search, replace }])
}

fn coding_to_agent_error(error: CodingError) -> AgentError {
    AgentError::new(error.code(), error.to_string())
}

fn serialize_tool_output(value: impl serde::Serialize) -> AgentResult<Value> {
    serde_json::to_value(value).map_err(|err| AgentError::invalid_input(err.to_string()))
}

fn required_non_empty_string(input: &Map<String, Value>, field: &str) -> AgentResult<String> {
    let value = required_string_allow_empty(input, field)?;
    if value.trim().is_empty() {
        return Err(AgentError::invalid_input(format!(
            "tool input `{field}` must not be empty"
        )));
    }
    Ok(value)
}

fn required_string_allow_empty(input: &Map<String, Value>, field: &str) -> AgentResult<String> {
    match input.get(field) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(_) => Err(AgentError::invalid_input(format!(
            "tool input `{field}` must be a string"
        ))),
        None => Err(AgentError::invalid_input(format!(
            "tool input requires `{field}`"
        ))),
    }
}

fn optional_string(input: &Map<String, Value>, field: &str) -> AgentResult<Option<String>> {
    match input.get(field) {
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(Value::Null) | None => Ok(None),
        Some(_) => Err(AgentError::invalid_input(format!(
            "tool input `{field}` must be a string"
        ))),
    }
}

fn optional_positive_usize(input: &Map<String, Value>, field: &str) -> AgentResult<Option<usize>> {
    match input.get(field) {
        Some(Value::Number(value)) => {
            let parsed = value.as_u64().ok_or_else(|| {
                AgentError::invalid_input(format!(
                    "tool input `{field}` must be a positive integer"
                ))
            })?;
            let clamped = usize::try_from(parsed).map_err(|_| {
                AgentError::invalid_input(format!("tool input `{field}` exceeds platform usize"))
            })?;
            if clamped == 0 {
                return Err(AgentError::invalid_input(format!(
                    "tool input `{field}` must be greater than zero"
                )));
            }
            Ok(Some(clamped))
        }
        Some(Value::Null) | None => Ok(None),
        Some(_) => Err(AgentError::invalid_input(format!(
            "tool input `{field}` must be an integer"
        ))),
    }
}

fn required_u32(input: &Map<String, Value>, field: &str) -> AgentResult<u32> {
    match input.get(field) {
        Some(Value::Number(value)) => {
            let parsed = value.as_u64().ok_or_else(|| {
                AgentError::invalid_input(format!(
                    "tool input `{field}` must be a non-negative integer"
                ))
            })?;
            u32::try_from(parsed).map_err(|_| {
                AgentError::invalid_input(format!("tool input `{field}` exceeds u32 range"))
            })
        }
        Some(_) => Err(AgentError::invalid_input(format!(
            "tool input `{field}` must be a non-negative integer"
        ))),
        None => Err(AgentError::invalid_input(format!(
            "tool input requires `{field}`"
        ))),
    }
}

fn optional_bool(input: &Map<String, Value>, field: &str) -> AgentResult<Option<bool>> {
    match input.get(field) {
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(Value::Null) | None => Ok(None),
        Some(_) => Err(AgentError::invalid_input(format!(
            "tool input `{field}` must be a boolean"
        ))),
    }
}
