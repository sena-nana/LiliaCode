use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::CreatorError;
use crate::manifest::{
    MANIFEST_FILE_NAME, UserPluginManifest, contain_plugin_dir, read_manifest_from_sandbox,
    validate_plugin_id,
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

const FORBIDDEN_CARGO_TOKENS: &[&str] = &["tauri", "vue", "vite", "node", "nodejs"];

const FORBIDDEN_ACL_PATTERNS: &[&str] = &[
    "icacls",
    "takeown",
    "cacls",
    "set-acl",
    "setnamedsecurityinfo",
    "setfilesecurity",
    "createrestrictedtoken",
    "createappcontainerprofile",
];

/// Validation report for a single user plugin under `$LILIA_HOME/plugins/<plugin_id>/`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginValidationReport {
    pub plugin_id: String,
    pub valid: bool,
    pub checks: Vec<String>,
    pub errors: Vec<String>,
}

/// Validates a user plugin directory inside `plugins_root`.
///
/// Verifies canonical containment, `manifest.json` schema and `@1` protocol id,
/// `Cargo.toml` and `src/lib.rs` presence, absence of JS/TS/web assets or
/// `tauri`/`vue`/`vite`/`node` dependencies, and absence of OS ACL / `unsafe` patterns.
pub fn validate_user_plugin(
    plugins_root: &Path,
    plugin_id: &str,
) -> Result<PluginValidationReport, CreatorError> {
    validate_plugin_id(plugin_id)?;

    let mut checks = Vec::new();
    let mut errors = Vec::new();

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
        });
    }
    if !plugin_dir.is_dir() {
        errors.push(format!("plugin path `{plugin_id}` is not a directory"));
        return Ok(PluginValidationReport {
            plugin_id: plugin_id.to_owned(),
            valid: false,
            checks,
            errors,
        });
    }

    for required in [MANIFEST_FILE_NAME, "Cargo.toml", "src/lib.rs"] {
        let rel = format!("{plugin_id}/{required}");
        match sandbox.resolve_existing(&rel) {
            Ok(resolved) if resolved.is_file() => {
                checks.push(format!("required_file:{required}:ok"));
            }
            Ok(_) => {
                errors.push(format!("required path `{required}` is not a regular file"));
            }
            Err(_) => {
                errors.push(format!("missing required file `{required}`"));
            }
        }
    }

    if sandbox
        .resolve_existing(&format!("{plugin_id}/{MANIFEST_FILE_NAME}"))
        .is_ok()
    {
        match read_manifest_from_sandbox(&sandbox, plugin_id) {
            Ok(manifest) => {
                validate_manifest(plugin_id, &manifest, &mut checks, &mut errors);
            }
            Err(err) => {
                errors.push(format!("invalid `{MANIFEST_FILE_NAME}`: {err}"));
            }
        }
    }

    if sandbox
        .resolve_existing(&format!("{plugin_id}/Cargo.toml"))
        .is_ok()
    {
        match sandbox.read_text_bounded(&format!("{plugin_id}/Cargo.toml"), None) {
            Ok(read) => {
                validate_cargo_toml(&read.content, &mut checks, &mut errors);
            }
            Err(err) => {
                errors.push(format!("failed to read `Cargo.toml`: {err}"));
            }
        }
    }

    scan_plugin_tree(&plugin_dir, &mut checks, &mut errors)?;

    Ok(PluginValidationReport {
        plugin_id: plugin_id.to_owned(),
        valid: errors.is_empty(),
        checks,
        errors,
    })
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
            if contains_unsafe_block(text) {
                security_violations.push(format!("`{rel}` contains forbidden `unsafe {{` block"));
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

fn contains_unsafe_block(text: &str) -> bool {
    if text.contains("unsafe {") || text.contains("unsafe{") {
        return true;
    }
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
            if cursor < bytes.len() && bytes[cursor] == b'{' {
                return true;
            }
        }
        idx = end;
    }
    false
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}
