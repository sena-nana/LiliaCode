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
use crate::validate::tool_name_problem;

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
        return Err(CreatorError::invalid_input(
            "plugin name must not be empty",
            "请填写名称",
        ));
    }
    let description = request.description.trim();
    if description.is_empty() {
        return Err(CreatorError::invalid_input(
            "plugin description must not be empty",
            "请填写说明",
        ));
    }
    // No Cargo.toml can hold these.
    if [name, description].iter().any(|text| text.contains('\0')) {
        return Err(CreatorError::invalid_input(
            "plugin name and description must not contain NUL",
            "名称和说明中有不能使用的字符",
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

    let tool_specs = vec![UserPluginToolSpec {
        name: tool_name.clone(),
        description: description.to_owned(),
        input_schema: json!({
            "type": "object",
            "properties": { "input": { "type": "string" } },
            "additionalProperties": true
        }),
        // What the tool will do is not known yet.
        requires_approval: Some(true),
    }];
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
                tool_specs,
            };
            let manifest_json = format!("{}\n", serde_json::to_string_pretty(&manifest)?);
            let cargo_toml = render_cargo_toml(&request.plugin_id, &normalized_ident, description);
            let lib_rs = render_lib_rs(&manifest, &normalized_ident, &tool_name);
            let main_rs = render_main_rs(&manifest, &tool_name);
            (
                manifest,
                vec![
                    (MANIFEST_FILE_NAME, manifest_json),
                    ("Cargo.toml", cargo_toml),
                    ("src/lib.rs", lib_rs),
                    ("src/main.rs", main_rs),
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
                tool_specs,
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

/// The answer of the script to `tools/list`. It has no character that ends a quoted string in a
/// shell or PowerShell, which also takes curly quotes and may read the file in another encoding.
fn scripted_tool(tool_name: &str, description: &str) -> String {
    let tool = json!({
        "name": tool_name,
        "description": description,
        "input_schema": { "type": "object", "additionalProperties": true }
    })
    .to_string();
    let mut quoted = String::with_capacity(tool.len());
    for unit in tool.encode_utf16() {
        match u8::try_from(unit) {
            Ok(byte) if (b' '..0x7f).contains(&byte) && byte != b'\'' => {
                quoted.push(char::from(byte));
            }
            _ => quoted.push_str(&format!("\\u{unit:04x}")),
        }
    }
    quoted
}

#[cfg(windows)]
fn render_process_plugin_script(
    plugin_id: &str,
    protocol_id: &str,
    tool_name: &str,
    description: &str,
) -> (&'static str, UserPluginEntrypoint, String) {
    let tool = scripted_tool(tool_name, description);
    let body = format!(
        r#"$ErrorActionPreference = 'Stop'
$tool = '{tool}' | ConvertFrom-Json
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
        tools = @($tool)
      }}
    }} | ConvertTo-Json -Depth 10 -Compress
    [Console]::Out.WriteLine($resp)
    [Console]::Out.Flush()
  }} elseif ($method -eq 'tools/list') {{
    $resp = @{{
      jsonrpc = '2.0'
      id = $id
      result = @{{
        tools = @($tool)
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
    let tool = scripted_tool(tool_name, description);
    let body = format!(
        r#"#!/bin/sh
tool='{tool}'
while IFS= read -r line; do
  [ -z "$line" ] && continue
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/handshake"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"plugin_id":"{plugin_id}","version":"0.1.0","protocol_id":"{protocol_id}","tools":[%s]}}}}\n' "$id" "$tool"
      ;;
    *'"method":"tools/list"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"tools":[%s]}}}}\n' "$id" "$tool"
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
    let requested = requested.map(str::trim).filter(|value| !value.is_empty());
    let own = format!("{normalized}.execute");
    let raw = requested.unwrap_or(&own);
    if let Some((told, _)) = tool_name_problem(raw) {
        let shown = "这个工具名已由 LiliaCode 使用，请换一个编号或工具名";
        return Err(CreatorError::invalid_input(told, shown));
    }
    if !(2..=64).contains(&raw.len())
        || !raw
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'_'))
        || raw.contains("..")
    {
        return Err(CreatorError::invalid_input(
            format!("invalid tool_name `{raw}`: expected 2..=64 lowercase ASCII chars [a-z0-9._-]"),
            "工具名只能用小写英文字母、数字、“.”、“-”和“_”",
        ));
    }
    Ok(raw.to_owned())
}

pub(crate) fn normalize_rust_ident(plugin_id: &str) -> String {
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
    // The escapes of JSON are valid in TOML, which also needs one for this character.
    let description = json!(description).to_string().replace('\u{7f}', "\\u007f");
    format!(
        r#"[package]
name = "{plugin_id}"
version = "0.1.0"
edition = "2024"
license = "MIT"
description = {description}

[lib]
name = "{lib_ident}"

[[bin]]
name = "{lib_ident}"
path = "src/main.rs"

[dependencies]
"#
    )
}

fn render_main_rs(manifest: &UserPluginManifest, tool_name: &str) -> String {
    let template = r#"//! Stdio JSON-RPC 2.0 binary entrypoint for the scaffolded Rust user plugin.

use std::io::{self, BufRead, Write};

const PLUGIN_ID: &str = __PLUGIN_ID__;
const VERSION: &str = __VERSION__;
const PROTOCOL_ID: &str = __PROTOCOL_ID__;
const TOOL_NAME: &str = __TOOL_NAME__;
const DESCRIPTION: &str = __DESCRIPTION__;

fn json_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

fn extract_id(line: &str) -> Option<String> {
    let key = "\"id\":";
    let start = line.find(key)? + key.len();
    let rest = line[start..].trim_start();
    let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    if end == 0 { None } else { Some(rest[..end].to_owned()) }
}

fn main() {
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let pid = json_escape(PLUGIN_ID);
    let ver = json_escape(VERSION);
    let proto = json_escape(PROTOCOL_ID);
    let tname = json_escape(TOOL_NAME);
    let tdesc = json_escape(DESCRIPTION);
    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(id) = extract_id(trimmed) else {
            continue;
        };
        let tool_json = format!(
            "{{\"name\":\"{tname}\",\"description\":\"{tdesc}\",\"input_schema\":{{\"type\":\"object\",\"additionalProperties\":true}}}}"
        );
        let resp = if trimmed.contains("\"method\":\"plugin/handshake\"") {
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"plugin_id\":\"{pid}\",\"version\":\"{ver}\",\"protocol_id\":\"{proto}\",\"tools\":[{tool_json}]}}}}"
            )
        } else if trimmed.contains("\"method\":\"tools/list\"") {
            format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"tools\":[{tool_json}]}}}}")
        } else if trimmed.contains("\"method\":\"tools/call\"") {
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"output\":{{\"plugin_id\":\"{pid}\",\"version\":\"{ver}\",\"tool\":\"{tname}\"}}}}}}"
            )
        } else {
            format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"error\":{{\"code\":-32601,\"message\":\"unknown method\"}}}}")
        };
        if writeln!(stdout, "{resp}").is_err() || stdout.flush().is_err() {
            break;
        }
    }
}
"#;
    template
        .replace("__PLUGIN_ID__", &format!("{:?}", manifest.plugin_id))
        .replace("__VERSION__", &format!("{:?}", manifest.version))
        .replace("__PROTOCOL_ID__", &format!("{:?}", manifest.protocol_id))
        .replace("__TOOL_NAME__", &format!("{tool_name:?}"))
        .replace("__DESCRIPTION__", &format!("{:?}", manifest.description))
}

fn render_lib_rs(manifest: &UserPluginManifest, _ident: &str, tool_name: &str) -> String {
    let plugin_id = &manifest.plugin_id;
    let protocol_id = &manifest.protocol_id;
    let description = &manifest.description;

    format!(
        r#"//! Self-contained Rust user plugin crate scaffolded by LiliaCode Creator Mode.

pub const PLUGIN_ID: &str = {plugin_id:?};
pub const TOOL_PROTOCOL_ID: &str = {protocol_id:?};
pub const TOOL_NAME: &str = {tool_name:?};
pub const DESCRIPTION: &str = {description:?};

pub fn execute_tool(input: &str) -> String {{
    format!("{{{{\"plugin_id\":\"{{}}\",\"tool\":\"{{}}\",\"input\":\"{{}}\"}}}}", PLUGIN_ID, TOOL_NAME, input.replace('"', "\\\""))
}}

#[cfg(test)]
mod tests {{
    use super::*;

    #[test]
    fn executes_plugin_tool() {{
        let out = execute_tool("hello");
        assert!(out.contains(PLUGIN_ID));
        assert!(out.contains(TOOL_NAME));
    }}
}}
"#
    )
}
