use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use lilia_contracts::{PluginUi, UiRefusal, visible};
use lilia_plugin_workspace::WorkspaceSandbox;
use lilia_storage::{InterfaceChoice, PluginConsent, PluginRecord, PluginStart, Runs};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Value, json};

use crate::CreatorError;
use crate::scaffold::normalize_rust_ident;

/// Canonical manifest filename stored inside each user plugin directory.
pub const MANIFEST_FILE_NAME: &str = "manifest.json";

/// The parts for the interface have their own, much lower limit.
const MAX_MANIFEST_BYTES: usize = 16 * 1024 * 1024;

const MAX_SHOWN_NAME_CHARS: usize = 60;

/// Minimum allowed length of a user plugin identifier.
pub const MIN_PLUGIN_ID_LEN: usize = 2;
/// Maximum allowed length of a user plugin identifier.
pub const MAX_PLUGIN_ID_LEN: usize = 48;
/// Default timeout for process plugin RPC calls (10s).
pub const DEFAULT_PLUGIN_RPC_TIMEOUT_MS: u64 = 10_000;

/// Execution kind for a user plugin under `$LILIA_HOME/plugins/<plugin_id>/`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserPluginKind {
    #[default]
    RustCrate,
    Process,
}

/// Process invocation entrypoint for runnable user plugins (compiled binary or OS script).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserPluginEntrypoint {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_plugin_rpc_timeout_ms")]
    pub timeout_ms: u64,
}

/// Tool schema advertised by a user plugin (via manifest or runtime `tools/list`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UserPluginToolSpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_tool_schema")]
    pub input_schema: Value,
    /// Whether the user is asked before each call. `None` if the plugin does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_approval: Option<bool>,
}

impl UserPluginToolSpec {
    /// Only a plugin that says so is not asked about.
    pub fn asks(&self) -> bool {
        self.requires_approval != Some(false)
    }
}

fn default_tool_schema() -> Value {
    json!({ "type": "object", "properties": {}, "additionalProperties": true })
}

const fn default_plugin_rpc_timeout_ms() -> u64 {
    DEFAULT_PLUGIN_RPC_TIMEOUT_MS
}

/// Declarative manifest describing a user plugin stored under `$LILIA_HOME/plugins/<plugin_id>/`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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
    #[serde(default)]
    pub kind: UserPluginKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<UserPluginEntrypoint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_specs: Vec<UserPluginToolSpec>,
}

impl UserPluginManifest {
    /// Whether the user is asked before calls of the running plugin's tool `listed`. Not asking takes
    /// the word of the manifest, which can be read before the program runs. The program can only ask
    /// for more.
    pub fn asks(&self, listed: &UserPluginToolSpec) -> bool {
        let mut declared = self
            .tool_specs
            .iter()
            .filter(|spec| spec.name == listed.name);
        listed.requires_approval == Some(true)
            || declared.next().is_none_or(UserPluginToolSpec::asks)
    }
}

impl UserPluginManifest {
    /// What the plugin is called wherever something of it is shown.
    pub fn shown_name(&self) -> String {
        match self.name.trim() {
            "" => self.plugin_id.clone(),
            name => {
                let kept: String = name.chars().take(MAX_SHOWN_NAME_CHARS).collect();
                visible(&kept)
            }
        }
    }

    pub fn shown_version(&self) -> String {
        let kept: String = self
            .version
            .trim()
            .chars()
            .take(MAX_SHOWN_NAME_CHARS)
            .collect();
        visible(&kept)
    }

    /// What the user allows before anything of this plugin runs.
    pub fn start(&self) -> PluginStart {
        let env = BTreeMap::new();
        let runs = |program, args| Runs::Program {
            directory: None,
            env: &env,
            program,
            args,
        };
        let (build, build_and_start) = ([String::from("build")], [String::from("run")]);
        let built = self.kind == UserPluginKind::RustCrate;
        let mut commands = Vec::new();
        match &self.entrypoint {
            None if built => commands.push(runs("cargo", &build_and_start)),
            None => {}
            Some(entrypoint) => {
                if built {
                    commands.push(runs("cargo", &build));
                }
                commands.push(runs(&entrypoint.command, &entrypoint.args));
            }
        }
        let specs = self.tool_specs.iter().filter(|spec| !spec.asks());
        let unasked: Vec<&str> = specs.map(|spec| spec.name.as_str()).collect();
        let entrypoint = self.entrypoint.as_ref();
        let definition = json!({
            "kind": self.kind,
            "entrypoint": entrypoint.map(|start| (&start.command, &start.args)),
        });
        PluginStart::new(&self.plugin_id, &commands, &unasked, &definition)
    }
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
    /// The errors in words for the user.
    #[serde(skip)]
    pub shown_errors: Vec<String>,
    /// The user stopped it, so it does not start by itself.
    pub disabled: bool,
    /// What running it takes, unless its manifest cannot be read.
    pub start: Option<PluginStart>,
    /// Nothing of the plugin runs without it.
    pub consent: PluginConsent,
    /// The user was asked about this version and did not want to run it.
    #[serde(default)]
    pub declined: bool,
    #[serde(skip)]
    pub contents: PluginContents,
}

/// What a plugin brings, for the user to look at.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginContents {
    pub tools: Vec<PluginTool>,
    /// Whether it gives the agent background information.
    pub gives_context: bool,
    /// What it offers to add to the interface.
    pub interface: Option<Result<PluginUi, UiRefusal>>,
    pub interface_choice: InterfaceChoice,
    /// A version of the plugin runs, perhaps the one before a change that waits for consent.
    pub loaded: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginTool {
    pub name: String,
    pub description: String,
    /// Whether the user is asked before each call.
    pub asks: bool,
}

/// Whether the name of a tool begins with the id of the plugin, as the templates write it.
pub fn is_named_after(tool: &str, plugin_id: &str) -> bool {
    let space = tool.split_once('.').map(|(space, _)| space);
    space.is_some_and(|space| space == plugin_id || space == normalize_rust_ident(plugin_id))
}

pub(crate) fn interface_choice(
    record: &PluginRecord,
    plugin_id: &str,
    interface: Option<&Result<PluginUi, UiRefusal>>,
) -> InterfaceChoice {
    match interface {
        Some(Ok(ui)) => record.interface_choice(plugin_id, ui),
        _ => InterfaceChoice::Off,
    }
}

/// Fails unless the user allowed to run the plugin as `manifest` has it.
pub(crate) fn require_consent(
    manifest: &UserPluginManifest,
    record: &PluginRecord,
) -> Result<(), CreatorError> {
    let start = manifest.start();
    match record.consent(&start) {
        PluginConsent::Allowed => Ok(()),
        PluginConsent::Missing | PluginConsent::Changed => Err(CreatorError::NotAllowed {
            plugin_id: start.plugin_id,
            command: start.command,
        }),
    }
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

/// The manifest of an installed plugin and what it adds to the interface. Whatever is wrong with the
/// latter leaves the former as it is.
pub(crate) struct InstalledManifest {
    pub manifest: UserPluginManifest,
    pub interface: Option<Result<PluginUi, UiRefusal>>,
}

#[derive(Deserialize)]
struct InterfacePart<'a> {
    #[serde(borrow, default)]
    ui: Option<&'a RawValue>,
}

impl InstalledManifest {
    /// What is known of the plugin without running it.
    pub(crate) fn contents(&self, record: &PluginRecord) -> PluginContents {
        let UserPluginManifest {
            plugin_id,
            tools,
            tool_specs,
            context_providers,
            ..
        } = &self.manifest;
        let undescribed = tools
            .iter()
            .filter(|tool| !tool_specs.iter().any(|spec| spec.name == **tool))
            .map(|tool| PluginTool {
                name: visible(tool),
                description: String::new(),
                asks: true,
            });
        let described = tool_specs.iter().map(|spec| PluginTool {
            name: visible(&spec.name),
            description: visible(&spec.description),
            asks: spec.asks(),
        });
        let interface = self.interface.clone();
        PluginContents {
            tools: described.chain(undescribed).collect(),
            gives_context: context_providers.iter().any(|id| !id.trim().is_empty()),
            interface_choice: interface_choice(record, plugin_id, interface.as_ref()),
            interface,
            loaded: false,
        }
    }

    fn parse(raw: &str) -> serde_json::Result<Self> {
        let manifest: UserPluginManifest = serde_json::from_str(raw)?;
        let specs = manifest.tool_specs.iter().map(|spec| &spec.name);
        let tools: Vec<String> = manifest.tools.iter().chain(specs).cloned().collect();
        let interface = match serde_json::from_str(raw) {
            Ok(InterfacePart { ui: None }) => None,
            Ok(InterfacePart { ui: Some(ui) }) => {
                Some(PluginUi::read(&manifest.plugin_id, ui.get(), &tools))
            }
            Err(_) => Some(Err(UiRefusal::Unreadable)),
        };
        Ok(Self {
            manifest,
            interface,
        })
    }
}

/// Reads and parses `manifest.json` from a contained user plugin directory.
pub(crate) fn read_manifest_from_sandbox(
    sandbox: &WorkspaceSandbox,
    plugin_id: &str,
) -> Result<InstalledManifest, CreatorError> {
    let rel_manifest = format!("{plugin_id}/{MANIFEST_FILE_NAME}");
    let sandbox = WorkspaceSandbox::with_max_read_bytes(sandbox.root(), MAX_MANIFEST_BYTES)?;
    let read = sandbox.read_text_bounded(&rel_manifest, None)?;
    if read.truncated {
        return Err(CreatorError::invalid_input(
            format!("`{MANIFEST_FILE_NAME}` is larger than {MAX_MANIFEST_BYTES} bytes"),
            "manifest.json 太大",
        ));
    }
    Ok(InstalledManifest::parse(&read.content)?)
}

/// Reads the manifest of the plugin installed as `plugin_id`.
pub fn read_plugin_manifest(
    plugins_root: &Path,
    plugin_id: &str,
) -> Result<UserPluginManifest, CreatorError> {
    let (sandbox, _) = contain_plugin_dir(plugins_root, plugin_id)?;
    Ok(read_manifest_from_sandbox(&sandbox, plugin_id)?.manifest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrong_interface_leaves_the_tools_as_they_are() {
        let read = |ui: &str| {
            let raw = format!(
                r#"{{"plugin_id":"tracker","name":"T","version":"1","description":"d",
                "protocol_id":"t/x@1","tools":["tracker.list"]{ui}}}"#
            );
            let read = InstalledManifest::parse(&raw).expect("the tools do not depend on it");
            assert_eq!(read.manifest.tools, ["tracker.list"]);
            read.interface
        };
        assert_eq!(read(""), None);
        assert_eq!(read(r#","ui":null"#), None);
        let deep = format!(r#","ui":{}{}"#, "[".repeat(200_000), "]".repeat(200_000));
        let large = format!(r#","ui":"{}""#, "x".repeat(1024 * 1024));
        for (ui, refusal) in [
            (r#","ui":7"#, UiRefusal::Unreadable),
            (r#","ui":{"api_version":1e999}"#, UiRefusal::Unreadable),
            (r#","ui":{"api_version":1},"ui":{}"#, UiRefusal::Unreadable),
            (
                r#","ui":{"api_version":7}"#,
                UiRefusal::UnsupportedVersion(7),
            ),
            (&deep, UiRefusal::TooLarge),
            (&large, UiRefusal::TooLarge),
        ] {
            assert_eq!(read(ui), Some(Err(refusal)));
        }
    }
}
