use std::fs;
use std::path::{Path, PathBuf};

use lilia_plugin_workspace::WorkspaceSandbox;
use serde::{Deserialize, Serialize};

use crate::CreatorError;

/// Canonical manifest filename stored inside each user plugin directory.
pub const MANIFEST_FILE_NAME: &str = "manifest.json";

/// Minimum allowed length of a user plugin identifier.
pub const MIN_PLUGIN_ID_LEN: usize = 2;
/// Maximum allowed length of a user plugin identifier.
pub const MAX_PLUGIN_ID_LEN: usize = 48;

/// Declarative manifest describing a user plugin stored under `$LILIA_HOME/plugins/<plugin_id>/`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserPluginManifest {
    pub plugin_id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub protocol_id: String,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub context_providers: Vec<String>,
}

/// Summary view of a discovered user plugin directory and its validation status.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserPluginSummary {
    pub plugin_id: String,
    pub name: String,
    pub version: String,
    pub path: String,
    pub valid: bool,
    pub errors: Vec<String>,
}

/// Strictly validates a user plugin identifier (`a-z0-9-_`, 2..=48 chars, no separators or `..`).
pub fn validate_plugin_id(plugin_id: &str) -> Result<(), CreatorError> {
    if plugin_id.is_empty() {
        return Err(CreatorError::InvalidPluginId {
            plugin_id: plugin_id.to_owned(),
            reason: "plugin_id must not be empty".to_owned(),
        });
    }
    if plugin_id.contains("..") {
        return Err(CreatorError::InvalidPluginId {
            plugin_id: plugin_id.to_owned(),
            reason: "plugin_id must not contain `..`".to_owned(),
        });
    }
    if plugin_id.contains('/') || plugin_id.contains('\\') || plugin_id.contains(':') {
        return Err(CreatorError::InvalidPluginId {
            plugin_id: plugin_id.to_owned(),
            reason: "plugin_id must not contain path separators".to_owned(),
        });
    }
    let len = plugin_id.len();
    if !(MIN_PLUGIN_ID_LEN..=MAX_PLUGIN_ID_LEN).contains(&len) {
        return Err(CreatorError::InvalidPluginId {
            plugin_id: plugin_id.to_owned(),
            reason: format!(
                "plugin_id length must be between {MIN_PLUGIN_ID_LEN} and {MAX_PLUGIN_ID_LEN} characters"
            ),
        });
    }
    if !plugin_id
        .bytes()
        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'))
    {
        return Err(CreatorError::InvalidPluginId {
            plugin_id: plugin_id.to_owned(),
            reason: "plugin_id may only contain lowercase ASCII letters, digits, `-`, and `_`"
                .to_owned(),
        });
    }
    Ok(())
}

/// Resolves and canonicalizes `plugins_root` and checks that `plugin_id` stays strictly contained.
pub(crate) fn contain_plugin_dir(
    plugins_root: &Path,
    plugin_id: &str,
) -> Result<(WorkspaceSandbox, PathBuf), CreatorError> {
    validate_plugin_id(plugin_id)?;
    let sandbox = WorkspaceSandbox::new(plugins_root)?;
    let candidate = sandbox.root().join(plugin_id);
    if !candidate.starts_with(sandbox.root()) {
        return Err(CreatorError::PathEscape {
            path: candidate.display().to_string(),
        });
    }
    if candidate.exists() {
        let canonical_dir = fs::canonicalize(&candidate)?;
        if !canonical_dir.starts_with(sandbox.root())
            || canonical_dir.parent() != Some(sandbox.root())
        {
            return Err(CreatorError::PathEscape {
                path: candidate.display().to_string(),
            });
        }
        return Ok((sandbox, canonical_dir));
    }
    Ok((sandbox, candidate))
}

/// Reads and parses `manifest.json` from a contained user plugin directory.
pub(crate) fn read_manifest_from_sandbox(
    sandbox: &WorkspaceSandbox,
    plugin_id: &str,
) -> Result<UserPluginManifest, CreatorError> {
    let rel_manifest = format!("{plugin_id}/{MANIFEST_FILE_NAME}");
    let read = sandbox.read_text_bounded(&rel_manifest, None)?;
    let manifest: UserPluginManifest = serde_json::from_str(&read.content)?;
    Ok(manifest)
}
