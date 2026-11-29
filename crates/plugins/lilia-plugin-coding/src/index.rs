use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use lilia_plugin_workspace::{WorkspaceError, WorkspaceSandbox};
use serde::{Deserialize, Serialize};

use crate::CodingError;

/// Default maximum number of symbols returned by [`index_symbols`].
pub const DEFAULT_MAX_INDEX_RESULTS: usize = 200;
/// Default maximum file size inspected by the symbol indexer (512 KiB).
pub const DEFAULT_MAX_INDEX_FILE_BYTES: usize = 512 * 1024;

/// Kind of symbol extracted by [`index_symbols`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Function,
    Struct,
    Enum,
    Trait,
    Impl,
    Heading,
    Section,
}

/// Deterministic symbol entry within a workspace file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolEntry {
    pub path: String,
    pub line: usize,
    pub kind: SymbolKind,
    pub name: String,
}

/// Bounded symbol index response used by `coding.code_index`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeIndexResult {
    pub query: Option<String>,
    pub path_prefix: Option<String>,
    pub symbols: Vec<SymbolEntry>,
    pub truncated: bool,
}

/// Indexes Rust (`fn`/`struct`/`enum`/`trait`/`impl`), Markdown (`#`), and TOML (`[...]`)
/// symbols inside `sandbox` in deterministic lexicographical path order.
pub fn index_symbols(
    sandbox: &WorkspaceSandbox,
    query: Option<&str>,
    path_prefix: Option<&str>,
    max_results: usize,
) -> Result<Vec<SymbolEntry>, CodingError> {
    let result = index_symbols_bounded(
        sandbox,
        query,
        path_prefix,
        max_results,
        DEFAULT_MAX_INDEX_FILE_BYTES,
    )?;
    Ok(result.symbols)
}

/// Bounded symbol indexing returning symbols along with truncation metadata.
pub fn index_symbols_bounded(
    sandbox: &WorkspaceSandbox,
    query: Option<&str>,
    path_prefix: Option<&str>,
    max_results: usize,
    max_file_bytes: usize,
) -> Result<CodeIndexResult, CodingError> {
    if max_results == 0 {
        return Err(CodingError::InvalidInput(
            "max_results must be greater than zero".into(),
        ));
    }
    if max_file_bytes == 0 {
        return Err(CodingError::InvalidInput(
            "max_file_bytes must be greater than zero".into(),
        ));
    }

    let normalized_prefix = normalize_path_prefix(sandbox, path_prefix)?;
    let query_needle = query
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_lowercase);

    let mut visited_dirs = BTreeSet::new();
    visited_dirs.insert(sandbox.root().to_path_buf());
    let mut files = Vec::new();
    collect_indexable_files(sandbox, sandbox.root(), &mut visited_dirs, &mut files)?;
    files.sort_by(|left, right| left.0.cmp(&right.0));

    let mut symbols = Vec::new();
    let mut truncated = false;

    'files: for (rel_path, full_path) in files {
        if let Some(prefix) = normalized_prefix.as_deref()
            && !rel_path.starts_with(prefix)
        {
            continue;
        }
        let Ok(meta) = fs::metadata(&full_path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > max_file_bytes as u64 {
            continue;
        }
        let Ok(bytes) = fs::read(&full_path) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };

        let extracted = match file_language(&rel_path) {
            Some(Language::Rust) => extract_rust_symbols(&rel_path, text),
            Some(Language::Markdown) => extract_markdown_headings(&rel_path, text),
            Some(Language::Toml) => extract_toml_sections(&rel_path, text),
            None => continue,
        };

        for entry in extracted {
            if let Some(needle) = query_needle.as_deref() {
                let matches_name = entry.name.to_lowercase().contains(needle);
                let matches_path = entry.path.to_lowercase().contains(needle);
                if !matches_name && !matches_path {
                    continue;
                }
            }
            if symbols.len() >= max_results {
                truncated = true;
                break 'files;
            }
            symbols.push(entry);
        }
    }

    Ok(CodeIndexResult {
        query: query
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        path_prefix: normalized_prefix,
        symbols,
        truncated,
    })
}

#[derive(Clone, Copy)]
enum Language {
    Rust,
    Markdown,
    Toml,
}

fn file_language(rel_path: &str) -> Option<Language> {
    let lower = rel_path.to_ascii_lowercase();
    if lower.ends_with(".rs") {
        Some(Language::Rust)
    } else if lower.ends_with(".md") || lower.ends_with(".markdown") {
        Some(Language::Markdown)
    } else if lower.ends_with(".toml") {
        Some(Language::Toml)
    } else {
        None
    }
}

fn normalize_path_prefix(
    sandbox: &WorkspaceSandbox,
    raw: Option<&str>,
) -> Result<Option<String>, CodingError> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if raw.contains('\0') {
        return Err(WorkspaceError::InvalidPath {
            path: raw.to_owned(),
            reason: "path_prefix contains null byte".into(),
        }
        .into());
    }
    let path = Path::new(raw);
    for component in path.components() {
        if matches!(component, Component::ParentDir) {
            return Err(WorkspaceError::PathEscape {
                path: raw.to_owned(),
            }
            .into());
        }
    }
    if path.is_absolute() {
        let resolved = sandbox.resolve_existing(raw)?;
        let rel = sandbox.relative_path(&resolved)?;
        return Ok((rel != ".").then_some(rel));
    }

    let normalized = raw.replace('\\', "/");
    let stripped = normalized.trim_start_matches("./");
    if stripped.is_empty() || stripped == "." {
        Ok(None)
    } else {
        Ok(Some(stripped.to_owned()))
    }
}

fn collect_indexable_files(
    sandbox: &WorkspaceSandbox,
    dir: &Path,
    visited_dirs: &mut BTreeSet<PathBuf>,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), CodingError> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir)? {
        entries.push(entry?);
    }
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let file_name = entry.file_name();
        if file_name == ".git" || file_name == "target" || file_name == "node_modules" {
            continue;
        }
        let entry_path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            let Ok(target_canon) = fs::canonicalize(&entry_path) else {
                continue;
            };
            if !target_canon.starts_with(sandbox.root()) {
                continue;
            }
            if target_canon.is_dir() {
                if visited_dirs.insert(target_canon.clone()) {
                    collect_indexable_files(sandbox, &target_canon, visited_dirs, out)?;
                }
            } else if target_canon.is_file()
                && let Ok(rel) = sandbox.relative_path(&target_canon)
                && file_language(&rel).is_some()
            {
                out.push((rel, target_canon));
            }
        } else if file_type.is_dir() {
            let canon_dir = fs::canonicalize(&entry_path)?;
            if canon_dir.starts_with(sandbox.root()) && visited_dirs.insert(canon_dir.clone()) {
                collect_indexable_files(sandbox, &canon_dir, visited_dirs, out)?;
            }
        } else if file_type.is_file()
            && let Ok(rel) = sandbox.relative_path(&entry_path)
            && file_language(&rel).is_some()
        {
            out.push((rel, entry_path));
        }
    }

    Ok(())
}

fn extract_rust_symbols(path: &str, text: &str) -> Vec<SymbolEntry> {
    let mut entries = Vec::new();
    let mut in_block_comment = false;

    for (idx, raw_line) in text.lines().enumerate() {
        let trimmed = raw_line.trim();
        if in_block_comment {
            if let Some(end) = trimmed.find("*/") {
                in_block_comment = false;
                let rest = trimmed[end + 2..].trim();
                if let Some((kind, name)) = parse_rust_symbol_line(rest) {
                    entries.push(SymbolEntry {
                        path: path.to_owned(),
                        line: idx + 1,
                        kind,
                        name,
                    });
                }
            }
            continue;
        }

        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        if let Some(comment_start) = trimmed.find("/*") {
            if let Some(comment_end) = trimmed[comment_start + 2..].find("*/") {
                let before = trimmed[..comment_start].trim();
                let after = trimmed[comment_start + 2 + comment_end + 2..].trim();
                let candidate = if before.is_empty() { after } else { before };
                if let Some((kind, name)) = parse_rust_symbol_line(candidate) {
                    entries.push(SymbolEntry {
                        path: path.to_owned(),
                        line: idx + 1,
                        kind,
                        name,
                    });
                }
            } else {
                in_block_comment = true;
            }
            continue;
        }

        if let Some((kind, name)) = parse_rust_symbol_line(trimmed) {
            entries.push(SymbolEntry {
                path: path.to_owned(),
                line: idx + 1,
                kind,
                name,
            });
        }
    }

    entries
}

fn parse_rust_symbol_line(line: &str) -> Option<(SymbolKind, String)> {
    let mut rest = strip_rust_prefixes(line);
    if let Some(after_fn) = strip_keyword(rest, "fn") {
        let name = extract_rust_ident(after_fn)?;
        return Some((SymbolKind::Function, name.to_owned()));
    }
    if let Some(after_struct) = strip_keyword(rest, "struct") {
        let name = extract_rust_ident(after_struct)?;
        return Some((SymbolKind::Struct, name.to_owned()));
    }
    if let Some(after_enum) = strip_keyword(rest, "enum") {
        let name = extract_rust_ident(after_enum)?;
        return Some((SymbolKind::Enum, name.to_owned()));
    }
    if let Some(after_trait) = strip_keyword(rest, "trait") {
        let name = extract_rust_ident(after_trait)?;
        return Some((SymbolKind::Trait, name.to_owned()));
    }
    rest = rest.trim_start();
    if let Some(after_impl) = rest.strip_prefix("impl")
        && (after_impl.is_empty()
            || after_impl.starts_with(char::is_whitespace)
            || after_impl.starts_with('<'))
    {
        let header = after_impl
            .split("//")
            .next()
            .unwrap_or(after_impl)
            .split('{')
            .next()
            .unwrap_or(after_impl)
            .trim();
        let header = header.split(" where ").next().unwrap_or(header).trim();
        if !header.is_empty() {
            return Some((SymbolKind::Impl, header.to_owned()));
        }
    }
    None
}

fn strip_rust_prefixes(mut line: &str) -> &str {
    loop {
        let trimmed = line.trim_start();
        if let Some(after_pub) = trimmed.strip_prefix("pub") {
            let after_ws = after_pub.trim_start();
            if after_pub.starts_with('(') {
                if let Some(close) = after_pub.find(')') {
                    line = &after_pub[close + 1..];
                    continue;
                }
            } else if after_pub.starts_with(char::is_whitespace) {
                line = after_ws;
                continue;
            }
        }
        let mut matched = false;
        for kw in ["default", "async", "unsafe", "const"] {
            if let Some(after) = strip_keyword(trimmed, kw) {
                line = after;
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }
        if let Some(after_extern) = strip_keyword(trimmed, "extern") {
            let after_ws = after_extern.trim_start();
            if let Some(after_quote) = after_ws.strip_prefix('"')
                && let Some(end_quote) = after_quote.find('"')
            {
                line = &after_quote[end_quote + 1..];
                continue;
            }
            line = after_ws;
            continue;
        }
        return trimmed;
    }
}

fn strip_keyword<'a>(line: &'a str, keyword: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(keyword)?;
    if rest.starts_with(char::is_whitespace) {
        Some(rest.trim_start())
    } else {
        None
    }
}

fn extract_rust_ident(raw: &str) -> Option<&str> {
    let ident_len = raw
        .char_indices()
        .take_while(|(idx, ch)| {
            if *idx == 0 {
                ch.is_ascii_alphabetic() || *ch == '_'
            } else {
                ch.is_ascii_alphanumeric() || *ch == '_'
            }
        })
        .last()
        .map(|(idx, ch)| idx + ch.len_utf8())?;
    Some(&raw[..ident_len])
}

fn extract_markdown_headings(path: &str, text: &str) -> Vec<SymbolEntry> {
    let mut entries = Vec::new();
    let mut active_fence: Option<(char, usize)> = None;

    for (idx, raw_line) in text.lines().enumerate() {
        let trimmed = raw_line.trim_start();
        if let Some((fence_char, fence_len)) = active_fence {
            let count = trimmed.chars().take_while(|c| *c == fence_char).count();
            if count >= fence_len && trimmed[count..].trim().is_empty() {
                active_fence = None;
            }
            continue;
        }

        if let Some(fence_char) = trimmed.chars().next().filter(|c| *c == '`' || *c == '~') {
            let count = trimmed.chars().take_while(|c| *c == fence_char).count();
            if count >= 3 {
                active_fence = Some((fence_char, count));
                continue;
            }
        }

        let hashes = trimmed.bytes().take_while(|b| *b == b'#').count();
        if (1..=6).contains(&hashes) {
            let after_hashes = &trimmed[hashes..];
            if after_hashes.starts_with(' ') || after_hashes.starts_with('\t') {
                let title = trim_markdown_closing_hashes(after_hashes.trim());
                if !title.is_empty() {
                    entries.push(SymbolEntry {
                        path: path.to_owned(),
                        line: idx + 1,
                        kind: SymbolKind::Heading,
                        name: title.to_owned(),
                    });
                }
            }
        }
    }

    entries
}

fn trim_markdown_closing_hashes(heading: &str) -> &str {
    let trimmed = heading.trim_end();
    let without_hashes = trimmed.trim_end_matches('#');
    if without_hashes.len() < trimmed.len()
        && (without_hashes.is_empty() || without_hashes.ends_with([' ', '\t']))
    {
        without_hashes.trim_end()
    } else {
        trimmed
    }
}

fn extract_toml_sections(path: &str, text: &str) -> Vec<SymbolEntry> {
    let mut entries = Vec::new();

    for (idx, raw_line) in text.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (inner, rest) = if let Some(after_open) = trimmed.strip_prefix("[[") {
            let Some((section, after_close)) = after_open.split_once("]]") else {
                continue;
            };
            (section.trim(), after_close.trim())
        } else if let Some(after_open) = trimmed.strip_prefix('[') {
            let Some((section, after_close)) = after_open.split_once(']') else {
                continue;
            };
            (section.trim(), after_close.trim())
        } else {
            continue;
        };

        if !inner.is_empty() && (rest.is_empty() || rest.starts_with('#')) {
            entries.push(SymbolEntry {
                path: path.to_owned(),
                line: idx + 1,
                kind: SymbolKind::Section,
                name: inner.to_owned(),
            });
        }
    }

    entries
}
