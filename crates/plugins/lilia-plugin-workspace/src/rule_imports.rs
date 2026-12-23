//! Resolution of `@path` imports inside `CLAUDE.md` / `AGENTS.md` rule files.

use std::collections::{HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};

use crate::sandbox::WorkspaceSandbox;

const MAX_IMPORT_DEPTH: usize = 5;
const MAX_IMPORTED_FILES: usize = 32;

/// Collects files imported by rule files, each at most once, without leaving `sandbox`.
pub(crate) struct RuleImporter<'a> {
    sandbox: &'a WorkspaceSandbox,
    user_home: Option<&'a Path>,
    seen: HashSet<PathBuf>,
}

impl<'a> RuleImporter<'a> {
    pub(crate) fn new(sandbox: &'a WorkspaceSandbox, user_home: Option<&'a Path>) -> Self {
        Self {
            sandbox,
            user_home,
            seen: HashSet::new(),
        }
    }

    /// Marks a file that is injected on its own, so importing it does not repeat its text.
    pub(crate) fn mark_loaded(&mut self, path: &str) {
        if let Ok(resolved) = self.sandbox.resolve_existing(path) {
            self.seen.insert(resolved);
        }
    }

    /// Renders every file reachable from `content`, reading at most `budget` bytes in total.
    ///
    /// `base_dir` is the directory of the importing file relative to the sandbox root. References
    /// that are missing, unreadable or outside the sandbox stay plain text.
    pub(crate) fn render_imports(
        &mut self,
        base_dir: &Path,
        content: &str,
        mut budget: usize,
    ) -> String {
        let mut rendered = String::new();
        let mut imported = 0usize;
        let mut pending: VecDeque<(PathBuf, String, usize)> = import_references(content)
            .into_iter()
            .map(|reference| (base_dir.to_path_buf(), reference, 1))
            .collect();
        while let Some((dir, reference, depth)) = pending.pop_front() {
            if budget == 0 || imported >= MAX_IMPORTED_FILES {
                break;
            }
            let Some((path, resolved)) = self.resolve(&dir, &reference) else {
                continue;
            };
            if self.seen.contains(&resolved) {
                continue;
            }
            let Ok(read) = self.sandbox.read_text_bounded(&path, Some(budget)) else {
                continue;
            };
            self.seen.insert(resolved);
            budget -= read.bytes_read.min(budget);
            let body = read.content.trim();
            if body.is_empty() {
                continue;
            }
            imported += 1;
            let note = if read.truncated { ", truncated" } else { "" };
            rendered.push_str(&format!(
                "\n\nImported by `@{reference}` (`{}`{note}):\n{body}",
                read.path
            ));
            if depth < MAX_IMPORT_DEPTH {
                let next_dir = Path::new(&read.path)
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default();
                pending.extend(
                    import_references(body)
                        .into_iter()
                        .map(|reference| (next_dir.clone(), reference, depth + 1)),
                );
            }
        }
        rendered
    }

    /// Resolves a reference as written, then without trailing sentence punctuation.
    fn resolve(&self, dir: &Path, reference: &str) -> Option<(String, PathBuf)> {
        let trimmed = reference.trim_end_matches(|c: char| {
            matches!(
                c,
                '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '"' | '\''
            )
        });
        let mut candidates = vec![reference];
        if trimmed != reference {
            candidates.push(trimmed);
        }
        candidates.into_iter().find_map(|candidate| {
            let path = self.locate(dir, candidate)?;
            let resolved = self.sandbox.resolve_existing(&path).ok()?;
            resolved.is_file().then_some((path, resolved))
        })
    }

    fn locate(&self, dir: &Path, reference: &str) -> Option<String> {
        if reference.is_empty() {
            return None;
        }
        let joined = match reference.strip_prefix("~/") {
            Some(rest) => self.user_home?.join(rest),
            None => dir.join(reference),
        };
        let mut normalized = PathBuf::new();
        for component in joined.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    if !normalized.pop() {
                        return None;
                    }
                }
                other => normalized.push(other),
            }
        }
        normalized.to_str().map(str::to_owned)
    }
}

/// Lists the `@path` tokens of a Markdown document, ignoring code blocks and code spans.
fn import_references(markdown: &str) -> Vec<String> {
    let mut references = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let mut in_list = false;
    let mut after_blank = true;
    let mut in_indented_code = false;
    for line in markdown.lines() {
        let body = line.trim_start();
        let indent: usize = line[..line.len() - body.len()]
            .chars()
            .map(|c| if c == '\t' { 4 } else { 1 })
            .sum();
        let marker = body.chars().next().filter(|c| matches!(c, '`' | '~'));
        let run = marker.map_or(0, |m| body.chars().take_while(|c| *c == m).count());
        if let Some((open_marker, open_run)) = fence {
            if marker == Some(open_marker) && run >= open_run && body[run..].trim().is_empty() {
                fence = None;
            }
            continue;
        }
        if body.is_empty() {
            after_blank = true;
            continue;
        }
        if let Some(marker) = marker
            && run >= 3
            && !(marker == '`' && body[run..].contains('`'))
        {
            fence = Some((marker, run));
            after_blank = false;
            continue;
        }
        if is_list_item(body) {
            in_list = true;
        } else if indent == 0 {
            in_list = false;
        }
        in_indented_code = !in_list && indent >= 4 && (after_blank || in_indented_code);
        after_blank = false;
        if !in_indented_code {
            collect_line_references(body, &mut references);
        }
    }
    references
}

fn is_list_item(body: &str) -> bool {
    let rest = body.trim_start_matches(|c: char| c.is_ascii_digit());
    let marker_matches = if rest.len() == body.len() {
        rest.starts_with(['-', '*', '+'])
    } else {
        rest.starts_with(['.', ')'])
    };
    marker_matches && rest[1..].starts_with([' ', '\t'])
}

fn collect_line_references(line: &str, references: &mut Vec<String>) {
    let mut rest = line;
    let mut at_boundary = true;
    while let Some(ch) = rest.chars().next() {
        if ch == '`' {
            let run = rest.chars().take_while(|c| *c == '`').count();
            rest = &rest[run..];
            if let Some(end) = closing_backticks(rest, run) {
                rest = &rest[end + run..];
            }
            at_boundary = false;
            continue;
        }
        rest = &rest[ch.len_utf8()..];
        if ch != '@' || !at_boundary {
            at_boundary = ch.is_whitespace() || matches!(ch, '(' | '[' | '"' | '\'');
            continue;
        }
        let mut reference = String::new();
        let mut chars = rest.char_indices().peekable();
        let mut end = rest.len();
        while let Some((index, c)) = chars.next() {
            if c == '\\' && chars.next_if(|(_, next)| *next == ' ').is_some() {
                reference.push(' ');
            } else if c.is_whitespace() || c == '`' {
                end = index;
                break;
            } else {
                reference.push(c);
            }
        }
        rest = &rest[end..];
        at_boundary = false;
        if !reference.is_empty() {
            references.push(reference);
        }
    }
}

/// Finds the start of a backtick run of exactly `run` characters.
fn closing_backticks(text: &str, run: usize) -> Option<usize> {
    let mut offset = 0;
    while let Some(found) = text[offset..].find('`') {
        let start = offset + found;
        let length = text[start..].chars().take_while(|c| *c == '`').count();
        if length == run {
            return Some(start);
        }
        offset = start + length;
    }
    None
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::*;

    #[test]
    fn references_skip_code_mentions_and_email_addresses() {
        let markdown = "See @README.md and (@docs/a\\ b.md) or mail me@example.com `@span.md`.\n\
            ``@double`tick.md`` @after.md\n\
            ```sh\n@fenced.md\n```\n\
            ~~~~\n@tilde.md\n~~~\n@still-fenced.md\n~~~~\n\n\
            \x20   @indented.md\n\nText\n- item\n\n    @nested.md\n";
        assert_eq!(
            import_references(markdown),
            ["README.md", "docs/a b.md)", "after.md", "nested.md"]
        );
    }

    #[test]
    fn imports_nest_to_five_levels_and_visit_cycles_once() {
        let root = tempdir().expect("root");
        for level in 1..=7 {
            let next = level + 1;
            fs::write(
                root.path().join(format!("l{level}.md")),
                format!("level-{level} @l{next}.md @l1.md"),
            )
            .expect("write level");
        }
        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
        let rendered =
            RuleImporter::new(&sandbox, None).render_imports(Path::new(""), "@l1.md", 64 * 1024);
        for level in 1..=5 {
            assert_eq!(rendered.matches(&format!("level-{level}")).count(), 1);
        }
        assert!(!rendered.contains("level-6"));
    }

    #[test]
    fn imports_stay_inside_the_sandbox_and_share_one_budget() {
        let base = tempdir().expect("base");
        let root = base.path().join("ws");
        fs::create_dir_all(root.join("docs/deep")).expect("dirs");
        fs::write(base.path().join("secret.md"), "outside-secret").expect("secret");
        fs::write(root.join("top.md"), "t".repeat(60)).expect("top");
        fs::write(root.join("docs/deep/a.md"), "nested @../../top.md.").expect("nested");
        #[cfg(unix)]
        std::os::unix::fs::symlink(base.path().join("secret.md"), root.join("link.md"))
            .expect("symlink");
        let sandbox = WorkspaceSandbox::new(&root).expect("sandbox");

        let absolute = base.path().join("secret.md");
        let content = format!(
            "@../secret.md @{} @link.md @~/secret.md @docs/deep/a.md",
            absolute.display()
        );
        let rendered = RuleImporter::new(&sandbox, Some(base.path())).render_imports(
            Path::new(""),
            &content,
            50,
        );
        assert!(!rendered.contains("outside-secret"));
        assert!(rendered.contains("nested @../../top.md."));
        assert!(rendered.contains("(`top.md`, truncated)"));
        let remaining = 50 - "nested @../../top.md.".len();
        assert!(rendered.ends_with(&format!("\n{}", "t".repeat(remaining))));
    }
}
