use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use lilia_plugin_workspace::{WorkspaceError, WorkspaceSandbox};
use serde::{Deserialize, Serialize};
use tree_sitter::{Language as TsLanguage, Node, Parser};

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
    Method,
    Struct,
    Class,
    Interface,
    Enum,
    Trait,
    Impl,
    TypeAlias,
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

/// Indexes multi-language symbols (Rust, TypeScript/TSX, JavaScript/JSX, Python, Go via
/// `tree-sitter` AST parsing, plus Markdown headings and TOML sections) inside `sandbox`
/// in deterministic lexicographical path order.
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
            Some(Language::Rust) => extract_tree_sitter_symbols(
                &rel_path,
                text,
                tree_sitter_rust::LANGUAGE.into(),
                Language::Rust,
            ),
            Some(Language::TypeScript) => extract_tree_sitter_symbols(
                &rel_path,
                text,
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
                Language::TypeScript,
            ),
            Some(Language::Tsx) => extract_tree_sitter_symbols(
                &rel_path,
                text,
                tree_sitter_typescript::LANGUAGE_TSX.into(),
                Language::Tsx,
            ),
            Some(Language::JavaScript) => extract_tree_sitter_symbols(
                &rel_path,
                text,
                tree_sitter_javascript::LANGUAGE.into(),
                Language::JavaScript,
            ),
            Some(Language::Python) => extract_tree_sitter_symbols(
                &rel_path,
                text,
                tree_sitter_python::LANGUAGE.into(),
                Language::Python,
            ),
            Some(Language::Go) => extract_tree_sitter_symbols(
                &rel_path,
                text,
                tree_sitter_go::LANGUAGE.into(),
                Language::Go,
            ),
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Language {
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
    Go,
    Markdown,
    Toml,
}

fn file_language(rel_path: &str) -> Option<Language> {
    let lower = rel_path.to_ascii_lowercase();
    if lower.ends_with(".rs") {
        Some(Language::Rust)
    } else if lower.ends_with(".tsx") {
        Some(Language::Tsx)
    } else if lower.ends_with(".ts") || lower.ends_with(".mts") || lower.ends_with(".cts") {
        Some(Language::TypeScript)
    } else if lower.ends_with(".js")
        || lower.ends_with(".jsx")
        || lower.ends_with(".mjs")
        || lower.ends_with(".cjs")
    {
        Some(Language::JavaScript)
    } else if lower.ends_with(".py") || lower.ends_with(".pyi") {
        Some(Language::Python)
    } else if lower.ends_with(".go") {
        Some(Language::Go)
    } else if lower.ends_with(".md") || lower.ends_with(".markdown") {
        Some(Language::Markdown)
    } else if lower.ends_with(".toml") {
        Some(Language::Toml)
    } else {
        None
    }
}

fn extract_tree_sitter_symbols(
    path: &str,
    source: &str,
    ts_language: TsLanguage,
    lang: Language,
) -> Vec<SymbolEntry> {
    let mut parser = Parser::new();
    if parser.set_language(&ts_language).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(source, None) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let root = tree.root_node();
    walk_ast_node(path, source.as_bytes(), root, lang, false, &mut out);
    out
}

fn walk_ast_node(
    path: &str,
    src: &[u8],
    node: Node<'_>,
    lang: Language,
    inside_container: bool,
    out: &mut Vec<SymbolEntry>,
) {
    let kind = node.kind();
    let line = node.start_position().row + 1;
    let mut child_inside_container = inside_container;

    match lang {
        Language::Rust => match kind {
            "struct_item" => {
                if let Some(name) = field_text(node, "name", src) {
                    push_symbol(out, path, line, SymbolKind::Struct, name);
                }
            }
            "enum_item" => {
                if let Some(name) = field_text(node, "name", src) {
                    push_symbol(out, path, line, SymbolKind::Enum, name);
                }
            }
            "trait_item" => {
                if let Some(name) = field_text(node, "name", src) {
                    push_symbol(out, path, line, SymbolKind::Trait, name);
                }
                child_inside_container = true;
            }
            "impl_item" => {
                let trait_part = field_text(node, "trait", src);
                let type_part = field_text(node, "type", src);
                let label = match (trait_part, type_part) {
                    (Some(tr), Some(ty)) => format!("{tr} for {ty}"),
                    (None, Some(ty)) => ty,
                    (Some(tr), None) => tr,
                    (None, None) => String::new(),
                };
                if !label.is_empty() {
                    push_symbol(out, path, line, SymbolKind::Impl, label);
                }
                child_inside_container = true;
            }
            "type_item" => {
                if let Some(name) = field_text(node, "name", src) {
                    push_symbol(out, path, line, SymbolKind::TypeAlias, name);
                }
            }
            "function_item" | "function_signature_item" => {
                if let Some(name) = field_text(node, "name", src) {
                    let sym_kind = if inside_container {
                        SymbolKind::Method
                    } else {
                        SymbolKind::Function
                    };
                    push_symbol(out, path, line, sym_kind, name);
                }
                child_inside_container = false;
            }
            _ => {}
        },
        Language::TypeScript | Language::Tsx | Language::JavaScript => match kind {
            "function_declaration" | "generator_function_declaration" => {
                if let Some(name) = field_text(node, "name", src) {
                    push_symbol(out, path, line, SymbolKind::Function, name);
                }
                child_inside_container = false;
            }
            "method_definition" | "method_signature" => {
                if let Some(name) = field_text(node, "name", src) {
                    push_symbol(out, path, line, SymbolKind::Method, name);
                }
                child_inside_container = false;
            }
            "class_declaration" | "abstract_class_declaration" => {
                if let Some(name) = field_text(node, "name", src) {
                    push_symbol(out, path, line, SymbolKind::Class, name);
                }
                child_inside_container = true;
            }
            "interface_declaration" => {
                if let Some(name) = field_text(node, "name", src) {
                    push_symbol(out, path, line, SymbolKind::Interface, name);
                }
                child_inside_container = true;
            }
            "enum_declaration" => {
                if let Some(name) = field_text(node, "name", src) {
                    push_symbol(out, path, line, SymbolKind::Enum, name);
                }
            }
            "type_alias_declaration" => {
                if let Some(name) = field_text(node, "name", src) {
                    push_symbol(out, path, line, SymbolKind::TypeAlias, name);
                }
            }
            "variable_declarator" => {
                if let Some(val) = node.child_by_field_name("value")
                    && matches!(
                        val.kind(),
                        "arrow_function" | "function_expression" | "function"
                    )
                    && let Some(name) = field_text(node, "name", src)
                {
                    push_symbol(out, path, line, SymbolKind::Function, name);
                }
            }
            _ => {}
        },
        Language::Python => match kind {
            "class_definition" => {
                if let Some(name) = field_text(node, "name", src) {
                    push_symbol(out, path, line, SymbolKind::Class, name);
                }
                child_inside_container = true;
            }
            "function_definition" => {
                if let Some(name) = field_text(node, "name", src) {
                    let sym_kind = if inside_container {
                        SymbolKind::Method
                    } else {
                        SymbolKind::Function
                    };
                    push_symbol(out, path, line, sym_kind, name);
                }
                child_inside_container = false;
            }
            _ => {}
        },
        Language::Go => match kind {
            "function_declaration" => {
                if let Some(name) = field_text(node, "name", src) {
                    push_symbol(out, path, line, SymbolKind::Function, name);
                }
            }
            "method_declaration" => {
                if let Some(name) = field_text(node, "name", src) {
                    push_symbol(out, path, line, SymbolKind::Method, name);
                }
            }
            "type_spec" => {
                if let Some(name) = field_text(node, "name", src) {
                    let sym_kind = match node.child_by_field_name("type").map(|t| t.kind()) {
                        Some("struct_type") => SymbolKind::Struct,
                        Some("interface_type") => SymbolKind::Interface,
                        _ => SymbolKind::TypeAlias,
                    };
                    push_symbol(out, path, line, sym_kind, name);
                }
            }
            _ => {}
        },
        Language::Markdown | Language::Toml => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.is_named() {
            walk_ast_node(path, src, child, lang, child_inside_container, out);
        }
    }
}

fn field_text(node: Node<'_>, field: &str, src: &[u8]) -> Option<String> {
    let child = node.child_by_field_name(field)?;
    let text = child.utf8_text(src).ok()?.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_owned())
    }
}

fn push_symbol(
    out: &mut Vec<SymbolEntry>,
    path: &str,
    line: usize,
    kind: SymbolKind,
    name: String,
) {
    out.push(SymbolEntry {
        path: path.to_owned(),
        line,
        kind,
        name,
    });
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
