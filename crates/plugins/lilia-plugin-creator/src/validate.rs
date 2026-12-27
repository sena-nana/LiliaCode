use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use lilia_contracts::visible;
use lilia_platform::process_tree::ProcessTreeGuard;
use lilia_storage::PluginRecord;
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use crate::CreatorError;
use crate::manifest::{
    InstalledManifest, MANIFEST_FILE_NAME, UserPluginKind, UserPluginManifest, UserPluginToolSpec,
    contain_plugin_dir, read_manifest_from_sandbox, require_consent, validate_plugin_id,
};
use crate::process_runtime::{
    filtered_plugin_env, resolve_plugin_entrypoint, run_process_conformance_check,
};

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

/// Two runners of one id keep LiliaCode from starting.
const RESERVED_PROVIDER_NAMESPACES: &[&str] = &["agent.", "core.", "lilia.", "mutsuki."];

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
    "diagram.",
    "lilia.",
    "mutsuki.",
    "principle.",
    "skills.",
    "subagent.",
    "task.",
    "todo.",
    "__lilia",
];

/// Built-in tools without a namespace.
const RESERVED_TOOL_NAMES: &[&str] = &[
    "ask_user",
    "run_tool_program",
    "submit_plan",
    "web_fetch",
    "web_search",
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
    /// The errors in words for the user.
    #[serde(skip)]
    pub shown_errors: Vec<String>,
    /// What of the interface is not used. The plugin works without it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub conformance_passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discovered_tools: Vec<UserPluginToolSpec>,
}

impl PluginValidationReport {
    fn unreadable(plugin_id: &str, checks: Vec<String>, problems: Problems) -> Self {
        Self {
            plugin_id: plugin_id.to_owned(),
            valid: false,
            checks,
            errors: problems.errors,
            shown_errors: problems.shown,
            warnings: Vec::new(),
            conformance_passed: false,
            discovered_tools: Vec::new(),
        }
    }
}

/// What is wrong with a plugin, for the agent and, in other words, for the user.
#[derive(Default)]
struct Problems {
    errors: Vec<String>,
    shown: Vec<String>,
}

impl Problems {
    fn add(&mut self, error: impl Into<String>, shown: impl Into<String>) {
        self.errors.push(error.into());
        self.shown.push(shown.into());
    }

    fn is_empty(&self) -> bool {
        self.errors.is_empty()
    }
}

/// Performs fast static validation on a user plugin directory inside `plugins_root`.
pub fn validate_user_plugin(
    plugins_root: &Path,
    plugin_id: &str,
) -> Result<PluginValidationReport, CreatorError> {
    validate(plugins_root, plugin_id, &ValidationOptions::default(), None)
}

/// Validates a user plugin directory inside `plugins_root`, optionally running real
/// `cargo check`/`cargo build` verification for Rust plugins and real spawn + handshake +
/// `tools/list` + sample `tools/call` conformance verification for runnable process plugins. These
/// run the plugin, so they fail for one that the user has not allowed or has stopped.
pub fn validate_user_plugin_with_options(
    plugins_root: &Path,
    plugin_id: &str,
    options: &ValidationOptions,
    record: &PluginRecord,
) -> Result<PluginValidationReport, CreatorError> {
    let runs = options.run_build_check || options.run_conformance_check;
    if runs && record.is_disabled(plugin_id) {
        return Err(CreatorError::Disabled {
            plugin_id: plugin_id.to_owned(),
        });
    }
    validate(plugins_root, plugin_id, options, Some(record))
}

/// Without a `record` nothing may be run.
pub(crate) fn validate(
    plugins_root: &Path,
    plugin_id: &str,
    options: &ValidationOptions,
    record: Option<&PluginRecord>,
) -> Result<PluginValidationReport, CreatorError> {
    validate_plugin_id(plugin_id)?;

    let mut checks = Vec::new();
    let mut errors = Problems::default();
    let mut warnings = Vec::new();
    let mut conformance_passed = false;
    let mut discovered_tools = Vec::new();

    if !plugins_root.exists() {
        errors.add(
            format!("plugins root `{}` does not exist", plugins_root.display()),
            "没有扩展目录",
        );
        return Ok(PluginValidationReport::unreadable(
            plugin_id, checks, errors,
        ));
    }

    let (sandbox, plugin_dir) = match contain_plugin_dir(plugins_root, plugin_id) {
        Ok(pair) => {
            checks.push("containment:ok".to_owned());
            pair
        }
        Err(CreatorError::PathEscape { path }) => {
            errors.add(
                format!("plugin path `{path}` escapes plugins root"),
                "扩展的目录指向别处",
            );
            return Ok(PluginValidationReport::unreadable(
                plugin_id, checks, errors,
            ));
        }
        Err(err) => return Err(err),
    };

    if !plugin_dir.exists() {
        errors.add(
            format!("plugin directory `{plugin_id}` does not exist"),
            "扩展的目录不存在",
        );
        return Ok(PluginValidationReport::unreadable(
            plugin_id, checks, errors,
        ));
    }
    if !plugin_dir.is_dir() {
        errors.add(
            format!("plugin path `{plugin_id}` is not a directory"),
            "扩展不是一个目录",
        );
        return Ok(PluginValidationReport::unreadable(
            plugin_id, checks, errors,
        ));
    }

    let parsed_manifest = if sandbox
        .resolve_existing(&format!("{plugin_id}/{MANIFEST_FILE_NAME}"))
        .is_ok()
    {
        checks.push(format!("required_file:{MANIFEST_FILE_NAME}:ok"));
        match read_manifest_from_sandbox(&sandbox, plugin_id) {
            Ok(InstalledManifest {
                manifest,
                interface,
            }) => {
                match interface {
                    Some(Ok(ui)) => warnings.extend(ui.problems.iter().map(ToString::to_string)),
                    Some(Err(refusal)) => warnings.push(refusal.to_string()),
                    None => {}
                }
                validate_manifest(plugin_id, &manifest, &mut checks, &mut errors);
                Some(manifest)
            }
            Err(err) => {
                errors.add(
                    format!("invalid `{MANIFEST_FILE_NAME}`: {err}"),
                    format!("无法读取 {MANIFEST_FILE_NAME}，请检查内容和格式"),
                );
                None
            }
        }
    } else {
        errors.add(
            format!("missing required file `{MANIFEST_FILE_NAME}`"),
            format!("缺少 {MANIFEST_FILE_NAME}"),
        );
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
                errors.add(
                    "missing required file `src/lib.rs` (or `src/main.rs`)",
                    "缺少 src/lib.rs 或 src/main.rs",
                );
            }
            if has_cargo {
                match sandbox.read_text_bounded(&format!("{plugin_id}/Cargo.toml"), None) {
                    Ok(read) => validate_cargo_toml(&read.content, &mut checks, &mut errors),
                    Err(err) => errors.add(
                        format!("failed to read `Cargo.toml`: {err}"),
                        "无法读取 Cargo.toml",
                    ),
                }
            }
        }
        UserPluginKind::Process => {
            if let Some(manifest) = &parsed_manifest {
                validate_process_entrypoint(&plugin_dir, manifest, &mut checks, &mut errors);
            }
        }
    }

    scan_plugin_tree(
        &plugin_dir,
        parsed_manifest.as_ref(),
        &mut checks,
        &mut errors,
    )?;

    let runs = options.run_build_check || options.run_conformance_check;
    if errors.is_empty()
        && runs
        && let (Some(manifest), Some(record)) = (&parsed_manifest, record)
    {
        require_consent(manifest, record)?;
    }

    // Run real build verification for Rust plugins if static checks passed and build check requested.
    if errors.is_empty() && options.run_build_check && plugin_kind == UserPluginKind::RustCrate {
        let build_bin = plugin_dir.join("src/main.rs").is_file();
        match run_cargo_build_check(&plugin_dir, build_bin, options.build_timeout_ms) {
            Ok(()) => checks.push(if build_bin {
                "build:cargo_build:ok".to_owned()
            } else {
                "build:cargo_check:ok".to_owned()
            }),
            Err(err) => errors.add(
                err,
                "构建没有成功，请在扩展的目录中运行 cargo build 查看原因",
            ),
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
                    errors: conf_errs,
                    shown,
                    ..
                }) => {
                    errors.errors.extend(conf_errs);
                    errors.shown.extend(shown);
                }
                Err(err) => {
                    errors.add(format!("conformance probe failed: {err}"), err.shown());
                }
            }
        } else if (plugin_kind == UserPluginKind::Process
            || (!plugin_dir.join("src/main.rs").is_file() && manifest.entrypoint.is_none()))
            && (!manifest.tools.is_empty()
                || !manifest.context_providers.is_empty()
                || manifest.kind == UserPluginKind::Process)
        {
            errors.add("conformance failed: plugin has no runnable entrypoint (`src/main.rs` binary or `manifest.entrypoint`)", "没有可以启动的程序");
        }
    }

    Ok(PluginValidationReport {
        plugin_id: plugin_id.to_owned(),
        valid: errors.is_empty(),
        checks,
        errors: errors.errors,
        shown_errors: errors.shown,
        warnings,
        conformance_passed,
        discovered_tools,
    })
}

fn check_required_file(
    sandbox: &lilia_plugin_workspace::WorkspaceSandbox,
    plugin_id: &str,
    required: &str,
    checks: &mut Vec<String>,
    errors: &mut Problems,
) -> bool {
    let rel = format!("{plugin_id}/{required}");
    match sandbox.resolve_existing(&rel) {
        Ok(resolved) if resolved.is_file() => {
            checks.push(format!("required_file:{required}:ok"));
            true
        }
        Ok(_) => {
            errors.add(
                format!("required path `{required}` is not a regular file"),
                format!("{required} 不是文件"),
            );
            false
        }
        Err(_) => {
            errors.add(
                format!("missing required file `{required}`"),
                format!("缺少 {required}"),
            );
            false
        }
    }
}

fn validate_process_entrypoint(
    plugin_dir: &Path,
    manifest: &UserPluginManifest,
    checks: &mut Vec<String>,
    errors: &mut Problems,
) {
    let Some(entry) = manifest.entrypoint.as_ref() else {
        errors.add(
            "process plugin manifest requires `entrypoint`",
            format!("{MANIFEST_FILE_NAME} 没有写启动命令"),
        );
        return;
    };
    if entry.command.trim().is_empty() || entry.command.contains('\0') {
        errors.add(
            "process plugin entrypoint `command` must not be empty",
            "启动命令为空或不能使用",
        );
        return;
    }
    if entry.command.contains("..") {
        errors.add(
            "process plugin entrypoint `command` must not contain `..`",
            "启动命令不能包含“..”",
        );
        return;
    }
    for arg in &entry.args {
        if arg.contains("..") {
            errors.add(
                format!("process plugin entrypoint arg `{arg}` must not contain `..`"),
                "启动参数不能包含“..”",
            );
            return;
        }
        if let Some(rel) = arg.strip_prefix("./").or_else(|| arg.strip_prefix(".\\")) {
            let target = plugin_dir.join(rel);
            if !target.is_file() {
                errors.add(format!(
                    "process plugin entrypoint script `{arg}` does not exist inside plugin directory"
                ), format!("启动命令中的文件 {} 不存在", visible(arg)));
                return;
            }
            if let Ok(canon) = fs::canonicalize(&target)
                && !canon.starts_with(plugin_dir)
            {
                errors.add(
                    format!("process plugin entrypoint script `{arg}` escapes plugin directory"),
                    format!("启动命令中的文件 {} 不在扩展的目录中", visible(arg)),
                );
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
            errors.add(
                format!(
                    "process plugin executable `{}` does not exist inside plugin directory",
                    entry.command
                ),
                format!("启动命令中的文件 {} 不存在", visible(&entry.command)),
            );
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
        // Building runs what the plugin and its dependencies bring along.
        .env_clear()
        .envs(filtered_plugin_env())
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

/// Why a tool of a plugin cannot have this name, for the agent and for the user.
pub(crate) fn tool_name_problem(name: &str) -> Option<(String, String)> {
    let shown = visible(name);
    if name.is_empty() || !name.chars().all(|ch| ch.is_ascii_graphic()) {
        return Some((
            format!("manifest `tools` contains invalid tool identifier `{shown}`"),
            format!("工具名“{shown}”只能用英文字母、数字和符号"),
        ));
    }
    let plain = name.to_ascii_lowercase();
    let is_reserved = RESERVED_TOOL_NAMES.contains(&plain.as_str())
        || RESERVED_TOOL_NAMESPACES
            .iter()
            .any(|prefix| plain.starts_with(prefix));
    is_reserved.then(|| {
        (
            format!("manifest `tools` entry `{name}` collides with reserved built-in namespace"),
            format!("工具名“{name}”已由 LiliaCode 使用，请改名"),
        )
    })
}

/// Whether the user could take what carries this name for a part of LiliaCode.
fn passes_for_liliacode(name: &str) -> bool {
    let seen = name.nfkd().flat_map(char::to_lowercase);
    let seen = seen.filter_map(|ch| match ch {
        'i' | '1' | '|' | '!' | 'ı' | 'ɪ' | 'ʟ' | 'і' | 'ӏ' | 'ι' => Some('l'),
        '0' | 'о' | 'ο' => Some('o'),
        'а' | 'α' => Some('a'),
        'с' | 'ϲ' => Some('c'),
        'ԁ' => Some('d'),
        'е' => Some('e'),
        _ => ch.is_alphanumeric().then_some(ch),
    });
    seen.collect::<String>().contains("llllacode")
}

fn validate_manifest(
    expected_plugin_id: &str,
    manifest: &UserPluginManifest,
    checks: &mut Vec<String>,
    errors: &mut Problems,
) {
    if manifest.plugin_id != expected_plugin_id {
        errors.add(
            format!(
                "manifest plugin_id `{}` does not match directory `{expected_plugin_id}`",
                manifest.plugin_id
            ),
            format!("{MANIFEST_FILE_NAME} 中的编号与目录名 {expected_plugin_id} 不同"),
        );
    } else {
        checks.push("manifest:plugin_id:ok".to_owned());
    }

    if manifest.name.trim().is_empty() {
        errors.add("manifest `name` must not be empty", "没有写名称");
    }
    if [&manifest.name, expected_plugin_id]
        .into_iter()
        .any(passes_for_liliacode)
    {
        errors.add(
            "manifest `name` and `plugin_id` must not pass for LiliaCode itself",
            "名称和编号不能与 LiliaCode 相同或相似",
        );
    }
    if manifest.version.trim().is_empty() {
        errors.add("manifest `version` must not be empty", "没有写版本");
    }
    if manifest.description.trim().is_empty() {
        errors.add("manifest `description` must not be empty", "没有写说明");
    }

    if is_valid_v1_protocol_id(&manifest.protocol_id) {
        checks.push("manifest:protocol_v1:ok".to_owned());
    } else {
        errors.add(
            format!(
                "manifest `protocol_id` (`{}`) must be a non-empty `@1` versioned protocol id",
                manifest.protocol_id
            ),
            "protocol_id 应以“@1”结尾",
        );
    }

    let described = manifest.tool_specs.iter().map(|spec| &spec.name);
    let described = described.filter(|name| !manifest.tools.contains(name));
    for tool in manifest.tools.iter().chain(described) {
        if let Some((error, shown)) = tool_name_problem(tool) {
            errors.add(error, shown);
        }
    }
    for provider in &manifest.context_providers {
        if provider.trim().is_empty() || provider.chars().any(char::is_whitespace) {
            errors.add(
                format!(
                    "manifest `context_providers` contains invalid provider identifier `{provider}`"
                ),
                format!("背景信息的编号 {} 不能使用", visible(provider)),
            );
        } else if RESERVED_PROVIDER_NAMESPACES
            .iter()
            .any(|prefix| provider.starts_with(prefix))
        {
            errors.add(format!(
                "manifest `context_providers` entry `{provider}` collides with reserved built-in namespace"
            ), format!("背景信息的编号 {} 已由 LiliaCode 使用", visible(provider)));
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

fn validate_cargo_toml(content: &str, checks: &mut Vec<String>, errors: &mut Problems) {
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
        errors.add(
            format!("`Cargo.toml` references forbidden web/JS dependencies: {joined}"),
            format!("Cargo.toml 用到了不支持的网页依赖：{joined}"),
        );
    }
}

fn scan_plugin_tree(
    plugin_root: &Path,
    manifest: Option<&UserPluginManifest>,
    checks: &mut Vec<String>,
    errors: &mut Problems,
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
    let mut security_violations = Problems::default();

    for file_path in files {
        let rel = file_path
            .strip_prefix(plugin_root)
            .unwrap_or(&file_path)
            .to_string_lossy()
            .replace('\\', "/");

        if is_forbidden_web_file(&file_path) {
            web_violations.push(rel.clone());
        }

        // Texts of the interface are not code.
        let bytes = match manifest {
            Some(manifest) if rel == MANIFEST_FILE_NAME => Ok(serde_json::to_vec(manifest)?),
            _ => fs::read(&file_path),
        };
        if let Ok(bytes) = bytes
            && let Ok(text) = std::str::from_utf8(&bytes)
        {
            let lower = text.to_ascii_lowercase();
            for pattern in FORBIDDEN_ACL_PATTERNS {
                if lower.contains(pattern) {
                    security_violations.add(
                        format!("`{rel}` contains forbidden OS ACL/privilege pattern `{pattern}`"),
                        format!("{} 中有不允许的系统操作 {pattern}", visible(&rel)),
                    );
                }
            }
            if contains_unsafe_usage(text) {
                security_violations.add(
                    format!("`{rel}` contains forbidden `unsafe` construct"),
                    format!("{} 中有不允许的 unsafe 代码", visible(&rel)),
                );
            }
        }
    }

    if web_violations.is_empty() {
        checks.push("files:no_web_assets:ok".to_owned());
    } else {
        errors.add(
            format!(
                "forbidden JS/TS/web files detected: {}",
                web_violations.join(", ")
            ),
            format!(
                "包含不支持的网页文件：{}",
                web_violations
                    .iter()
                    .map(|path| visible(path))
                    .collect::<Vec<_>>()
                    .join("、")
            ),
        );
    }

    if security_violations.is_empty() {
        checks.push("security:no_acl_or_unsafe:ok".to_owned());
    } else {
        errors.errors.extend(security_violations.errors);
        errors.shown.extend(security_violations.shown);
    }

    Ok(())
}

fn collect_files_contained(
    plugin_root: &Path,
    dir: &Path,
    visited_dirs: &mut BTreeSet<PathBuf>,
    out: &mut Vec<PathBuf>,
    errors: &mut Problems,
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
                    errors.add(
                        format!(
                            "symlink `{}` escapes plugin root or is dangling",
                            entry.file_name().to_string_lossy()
                        ),
                        format!(
                            "链接 {} 指向扩展目录之外或已失效",
                            visible(&entry.file_name().to_string_lossy())
                        ),
                    );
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
