//! What the user has open in the editor when a message is sent.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use lilia_contracts::TimelineAttachedFile;
use lilia_plugin_workspace::WorkspaceSandbox;
use mutsuki_agent_contracts::{
    AgentMessageContextInjection, CONTEXT_SOURCE_PROMPT, ContextInjectionPlacement,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::checkpoint::render_unified_diff;

/// Metadata key of the user message that carries its [`EditorContext`].
pub(crate) const EDITOR_CONTEXT_META: &str = "editor_context";
const MAX_EXCERPT_BYTES: usize = 16 * 1024;
const MAX_CONTEXT_BYTES: usize = 48 * 1024;
const MAX_DIFFED_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorSelection {
    pub first_line: u32,
    pub last_line: u32,
    pub text: String,
}

/// A file as the editor holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorFile {
    pub path: String,
    /// The text of the editor, when it differs from the saved file.
    pub unsaved_text: Option<String>,
    pub selection: Option<EditorSelection>,
}

/// The editor as it was when a message was sent. It is taken once, so the whole turn sees the same
/// text whatever the user does in the editor meanwhile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorContext {
    pub files: Vec<TimelineAttachedFile>,
    pub text: String,
}

impl EditorContext {
    /// Describes `files`, whose paths are relative to `root`. Sensitive files are left out, and text
    /// beyond the limits is replaced by a note that it is missing.
    pub fn capture(root: &Path, files: &[EditorFile]) -> Option<Self> {
        let sandbox = WorkspaceSandbox::new(root).ok();
        let mut attached = Vec::new();
        let mut body = String::new();
        let mut left = MAX_CONTEXT_BYTES;
        for file in files.iter().filter(|file| !is_sensitive_file(&file.path)) {
            let mut row = TimelineAttachedFile {
                path: file.path.clone(),
                lines: file
                    .selection
                    .as_ref()
                    .map(|selection| (selection.first_line, selection.last_line)),
                unsaved: false,
                omitted: false,
            };
            let _ = writeln!(body, "\n## {}", file.path);
            if let Some(selection) = &file.selection {
                let (first, last) = (selection.first_line, selection.last_line);
                if take(&mut left, &selection.text) {
                    let _ = writeln!(
                        body,
                        "Selected lines {first}-{last}:\n{}",
                        fenced(&selection.text, "")
                    );
                } else {
                    row.omitted = true;
                    let _ = writeln!(body, "Selected lines {first}-{last} (too long to include).");
                }
            }
            if let Some(text) = &file.unsaved_text {
                let diff = unsaved_diff(sandbox.as_ref(), &file.path, text)
                    .filter(|diff| take(&mut left, diff));
                match diff {
                    Some(diff) => {
                        row.unsaved = true;
                        let _ = writeln!(
                            body,
                            "Unsaved changes, from the file on disk to the editor:\n{}",
                            fenced(&diff, "diff")
                        );
                    }
                    None => {
                        row.omitted = true;
                        body.push_str("It has unsaved changes that are too long to include.\n");
                    }
                }
            }
            if file.selection.is_none() && file.unsaved_text.is_none() {
                body.push_str("Open in the editor, no selection.\n");
            }
            attached.push(row);
        }
        (!attached.is_empty()).then(|| Self {
            text: format!(
                "The user's editor when they sent this message. Paths are relative to {}. Line \
                 numbers are those of the editor. Files on disk do not contain the unsaved changes, \
                 and you cannot write a file until the user saves or discards its unsaved \
                 changes.\n{body}",
                root.display()
            ),
            files: attached,
        })
    }

    pub(crate) fn from_metadata(metadata: Option<&Value>) -> Option<Self> {
        serde_json::from_value(metadata?.get(EDITOR_CONTEXT_META)?.clone()).ok()
    }

    pub(crate) fn injection(&self) -> AgentMessageContextInjection {
        AgentMessageContextInjection {
            source_kind: CONTEXT_SOURCE_PROMPT.to_owned(),
            text: self.text.clone(),
            source_id: "desktop.editor".to_owned(),
            placement: ContextInjectionPlacement::Trailing,
        }
    }
}

/// Whether the name of a file says that it holds credentials.
pub fn is_sensitive_file(path: &str) -> bool {
    let path = PathBuf::from(path.replace('\\', "/").to_ascii_lowercase());
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default();
    let sample = [".example", ".sample", ".template"]
        .iter()
        .any(|suffix| name.ends_with(suffix));
    let env_file = !sample && (name == ".env" || name.starts_with(".env.") || extension == "env");
    let key_file = matches!(
        extension,
        "pem" | "key" | "p12" | "pfx" | "jks" | "keystore" | "kdbx" | "ppk"
    );
    let known_name = matches!(
        name,
        ".npmrc" | ".pypirc" | ".netrc" | "_netrc" | ".pgpass" | ".git-credentials" | ".htpasswd"
    );
    let stem = name.split('.').next().unwrap_or_default();
    let known_stem = matches!(stem, "id_rsa" | "id_dsa" | "id_ecdsa" | "id_ed25519")
        && extension != "pub"
        || matches!(stem, "credentials" | "secrets")
            && matches!(
                extension,
                "" | "json" | "yml" | "yaml" | "toml" | "ini" | "csv" | "txt"
            );
    let secret_dir = path
        .components()
        .any(|part| matches!(part.as_os_str().to_str(), Some(".ssh" | ".aws" | ".gnupg")));
    env_file || key_file || known_name || known_stem || secret_dir
}

fn take(left: &mut usize, text: &str) -> bool {
    let fits = text.len() <= MAX_EXCERPT_BYTES.min(*left);
    if fits {
        *left -= text.len();
    }
    fits
}

/// A fence longer than any run of backticks in the text, so the text cannot close it.
fn fenced(text: &str, language: &str) -> String {
    let longest = text
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let fence = "`".repeat(3.max(longest + 1));
    let end = if text.ends_with('\n') { "" } else { "\n" };
    format!("{fence}{language}\n{text}{end}{fence}")
}

/// `None` when the saved file cannot be compared with `text`.
fn unsaved_diff(sandbox: Option<&WorkspaceSandbox>, path: &str, text: &str) -> Option<String> {
    if text.len() as u64 > MAX_DIFFED_FILE_BYTES {
        return None;
    }
    let saved = match sandbox?.resolve_existing(path) {
        Ok(file) => {
            if file.metadata().ok()?.len() > MAX_DIFFED_FILE_BYTES {
                return None;
            }
            Some(std::fs::read(file).ok()?)
        }
        Err(_) => None,
    };
    let diff = render_unified_diff(path, saved.as_deref(), Some(text.as_bytes()));
    (!diff.trim().is_empty()).then_some(diff)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, unsaved_text: Option<&str>) -> EditorFile {
        EditorFile {
            path: path.to_owned(),
            unsaved_text: unsaved_text.map(str::to_owned),
            selection: None,
        }
    }

    #[test]
    fn unsaved_text_reaches_the_agent_as_changes_to_the_saved_file() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.rs"), "one\ntwo\n").unwrap();
        let context =
            EditorContext::capture(root.path(), &[file("a.rs", Some("one\nTWO\n"))]).unwrap();
        assert!(context.files[0].unsaved && !context.files[0].omitted);
        assert!(context.text.contains("-two\n+TWO"), "{}", context.text);
    }

    #[test]
    fn long_text_is_left_out_and_said_to_be_missing() {
        let root = tempfile::tempdir().unwrap();
        let long = "SECRET_LINE\n".repeat(4000);
        let mut selected = file("b.rs", None);
        selected.selection = Some(EditorSelection {
            first_line: 1,
            last_line: 4000,
            text: long.clone(),
        });
        let context =
            EditorContext::capture(root.path(), &[file("a.rs", Some(&long)), selected]).unwrap();
        assert!(!context.text.contains("SECRET_LINE"));
        assert!(
            context
                .files
                .iter()
                .all(|file| file.omitted && !file.unsaved)
        );
        assert_eq!(context.files[1].lines, Some((1, 4000)));
    }

    #[test]
    fn all_files_together_stay_within_the_limit() {
        let root = tempfile::tempdir().unwrap();
        let text = "x".repeat(MAX_EXCERPT_BYTES - 200);
        let files: Vec<_> = (0..8)
            .map(|index| file(&format!("{index}.txt"), Some(&text)))
            .collect();
        let context = EditorContext::capture(root.path(), &files).unwrap();
        assert_eq!(context.files.len(), 8);
        assert!(context.text.len() < MAX_CONTEXT_BYTES + 4096);
        assert!(context.files.iter().any(|file| file.omitted));
    }

    #[test]
    fn files_that_hold_credentials_are_never_attached() {
        let root = tempfile::tempdir().unwrap();
        for path in [
            ".env",
            "apps/.env.local",
            "prod.env",
            "certs/server.PEM",
            "home/.ssh/config",
            "id_ed25519",
            "config/secrets.yml",
            "win\\.env",
        ] {
            assert_eq!(
                EditorContext::capture(root.path(), &[file(path, Some("token"))]),
                None,
                "{path}"
            );
        }
        for path in [".env.example", "src/secrets.rs", "id_rsa.pub", "keys.md"] {
            assert!(!is_sensitive_file(path), "{path}");
        }
    }

    #[test]
    fn text_cannot_close_the_fence_around_it() {
        let block = fenced("a\n````\nb", "");
        assert!(block.starts_with("`````\n") && block.ends_with("\n`````"));
    }
}
