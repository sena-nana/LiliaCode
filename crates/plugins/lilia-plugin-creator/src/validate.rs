use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use lilia_platform::process_tree::ProcessTreeGuard;
use serde::{Deserialize, Serialize};

use crate::CreatorError;
use crate::manifest::{
    MANIFEST_FILE_NAME, UserPluginKind, UserPluginManifest, UserPluginToolSpec, contain_plugin_dir,
    read_manifest_from_sandbox, validate_plugin_id,
};
use crate::process_runtime::{resolve_plugin_entrypoint, run_process_conformance_check};

const FORBIDDEN_WEB_EXTENSIONS: &[&str] = &[
    "js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx", "html", "htm", "css", "scss", "sass",
    "less", "vue", "svelte",
];

const FORBIDDEN_WEB_FILENAMES: &[&str] = &[
    "package.json",
    "pnpm-lock.yaml",
    "package-lock.json",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "tsconfig.json",
];

const FORBIDDEN_CARGO_TOKENS: &[&str] = &[
    "tauri", "vue", "vite", "node", "nodejs", "electron", "deno", "bun", "webpack", "esbuild",
    "parcel",
];

const FORBIDDEN_ACL_PATTERNS: &[&str] = &[
    "icacls",
    "takeown",
    "cacls",
    "set-acl",
    "setnamedsecurityinfo",
    "setfilesecurity",
    "createrestrictedtoken",
    "createappcontainerprofile",
    "net user",
    "net localgroup",
    "sc create",
    "sc.exe create",
    "sc config",
    "schtasks /create",
    "reg add",
    "reg.exe add",
    "chmod +s",
    "setuid(",
    "setgid(",
    "seteuid(",
    "virtualalloc",
    "writeprocessmemory",
    "createremotethread",
    "ntcreatethreadex",
    "std::mem::transmute",
    "core::mem::transmute",
    "std::arch::asm!",
    "core::arch::asm!",
    "#[link(",
    "extern \"system\"",
    "extern \"c\"",
    "libloading::",
    "libc::dlopen",
];

const RESERVED_TOOL_NAMESPACES: &[&str] = &[
    "workspace.",
    "coding.",
    "terminal.",
    "browser.",
    "web.",
    "ptc.",
    "creator.",
    "mcp.",
    "extensions.",
    "memory.",
    "agent.",
    "__lilia.",
];

const DEFAULT_BUILD_TIMEOUT_MS: u64 = 120_000;

/// Options controlling deeper build and live conformance verification during validation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationOptions {
    #[serde(default)]
    pub run_build_check: bool,
    #[serde(default)]
    pub run_conformance_check: bool,
    #[serde(default = "default_build_timeout_ms")]
    pub build_timeout_ms: u64,
}

impl Default for ValidationOptions {
    fn default() -> Self {
        Self {
            run_build_check: false,
            run_conformance_check: false,
            build_timeout_ms: DEFAULT_BUILD_TIMEOUT_MS,
        }
    }
}

/// Validation report for a single user plugin under `$LILIA_HOME/plugins/<plugin_id>/`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PluginValidationReport {
    pub plugin_id: String,
    pub valid: bool,
    pub checks: Vec<String>,
    pub errors: Vec<String>,
    #[serde(default)]
    pub conformance_passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discovered_tools: Vec<UserPluginToolSpec>,
}

/// Performs fast static validation on a user plugin directory inside `plugins_root`.
pub fn validate_user_plugin(
    plugins_root: &Path,
    plugin_id: &str,
) -> Result<PluginValidationReport, CreatorError> {
    validate_user_plugin_with_options(plugins_root, plugin_id, &ValidationOptions::default())
}

/// Validates a user plugin directory inside `plugins_root`, optionally running real
/// `cargo check`/`cargo build` verification for Rust plugins and real spawn + handshake +
/// `tools/list` + sample `tools/call` conformance verification for runnable process plugins.
pub fn validate_user_plugin_with_options(
    plugins_root: &Path,
    plugin_id: &str,
    options: &ValidationOptions,
) -> Result<PluginValidationReport, CreatorError> {
    validate_plugin_id(plugin_id)?;

    let mut checks = Vec::new();
    let mut errors = Vec::new();
    let mut conformance_passed = false;
    let mut discovered_tools = Vec::new();

    if !plugins_root.exists() {
        errors.push(format!(
            "plugins root `{}` does not exist",
            plugins_root.display()
        ));
        return Ok(PluginValidationReport {
            plugin_id: plugin_id.to_owned(),
            valid: false,
            checks,
            errors,
            conformance_passed,
            discovered_tools,
        });
    }

    let (sandbox, plugin_dir) = match contain_plugin_dir(plugins_root, plugin_id) {
        Ok(pair) => {
            checks.push("containment:ok".to_owned());
            pair
        }
        Err(CreatorError::PathEscape { path }) => {
            errors.push(format!("plugin path `{path}` escapes plugins root"));
            return Ok(PluginValidationReport {
                plugin_id: plugin_id.to_owned(),
                valid: false,
                checks,
                errors,
                conformance_passed,
                discovered_tools,
            });
        }
        Err(err) => return Err(err),
    };

    if !plugin_dir.exists() {
        errors.push(format!("plugin directory `{plugin_id}` does not exist"));
        return Ok(PluginValidationReport {
            plugin_id: plugin_id.to_owned(),
            valid: false,
            checks,
            errors,
            conformance_passed,
            discovered_tools,
        });
    }
    if !plugin_dir.is_dir() {
        errors.push(format!("plugin path `{plugin_id}` is not a directory"));
        return Ok(PluginValidationReport {
            plugin_id: plugin_id.to_owned(),
            valid: false,
            checks,
            errors,
            conformance_passed,
            discovered_tools,
        });
    }

    let parsed_manifest = if sandbox
        .resolve_existing(&format!("{plugin_id}/{MANIFEST_FILE_NAME}"))
        .is_ok()
    {
        checks.push(format!("required_file:{MANIFEST_FILE_NAME}:ok"));
        match read_manifest_from_sandbox(&sandbox, plugin_id) {
            Ok(manifest) => {
                validate_manifest(plugin_id, &manifest, &mut checks, &mut errors);
                Some(manifest)
            }
            Err(err) => {
                errors.push(format!("invalid `{MANIFEST_FILE_NAME}`: {err}"));
                None
            }
        }
    } else {
        errors.push(format!("missing required file `{MANIFEST_FILE_NAME}`"));
        None
    };

    let plugin_kind = parsed_manifest
        .as_ref()
        .map(|m| m.kind)
        .unwrap_or(UserPluginKind::RustCrate);

    match plugin_kind {
        UserPluginKind::RustCrate => {
            let has_cargo =
                check_required_file(&sandbox, plugin_id, "Cargo.toml", &mut checks, &mut errors);
            let has_lib = sandbox
                .resolve_existing(&format!("{plugin_id}/src/lib.rs"))
                .is_ok_and(|p| p.is_file());
            let has_main = sandbox
                .resolve_existing(&format!("{plugin_id}/src/main.rs"))
                .is_ok_and(|p| p.is_file());
            if has_lib {
                checks.push("required_file:src/lib.rs:ok".to_owned());
            } else if has_main {
                checks.push("required_file:src/main.rs:ok".to_owned());
            } else {
                errors.push("missing required file `src/lib.rs` (or `src/main.rs`)".to_owned());
            }
            if has_cargo {
                match sandbox.read_text_bounded(&format!("{plugin_id}/Cargo.toml"), None) {
                    Ok(read) => validate_cargo_toml(&read.content, &mut checks, &mut errors),
                    Err(err) => errors.push(format!("failed to read `Cargo.toml`: {err}")),
                }
            }
        }
        UserPluginKind::Process => {
            if let Some(manifest) = &parsed_manifest {
                validate_process_entrypoint(&plugin_dir, manifest, &mut checks, &mut errors);
            }
        }
    }

    scan_plugin_tree(&plugin_dir, &mut checks, &mut errors)?;

    // Run real build verification for Rust plugins if static checks passed and build check requested.
    if errors.is_empty() && options.run_build_check && plugin_kind == UserPluginKind::RustCrate {
        let build_bin = plugin_dir.join("src/main.rs").is_file();
        match run_cargo_build_check(&plugin_dir, build_bin, options.build_timeout_ms) {
            Ok(()) => checks.push(if build_bin {
                "build:cargo_build:ok".to_owned()
            } else {
                "build:cargo_check:ok".to_owned()
            }),
            Err(err) => errors.push(err),
        }
    }

    // Run real live process conformance probe (spawn + handshake + tools/list + safe probe).
    if errors.is_empty()
        && options.run_conformance_check
        && let Some(manifest) = &parsed_manifest
    {
        if resolve_plugin_entrypoint(&plugin_dir, manifest).is_some() {
            match run_process_conformance_check(&plugin_dir, manifest) {
                Ok(report) => {
                    conformance_passed = true;
                    discovered_tools = report.listed_tools;
                    checks.push("conformance:handshake:ok".to_owned());
                    checks.push("conformance:tools_list:ok".to_owned());
                    if let Some(probe) = report.probe_tool {
                        checks.push(format!("conformance:tool_probe:{probe}:ok"));
                    }
                }
                Err(CreatorError::ValidationFailed {
                    errors: conf_errs, ..
                }) => {
                    errors.extend(conf_errs);
                }
                Err(err) => {
                    errors.push(format!("conformance probe failed: {err}"));
                }
            }
        } else if (plugin_kind == UserPluginKind::Process
            || (!plugin_dir.join("src/main.rs").is_file() && manifest.entrypoint.is_none()))
            && (!manifest.tools.is_empty()
                || !manifest.context_providers.is_empty()
                || manifest.kind == UserPluginKind::Process)
        {
            errors.push(
                "conformance failed: plugin has no runnable entrypoint (`src/main.rs` binary or `manifest.entrypoint`)".to_owned(),
            );
        }
    }

    Ok(PluginValidationReport {
        plugin_id: plugin_id.to_owned(),
        valid: errors.is_empty(),
        checks,
        errors,
        conformance_passed,
        discovered_tools,
    })
}

fn check_required_file(
    sandbox: &lilia_plugin_workspace::WorkspaceSandbox,
    plugin_id: &str,
    required: &str,
    checks: &mut Vec<String>,
    errors: &mut Vec<String>,
) -> bool {
    let rel = format!("{plugin_id}/{required}");
    match sandbox.resolve_existing(&rel) {
        Ok(resolved) if resolved.is_file() => {
            checks.push(format!("required_file:{required}:ok"));
            true
        }
        Ok(_) => {
            errors.push(format!("required path `{required}` is not a regular file"));
            false
        }
        Err(_) => {
            errors.push(format!("missing required file `{required}`"));
            false
        }
    }
}

fn validate_process_entrypoint(
    plugin_dir: &Path,
    manifest: &UserPluginManifest,
    checks: &mut Vec<String>,
    errors: &mut Vec<String>,
) {
    let Some(entry) = manifest.entrypoint.as_ref() else {
        errors.push("process plugin manifest requires `entrypoint`".to_owned());
        return;
    };
    if entry.command.trim().is_empty() || entry.command.contains('\0') {
        errors.push("process plugin entrypoint `command` must not be empty".to_owned());
        return;
    }
    if entry.command.contains("..") {
        errors.push("process plugin entrypoint `command` must not contain `..`".to_owned());
        return;
    }
    for arg in &entry.args {
        if arg.contains("..") {
            errors.push(format!(
                "process plugin entrypoint arg `{arg}` must not contain `..`"
            ));
            return;
        }
        if let Some(rel) = arg.strip_prefix("./").or_else(|| arg.strip_prefix(".\\")) {
            let target = plugin_dir.join(rel);
            if !target.is_file() {
                errors.push(format!(
                    "process plugin entrypoint script `{arg}` does not exist inside plugin directory"
                ));
                return;
            }
            if let Ok(canon) = fs::canonicalize(&target)
                && !canon.starts_with(plugin_dir)
            {
                errors.push(format!(
                    "process plugin entrypoint script `{arg}` escapes plugin directory"
                ));
                return;
            }
        }
    }
    if let Some(rel) = entry
        .command
        .strip_prefix("./")
        .or_else(|| entry.command.strip_prefix(".\\"))
    {
        let target = plugin_dir.join(rel);
        if !target.is_file() {
            errors.push(format!(
                "process plugin executable `{}` does not exist inside plugin directory",
                entry.command
            ));
            return;
        }
    }
    checks.push("entrypoint:process:ok".to_owned());
}

fn run_cargo_build_check(
    plugin_dir: &Path,
    build_binary: bool,
    timeout_ms: u64,
) -> Result<(), String> {
    let subcmd = if build_binary { "build" } else { "check" };
    let mut cmd = Command::new("cargo");
    cmd.arg(subcmd)
        .arg("--target-dir")
        .arg(plugin_dir.join("target"))
        .env_remove("CARGO_TARGET_DIR")
        .current_dir(plugin_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    ProcessTreeGuard::configure_command(&mut cmd, true);

    let mut child = cmd
        .spawn()
        .map_err(|err| format!("failed spawning `cargo {subcmd}`: {err}"))?;
    let mut tree_guard = ProcessTreeGuard::attach(&child);
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1_000));
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let _ = stdout_thread.join();
                let stderr_bytes = stderr_thread.join().unwrap_or_default();
                if status.success() {
                    return Ok(());
                }
                let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_owned();
                return Err(format!("`cargo {subcmd}` failed: {stderr}"));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    tree_guard.terminate();
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_thread.join();
                    let _ = stderr_thread.join();
                    return Err(format!("`cargo {subcmd}` timed out after {timeout_ms}ms"));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(err) => {
                tree_guard.terminate();
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_thread.join();
                let _ = stderr_thread.join();
                return Err(format!("failed waiting on `cargo {subcmd}`: {err}"));
            }
        }
    }
}

fn validate_manifest(
    expected_plugin_id: &str,
    manifest: &UserPluginManifest,
    checks: &mut Vec<String>,
    errors: &mut Vec<String>,
) {
    if manifest.plugin_id != expected_plugin_id {
        errors.push(format!(
            "manifest plugin_id `{}` does not match directory `{expected_plugin_id}`",
            manifest.plugin_id
        ));
    } else {
        checks.push("manifest:plugin_id:ok".to_owned());
    }

    if manifest.name.trim().is_empty() {
        errors.push("manifest `name` must not be empty".to_owned());
    }
    if manifest.version.trim().is_empty() {
        errors.push("manifest `version` must not be empty".to_owned());
    }
    if manifest.description.trim().is_empty() {
        errors.push("manifest `description` must not be empty".to_owned());
    }

    if is_valid_v1_protocol_id(&manifest.protocol_id) {
        checks.push("manifest:protocol_v1:ok".to_owned());
    } else {
        errors.push(format!(
            "manifest `protocol_id` (`{}`) must be a non-empty `@1` versioned protocol id",
            manifest.protocol_id
        ));
    }

    for tool in &manifest.tools {
        if tool.trim().is_empty() || tool.chars().any(char::is_whitespace) {
            errors.push(format!(
                "manifest `tools` contains invalid tool identifier `{tool}`"
            ));
        } else if RESERVED_TOOL_NAMESPACES
            .iter()
            .any(|prefix| tool.starts_with(prefix))
        {
            errors.push(format!(
                "manifest `tools` entry `{tool}` collides with reserved built-in namespace"
            ));
        }
    }
    for provider in &manifest.context_providers {
        if provider.trim().is_empty() || provider.chars().any(char::is_whitespace) {
            errors.push(format!(
                "manifest `context_providers` contains invalid provider identifier `{provider}`"
            ));
        }
    }
}

fn is_valid_v1_protocol_id(protocol_id: &str) -> bool {
    let trimmed = protocol_id.trim();
    if trimmed != protocol_id || trimmed.chars().any(char::is_whitespace) {
        return false;
    }
    let Some(prefix) = trimmed.strip_suffix("@1") else {
        return false;
    };
    !prefix.is_empty()
}

fn validate_cargo_toml(content: &str, checks: &mut Vec<String>, errors: &mut Vec<String>) {
    let mut found_forbidden = BTreeSet::new();
    for token in content.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')) {
        let lower = token.to_ascii_lowercase();
        for forbidden in FORBIDDEN_CARGO_TOKENS {
            if lower == *forbidden
                || lower.starts_with(&format!("{forbidden}-"))
                || lower.starts_with(&format!("{forbidden}_"))
            {
                found_forbidden.insert(*forbidden);
            }
        }
    }

    if found_forbidden.is_empty() {
        checks.push("cargo_deps:rust_only:ok".to_owned());
    } else {
        let joined = found_forbidden.into_iter().collect::<Vec<_>>().join(", ");
        errors.push(format!(
            "`Cargo.toml` references forbidden web/JS dependencies: {joined}"
        ));
    }
}

fn scan_plugin_tree(
    plugin_root: &Path,
    checks: &mut Vec<String>,
    errors: &mut Vec<String>,
) -> Result<(), CreatorError> {
    let mut visited_dirs = BTreeSet::new();
    visited_dirs.insert(plugin_root.to_path_buf());
    let mut files = Vec::new();
    collect_files_contained(
        plugin_root,
        plugin_root,
        &mut visited_dirs,
        &mut files,
        errors,
    )?;
    files.sort();

    let mut web_violations = Vec::new();
    let mut security_violations = Vec::new();

    for file_path in files {
        let rel = file_path
            .strip_prefix(plugin_root)
            .unwrap_or(&file_path)
            .to_string_lossy()
            .replace('\\', "/");

        if is_forbidden_web_file(&file_path) {
            web_violations.push(rel.clone());
        }

        if let Ok(bytes) = fs::read(&file_path)
            && let Ok(text) = std::str::from_utf8(&bytes)
        {
            let lower = text.to_ascii_lowercase();
            for pattern in FORBIDDEN_ACL_PATTERNS {
                if lower.contains(pattern) {
                    security_violations.push(format!(
                        "`{rel}` contains forbidden OS ACL/privilege pattern `{pattern}`"
                    ));
                }
            }
            if contains_unsafe_usage(text) {
                security_violations.push(format!("`{rel}` contains forbidden `unsafe` construct"));
            }
        }
    }

    if web_violations.is_empty() {
        checks.push("files:no_web_assets:ok".to_owned());
    } else {
        errors.push(format!(
            "forbidden JS/TS/web files detected: {}",
            web_violations.join(", ")
        ));
    }

    if security_violations.is_empty() {
        checks.push("security:no_acl_or_unsafe:ok".to_owned());
    } else {
        errors.extend(security_violations);
    }

    Ok(())
}

fn collect_files_contained(
    plugin_root: &Path,
    dir: &Path,
    visited_dirs: &mut BTreeSet<PathBuf>,
    out: &mut Vec<PathBuf>,
    errors: &mut Vec<String>,
) -> Result<(), CreatorError> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir)? {
        entries.push(entry?);
    }
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let file_name = entry.file_name();
        if file_name == "target" || file_name == ".git" {
            continue;
        }
        let entry_path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            match fs::canonicalize(&entry_path) {
                Ok(target) if target.starts_with(plugin_root) => {
                    if target.is_dir() {
                        if visited_dirs.insert(target.clone()) {
                            collect_files_contained(
                                plugin_root,
                                &target,
                                visited_dirs,
                                out,
                                errors,
                            )?;
                        }
                    } else if target.is_file() {
                        out.push(target);
                    }
                }
                _ => {
                    errors.push(format!(
                        "symlink `{}` escapes plugin root or is dangling",
                        entry.file_name().to_string_lossy()
                    ));
                }
            }
        } else if file_type.is_dir() {
            let canon = fs::canonicalize(&entry_path)?;
            if canon.starts_with(plugin_root) && visited_dirs.insert(canon.clone()) {
                collect_files_contained(plugin_root, &canon, visited_dirs, out, errors)?;
            }
        } else if file_type.is_file() {
            out.push(entry_path);
        }
    }
    Ok(())
}

fn is_forbidden_web_file(path: &Path) -> bool {
    if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
        let lower_name = name.to_ascii_lowercase();
        if FORBIDDEN_WEB_FILENAMES.contains(&lower_name.as_str())
            || lower_name.starts_with("vite.config.")
        {
            return true;
        }
    }
    if let Some(ext) = path.extension().and_then(|s| s.to_str()) {
        let lower_ext = ext.to_ascii_lowercase();
        if FORBIDDEN_WEB_EXTENSIONS.contains(&lower_ext.as_str()) {
            return true;
        }
    }
    false
}

fn contains_unsafe_usage(text: &str) -> bool {
    let bytes = text.as_bytes();
    let needle = b"unsafe";
    let mut idx = 0usize;
    while let Some(pos) = text[idx..].find("unsafe") {
        let start = idx + pos;
        let end = start + needle.len();
        let left_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        if left_ok {
            let mut cursor = end;
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if cursor < bytes.len() {
                let rest = &text[cursor..];
                if rest.starts_with('{')
                    || starts_with_keyword(rest, "fn")
                    || starts_with_keyword(rest, "impl")
                    || starts_with_keyword(rest, "trait")
                    || starts_with_keyword(rest, "extern")
                {
                    return true;
                }
            }
        }
        idx = end;
    }
    false
}

fn starts_with_keyword(rest: &str, keyword: &str) -> bool {
    if !rest.starts_with(keyword) {
        return false;
    }
    let after = rest.as_bytes().get(keyword.len()).copied();
    after.is_none_or(|b| !is_ident_byte(b))
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

const fn default_build_timeout_ms() -> u64 {
    DEFAULT_BUILD_TIMEOUT_MS
}
