use std::fs;
use std::path::{Path, PathBuf};

use lilia_harness::{
    AgentContentPart, ResourceAccess, ResourceId, ResourceLifetime, ResourceRef, ResourceSealState,
    ResourceSemantic,
};
use lilia_platform::ClipboardImage;

use crate::store::{ComposerAttachmentRow, ComposerSkillRow, WorkspaceFileEntryRow};

pub const MAX_ATTACHMENT_BYTES: u64 = 25 * 1024 * 1024;
pub const MAX_MENTION_FILE_BYTES: usize = 32 * 1024;
const ATTACHMENTS_SUBDIR: &str = "artifacts/attachments";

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
pub enum ParsedSlashCommand {
    Plan,
    Compact,
    Fork,
    Clear,
    Mode(String),
    Skill { name: String, args: String },
}

pub fn attachments_dir(home: &Path) -> PathBuf {
    home.join(ATTACHMENTS_SUBDIR)
}

pub fn persist_file_attachment(
    home: &Path,
    source_path: &Path,
) -> Result<ComposerAttachmentRow, String> {
    let metadata = fs::metadata(source_path)
        .map_err(|err| format!("无法读取附件 {}: {err}", source_path.display()))?;
    if !metadata.is_file() {
        return Err(format!("仅支持添加文件附件: {}", source_path.display()));
    }
    let size_bytes = metadata.len();
    if size_bytes > MAX_ATTACHMENT_BYTES {
        return Err(format!(
            "附件 {} 超过 25 MB 大小限制",
            source_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("文件")
        ));
    }

    let original_name = source_path
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("attachment.bin")
        .to_owned();
    let safe_name = sanitize_filename(&original_name);
    let id = next_attachment_id();
    let dir = attachments_dir(home);
    fs::create_dir_all(&dir).map_err(|err| format!("创建附件目录失败: {err}"))?;
    let stored_path = dir.join(format!("{id}-{safe_name}"));
    fs::copy(source_path, &stored_path).map_err(|err| format!("保存附件失败: {err}"))?;

    let bytes = fs::read(&stored_path).unwrap_or_default();
    let mime_type = detect_mime_type(source_path, &bytes).to_owned();
    let is_image = mime_type.starts_with("image/");
    let (width, height) = if is_image {
        detect_image_dimensions(&bytes).map_or((None, None), |(w, h)| (Some(w), Some(h)))
    } else {
        (None, None)
    };

    Ok(ComposerAttachmentRow {
        id,
        filename: original_name,
        mime_type,
        stored_path: stored_path.to_string_lossy().into_owned(),
        size_bytes,
        is_image,
        width,
        height,
    })
}

pub fn persist_clipboard_image(
    home: &Path,
    image: &ClipboardImage,
) -> Result<ComposerAttachmentRow, String> {
    if image.width == 0 || image.height == 0 {
        return Err(String::from("剪贴板图片尺寸无效"));
    }
    let expected_len = (image.width as usize)
        .checked_mul(image.height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| String::from("剪贴板图片尺寸溢出"))?;
    if image.rgba.len() != expected_len {
        return Err(String::from("剪贴板图片像素数据不完整"));
    }

    let png_bytes = encode_rgba_png(image.width, image.height, &image.rgba)?;
    let size_bytes = png_bytes.len() as u64;
    if size_bytes > MAX_ATTACHMENT_BYTES {
        return Err(String::from("剪贴板图片超过 25 MB 大小限制"));
    }

    let id = next_attachment_id();
    let filename = format!("clipboard-{id}.png");
    let dir = attachments_dir(home);
    fs::create_dir_all(&dir).map_err(|err| format!("创建附件目录失败: {err}"))?;
    let stored_path = dir.join(&filename);
    fs::write(&stored_path, &png_bytes).map_err(|err| format!("保存剪贴板图片失败: {err}"))?;

    Ok(ComposerAttachmentRow {
        id,
        filename,
        mime_type: String::from("image/png"),
        stored_path: stored_path.to_string_lossy().into_owned(),
        size_bytes,
        is_image: true,
        width: Some(image.width),
        height: Some(image.height),
    })
}

pub fn format_attachment_size(size_bytes: u64) -> String {
    if size_bytes < 1024 {
        format!("{size_bytes} B")
    } else if size_bytes < 1024 * 1024 {
        format!("{:.1} KB", size_bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", size_bytes as f64 / (1024.0 * 1024.0))
    }
}

pub fn attachments_to_content_parts(
    attachments: &[ComposerAttachmentRow],
) -> Vec<AgentContentPart> {
    attachments
        .iter()
        .map(|item| {
            let kind_id = if item.is_image {
                String::from("attachment.image")
            } else {
                String::from("attachment.document")
            };
            let resource = ResourceRef {
                ref_id: format!("attachment:{}", item.id).into(),
                resource_id: ResourceId {
                    kind_id: kind_id.clone(),
                    slot_id: item.id.clone(),
                    generation: 1,
                    version: 1,
                },
                semantic: ResourceSemantic::FrozenValue,
                provider_id: String::from("lilia.desktop.composer"),
                resource_kind: kind_id,
                schema: item.mime_type.clone(),
                version: 1,
                generation: 1,
                access: ResourceAccess::MmapFile {
                    path: item.stored_path.clone(),
                    offset: 0,
                    len: item.size_bytes,
                    readonly: true,
                },
                size_hint: Some(item.size_bytes),
                content_hash: None,
                lifetime: ResourceLifetime::Persistent,
                lease: None,
                seal_state: ResourceSealState::Sealed,
            };
            if item.is_image {
                AgentContentPart::Image {
                    resource,
                    mime_type: item.mime_type.clone(),
                    width: item.width,
                    height: item.height,
                    size_bytes: Some(item.size_bytes),
                    provenance: Some(String::from("desktop.composer")),
                }
            } else {
                AgentContentPart::Document {
                    resource,
                    mime_type: item.mime_type.clone(),
                    filename: Some(item.filename.clone()),
                    size_bytes: Some(item.size_bytes),
                    provenance: Some(String::from("desktop.composer")),
                }
            }
        })
        .collect()
}

pub fn format_prompt_with_attachments(
    prompt: &str,
    attachments: &[ComposerAttachmentRow],
) -> String {
    let trimmed = prompt.trim();
    if attachments.is_empty() {
        return trimmed.to_owned();
    }
    let mut lines = Vec::new();
    if !trimmed.is_empty() {
        lines.push(trimmed.to_owned());
        lines.push(String::new());
    }
    lines.push(String::from("Attached files:"));
    for item in attachments {
        let kind = if item.is_image { "image" } else { "file" };
        lines.push(format!(
            "- [{kind}] {} ({}, {}) -> {}",
            item.filename,
            item.mime_type,
            format_attachment_size(item.size_bytes),
            item.stored_path
        ));
    }
    lines.join("\n")
}

/// Resolves `@rel_path` tokens referencing UTF-8 workspace files (bounded to 32 KiB per file)
/// and appends `<file path="...">` context blocks without mutating the visible draft.
pub fn expand_workspace_mentions(prompt: &str, workspace_root: Option<&Path>) -> String {
    let trimmed = prompt.trim();
    let Some(root) = workspace_root else {
        return trimmed.to_owned();
    };
    let Ok(canon_root) = fs::canonicalize(root) else {
        return trimmed.to_owned();
    };
    let mut attached_blocks = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for raw_token in trimmed.split_whitespace() {
        let Some(after_at) = raw_token.strip_prefix('@') else {
            continue;
        };
        let rel = after_at.trim_end_matches([',', '.', ';', ':', ')', ']', '}']);
        if rel.is_empty()
            || rel.contains("..")
            || Path::new(rel).is_absolute()
            || !seen.insert(rel.to_owned())
        {
            continue;
        }
        let candidate = root.join(rel);
        let Ok(canon_file) = fs::canonicalize(&candidate) else {
            continue;
        };
        if !canon_file.starts_with(&canon_root) {
            continue;
        }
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
    if let Some(mention) = active_mention_query(draft) {
        let mut out = String::with_capacity(mention.start_byte + rel_path.len() + 2);
        out.push_str(&draft[..mention.start_byte]);
        out.push('@');
        out.push_str(rel_path);
        out.push(' ');
        out
    } else if draft.trim().is_empty() {
        format!("@{rel_path} ")
    } else if draft.ends_with(char::is_whitespace) {
        format!("{draft}@{rel_path} ")
    } else {
        format!("{draft} @{rel_path} ")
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
        "mode" if !rest.is_empty() => Some(ParsedSlashCommand::Mode(rest.to_ascii_lowercase())),
        other => skills
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(other))
            .map(|skill| ParsedSlashCommand::Skill {
                name: skill.name.clone(),
                args: rest.to_owned(),
            }),
    }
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

pub fn discover_local_skills(home: &Path, workspace_root: Option<&Path>) -> Vec<ComposerSkillRow> {
    let Ok(registry) = lilia_harness::SkillRegistry::discover(Some(home), workspace_root) else {
        return Vec::new();
    };
    skill_rows_from_descriptors(registry.list())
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

fn sanitize_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('.');
    if trimmed.is_empty() {
        String::from("attachment.bin")
    } else {
        trimmed.chars().take(80).collect()
    }
}

fn next_attachment_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static SEQ: AtomicU64 = AtomicU64::new(1);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("att-{ts}-{seq}")
}

fn detect_mime_type(path: &Path, bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return "image/png";
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg";
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return "image/gif";
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "image/webp";
    }
    if bytes.starts_with(b"%PDF-") {
        return "application/pdf";
    }

    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("json") => "application/json",
        Some("md" | "markdown") => "text/markdown",
        Some(
            "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "java" | "kt" | "c" | "cpp" | "h"
            | "hpp" | "toml" | "yaml" | "yml" | "xml" | "html" | "css" | "sh" | "ps1" | "sql"
            | "txt" | "csv" | "log",
        ) => "text/plain",
        _ => "application/octet-stream",
    }
}

fn detect_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    // PNG IHDR
    if bytes.len() >= 24 && bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return Some((w, h));
    }
    // GIF
    if bytes.len() >= 10 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        let w = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
        let h = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
        return Some((w, h));
    }
    None
}

/// Minimal pure-Rust valid PNG encoder using uncompressed zlib/DEFLATE blocks.
/// Produces standard 8-bit RGBA PNG readable by all decoders and vision models.
pub fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let row_bytes = (width as usize)
        .checked_mul(4)
        .ok_or_else(|| String::from("PNG width overflow"))?;
    let expected = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| String::from("PNG size overflow"))?;
    if rgba.len() != expected {
        return Err(String::from("RGBA buffer length mismatch"));
    }

    // Raw filtered scanlines: 1 filter byte (0 = None) + row_bytes per row.
    let mut raw = Vec::with_capacity((row_bytes + 1) * (height as usize));
    for y in 0..(height as usize) {
        raw.push(0u8);
        let start = y * row_bytes;
        raw.extend_from_slice(&rgba[start..start + row_bytes]);
    }

    // Wrap raw data in a valid zlib stream (stored DEFLATE blocks).
    let mut zlib = Vec::with_capacity(raw.len() + (raw.len() / 65535 + 1) * 5 + 6);
    zlib.push(0x78); // CMF: deflate, 32K window
    zlib.push(0x01); // FLG: no dict, check bits so (0x78*256+0x01) % 31 == 0
    let mut offset = 0usize;
    while offset < raw.len() {
        let chunk_len = (raw.len() - offset).min(65535);
        let is_final = offset + chunk_len == raw.len();
        zlib.push(if is_final { 0x01 } else { 0x00 });
        let len_u16 = chunk_len as u16;
        let nlen_u16 = !len_u16;
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&nlen_u16.to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
        offset += chunk_len;
    }
    if raw.is_empty() {
        zlib.extend_from_slice(&[0x01, 0x00, 0x00, 0xFF, 0xFF]);
    }
    let adler = adler32(&raw);
    zlib.extend_from_slice(&adler.to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // color type: RGBA
    ihdr[10] = 0; // compression
    ihdr[11] = 0; // filter
    ihdr[12] = 0; // interlace
    write_png_chunk(&mut png, b"IHDR", &ihdr);
    write_png_chunk(&mut png, b"IDAT", &zlib);
    write_png_chunk(&mut png, b"IEND", &[]);
    Ok(png)
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(chunk_type);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65521;
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + byte as u32) % MOD_ADLER;
        b = (b + a) % MOD_ADLER;
    }
    (b << 16) | a
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}
