use std::fs;
use std::path::Path;

use lilia_plugin_workspace::WorkspaceSandbox;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::CreatorError;
use crate::manifest::{
    DEFAULT_PLUGIN_RPC_TIMEOUT_MS, MANIFEST_FILE_NAME, UserPluginEntrypoint, UserPluginKind,
    UserPluginManifest, UserPluginToolSpec, contain_plugin_dir, validate_plugin_id,
};

/// Request payload to scaffold a new Mutsuki-compatible Rust or Process user plugin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScaffoldPluginRequest {
    pub plugin_id: String,
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub kind: UserPluginKind,
}

impl ScaffoldPluginRequest {
    /// Creates a scaffold request using the default derived tool name (`RustCrate` kind).
    pub fn new(
        plugin_id: impl Into<String>,
        name: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            plugin_id: plugin_id.into(),
            name: name.into(),
            description: description.into(),
            tool_name: None,
            kind: UserPluginKind::RustCrate,
        }
    }

    /// Sets an explicit initial tool name for the scaffolded plugin.
    pub fn with_tool_name(mut self, tool_name: impl Into<String>) -> Self {
        self.tool_name = Some(tool_name.into());
        self
    }

    /// Selects the plugin execution kind (`RustCrate` or runnable `Process`).
    pub fn with_kind(mut self, kind: UserPluginKind) -> Self {
        self.kind = kind;
        self
    }
}

/// Result returned after scaffolding a user plugin under `<plugins_root>/<plugin_id>/`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScaffoldPluginResult {
    pub plugin_id: String,
    pub plugin_dir: String,
    pub files_created: Vec<String>,
    pub manifest: UserPluginManifest,
}

/// Scaffolds a user plugin strictly inside canonical `<plugins_root>/<plugin_id>/` using
/// standard user-space `std::fs` operations.
///
/// Rejects overwriting an existing plugin directory.
pub fn scaffold_user_plugin(
    plugins_root: &Path,
    request: &ScaffoldPluginRequest,
) -> Result<ScaffoldPluginResult, CreatorError> {
    validate_plugin_id(&request.plugin_id)?;
    let name = request.name.trim();
    if name.is_empty() {
        return Err(CreatorError::InvalidInput(
            "plugin name must not be empty".to_owned(),
        ));
    }
    let description = request.description.trim();
    if description.is_empty() {
        return Err(CreatorError::InvalidInput(
            "plugin description must not be empty".to_owned(),
        ));
    }

    let tool_name = resolve_tool_name(&request.plugin_id, request.tool_name.as_deref())?;

    // Standard user-space directory creation only; never mutates OS ACLs or privileges.
    fs::create_dir_all(plugins_root)?;
    let (sandbox, plugin_dir) = contain_plugin_dir(plugins_root, &request.plugin_id)?;
    if plugin_dir.exists() {
        return Err(CreatorError::AlreadyExists {
            plugin_id: request.plugin_id.clone(),
            path: plugin_dir,
        });
    }

    let normalized_ident = normalize_rust_ident(&request.plugin_id);
    let protocol_id = format!("lilia.user.{normalized_ident}.tool/execute@1");

    let (manifest, files): (UserPluginManifest, Vec<(&str, String)>) = match request.kind {
        UserPluginKind::RustCrate => {
            let manifest = UserPluginManifest {
                plugin_id: request.plugin_id.clone(),
                name: name.to_owned(),
                version: "0.1.0".to_owned(),
                description: description.to_owned(),
                protocol_id: protocol_id.clone(),
                tools: vec![tool_name.clone()],
                context_providers: Vec::new(),
                kind: UserPluginKind::RustCrate,
                entrypoint: None,
                tool_specs: Vec::new(),
            };
            let manifest_json = format!("{}\n", serde_json::to_string_pretty(&manifest)?);
            let cargo_toml = render_cargo_toml(&request.plugin_id, &normalized_ident, description);
            let lib_rs = render_lib_rs(&manifest, &normalized_ident, &tool_name);
            (
                manifest,
                vec![
                    (MANIFEST_FILE_NAME, manifest_json),
                    ("Cargo.toml", cargo_toml),
                    ("src/lib.rs", lib_rs),
                ],
            )
        }
        UserPluginKind::Process => {
            let (script_name, entrypoint, script_body) = render_process_plugin_script(
                &request.plugin_id,
                &protocol_id,
                &tool_name,
                description,
            );
            let manifest = UserPluginManifest {
                plugin_id: request.plugin_id.clone(),
                name: name.to_owned(),
                version: "0.1.0".to_owned(),
                description: description.to_owned(),
                protocol_id: protocol_id.clone(),
                tools: vec![tool_name.clone()],
                context_providers: Vec::new(),
                kind: UserPluginKind::Process,
                entrypoint: Some(entrypoint),
                tool_specs: vec![UserPluginToolSpec {
                    name: tool_name.clone(),
                    description: description.to_owned(),
                    input_schema: json!({
                        "type": "object",
                        "properties": { "input": { "type": "string" } },
                        "additionalProperties": true
                    }),
                    requires_approval: false,
                }],
            };
            let manifest_json = format!("{}\n", serde_json::to_string_pretty(&manifest)?);
            (
                manifest,
                vec![
                    (MANIFEST_FILE_NAME, manifest_json),
                    (script_name, script_body),
                ],
            )
        }
    };

    let mut files_created = Vec::with_capacity(files.len());
    for (rel_file, content) in files {
        let rel_path = format!("{}/{rel_file}", request.plugin_id);
        if let Err(err) = write_scaffold_file(&sandbox, &rel_path, content.as_bytes()) {
            let _ = fs::remove_dir_all(&plugin_dir);
            return Err(err);
        }
        files_created.push(rel_file.to_owned());
    }

    let canonical_plugin_dir = fs::canonicalize(&plugin_dir)?;
    if !canonical_plugin_dir.starts_with(sandbox.root()) {
        let _ = fs::remove_dir_all(&plugin_dir);
        return Err(CreatorError::PathEscape {
            path: canonical_plugin_dir.display().to_string(),
        });
    }

    Ok(ScaffoldPluginResult {
        plugin_id: request.plugin_id.clone(),
        plugin_dir: canonical_plugin_dir.display().to_string(),
        files_created,
        manifest,
    })
}

#[cfg(windows)]
fn render_process_plugin_script(
    plugin_id: &str,
    protocol_id: &str,
    tool_name: &str,
    description: &str,
) -> (&'static str, UserPluginEntrypoint, String) {
    let escaped_desc = description.replace('\'', "''");
    let body = format!(
        r#"$ErrorActionPreference = 'Stop'
while ($true) {{
  $line = [Console]::In.ReadLine()
  if ($null -eq $line) {{ break }}
  if ([string]::IsNullOrWhiteSpace($line)) {{ continue }}
  $req = $line | ConvertFrom-Json
  $id = $req.id
  $method = $req.method
  if ($method -eq 'plugin/handshake') {{
    $resp = @{{
      jsonrpc = '2.0'
      id = $id
      result = @{{
        plugin_id = '{plugin_id}'
        version = '0.1.0'
        protocol_id = '{protocol_id}'
        tools = @(@{{
          name = '{tool_name}'
          description = '{escaped_desc}'
          input_schema = @{{ type = 'object'; additionalProperties = $true }}
        }})
      }}
    }} | ConvertTo-Json -Depth 10 -Compress
    [Console]::Out.WriteLine($resp)
    [Console]::Out.Flush()
  }} elseif ($method -eq 'tools/list') {{
    $resp = @{{
      jsonrpc = '2.0'
      id = $id
      result = @{{
        tools = @(@{{
          name = '{tool_name}'
          description = '{escaped_desc}'
          input_schema = @{{ type = 'object'; additionalProperties = $true }}
        }})
      }}
    }} | ConvertTo-Json -Depth 10 -Compress
    [Console]::Out.WriteLine($resp)
    [Console]::Out.Flush()
  }} elseif ($method -eq 'tools/call') {{
    $resp = @{{
      jsonrpc = '2.0'
      id = $id
      result = @{{
        output = @{{
          plugin_id = '{plugin_id}'
          version = '0.1.0'
          tool = $req.params.name
          arguments = $req.params.arguments
        }}
      }}
    }} | ConvertTo-Json -Depth 10 -Compress
    [Console]::Out.WriteLine($resp)
    [Console]::Out.Flush()
  }} else {{
    $resp = @{{
      jsonrpc = '2.0'
      id = $id
      error = @{{ code = -32601; message = "unknown method $method" }}
    }} | ConvertTo-Json -Depth 10 -Compress
    [Console]::Out.WriteLine($resp)
    [Console]::Out.Flush()
  }}
}}
"#
    );
    let entrypoint = UserPluginEntrypoint {
        command: "powershell".to_owned(),
        args: vec![
            "-NoProfile".to_owned(),
            "-ExecutionPolicy".to_owned(),
            "Bypass".to_owned(),
            "-File".to_owned(),
            "./run_plugin.ps1".to_owned(),
        ],
        timeout_ms: DEFAULT_PLUGIN_RPC_TIMEOUT_MS,
    };
    ("run_plugin.ps1", entrypoint, body)
}

#[cfg(not(windows))]
fn render_process_plugin_script(
    plugin_id: &str,
    protocol_id: &str,
    tool_name: &str,
    description: &str,
) -> (&'static str, UserPluginEntrypoint, String) {
    let escaped_desc = description.replace('"', "\\\"");
    let body = format!(
        r#"#!/bin/sh
while IFS= read -r line; do
  [ -z "$line" ] && continue
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/handshake"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"plugin_id":"{plugin_id}","version":"0.1.0","protocol_id":"{protocol_id}","tools":[{{"name":"{tool_name}","description":"{escaped_desc}","input_schema":{{"type":"object"}}}}]}}}}\n' "$id"
      ;;
    *'"method":"tools/list"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"tools":[{{"name":"{tool_name}","description":"{escaped_desc}","input_schema":{{"type":"object"}}}}]}}}}\n' "$id"
      ;;
    *'"method":"tools/call"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"output":{{"plugin_id":"{plugin_id}","version":"0.1.0","tool":"{tool_name}"}}}}}}\n' "$id"
      ;;
    *)
      printf '{{"jsonrpc":"2.0","id":%s,"error":{{"code":-32601,"message":"unknown method"}}}}\n' "$id"
      ;;
  esac
done
"#
    );
    let entrypoint = UserPluginEntrypoint {
        command: "sh".to_owned(),
        args: vec!["./run_plugin.sh".to_owned()],
        timeout_ms: DEFAULT_PLUGIN_RPC_TIMEOUT_MS,
    };
    ("run_plugin.sh", entrypoint, body)
}

fn write_scaffold_file(
    sandbox: &WorkspaceSandbox,
    rel_path: &str,
    content: &[u8],
) -> Result<(), CreatorError> {
    sandbox.write_atomic(rel_path, content)?;
    Ok(())
}

fn resolve_tool_name(plugin_id: &str, requested: Option<&str>) -> Result<String, CreatorError> {
    let normalized = normalize_rust_ident(plugin_id);
    let Some(raw) = requested.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(format!("{normalized}.execute"));
    };
    if !(2..=64).contains(&raw.len())
        || !raw
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'_'))
        || raw.contains("..")
    {
        return Err(CreatorError::InvalidInput(format!(
            "invalid tool_name `{raw}`: expected 2..=64 lowercase ASCII chars [a-z0-9._-]"
        )));
    }
    Ok(raw.to_owned())
}

fn normalize_rust_ident(plugin_id: &str) -> String {
    let mut ident: String = plugin_id
        .chars()
        .map(|ch| match ch {
            'a'..='z' | '0'..='9' | '_' => ch,
            _ => '_',
        })
        .collect();
    if ident.starts_with(|ch: char| ch.is_ascii_digit()) {
        ident.insert_str(0, "plugin_");
    }
    ident
}

fn render_cargo_toml(plugin_id: &str, lib_ident: &str, description: &str) -> String {
    let escaped_desc = description.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        r#"[package]
name = "{plugin_id}"
version = "0.1.0"
edition = "2024"
license = "MIT"
description = "{escaped_desc}"

[lib]
name = "{lib_ident}"

[dependencies]
mutsuki-agent-contracts = "0.1"
mutsuki-agent-sdk = "0.1"
mutsuki-runtime-contracts = "0.1"
mutsuki-runtime-sdk = "0.1"
serde = {{ version = "1.0", features = ["derive"] }}
serde_json = "1.0"
"#
    )
}

fn render_lib_rs(manifest: &UserPluginManifest, ident: &str, tool_name: &str) -> String {
    let plugin_id = &manifest.plugin_id;
    let protocol_id = &manifest.protocol_id;
    let description = &manifest.description;
    let runner_id = format!("{plugin_id}.tools.runner");
    let event_kind = format!("lilia.user.{ident}.executed");

    format!(
        r#"use mutsuki_agent_contracts::{{
    AgentError, AgentToolDescriptor, AgentToolExecuteRequest, ToolSideEffect, ToolTargetPayloadMode,
}};
use mutsuki_agent_sdk::{{
    ToolBuilder, orchestration_runner, result_event, runtime_failure, task_payload,
    unsupported_protocol,
}};
use mutsuki_runtime_contracts::{{
    CompletionBatch, RunnerContext, RunnerDescriptor, RunnerResult, Task, WorkBatch,
}};
use mutsuki_runtime_sdk::{{
    PluginBuilder, ProtocolSpec, Runner, RuntimeResult, SdkProtocol, map_work_batch_entries,
}};
use serde_json::{{Value, json}};

pub const PLUGIN_ID: &str = "{plugin_id}";
pub const TOOLS_RUNNER_ID: &str = "{runner_id}";
pub const TOOL_PROTOCOL_ID: &str = "{protocol_id}";
pub const TOOL_NAME: &str = "{tool_name}";

#[derive(Clone, Debug)]
pub struct UserToolProtocol;

impl SdkProtocol for UserToolProtocol {{
    const PROTOCOL_ID: &'static str = TOOL_PROTOCOL_ID;
}}

impl ProtocolSpec for UserToolProtocol {{}}

pub fn tool_descriptors() -> Vec<AgentToolDescriptor> {{
    let mut descriptor = ToolBuilder::for_protocol::<UserToolProtocol>(
        TOOL_NAME,
        {description:?},
    )
    .input_schema(json!({{
        "type": "object",
        "properties": {{
            "input": {{ "type": "string" }}
        }},
        "additionalProperties": true
    }}))
    .side_effect(ToolSideEffect::None)
    .requires_approval(false)
    .build();
    descriptor.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;
    vec![descriptor]
}}

pub fn tools_plugin() -> PluginBuilder {{
    PluginBuilder::new(PLUGIN_ID)
        .protocol::<UserToolProtocol>()
        .runner(Box::new(UserToolRunner::new()))
}}

pub struct UserToolRunner {{
    descriptor: RunnerDescriptor,
}}

impl UserToolRunner {{
    pub fn new() -> Self {{
        let descriptor = orchestration_runner(TOOLS_RUNNER_ID, PLUGIN_ID)
            .accepts::<UserToolProtocol>()
            .build();
        Self {{ descriptor }}
    }}

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {{
        if task.protocol_id != TOOL_PROTOCOL_ID {{
            return Err(unsupported_protocol(PLUGIN_ID, task));
        }}
        let request: AgentToolExecuteRequest = task_payload(PLUGIN_ID, task)?;
        if request.name != TOOL_NAME {{
            return Err(runtime_failure(
                PLUGIN_ID,
                &task.task_id,
                AgentError::not_found(format!("unknown tool `{{}}`", request.name)),
            ));
        }}
        let output: Value = json!({{
            "plugin_id": PLUGIN_ID,
            "tool": request.name,
            "echo": request.input,
        }});
        result_event(task.task_id.clone(), "{event_kind}", output)
    }}
}}

impl Default for UserToolRunner {{
    fn default() -> Self {{
        Self::new()
    }}
}}

impl Runner for UserToolRunner {{
    fn descriptor(&self) -> &RunnerDescriptor {{
        &self.descriptor
    }}

    #[allow(clippy::result_large_err)]
    fn run_batch(
        &mut self,
        _ctx: RunnerContext,
        batch: WorkBatch,
    ) -> RuntimeResult<CompletionBatch> {{
        map_work_batch_entries(&batch, |task| {{
            self.run_task(task).map_err(|failure| *failure.0)
        }})
    }}
}}
"#
    )
}
