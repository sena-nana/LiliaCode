use super::*;

pub fn language_for_path(path: &str) -> Option<&'static str> {
    let ext = path.rsplit('.').next()?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some("rust"),
        "ts" | "mts" | "cts" => Some("typescript"),
        "tsx" => Some("tsx"),
        "js" | "mjs" | "cjs" => Some("javascript"),
        "jsx" => Some("jsx"),
        "py" | "pyi" => Some("python"),
        "go" => Some("go"),
        "json" => Some("json"),
        "toml" => Some("toml"),
        "yaml" | "yml" => Some("yaml"),
        "md" | "markdown" => Some("markdown"),
        "html" | "htm" => Some("html"),
        "css" => Some("css"),
        "sh" | "bash" | "zsh" => Some("bash"),
        "ps1" => Some("powershell"),
        "sql" => Some("sql"),
        "xml" => Some("xml"),
        "c" | "h" => Some("c"),
        "cpp" | "cc" | "cxx" | "hpp" => Some("cpp"),
        "java" => Some("java"),
        "kt" | "kts" => Some("kotlin"),
        _ => None,
    }
}

pub fn byte_offset_to_lsp_position(text: &str, byte_offset: usize) -> (u32, u32) {
    let clamped = byte_offset.min(text.len());
    let mut safe = clamped;
    while safe > 0 && !text.is_char_boundary(safe) {
        safe -= 1;
    }
    let prefix = &text[..safe];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() as u32;
    let line_start = prefix.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let character = prefix[line_start..].encode_utf16().count() as u32;
    (line, character)
}

pub(super) fn normalize_diag_path(path: &str) -> String {
    let replaced = path.trim().replace('\\', "/");
    replaced.strip_prefix("./").unwrap_or(&replaced).to_owned()
}

pub(super) fn diagnostic_paths_match(diag_path: &str, selected_path: &str) -> bool {
    let selected = normalize_diag_path(selected_path);
    if selected.is_empty() {
        return false;
    }
    let diag = normalize_diag_path(diag_path);
    if diag == selected {
        return true;
    }
    if diag.starts_with("file://") {
        return diag
            .strip_suffix(&selected)
            .is_some_and(|prefix| prefix.ends_with('/'));
    }
    false
}

pub(super) fn diagnostic_severity(label: &str) -> TextDiagnosticSeverity {
    match label {
        "错误" => TextDiagnosticSeverity::Error,
        "警告" => TextDiagnosticSeverity::Warning,
        "提示" => TextDiagnosticSeverity::Information,
        _ => TextDiagnosticSeverity::Hint,
    }
}

/// Converts 1-based LSP `(line, character)` coordinates into UTF-8 `(offset, length)`
/// byte offsets expected by NanaUI [`TextDiagnosticSpan`].
pub fn lsp_position_to_byte_span(text: &str, line_1based: u32, col_1based: u32) -> (usize, usize) {
    if text.is_empty() {
        return (0, 0);
    }
    let target_line = usize::try_from(line_1based.saturating_sub(1)).unwrap_or(usize::MAX);
    let target_utf16_col = usize::try_from(col_1based.saturating_sub(1)).unwrap_or(usize::MAX);

    let mut line_start_byte = 0usize;
    for (idx, raw_line) in text.split('\n').enumerate() {
        let line_str = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if idx == target_line {
            let mut utf16_pos = 0usize;
            let mut col_byte = line_str.len();
            for (byte_idx, ch) in line_str.char_indices() {
                if utf16_pos >= target_utf16_col {
                    col_byte = byte_idx;
                    break;
                }
                utf16_pos += ch.len_utf16();
            }

            if col_byte < line_str.len() {
                let rest = &line_str[col_byte..];
                let first = rest.chars().next().expect("non-empty slice");
                let length = if first.is_alphanumeric() || first == '_' {
                    rest.char_indices()
                        .take_while(|&(_, ch)| ch.is_alphanumeric() || ch == '_')
                        .last()
                        .map(|(i, ch)| i + ch.len_utf8())
                        .unwrap_or(first.len_utf8())
                } else {
                    first.len_utf8()
                };
                return (line_start_byte + col_byte, length);
            }

            if let Some((last_idx, last_ch)) = line_str.char_indices().next_back() {
                return (line_start_byte + last_idx, last_ch.len_utf8());
            }
            let len = usize::from(line_start_byte < text.len());
            return (line_start_byte, len);
        }
        line_start_byte = line_start_byte.saturating_add(raw_line.len() + 1);
    }

    if let Some((last_idx, last_ch)) = text.char_indices().next_back() {
        (last_idx, last_ch.len_utf8())
    } else {
        (0, 0)
    }
}

pub fn map_lsp_diagnostics_for_file(
    selected_path: &str,
    text: &str,
    rows: &[LspDiagnosticRow],
) -> Arc<[TextDiagnosticSpan]> {
    let spans: Vec<TextDiagnosticSpan> = rows
        .iter()
        .filter(|row| diagnostic_paths_match(&row.path, selected_path))
        .map(|row| {
            if row.end_line > 0 && row.end_character > 0 {
                TextDiagnosticSpan::at_utf16_position(
                    text,
                    row.line.saturating_sub(1),
                    row.character.saturating_sub(1),
                    row.end_line.saturating_sub(1),
                    row.end_character.saturating_sub(1),
                    diagnostic_severity(&row.severity),
                    row.message.clone(),
                )
            } else {
                let (offset, fallback_len) =
                    lsp_position_to_byte_span(text, row.line, row.character);
                TextDiagnosticSpan::new(offset, fallback_len, diagnostic_severity(&row.severity))
                    .with_message(row.message.clone())
            }
        })
        .collect();
    Arc::from(spans)
}
