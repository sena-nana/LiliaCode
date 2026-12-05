use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use lilia_contracts::{ChatAttachment, ChatAttachmentKind};
use lilia_platform::{ClipboardImage, encode_rgba_png};
use mutsuki_agent_contracts::AgentContentPart;
use mutsuki_runtime_contracts::{
    ResourceAccess, ResourceId, ResourceLifetime, ResourceRef, ResourceSealState, ResourceSemantic,
};
use serde::{Deserialize, Serialize};

use crate::HarnessError;

pub const MAX_ATTACHMENT_BYTES: u64 = 25 * 1024 * 1024;
pub const ATTACHMENT_HEADER_SNIFF_BYTES: usize = 64;
const ATTACHMENTS_SUBDIR: &str = "artifacts/attachments";

/// Product-backed composer attachment holding [`lilia_contracts::ChatAttachment`]
/// plus optional image dimensions extracted from header metadata or clipboard pixels.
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
/// sniffing and image dimensions so files up to 25 MiB are never loaded into memory.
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
            "附件 {} 超过 25 MB 大小限制",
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
    fs::copy(source_path, &stored_path)?;

    let header = read_header_magic_bytes(&stored_path)?;
    let mime_type = detect_mime_type_from_header(source_path, &header).to_owned();
    let is_image = mime_type.starts_with("image/");
    let (width, height) = if is_image {
        detect_image_dimensions_from_header(&header)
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
            size: Some(size_bytes),
            exists: true,
            mime: Some(mime_type),
            directory: None,
        },
        width,
        height,
    })
}

/// Encodes a [`ClipboardImage`] to PNG via `lilia_platform::encode_rgba_png` (using the
/// workspace `png` crate) and stores it under `home/artifacts/attachments`.
pub fn prepare_clipboard_image_attachment(
    home: &Path,
    image: &ClipboardImage,
) -> Result<PreparedChatAttachment, HarnessError> {
    if image.width == 0 || image.height == 0 {
        return Err(HarnessError::Agent(String::from("剪贴板图片尺寸无效")));
    }
    let expected_len = (image.width as usize)
        .checked_mul(image.height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| HarnessError::Agent(String::from("剪贴板图片尺寸溢出")))?;
    if image.rgba.len() != expected_len {
        return Err(HarnessError::Agent(String::from(
            "剪贴板图片像素数据不完整",
        )));
    }

    let png_bytes = encode_rgba_png(image.width, image.height, &image.rgba)
        .map_err(|err| HarnessError::Agent(err.to_string()))?;
    let size_bytes = png_bytes.len() as u64;
    if size_bytes > MAX_ATTACHMENT_BYTES {
        return Err(HarnessError::Agent(String::from(
            "剪贴板图片超过 25 MB 大小限制",
        )));
    }

    let id = next_attachment_id();
    let filename = format!("clipboard-{id}.png");
    let dir = attachments_dir(home);
    fs::create_dir_all(&dir)?;
    let stored_path = dir.join(&filename);
    fs::write(&stored_path, &png_bytes)?;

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
    attachments: &[PreparedChatAttachment],
) -> Vec<AgentContentPart> {
    attachments
        .iter()
        .map(|item| {
            let att = &item.attachment;
            let size_bytes = item.size_bytes();
            let mime_type = item.mime_type().to_owned();
            let is_image = item.is_image();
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
        lines.push(format!(
            "- [{kind}] {} ({}, {}) -> {}",
            att.name,
            item.mime_type(),
            format_attachment_size(item.size_bytes()),
            att.path
        ));
    }
    lines.join("\n")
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

pub fn detect_image_dimensions_from_header(header: &[u8]) -> Option<(u32, u32)> {
    if header.len() >= 24 && header.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        let w = u32::from_be_bytes([header[16], header[17], header[18], header[19]]);
        let h = u32::from_be_bytes([header[20], header[21], header[22], header[23]]);
        return Some((w, h));
    }
    if header.len() >= 10 && (header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a")) {
        let w = u16::from_le_bytes([header[6], header[7]]) as u32;
        let h = u16::from_le_bytes([header[8], header[9]]) as u32;
        return Some((w, h));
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
    use std::io::Seek;

    use super::*;

    #[test]
    fn prepare_file_attachment_sniffs_64_byte_header_for_large_sparse_file() {
        let temp = tempfile::tempdir().expect("temp dir");
        let src = temp.path().join("huge.png");
        let mut file = fs::File::create(&src).expect("create file");
        let png = encode_rgba_png(3, 2, &[255u8; 3 * 2 * 4]).expect("png");
        std::io::Write::write_all(&mut file, &png).expect("write png header");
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
    fn prepare_clipboard_image_encodes_with_workspace_png_crate() {
        let temp = tempfile::tempdir().expect("temp dir");
        let img = ClipboardImage {
            width: 2,
            height: 2,
            rgba: vec![255u8; 16],
        };
        let prepared =
            prepare_clipboard_image_attachment(temp.path(), &img).expect("prepare clipboard");
        assert_eq!(prepared.attachment.mime.as_deref(), Some("image/png"));
        assert_eq!(prepared.width, Some(2));
        assert_eq!(prepared.height, Some(2));
        let stored_bytes = fs::read(&prepared.attachment.path).expect("read stored png");
        assert!(stored_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

        let parts = attachments_to_content_parts(&[prepared.clone()]);
        assert_eq!(parts.len(), 1);
        let prompt = format_prompt_with_attachments("describe", &[prepared]);
        assert!(prompt.contains("Attached files:"));
        assert!(prompt.contains("image/png"));
    }
}
