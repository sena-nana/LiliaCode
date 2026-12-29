use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use lilia_contracts::{ChatAttachment, ChatAttachmentKind};
use mutsuki_agent_contracts::AgentContentPart;
use mutsuki_runtime_contracts::{
    ResourceAccess, ResourceId, ResourceLifetime, ResourceRef, ResourceSealState, ResourceSemantic,
};
use serde::{Deserialize, Serialize};

use crate::HarnessError;

pub const MAX_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;
pub const MAX_INLINE_TEXT_ATTACHMENT_BYTES: usize = 128 * 1024;
pub const ATTACHMENT_HEADER_SNIFF_BYTES: usize = 64;
const ATTACHMENTS_SUBDIR: &str = "artifacts/attachments";
const TEXT_TRUNCATION_MARKER: &str = "\n\n[... 已截断：原文本附件超过 128 KB，如需查看完整内容请使用 workspace.read_file 分段读取 ...]";

/// Product-backed composer attachment holding [`lilia_contracts::ChatAttachment`]
/// plus optional image dimensions extracted from header metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedChatAttachment {
    pub attachment: ChatAttachment,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

impl PreparedChatAttachment {
    pub fn is_image(&self) -> bool {
        self.attachment.is_image()
    }

    pub fn size_bytes(&self) -> u64 {
        self.attachment.size.unwrap_or(0)
    }

    pub fn mime_type(&self) -> &str {
        self.attachment
            .mime
            .as_deref()
            .unwrap_or("application/octet-stream")
    }
}

pub fn attachments_dir(home: &Path) -> PathBuf {
    home.join(ATTACHMENTS_SUBDIR)
}

/// Validates, copies, and inspects a file attachment under `home/artifacts/attachments`.
///
/// Only the first [`ATTACHMENT_HEADER_SNIFF_BYTES`] (64 bytes) are read for MIME magic-byte
/// sniffing and image dimensions so binary/image files up to 20 MiB are never loaded into memory.
/// Text files larger than [`MAX_INLINE_TEXT_ATTACHMENT_BYTES`] (128 KiB) have their stored copy
/// safely truncated on a UTF-8 boundary with a notice so model requests stay within inline limits.
pub fn prepare_file_attachment(
    home: &Path,
    source_path: &Path,
) -> Result<PreparedChatAttachment, HarnessError> {
    let metadata = fs::metadata(source_path).map_err(|err| {
        HarnessError::Agent(format!("无法读取附件 {}: {err}", source_path.display()))
    })?;
    if !metadata.is_file() {
        return Err(HarnessError::Agent(format!(
            "仅支持添加文件附件: {}",
            source_path.display()
        )));
    }
    let size_bytes = metadata.len();
    if size_bytes > MAX_ATTACHMENT_BYTES {
        return Err(HarnessError::Agent(format!(
            "附件 {} 超过 20 MB 大小限制",
            source_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("文件")
        )));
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
    fs::create_dir_all(&dir)?;
    let stored_path = dir.join(format!("{id}-{safe_name}"));

    let header = read_header_magic_bytes(source_path)?;
    let mut mime_type = detect_mime_type_from_header(source_path, &header).to_owned();
    let office_kind = detect_office_extension(source_path);
    let stored_size_bytes = if let Some(kind) = office_kind {
        let extracted =
            extract_office_document_text(source_path, kind, MAX_INLINE_TEXT_ATTACHMENT_BYTES)?;
        let bytes = extracted.as_bytes();
        fs::write(&stored_path, bytes)?;
        mime_type = String::from("text/plain");
        bytes.len() as u64
    } else if is_text_attachment_mime(&mime_type) {
        let (override_mime, written_bytes) =
            normalize_and_store_text_attachment(source_path, &stored_path, size_bytes)?;
        if let Some(m) = override_mime {
            mime_type = m.to_owned();
        }
        written_bytes
    } else {
        fs::copy(source_path, &stored_path)?;
        size_bytes
    };

    let is_image = matches!(
        mime_type.as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    );
    let (width, height) = if is_image {
        detect_image_dimensions_from_file(source_path)
            .or_else(|| detect_image_dimensions_from_header(&header))
            .map_or((None, None), |(w, h)| (Some(w), Some(h)))
    } else {
        (None, None)
    };

    Ok(PreparedChatAttachment {
        attachment: ChatAttachment {
            id,
            name: original_name,
            path: stored_path.to_string_lossy().into_owned(),
            kind: ChatAttachmentKind::File,
            size: Some(stored_size_bytes),
            exists: true,
            mime: Some(mime_type),
            directory: None,
        },
        width,
        height,
    })
}

/// Stores PNG bytes taken from the clipboard under `home/artifacts/attachments`.
pub fn prepare_clipboard_image_attachment(
    home: &Path,
    png_bytes: &[u8],
) -> Result<PreparedChatAttachment, HarnessError> {
    let (width, height) = detect_png_dimensions(png_bytes)
        .filter(|(width, height)| *width > 0 && *height > 0)
        .ok_or_else(|| HarnessError::Agent(String::from("剪贴板图片数据无效")))?;
    let size_bytes = png_bytes.len() as u64;
    if size_bytes > MAX_ATTACHMENT_BYTES {
        return Err(HarnessError::Agent(String::from(
            "剪贴板图片超过 20 MB 大小限制",
        )));
    }

    let id = next_attachment_id();
    let filename = format!("clipboard-{id}.png");
    let dir = attachments_dir(home);
    fs::create_dir_all(&dir)?;
    let stored_path = dir.join(&filename);
    fs::write(&stored_path, png_bytes)?;

    Ok(PreparedChatAttachment {
        attachment: ChatAttachment {
            id,
            name: filename,
            path: stored_path.to_string_lossy().into_owned(),
            kind: ChatAttachmentKind::File,
            size: Some(size_bytes),
            exists: true,
            mime: Some(String::from("image/png")),
            directory: None,
        },
        width: Some(width),
        height: Some(height),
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
    attachments: &[PreparedChatAttachment],
) -> Vec<AgentContentPart> {
    attachments
        .iter()
        .map(|item| {
            let att = &item.attachment;
            let size_bytes = item.size_bytes();
            let mime_type = item.mime_type().to_owned();
            let is_image = item.is_image() && mime_type != "image/svg+xml";
            if !att.path.is_empty() && !Path::new(&att.path).exists() {
                return AgentContentPart::Text {
                    text: format!(
                        "[Missing attachment `{}` ({}, {}); original file was removed]",
                        att.name,
                        mime_type,
                        format_attachment_size(size_bytes)
                    ),
                };
            }
            if !is_image && !is_supported_document_mime(&mime_type) {
                return AgentContentPart::Text {
                    text: format!(
                        "[Unsupported binary attachment `{}` ({}, {}); not sent inline to model]",
                        att.name,
                        mime_type,
                        format_attachment_size(size_bytes)
                    ),
                };
            }
            let kind_id = if is_image {
                String::from("attachment.image")
            } else {
                String::from("attachment.document")
            };
            let resource = ResourceRef {
                ref_id: format!("attachment:{}", att.id).into(),
                resource_id: ResourceId {
                    kind_id: kind_id.clone(),
                    slot_id: att.id.clone(),
                    generation: 1,
                    version: 1,
                },
                semantic: ResourceSemantic::FrozenValue,
                provider_id: String::from("lilia.desktop.composer"),
                resource_kind: kind_id,
                schema: mime_type.clone(),
                version: 1,
                generation: 1,
                access: ResourceAccess::MmapFile {
                    path: att.path.clone(),
                    offset: 0,
                    len: size_bytes,
                    readonly: true,
                },
                size_hint: Some(size_bytes),
                content_hash: None,
                lifetime: ResourceLifetime::Persistent,
                lease: None,
                seal_state: ResourceSealState::Sealed,
            };
            if is_image {
                AgentContentPart::Image {
                    resource,
                    mime_type,
                    width: item.width,
                    height: item.height,
                    size_bytes: Some(size_bytes),
                    provenance: Some(String::from("desktop.composer")),
                }
            } else {
                AgentContentPart::Document {
                    resource,
                    mime_type,
                    filename: Some(att.name.clone()),
                    size_bytes: Some(size_bytes),
                    provenance: Some(String::from("desktop.composer")),
                }
            }
        })
        .collect()
}

pub fn format_prompt_with_attachments(
    prompt: &str,
    attachments: &[PreparedChatAttachment],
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
        let att = &item.attachment;
        let kind = if item.is_image() { "image" } else { "file" };
        let mut details = vec![
            item.mime_type().to_owned(),
            format_attachment_size(item.size_bytes()),
        ];
        if let (Some(w), Some(h)) = (item.width, item.height) {
            details.push(format!("{w}x{h}"));
        }
        lines.push(format!("- [{kind}] {} ({})", att.name, details.join(", ")));
    }
    lines.join("\n")
}

fn is_text_attachment_mime(mime: &str) -> bool {
    mime.starts_with("text/") || mime == "application/json" || mime == "image/svg+xml"
}

fn is_supported_document_mime(mime: &str) -> bool {
    is_text_attachment_mime(mime) || mime == "application/pdf"
}

fn normalize_and_store_text_attachment(
    source_path: &Path,
    dest_path: &Path,
    size_bytes: u64,
) -> Result<(Option<&'static str>, u64), HarnessError> {
    let raw_sample = read_bounded_bytes(source_path, MAX_INLINE_TEXT_ATTACHMENT_BYTES)?;
    if raw_sample.starts_with(&[0xFF, 0xFE]) || raw_sample.starts_with(&[0xFE, 0xFF]) {
        let le = raw_sample.starts_with(&[0xFF, 0xFE]);
        let payload = &raw_sample[2..];
        let mut units = Vec::with_capacity(payload.len() / 2);
        for chunk in payload.as_chunks::<2>().0 {
            units.push(if le {
                u16::from_le_bytes([chunk[0], chunk[1]])
            } else {
                u16::from_be_bytes([chunk[0], chunk[1]])
            });
        }
        let decoded = String::from_utf16_lossy(&units);
        let mut final_text = truncate_utf8_to_budget(&decoded, MAX_INLINE_TEXT_ATTACHMENT_BYTES);
        if size_bytes > MAX_INLINE_TEXT_ATTACHMENT_BYTES as u64
            && !final_text.ends_with(TEXT_TRUNCATION_MARKER)
        {
            let body_budget =
                MAX_INLINE_TEXT_ATTACHMENT_BYTES.saturating_sub(TEXT_TRUNCATION_MARKER.len());
            final_text = format!(
                "{}{}",
                truncate_utf8_to_budget(&final_text, body_budget),
                TEXT_TRUNCATION_MARKER
            );
        }
        let bytes = final_text.as_bytes();
        fs::write(dest_path, bytes)?;
        return Ok((Some("text/plain"), bytes.len() as u64));
    }

    // Detect binary files mislabeled with a text extension (NUL bytes in non-UTF-16 stream).
    if raw_sample.contains(&0) {
        fs::copy(source_path, dest_path)?;
        return Ok((Some("application/octet-stream"), size_bytes));
    }

    if size_bytes <= MAX_INLINE_TEXT_ATTACHMENT_BYTES as u64 {
        match std::str::from_utf8(&raw_sample) {
            Ok(_) => {
                fs::copy(source_path, dest_path)?;
                return Ok((None, size_bytes));
            }
            Err(_) => {
                let notice =
                    "[Note: non-UTF-8 text file transcoded lossily for model compatibility]\n";
                let decoded = String::from_utf8_lossy(&raw_sample);
                let body = truncate_utf8_to_budget(
                    &decoded,
                    MAX_INLINE_TEXT_ATTACHMENT_BYTES.saturating_sub(notice.len()),
                );
                let combined = format!("{notice}{body}");
                let bytes = combined.as_bytes();
                fs::write(dest_path, bytes)?;
                return Ok((Some("text/plain"), bytes.len() as u64));
            }
        }
    }

    let written = write_truncated_text_attachment(source_path, dest_path)?;
    Ok((None, written))
}

fn read_bounded_bytes(source_path: &Path, limit: usize) -> Result<Vec<u8>, HarnessError> {
    let mut file = fs::File::open(source_path)?;
    let mut buf = vec![0u8; limit];
    let mut total = 0usize;
    while total < limit {
        let n = file.read(&mut buf[total..])?;
        if n == 0 {
            break;
        }
        total += n;
    }
    buf.truncate(total);
    Ok(buf)
}

fn truncate_utf8_to_budget(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn write_truncated_text_attachment(
    source_path: &Path,
    dest_path: &Path,
) -> Result<u64, HarnessError> {
    let budget = MAX_INLINE_TEXT_ATTACHMENT_BYTES.saturating_sub(TEXT_TRUNCATION_MARKER.len());
    let mut file = fs::File::open(source_path)?;
    let mut buf = vec![0u8; budget];
    let mut total = 0usize;
    while total < budget {
        let n = file.read(&mut buf[total..])?;
        if n == 0 {
            break;
        }
        total += n;
    }
    buf.truncate(total);
    let prefix = match std::str::from_utf8(&buf) {
        Ok(valid) => valid.to_owned(),
        Err(err) => {
            let valid_up_to = err.valid_up_to();
            if valid_up_to > 0 {
                String::from_utf8_lossy(&buf[..valid_up_to]).into_owned()
            } else {
                String::from_utf8_lossy(&buf).into_owned()
            }
        }
    };
    let mut out = String::with_capacity(prefix.len() + TEXT_TRUNCATION_MARKER.len());
    out.push_str(&prefix);
    out.push_str(TEXT_TRUNCATION_MARKER);
    let bytes = out.as_bytes();
    fs::write(dest_path, bytes)?;
    Ok(bytes.len() as u64)
}

/// Reads at most [`ATTACHMENT_HEADER_SNIFF_BYTES`] (64 bytes) from `path`.
pub fn read_header_magic_bytes(path: &Path) -> Result<Vec<u8>, HarnessError> {
    let mut file = fs::File::open(path)?;
    let mut buf = [0u8; ATTACHMENT_HEADER_SNIFF_BYTES];
    let mut total = 0usize;
    while total < buf.len() {
        let n = file.read(&mut buf[total..])?;
        if n == 0 {
            break;
        }
        total += n;
    }
    Ok(buf[..total].to_vec())
}

pub fn detect_mime_type_from_header(path: &Path, header: &[u8]) -> &'static str {
    if header.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return "image/png";
    }
    if header.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg";
    }
    if header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a") {
        return "image/gif";
    }
    if header.len() >= 12 && &header[0..4] == b"RIFF" && &header[8..12] == b"WEBP" {
        return "image/webp";
    }
    if header.starts_with(b"%PDF-") {
        return "application/pdf";
    }

    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(
        file_name.as_str(),
        "makefile"
            | "gnumakefile"
            | "dockerfile"
            | "rakefile"
            | "gemfile"
            | "cmakelists.txt"
            | ".gitignore"
            | ".gitattributes"
            | ".editorconfig"
            | ".dockerignore"
            | "cargo.lock"
    ) || file_name.starts_with(".env")
    {
        return "text/plain";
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
        Some("svg") => "text/plain",
        Some("pdf") => "application/pdf",
        Some("json" | "jsonl" | "jsonc") => "application/json",
        Some("md" | "markdown" | "mdx") => "text/markdown",
        Some(
            "rs" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "py" | "pyi" | "go" | "java"
            | "kt" | "kts" | "c" | "cpp" | "cc" | "cxx" | "h" | "hpp" | "hh" | "cs" | "fs" | "rb"
            | "php" | "swift" | "lua" | "zig" | "dart" | "r" | "scala" | "clj" | "ex" | "exs"
            | "erl" | "hs" | "ml" | "vue" | "svelte" | "astro" | "toml" | "yaml" | "yml" | "xml"
            | "html" | "htm" | "css" | "scss" | "sass" | "less" | "sh" | "bash" | "zsh" | "fish"
            | "ps1" | "psm1" | "bat" | "cmd" | "sql" | "proto" | "graphql" | "gql" | "env" | "ini"
            | "cfg" | "conf" | "properties" | "tf" | "tfvars" | "hcl" | "nix" | "gradle" | "cmake"
            | "diff" | "patch" | "txt" | "csv" | "tsv" | "log" | "lock",
        ) => "text/plain",
        _ if is_likely_utf8_text(header) => "text/plain",
        _ => "application/octet-stream",
    }
}

fn is_likely_utf8_text(sample: &[u8]) -> bool {
    if sample.is_empty() || sample.contains(&0) {
        return false;
    }
    let valid_len = match std::str::from_utf8(sample) {
        Ok(_) => sample.len(),
        Err(err) => {
            // Allow trailing incomplete multibyte UTF-8 sequence at sniff boundary.
            if err.error_len().is_some() {
                return false;
            }
            err.valid_up_to()
        }
    };
    let text = match std::str::from_utf8(&sample[..valid_len]) {
        Ok(t) => t,
        Err(_) => return false,
    };
    !text
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
}

#[derive(Clone, Copy)]
enum OfficeFormat {
    Docx,
    Xlsx,
    Pptx,
}

fn detect_office_extension(path: &Path) -> Option<OfficeFormat> {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("docx") => Some(OfficeFormat::Docx),
        Some("xlsx") => Some(OfficeFormat::Xlsx),
        Some("pptx") => Some(OfficeFormat::Pptx),
        _ => None,
    }
}

fn extract_office_document_text(
    source_path: &Path,
    format: OfficeFormat,
    max_bytes: usize,
) -> Result<String, HarnessError> {
    let file = fs::File::open(source_path)?;
    let mut archive = zip::ZipArchive::new(file).map_err(|err| {
        HarnessError::Agent(format!(
            "无法解析 Office 文档 {}: {err}",
            source_path.display()
        ))
    })?;
    let mut target_entries: Vec<String> = Vec::new();
    for idx in 0..archive.len() {
        if let Ok(entry) = archive.by_index(idx)
            && let Ok(name) = entry.name()
        {
            let wanted = match format {
                OfficeFormat::Docx => name == "word/document.xml",
                OfficeFormat::Xlsx => {
                    name == "xl/sharedStrings.xml"
                        || (name.starts_with("xl/worksheets/sheet") && name.ends_with(".xml"))
                }
                OfficeFormat::Pptx => {
                    name.starts_with("ppt/slides/slide") && name.ends_with(".xml")
                }
            };
            if wanted {
                target_entries.push(name.into_owned());
            }
        }
    }
    target_entries.sort();
    let mut out = String::new();
    for entry_name in target_entries {
        let Ok(mut entry) = archive.by_name(&entry_name) else {
            continue;
        };
        let mut xml = String::new();
        let mut limited = (&mut entry).take((2 * 1024 * 1024) as u64);
        if limited.read_to_string(&mut xml).is_err() {
            continue;
        }
        let plain = strip_xml_tags_to_text(&xml);
        if !plain.trim().is_empty() {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(&format!("[{entry_name}]\n{plain}"));
        }
        if out.len() >= max_bytes {
            break;
        }
    }
    if out.trim().is_empty() {
        out = String::from("[Office 文档未包含可提取的纯文本内容]");
    }
    if out.len() > max_bytes {
        let mut cut = max_bytes;
        while cut > 0 && !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        out.push_str(TEXT_TRUNCATION_MARKER);
    }
    Ok(out)
}

fn strip_xml_tags_to_text(xml: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    let mut tag_buf = String::new();
    for ch in xml.chars() {
        if ch == '<' {
            in_tag = true;
            tag_buf.clear();
            continue;
        }
        if in_tag {
            if ch == '>' {
                in_tag = false;
                let tag = tag_buf.trim();
                if tag.starts_with("/w:p")
                    || tag.starts_with("/a:p")
                    || tag.starts_with("/row")
                    || tag.starts_with("w:br")
                    || tag.starts_with("w:cr")
                {
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                } else if (tag.starts_with("/w:tc")
                    || tag.starts_with("/c")
                    || tag.starts_with("w:tab"))
                    && !out.ends_with([' ', '\t', '\n'])
                {
                    out.push('\t');
                }
            } else {
                tag_buf.push(ch);
            }
            continue;
        }
        out.push(ch);
    }
    decode_xml_entities(&out)
}

fn decode_xml_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        // The longest entity is `&#1114111;`.
        let decoded = rest
            .bytes()
            .take(12)
            .position(|byte| byte == b';')
            .and_then(|end| Some((xml_entity(&rest[1..end])?, end)));
        if let Some((ch, end)) = decoded {
            out.push(ch);
            rest = &rest[end + 1..];
        } else {
            out.push('&');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

fn xml_entity(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => {
            let code = name.strip_prefix('#')?;
            let code = match code.strip_prefix('x') {
                Some(hex) => u32::from_str_radix(hex, 16),
                None => code.parse(),
            };
            char::from_u32(code.ok()?).filter(|ch| *ch != '\0')
        }
    }
}

fn detect_png_dimensions(header: &[u8]) -> Option<(u32, u32)> {
    if header.len() >= 24 && header.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        let w = u32::from_be_bytes([header[16], header[17], header[18], header[19]]);
        let h = u32::from_be_bytes([header[20], header[21], header[22], header[23]]);
        return Some((w, h));
    }
    None
}

fn detect_webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 30 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    match &bytes[12..16] {
        b"VP8X" if bytes.len() >= 30 => {
            let w = 1 + u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]);
            let h = 1 + u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]);
            Some((w, h))
        }
        b"VP8L" if bytes.len() >= 25 && bytes[20] == 0x2F => {
            let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            Some((w, h))
        }
        b"VP8 " if bytes.len() >= 30 && bytes[23..26] == [0x9D, 0x01, 0x2A] => {
            let w = (u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF) as u32;
            let h = (u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF) as u32;
            Some((w, h))
        }
        _ => None,
    }
}

fn detect_jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 3 < bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        if marker == 0xD8 || marker == 0xD9 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        if i + 2 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            break;
        }
        let is_sof = matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        );
        if is_sof && seg_len >= 7 && i + 7 <= bytes.len() {
            let h = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
            let w = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            if w > 0 && h > 0 {
                return Some((w, h));
            }
        }
        i += seg_len;
    }
    None
}

pub fn detect_image_dimensions_from_file(path: &Path) -> Option<(u32, u32)> {
    let mut file = fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0usize;
    while total < buf.len() {
        let n = file.read(&mut buf[total..]).ok()?;
        if n == 0 {
            break;
        }
        total += n;
    }
    detect_image_dimensions_from_header(&buf[..total])
}

pub fn detect_image_dimensions_from_header(header: &[u8]) -> Option<(u32, u32)> {
    if let Some(dimensions) = detect_png_dimensions(header) {
        return Some(dimensions);
    }
    if header.len() >= 10 && (header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a")) {
        let w = u16::from_le_bytes([header[6], header[7]]) as u32;
        let h = u16::from_le_bytes([header[8], header[9]]) as u32;
        return Some((w, h));
    }
    if let Some(dimensions) = detect_webp_dimensions(header) {
        return Some(dimensions);
    }
    detect_jpeg_dimensions(header)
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
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("att-{ts}-{seq}")
}

#[cfg(test)]
mod tests {
    use std::io::{Seek, Write};

    use super::*;

    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes
    }

    #[test]
    fn prepare_file_attachment_sniffs_64_byte_header_for_large_sparse_file() {
        let temp = tempfile::tempdir().expect("temp dir");
        let src = temp.path().join("huge.png");
        let mut file = fs::File::create(&src).expect("create file");
        std::io::Write::write_all(&mut file, &png_header(3, 2)).expect("write png header");
        // Extend to 10 MiB to prove header sniffing succeeds without full-file read.
        file.set_len(10 * 1024 * 1024).expect("set_len");
        file.rewind().expect("rewind");

        let prepared = prepare_file_attachment(temp.path(), &src).expect("prepare attachment");
        assert_eq!(prepared.attachment.mime.as_deref(), Some("image/png"));
        assert_eq!(prepared.attachment.size, Some(10 * 1024 * 1024));
        assert_eq!(prepared.width, Some(3));
        assert_eq!(prepared.height, Some(2));
        assert!(Path::new(&prepared.attachment.path).is_file());
    }

    #[test]
    fn prepare_clipboard_image_stores_png_bytes_and_rejects_other_data() {
        let temp = tempfile::tempdir().expect("temp dir");
        let png = png_header(2, 2);
        let prepared =
            prepare_clipboard_image_attachment(temp.path(), &png).expect("prepare clipboard");
        assert_eq!(prepared.attachment.mime.as_deref(), Some("image/png"));
        assert_eq!(prepared.width, Some(2));
        assert_eq!(prepared.height, Some(2));
        let stored_bytes = fs::read(&prepared.attachment.path).expect("read stored png");
        assert_eq!(stored_bytes, png);
        assert!(prepare_clipboard_image_attachment(temp.path(), b"not a png").is_err());
        assert!(prepare_clipboard_image_attachment(temp.path(), &png_header(0, 2)).is_err());

        let parts = attachments_to_content_parts(std::slice::from_ref(&prepared));
        assert_eq!(parts.len(), 1);
        let prompt = format_prompt_with_attachments("describe", std::slice::from_ref(&prepared));
        assert!(prompt.contains("Attached files:"));
        assert!(prompt.contains("image/png"));
        assert!(!prompt.contains("artifacts"));
    }

    #[test]
    fn large_text_attachment_truncates_safely_at_128_kib_and_20_mib_limit_enforced() {
        let temp = tempfile::tempdir().expect("temp dir");
        let big_text = temp.path().join("notes.md");
        // Multi-byte UTF-8 content exceeding 128 KiB to verify char-boundary safety.
        let chunk = "中文测试内容与代码说明\n";
        let repeated = chunk.repeat((MAX_INLINE_TEXT_ATTACHMENT_BYTES / chunk.len()) + 500);
        fs::write(&big_text, &repeated).expect("write big text");

        let prepared = prepare_file_attachment(temp.path(), &big_text).expect("prepare big text");
        let stored = fs::read_to_string(&prepared.attachment.path).expect("valid utf8 stored");
        assert!(stored.len() <= MAX_INLINE_TEXT_ATTACHMENT_BYTES);
        assert!(stored.contains("已截断"));
        // Original source file must remain untouched.
        assert_eq!(fs::read_to_string(&big_text).unwrap().len(), repeated.len());

        let too_large = temp.path().join("huge.bin");
        let f = fs::File::create(&too_large).expect("create huge");
        f.set_len(MAX_ATTACHMENT_BYTES + 1)
            .expect("set len > 20MiB");
        assert!(prepare_file_attachment(temp.path(), &too_large).is_err());
    }

    #[test]
    fn svg_non_utf8_and_binary_attachments_degrade_gracefully() {
        let temp = tempfile::tempdir().expect("temp dir");

        let svg = temp.path().join("diagram.svg");
        fs::write(&svg, "<svg xmlns=\"http://www.w3.org/2000/svg\"/>").expect("write svg");
        let svg_prep = prepare_file_attachment(temp.path(), &svg).expect("prep svg");
        assert!(!svg_prep.is_image());
        assert_eq!(svg_prep.mime_type(), "text/plain");
        let svg_parts = attachments_to_content_parts(&[svg_prep]);
        assert!(matches!(svg_parts[0], AgentContentPart::Document { .. }));

        let latin1 = temp.path().join("legacy.txt");
        fs::write(&latin1, b"caf\xe9 au lait").expect("write non-utf8");
        let latin1_prep = prepare_file_attachment(temp.path(), &latin1).expect("prep non-utf8");
        let stored_text = fs::read_to_string(&latin1_prep.attachment.path).expect("valid utf8");
        assert!(stored_text.contains("non-UTF-8"));

        let bin = temp.path().join("archive.bin");
        fs::write(&bin, [0x00u8, 0x01, 0x02, 0xFF]).expect("write bin");
        let bin_prep = prepare_file_attachment(temp.path(), &bin).expect("prep bin");
        let bin_parts = attachments_to_content_parts(&[bin_prep]);
        assert!(matches!(bin_parts[0], AgentContentPart::Text { .. }));
    }

    #[test]
    fn office_documents_are_stored_as_their_text() {
        let temp = tempfile::tempdir().expect("temp dir");
        let text_of = |name: &str, parts: &[(&str, &str)]| {
            let source = temp.path().join(name);
            let mut archive = zip::ZipWriter::new(fs::File::create(&source).unwrap());
            for (part, xml) in parts {
                let options = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated);
                archive.start_file(*part, options).unwrap();
                archive.write_all(xml.as_bytes()).unwrap();
            }
            archive.finish().unwrap();
            let prepared = prepare_file_attachment(temp.path(), &source).unwrap();
            assert_eq!(prepared.mime_type(), "text/plain");
            fs::read_to_string(&prepared.attachment.path).unwrap()
        };

        let docx = text_of(
            "a.docx",
            &[
                ("[Content_Types].xml", "<Types>not text</Types>"),
                (
                    "word/document.xml",
                    "<w:p><w:t>第一段</w:t></w:p><w:p><w:t>A &amp; B</w:t></w:p>",
                ),
            ],
        );
        assert!(docx.contains("第一段\nA & B") && !docx.contains("not text"));
        let xlsx = text_of(
            "a.xlsx",
            &[
                ("xl/worksheets/sheet1.xml", "<row><c><v>42</v></c></row>"),
                (
                    "xl/sharedStrings.xml",
                    "<si><t>名称</t></si><si><t>&#34920;&#x683C; &amp;#65; &#0; a&b;</t></si>",
                ),
            ],
        );
        assert!(xlsx.contains("42") && xlsx.contains("名称"));
        assert!(xlsx.contains("表格 &#65; &#0; a&b;"), "{xlsx}");
        let pptx = text_of(
            "a.pptx",
            &[
                ("ppt/slides/slide2.xml", "<a:p><a:t>第二页</a:t></a:p>"),
                ("ppt/slides/slide1.xml", "<a:p><a:t>第一页</a:t></a:p>"),
            ],
        );
        assert!(pptx.find("第一页") < pptx.find("第二页"));
        assert!(pptx.contains("第一页"));
    }
}
