use std::collections::BTreeMap;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use lilia_contracts::{ComposedPrompt, UiCommand};
use lilia_harness::{
    ActiveInterface, AgentContentPart, WorkspaceSandbox,
    attachments_dir as harness_attachments_dir,
    attachments_to_content_parts as harness_attachments_to_content_parts,
    detect_mime_type_from_header, format_attachment_size as harness_format_attachment_size,
    format_prompt_with_attachments as harness_format_prompt_with_attachments,
    prepare_clipboard_image_attachment, prepare_file_attachment, read_header_magic_bytes,
};
use nana_ui::runtime::{TextCompletion, TextCompletionEdit, TextSelection};

use crate::clipboard::ClipboardAttachments;
use crate::store::{
    ComposerAttachmentRow, ComposerSkillRow, McpServerExtra, RefusedFile, WorkspaceFileEntryRow,
};

pub use lilia_harness::MAX_ATTACHMENT_BYTES;
pub const MAX_MENTION_FILE_BYTES: usize = 32 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlashCommandCandidate {
    pub command: String,
    pub label: String,
    pub description: String,
    pub category: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MentionQuery {
    pub start_byte: usize,
    pub query: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MentionCandidate {
    pub path: String,
    pub name: String,
    pub parent_path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpResourceCandidate {
    pub server_name: String,
    pub uri: String,
    pub name: String,
    pub token: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParsedSlashCommand {
    Plan,
    Compact,
    Fork,
    Clear,
    Diff,
    Help,
    Mode(String),
    Model(String),
    Effort(String),
    Permissions(String),
    Skill {
        name: String,
        args: String,
    },
    McpPrompt {
        server: String,
        name: String,
        args: String,
    },
}

pub fn attachments_dir(home: &Path) -> PathBuf {
    harness_attachments_dir(home)
}

/// What came of files the user gave to the composer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AddedFiles {
    /// Paths in the workspace, which the message refers to instead of carrying a copy.
    pub mentions: Vec<String>,
    pub attachments: Vec<ComposerAttachmentRow>,
    pub refused: Vec<RefusedFile>,
    pub note: Option<(&'static str, String)>,
}

impl RefusedFile {
    pub fn new(path: &Path, reason: &str) -> Self {
        let name = path.file_name().unwrap_or(path.as_os_str());
        Self {
            name: name.to_string_lossy().into_owned(),
            reason: reason.to_owned(),
        }
    }
}

/// What the user let go over a window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Dropped {
    pub files: Vec<PathBuf>,
    pub folders: Vec<PathBuf>,
    /// On a drive that did not answer in time.
    pub silent: Vec<PathBuf>,
}

/// Looks at paths side by side: one on a network drive that is gone may hang for good.
pub fn sort_dropped(paths: Vec<PathBuf>, limit: Duration, is_dir: fn(&Path) -> bool) -> Dropped {
    const LOOKERS: usize = 8;
    let (tell, told) = mpsc::channel();
    let left: Vec<_> = paths.iter().cloned().enumerate().collect();
    let left = Arc::new(Mutex::new(left.into_iter()));
    let look = move || {
        loop {
            let next = left.lock().unwrap_or_else(|e| e.into_inner()).next();
            let Some((index, path)) = next else { break };
            if tell.send((index, is_dir(&path))).is_err() {
                break;
            }
        }
    };
    let started = (0..LOOKERS.min(paths.len()))
        .filter(|_| {
            let looker = std::thread::Builder::new().spawn(look.clone());
            looker.is_ok()
        })
        .count();
    if started == 0 {
        look();
    } else {
        drop(look);
    }
    let end = Instant::now() + limit;
    let mut folders = vec![None; paths.len()];
    while let Ok((index, is_dir)) = told.recv_timeout(end.saturating_duration_since(Instant::now()))
    {
        folders[index] = Some(is_dir);
    }
    let mut dropped = Dropped::default();
    for (path, is_folder) in paths.into_iter().zip(folders) {
        let kind = match is_folder {
            Some(true) => &mut dropped.folders,
            Some(false) => &mut dropped.files,
            None => &mut dropped.silent,
        };
        kind.push(path);
    }
    dropped
}

pub fn add_files(home: &Path, workspace: Option<&Path>, paths: &[PathBuf]) -> AddedFiles {
    let mut added = AddedFiles::default();
    for path in paths {
        match add_file(home, workspace, path) {
            Ok(AddedFile::Mention(path)) => added.mentions.push(path),
            Ok(AddedFile::Attachment(row)) => added.attachments.push(row),
            Err(reason) => added.refused.push(RefusedFile::new(path, reason)),
        }
    }
    let count = added.mentions.len() + added.attachments.len();
    if count > 0 {
        added.note = Some(("success", format!("已添加 {count} 个文件")));
    }
    added
}

enum AddedFile {
    Mention(String),
    Attachment(ComposerAttachmentRow),
}

fn add_file(home: &Path, workspace: Option<&Path>, path: &Path) -> Result<AddedFile, &'static str> {
    const UNREADABLE: &str = "无法读取";
    let metadata = fs::metadata(path).map_err(|_| UNREADABLE)?;
    if metadata.is_dir() {
        return Err("这是文件夹");
    }
    // Reading a pipe would wait for whoever writes to it.
    if !metadata.is_file() {
        return Err(UNREADABLE);
    }
    let header = read_header_magic_bytes(path).map_err(|_| UNREADABLE)?;
    let own_path = workspace
        .and_then(|root| path_within(root, path))
        .filter(|own| reads_back(own) && !is_sent_as_a_copy(path, &header));
    if let Some(own) = own_path {
        return Ok(AddedFile::Mention(own));
    }
    if metadata.len() > MAX_ATTACHMENT_BYTES {
        return Err("超过 20 MB");
    }
    prepare_file_attachment(home, path)
        .map(|prepared| AddedFile::Attachment(ComposerAttachmentRow::from_prepared(&prepared)))
        .map_err(|_| "无法读取内容")
}

/// Whether the model gets something from an attached copy that the path in the message would not
/// give it.
fn is_sent_as_a_copy(path: &Path, header: &[u8]) -> bool {
    let mime = detect_mime_type_from_header(path, header);
    let extension = path.extension().and_then(|extension| extension.to_str());
    (mime.starts_with("image/") && mime != "image/svg+xml")
        || mime == "application/pdf"
        || extension.is_some_and(|extension| {
            ["docx", "xlsx", "pptx"]
                .iter()
                .any(|office| extension.eq_ignore_ascii_case(office))
        })
}

/// `location` as a path in the workspace at `root`, if it is there.
pub fn path_within(root: &Path, location: &Path) -> Option<String> {
    let root = fs::canonicalize(root).ok()?;
    let location = fs::canonicalize(location).ok()?;
    let path = location.strip_prefix(root).ok()?;
    let names: Option<Vec<_>> = path.iter().map(|name| name.to_str()).collect();
    Some(names?.join("/"))
}

/// Whether a mention of `own_path` is taken for that path again when the message is sent.
fn reads_back(own_path: &str) -> bool {
    let mention = format_mention_token(own_path);
    !own_path.contains('\\') && mention_tokens(&mention) == [(0..mention.len(), own_path)]
}

pub fn add_from_clipboard(
    home: &Path,
    workspace: Option<&Path>,
    found: &ClipboardAttachments,
) -> AddedFiles {
    match found {
        ClipboardAttachments::Files(paths) => add_files(home, workspace, paths),
        ClipboardAttachments::Png(png) => match prepare_clipboard_image_attachment(home, png) {
            Ok(prepared) => {
                let row = ComposerAttachmentRow::from_prepared(&prepared);
                AddedFiles {
                    note: Some(("success", pasted_image_toast(&row))),
                    attachments: vec![row],
                    ..AddedFiles::default()
                }
            }
            Err(err) => AddedFiles {
                note: Some(("warning", err.to_string())),
                ..AddedFiles::default()
            },
        },
    }
}

fn pasted_image_toast(row: &ComposerAttachmentRow) -> String {
    match (row.width, row.height) {
        (Some(width), Some(height)) => format!("已粘贴剪贴板图片 ({width}×{height})"),
        _ => String::from("已粘贴剪贴板图片"),
    }
}

pub fn format_attachment_size(size_bytes: u64) -> String {
    harness_format_attachment_size(size_bytes)
}

pub fn attachments_to_content_parts(
    attachments: &[ComposerAttachmentRow],
) -> Vec<AgentContentPart> {
    let prepared: Vec<_> = attachments
        .iter()
        .map(ComposerAttachmentRow::to_prepared)
        .collect();
    harness_attachments_to_content_parts(&prepared)
}

pub fn format_prompt_with_attachments(
    prompt: &str,
    attachments: &[ComposerAttachmentRow],
) -> String {
    let prepared: Vec<_> = attachments
        .iter()
        .map(ComposerAttachmentRow::to_prepared)
        .collect();
    harness_format_prompt_with_attachments(prompt, &prepared)
}

/// Formats a workspace relative path as a `@mention` token, quoting paths with whitespace.
pub fn format_mention_token(rel_path: &str) -> String {
    if rel_path.chars().any(char::is_whitespace) {
        format!("@\"{rel_path}\"")
    } else {
        format!("@{rel_path}")
    }
}

/// The names behind an `@`, and where each stands with its `@` and quotes.
fn mention_tokens(text: &str) -> Vec<(Range<usize>, &str)> {
    let mut tokens = Vec::new();
    let mut from = 0usize;
    while let Some(at) = text[from..].find('@').map(|found| from + found) {
        let after = at + 1;
        from = after;
        let opens = text[..at]
            .chars()
            .next_back()
            .is_none_or(|prev| prev.is_whitespace() || matches!(prev, '(' | '[' | '{' | ',' | ';'));
        if !opens {
            continue;
        }
        let rest = &text[after..];
        if let Some(quote) = rest.chars().next().filter(|ch| matches!(ch, '"' | '\'')) {
            let Some(length) = rest[1..].find(quote) else {
                continue;
            };
            let end = after + length + 2;
            tokens.push((at..end, rest[1..=length].trim()));
            from = end;
        } else {
            let length = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let name = rest[..length].trim_end_matches([',', '.', ';', ':', ')', ']', '}']);
            tokens.push((at..after + name.len(), name));
            from = after + length;
        }
    }
    tokens.retain(|(_, name)| !name.is_empty());
    tokens
}

fn extract_mention_tokens(text: &str) -> Vec<String> {
    mention_tokens(text)
        .into_iter()
        .map(|(_, name)| name.to_owned())
        .collect()
}

/// Where `draft` mentions one of `files`.
pub fn file_mentions(draft: &str, files: &[WorkspaceFileEntryRow]) -> Vec<Range<usize>> {
    mention_tokens(draft)
        .into_iter()
        .filter(|(_, name)| files.iter().any(|file| !file.is_dir && file.path == *name))
        .map(|(range, _)| range)
        .collect()
}

/// Resolves `@rel_path` and `@"rel path with spaces"` tokens referencing UTF-8 workspace files
/// (bounded to 32 KiB per file) and appends `<file path="...">` context blocks without mutating the visible draft.
pub fn expand_workspace_mentions(prompt: &str, workspace_root: Option<&Path>) -> String {
    let trimmed = prompt.trim();
    let Some(root) = workspace_root else {
        return trimmed.to_owned();
    };
    let Ok(sandbox) = WorkspaceSandbox::new(root) else {
        return trimmed.to_owned();
    };
    let mut attached_blocks = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for rel in extract_mention_tokens(trimmed) {
        if rel.is_empty() || rel.starts_with("mcp:") || !seen.insert(rel.clone()) {
            continue;
        }
        let Ok(canon_file) = sandbox.resolve_existing(&rel) else {
            continue;
        };
        let Ok(meta) = fs::metadata(&canon_file) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Ok(bytes) = fs::read(&canon_file) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let (snippet, truncated) = if text.len() > MAX_MENTION_FILE_BYTES {
            let mut end = MAX_MENTION_FILE_BYTES;
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            (&text[..end], true)
        } else {
            (text, false)
        };
        let suffix = if truncated {
            "\n... [truncated to 32 KiB]"
        } else {
            ""
        };
        attached_blocks.push(format!("<file path=\"{rel}\">\n{snippet}{suffix}\n</file>"));
        if attached_blocks.len() >= 8 {
            break;
        }
    }
    if attached_blocks.is_empty() {
        trimmed.to_owned()
    } else {
        format!("{trimmed}\n\n{}", attached_blocks.join("\n\n"))
    }
}

pub fn format_mcp_resource_value(val: &serde_json::Value) -> String {
    if let Some(contents) = val.get("contents").and_then(serde_json::Value::as_array) {
        let parts: Vec<String> = contents
            .iter()
            .filter_map(|item| {
                item.get("text")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| {
                        let mime = item
                            .get("mimeType")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("application/octet-stream");
                        item.get("blob")
                            .and_then(serde_json::Value::as_str)
                            .map(|b| {
                                format!("[binary resource mime={mime}, base64_len={}]", b.len())
                            })
                    })
            })
            .collect();
        if !parts.is_empty() {
            return parts.join("\n\n");
        }
    }
    serde_json::to_string_pretty(val).unwrap_or_else(|_| val.to_string())
}

pub fn format_mcp_prompt_value(val: &serde_json::Value, fallback_name: &str) -> String {
    if let Some(messages) = val.get("messages").and_then(serde_json::Value::as_array) {
        let mut rendered = Vec::new();
        for msg in messages {
            let role = msg
                .get("role")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("user");
            let text = match msg.get("content") {
                Some(serde_json::Value::String(s)) => s.clone(),
                Some(serde_json::Value::Object(obj)) => obj
                    .get("text")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| serde_json::Value::Object(obj.clone()).to_string()),
                Some(serde_json::Value::Array(arr)) => arr
                    .iter()
                    .filter_map(|p| p.get("text").and_then(serde_json::Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n"),
                Some(other) => other.to_string(),
                None => String::new(),
            };
            if !text.trim().is_empty() {
                rendered.push(format!("[{role}]: {text}"));
            }
        }
        if !rendered.is_empty() {
            return rendered.join("\n\n");
        }
    }
    format!(
        "请按照 MCP 提示 `{fallback_name}` 执行：\n\n{}",
        serde_json::to_string_pretty(val).unwrap_or_else(|_| val.to_string())
    )
}

pub fn expand_prompt_mentions_with_mcp<F>(
    prompt: &str,
    workspace_root: Option<&Path>,
    mut read_mcp_resource: F,
) -> String
where
    F: FnMut(&str, &str) -> Result<String, String>,
{
    let base = expand_workspace_mentions(prompt, workspace_root);
    let trimmed = prompt.trim();
    let mut mcp_blocks = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for token in extract_mention_tokens(trimmed) {
        let Some(rest) = token.strip_prefix("mcp:") else {
            continue;
        };
        let Some((server, uri)) = rest.split_once(':') else {
            continue;
        };
        let server = server.trim();
        let uri = uri.trim();
        if server.is_empty() || uri.is_empty() || !seen.insert(format!("{server}:{uri}")) {
            continue;
        }
        if let Ok(raw_text) = read_mcp_resource(server, uri) {
            let trimmed_res = raw_text.trim();
            if trimmed_res.is_empty() {
                continue;
            }
            let (snippet, truncated) = if trimmed_res.len() > MAX_MENTION_FILE_BYTES {
                let mut end = MAX_MENTION_FILE_BYTES;
                while end > 0 && !trimmed_res.is_char_boundary(end) {
                    end -= 1;
                }
                (&trimmed_res[..end], true)
            } else {
                (trimmed_res, false)
            };
            let suffix = if truncated { "\n[... truncated]" } else { "" };
            mcp_blocks.push(format!(
                "<mcp-resource server=\"{server}\" uri=\"{uri}\">\n{snippet}{suffix}\n</mcp-resource>"
            ));
        }
    }
    if mcp_blocks.is_empty() {
        base
    } else if base.is_empty() {
        mcp_blocks.join("\n\n")
    } else {
        format!("{base}\n\n{}", mcp_blocks.join("\n\n"))
    }
}

pub fn match_mcp_resource_mentions(
    mcp_extras: &BTreeMap<String, McpServerExtra>,
    query: &str,
    limit: usize,
) -> Vec<McpResourceCandidate> {
    let clean_query = query.trim();
    let mcp_needle = clean_query
        .strip_prefix("mcp:")
        .unwrap_or(clean_query)
        .to_ascii_lowercase();
    let mut out = Vec::new();
    for (scope_key, extra) in mcp_extras {
        let server_name = scope_key
            .split_once("::")
            .map(|(_, name)| name)
            .unwrap_or(scope_key.as_str());
        for (uri, name) in &extra.resource_items {
            let token = format!("mcp:{server_name}:{uri}");
            let haystack = format!("{server_name} {uri} {name}").to_ascii_lowercase();
            if !mcp_needle.is_empty() && !haystack.contains(&mcp_needle) {
                continue;
            }
            out.push(McpResourceCandidate {
                server_name: server_name.to_owned(),
                uri: uri.clone(),
                name: if name.trim().is_empty() {
                    uri.clone()
                } else {
                    name.clone()
                },
                token,
            });
            if out.len() >= limit {
                return out;
            }
        }
    }
    out
}

pub fn matching_mcp_prompt_commands(
    draft: &str,
    mcp_extras: &BTreeMap<String, McpServerExtra>,
    limit: usize,
) -> Vec<SlashCommandCandidate> {
    let Some(raw_query) = active_slash_query(draft) else {
        return Vec::new();
    };
    let needle = raw_query.trim().to_ascii_lowercase();
    let mut out = Vec::new();
    for (scope_key, extra) in mcp_extras {
        let server_name = scope_key
            .split_once("::")
            .map(|(_, name)| name)
            .unwrap_or(scope_key.as_str());
        for (prompt_name, desc) in &extra.prompt_items {
            let command = format!("/mcp:{server_name}:{prompt_name}");
            let cmd_lower = command.trim_start_matches('/').to_ascii_lowercase();
            if !needle.is_empty()
                && !cmd_lower.contains(&needle)
                && !desc.to_ascii_lowercase().contains(&needle)
            {
                continue;
            }
            out.push(SlashCommandCandidate {
                label: command.clone(),
                command,
                description: if desc.trim().is_empty() {
                    format!("MCP 服务 `{server_name}` 提示模板")
                } else {
                    desc.clone()
                },
                category: String::from("MCP"),
            });
            if out.len() >= limit {
                return out;
            }
        }
    }
    out
}

pub fn active_mention_query(draft: &str) -> Option<MentionQuery> {
    if draft.is_empty() {
        return None;
    }
    let at_pos = draft.rfind('@')?;
    if at_pos > 0 {
        let prev = draft[..at_pos].chars().next_back()?;
        if !prev.is_whitespace() && !matches!(prev, '(' | '[' | '{' | ',' | ';') {
            return None;
        }
    }
    let tail = &draft[at_pos + 1..];
    if let Some(rest) = tail.strip_prefix('"').or_else(|| tail.strip_prefix('\'')) {
        let quote = tail.chars().next()?;
        if rest.contains(quote) {
            return None;
        }
        return Some(MentionQuery {
            start_byte: at_pos,
            query: rest.to_owned(),
        });
    }
    if tail.chars().any(char::is_whitespace) {
        return None;
    }
    Some(MentionQuery {
        start_byte: at_pos,
        query: tail.to_owned(),
    })
}

pub fn match_workspace_mentions(
    files: &[WorkspaceFileEntryRow],
    query: &str,
    limit: usize,
) -> Vec<MentionCandidate> {
    let needle = query.trim().to_ascii_lowercase();
    let mut scored: Vec<(i32, &WorkspaceFileEntryRow)> = files
        .iter()
        .filter(|entry| !entry.is_dir)
        .filter_map(|entry| {
            let score = fuzzy_path_score(&entry.path, &entry.name, &needle)?;
            Some((score, entry))
        })
        .collect();
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.path.len().cmp(&b.1.path.len()))
            .then_with(|| a.1.path.cmp(&b.1.path))
    });
    scored
        .into_iter()
        .take(limit)
        .map(|(_, entry)| MentionCandidate {
            path: entry.path.clone(),
            name: entry.name.clone(),
            parent_path: entry.parent_path.clone(),
        })
        .collect()
}

pub fn apply_mention_selection(draft: &str, rel_path: &str) -> String {
    match active_mention_query(draft) {
        Some(mention) => {
            let token = format_mention_token(rel_path);
            format!("{}{token} ", &draft[..mention.start_byte])
        }
        None => append_mention(draft, rel_path),
    }
}

pub fn append_mention(draft: &str, rel_path: &str) -> String {
    let token = format_mention_token(rel_path);
    if draft.trim().is_empty() {
        format!("{token} ")
    } else if draft.ends_with(char::is_whitespace) {
        format!("{draft}{token} ")
    } else {
        format!("{draft} {token} ")
    }
}

pub fn active_slash_query(draft: &str) -> Option<&str> {
    if !draft.starts_with('/') || draft.contains('\n') {
        return None;
    }
    Some(draft.trim_start_matches('/'))
}

pub fn matching_slash_commands(
    draft: &str,
    skills: &[ComposerSkillRow],
    limit: usize,
) -> Vec<SlashCommandCandidate> {
    let Some(raw_query) = active_slash_query(draft) else {
        return Vec::new();
    };
    let needle = raw_query.trim().to_ascii_lowercase();
    let mut all = builtin_slash_commands();
    for skill in skills {
        all.push(SlashCommandCandidate {
            command: format!("/{}", skill.name),
            label: format!("/{}", skill.name),
            description: if skill.description.trim().is_empty() {
                String::from("工作区或全局技能")
            } else {
                skill.description.clone()
            },
            category: String::from("技能"),
        });
    }

    let mut scored: Vec<(i32, SlashCommandCandidate)> = all
        .into_iter()
        .filter_map(|cmd| {
            if needle.is_empty() {
                return Some((100, cmd));
            }
            let cmd_lower = cmd.command.trim_start_matches('/').to_ascii_lowercase();
            let desc_lower = cmd.description.to_ascii_lowercase();
            if cmd_lower == needle {
                Some((400, cmd))
            } else if cmd_lower.starts_with(&needle) {
                Some((300, cmd))
            } else if cmd_lower.contains(&needle) {
                Some((200, cmd))
            } else if desc_lower.contains(&needle) {
                Some((100, cmd))
            } else {
                None
            }
        })
        .collect();
    scored.sort_by_key(|a| std::cmp::Reverse(a.0));
    scored.into_iter().take(limit).map(|(_, cmd)| cmd).collect()
}

pub fn parse_slash_command(input: &str, skills: &[ComposerSkillRow]) -> Option<ParsedSlashCommand> {
    let trimmed = input.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let body = trimmed.trim_start_matches('/').trim();
    if body.is_empty() {
        return None;
    }
    let mut parts = body.splitn(2, char::is_whitespace);
    let head = parts.next()?.trim().to_ascii_lowercase();
    let rest = parts.next().map(str::trim).unwrap_or_default();

    match head.as_str() {
        "plan" => Some(ParsedSlashCommand::Plan),
        "compact" => Some(ParsedSlashCommand::Compact),
        "fork" => Some(ParsedSlashCommand::Fork),
        "clear" => Some(ParsedSlashCommand::Clear),
        "diff" => Some(ParsedSlashCommand::Diff),
        "help" | "?" => Some(ParsedSlashCommand::Help),
        "mode" if !rest.is_empty() => Some(ParsedSlashCommand::Mode(rest.to_ascii_lowercase())),
        "model" => Some(ParsedSlashCommand::Model(rest.to_owned())),
        "effort" => Some(ParsedSlashCommand::Effort(rest.to_ascii_lowercase())),
        "permissions" | "perm" => Some(ParsedSlashCommand::Permissions(rest.to_ascii_lowercase())),
        other => {
            if let Some(mcp_rest) = other.strip_prefix("mcp:")
                && let Some((server, name)) = mcp_rest.split_once(':')
                && !server.trim().is_empty()
                && !name.trim().is_empty()
            {
                return Some(ParsedSlashCommand::McpPrompt {
                    server: server.trim().to_owned(),
                    name: name.trim().to_owned(),
                    args: rest.to_owned(),
                });
            }
            skills
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case(other))
                .map(|skill| ParsedSlashCommand::Skill {
                    name: skill.name.clone(),
                    args: rest.to_owned(),
                })
        }
    }
}

/// Returns the unrecognized slash command token (without `/`) when the user
/// enters `/unknown` (not an absolute filesystem path like `/usr/bin`).
pub fn unrecognized_slash_command(input: &str, skills: &[ComposerSkillRow]) -> Option<String> {
    let trimmed = input.trim();
    if !trimmed.starts_with('/') || parse_slash_command(trimmed, skills).is_some() {
        return None;
    }
    let body = trimmed.trim_start_matches('/').trim();
    if body.is_empty() {
        return None;
    }
    let head = body.split_whitespace().next().unwrap_or("");
    if head.is_empty() || head.contains('/') {
        return None;
    }
    Some(head.to_owned())
}

pub fn skill_rows_from_descriptors(
    skills: &[lilia_harness::SkillDescriptor],
) -> Vec<ComposerSkillRow> {
    skills
        .iter()
        .map(|skill| ComposerSkillRow {
            name: skill.name.clone(),
            description: skill.description.clone(),
            source: match skill.scope {
                lilia_harness::SkillScope::Global => String::from("全局"),
                lilia_harness::SkillScope::Workspace => String::from("工作区"),
            },
            path: skill.path.to_string_lossy().into_owned(),
        })
        .collect()
}

fn builtin_slash_commands() -> Vec<SlashCommandCandidate> {
    vec![
        SlashCommandCandidate {
            command: String::from("/plan"),
            label: String::from("/plan"),
            description: String::from("切换计划模式（先只读分析并生成计划方案）"),
            category: String::from("会话"),
        },
        SlashCommandCandidate {
            command: String::from("/compact"),
            label: String::from("/compact"),
            description: String::from("压缩当前会话上下文，保留近期关键对话"),
            category: String::from("会话"),
        },
        SlashCommandCandidate {
            command: String::from("/fork"),
            label: String::from("/fork"),
            description: String::from("从当前会话分叉创建新任务分支"),
            category: String::from("会话"),
        },
        SlashCommandCandidate {
            command: String::from("/clear"),
            label: String::from("/clear"),
            description: String::from("在当前项目中新建空白对话"),
            category: String::from("会话"),
        },
        SlashCommandCandidate {
            command: String::from("/mode standard"),
            label: String::from("/mode standard"),
            description: String::from("切换到标准模式"),
            category: String::from("模式"),
        },
        SlashCommandCandidate {
            command: String::from("/mode code"),
            label: String::from("/mode code"),
            description: String::from("切换到代码模式"),
            category: String::from("模式"),
        },
        SlashCommandCandidate {
            command: String::from("/mode minimal"),
            label: String::from("/mode minimal"),
            description: String::from("切换到精简模式"),
            category: String::from("模式"),
        },
        SlashCommandCandidate {
            command: String::from("/mode creator"),
            label: String::from("/mode creator"),
            description: String::from("切换到创造者模式"),
            category: String::from("模式"),
        },
        SlashCommandCandidate {
            command: String::from("/model"),
            label: String::from("/model"),
            description: String::from("查看/切换当前会话模型（例如 /model claude）"),
            category: String::from("模型"),
        },
        SlashCommandCandidate {
            command: String::from("/effort"),
            label: String::from("/effort"),
            description: String::from("调整推理深度（自动 / 低 / 中 / 高）"),
            category: String::from("模型"),
        },
        SlashCommandCandidate {
            command: String::from("/permissions"),
            label: String::from("/permissions"),
            description: String::from("切换执行模式或打开权限安全设置"),
            category: String::from("权限"),
        },
        SlashCommandCandidate {
            command: String::from("/diff"),
            label: String::from("/diff"),
            description: String::from("打开代码变更视图查看工作区修改"),
            category: String::from("视图"),
        },
        SlashCommandCandidate {
            command: String::from("/help"),
            label: String::from("/help"),
            description: String::from("显示全部可用斜杠命令与快捷提示"),
            category: String::from("会话"),
        },
    ]
}

fn fuzzy_path_score(path: &str, name: &str, needle: &str) -> Option<i32> {
    if needle.is_empty() {
        return Some(100);
    }
    let path_lower = path.to_ascii_lowercase();
    let name_lower = name.to_ascii_lowercase();
    if name_lower == needle {
        return Some(1000);
    }
    if name_lower.starts_with(needle) {
        return Some(800 - (name_lower.len() as i32).min(200));
    }
    if path_lower.starts_with(needle) {
        return Some(700 - (path_lower.len() as i32).min(200));
    }
    if let Some(idx) = name_lower.find(needle) {
        return Some(600 - (idx as i32).min(150));
    }
    if let Some(idx) = path_lower.find(needle) {
        return Some(450 - (idx as i32).min(150));
    }
    // Subsequence fuzzy match
    let mut needle_chars = needle.chars();
    let mut current = needle_chars.next()?;
    let mut consecutive = 0i32;
    let mut bonus = 0i32;
    let mut last_matched = false;
    for ch in path_lower.chars() {
        if ch == current {
            if last_matched {
                consecutive += 1;
                bonus += consecutive * 6;
            } else {
                consecutive = 0;
            }
            last_matched = true;
            if let Some(next) = needle_chars.next() {
                current = next;
            } else {
                return Some(200 + bonus.min(180));
            }
        } else {
            last_matched = false;
        }
    }
    None
}

fn plugin_command_label(plugin: &ActiveInterface, command: &UiCommand) -> String {
    format!("/{}:{}", plugin.plugin_id, command.name)
}

fn starts_with_ignoring_case(text: &str, start: &str) -> bool {
    text.to_lowercase().starts_with(&start.to_lowercase())
}

/// The commands of plugins that fit what is written up to `caret`. Accepting one puts its text into
/// the composer, with the caret where the user goes on.
fn plugin_command_completions(
    source: &Arc<str>,
    caret: usize,
    plugins: &[ActiveInterface],
) -> Vec<TextCompletion> {
    let Some(query) = active_slash_query(&source[..caret]) else {
        return Vec::new();
    };
    let query = query.trim().to_lowercase();
    let mut items = Vec::new();
    for plugin in plugins {
        for command in &plugin.ui.commands {
            let label = plugin_command_label(plugin, command);
            let texts = [label.as_str(), &command.description, &plugin.name];
            if !texts
                .iter()
                .any(|text| text.to_lowercase().contains(&query))
            {
                continue;
            }
            let ComposedPrompt { text, cursor } = command.compose("");
            let mut item = TextCompletion::new(label, plugin.name.clone());
            item.detail = command.description.clone();
            item.edit = Some(TextCompletionEdit {
                snippet: None,
                variables: Default::default(),
                source: Arc::clone(source),
                caret,
                range: 0..caret,
                text,
                additional: Vec::new(),
                stops: std::iter::once(cursor..cursor).collect(),
            });
            items.push(item);
        }
    }
    items
}

/// The text of the command of a plugin that `input` starts with, such as `/tracker:查缺陷 1482`.
pub fn composed_plugin_command(input: &str, plugins: &[ActiveInterface]) -> Option<ComposedPrompt> {
    let input = input.trim();
    let (name, rest) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
    let name = name.to_lowercase();
    plugins.iter().find_map(|plugin| {
        let mut commands = plugin.ui.commands.iter();
        let is_meant =
            |command: &&UiCommand| plugin_command_label(plugin, command).to_lowercase() == name;
        Some(commands.find(is_meant)?.compose(rest))
    })
}

pub fn build_composer_completions(
    source: &Arc<str>,
    selection: TextSelection,
    skills: &[ComposerSkillRow],
    files: &[WorkspaceFileEntryRow],
    mcp_extras: &BTreeMap<String, McpServerExtra>,
    plugins: &[ActiveInterface],
) -> Arc<[TextCompletion]> {
    if selection.anchor != selection.focus {
        return Arc::from([]);
    }
    let caret = selection.focus;
    if caret > source.len() || !source.is_char_boundary(caret) {
        return Arc::from([]);
    }
    let prefix = &source[..caret];
    let mut slash_matches = matching_slash_commands(prefix, skills, 8);
    let mcp_slash = matching_mcp_prompt_commands(prefix, mcp_extras, 4);
    if !mcp_slash.is_empty() {
        if prefix.starts_with("/mcp:") {
            slash_matches = mcp_slash;
        } else {
            slash_matches.extend(mcp_slash);
            slash_matches.truncate(10);
        }
    }
    let of_plugins = plugin_command_completions(source, caret, plugins);
    if !slash_matches.is_empty() || !of_plugins.is_empty() {
        let items = slash_matches.into_iter().map(|cmd| {
            let needs_trailing_space = matches!(cmd.category.as_str(), "技能" | "MCP");
            let insert_text = if needs_trailing_space {
                format!("{} ", cmd.command)
            } else {
                cmd.command.clone()
            };
            let edit = TextCompletionEdit {
                snippet: None,
                variables: Default::default(),
                source: Arc::clone(source),
                caret,
                range: 0..caret,
                text: insert_text,
                additional: Vec::new(),
                stops: Vec::new(),
            };
            let mut item = TextCompletion::new(cmd.command, cmd.category);
            item.detail = cmd.description;
            item.edit = Some(edit);
            item
        });
        let of_plugins = of_plugins.into_iter();
        let (named, described): (Vec<_>, Vec<_>) =
            of_plugins.partition(|item| starts_with_ignoring_case(&item.label, prefix));
        return items.chain(named).chain(described).collect();
    }

    if let Some(mention) = active_mention_query(prefix) {
        let mut items: Vec<TextCompletion> = Vec::new();
        if mention.query.starts_with("mcp:") {
            let mcp_res = match_mcp_resource_mentions(mcp_extras, &mention.query, 8);
            for cand in mcp_res {
                let edit = TextCompletionEdit {
                    snippet: None,
                    variables: Default::default(),
                    source: Arc::clone(source),
                    caret,
                    range: mention.start_byte..caret,
                    text: format!("{} ", format_mention_token(&cand.token)),
                    additional: Vec::new(),
                    stops: Vec::new(),
                };
                let mut item = TextCompletion::new(cand.name, format!("MCP:{}", cand.server_name));
                item.detail = cand.uri;
                item.edit = Some(edit);
                items.push(item);
            }
            if !items.is_empty() {
                return Arc::from(items);
            }
        }
        let candidates = match_workspace_mentions(files, &mention.query, 8);
        if !candidates.is_empty() {
            items.extend(candidates.into_iter().map(|cand| {
                let edit = TextCompletionEdit {
                    snippet: None,
                    variables: Default::default(),
                    source: Arc::clone(source),
                    caret,
                    range: mention.start_byte..caret,
                    text: format!("{} ", format_mention_token(&cand.path)),
                    additional: Vec::new(),
                    stops: Vec::new(),
                };
                let mut item = TextCompletion::new(cand.name, "文件");
                item.detail = if cand.parent_path.is_empty() {
                    cand.path
                } else {
                    cand.parent_path
                };
                item.edit = Some(edit);
                item
            }));
            return Arc::from(items);
        }
    }

    Arc::from([])
}
