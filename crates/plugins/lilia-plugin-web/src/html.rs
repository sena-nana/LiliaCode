use url::Url;

/// Result of extracting clean Markdown/text from an HTML document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractedHtml {
    pub title: Option<String>,
    pub markdown: String,
}

const SKIP_TAGS: &[&str] = &[
    "script", "style", "noscript", "template", "svg", "nav", "footer", "aside", "iframe", "canvas",
    "object", "embed",
];

const BLOCK_TAGS: &[&str] = &[
    "p",
    "div",
    "section",
    "article",
    "main",
    "blockquote",
    "ul",
    "ol",
    "dl",
    "dt",
    "dd",
    "table",
    "tr",
    "figure",
    "figcaption",
];

/// Converts an HTML document to clean Markdown while stripping script/style/nav boilerplate.
pub fn html_to_markdown(html: &str, base_url: Option<&Url>) -> ExtractedHtml {
    let mut out = String::with_capacity(html.len() / 2);
    let mut title = String::new();
    let mut in_title = false;
    let mut skip_stack: Vec<String> = Vec::new();
    let mut content_depth: usize = 0;
    let mut in_pre = false;
    let mut list_stack: Vec<ListKind> = Vec::new();
    let mut active_link: Option<LinkState> = None;
    let mut table_row_count: usize = 0;
    let mut current_row_cells: usize = 0;

    let bytes = html.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            // HTML comment: <!-- ... -->
            if html[i..].starts_with("<!--") {
                if let Some(end) = html[i + 4..].find("-->") {
                    i += 4 + end + 3;
                } else {
                    break;
                }
                continue;
            }
            // DOCTYPE / processing instruction
            if html[i..].starts_with("<!") || html[i..].starts_with("<?") {
                if let Some(end) = html[i + 2..].find('>') {
                    i += 2 + end + 1;
                } else {
                    break;
                }
                continue;
            }

            if let Some(tag_end_rel) = find_tag_end(&html[i..]) {
                let raw_tag = &html[i + 1..i + tag_end_rel];
                i += tag_end_rel + 1;

                let trimmed = raw_tag.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let is_closing = trimmed.starts_with('/');
                let is_self_closing = trimmed.ends_with('/');
                let body = trimmed.trim_start_matches('/').trim_end_matches('/').trim();
                let (tag_name_raw, attrs_raw) = split_tag_name_and_attrs(body);
                let tag_name = tag_name_raw.to_ascii_lowercase();

                if tag_name == "title" {
                    in_title = !is_closing;
                    continue;
                }

                if tag_name == "article" || tag_name == "main" {
                    if !is_closing && !is_self_closing {
                        content_depth = content_depth.saturating_add(1);
                    } else if is_closing {
                        content_depth = content_depth.saturating_sub(1);
                    }
                }

                if tag_name == "header" {
                    if !is_closing && !is_self_closing {
                        if content_depth == 0 {
                            skip_stack.push(tag_name);
                        } else if skip_stack.is_empty() {
                            ensure_blank_line(&mut out);
                        }
                    } else if is_closing {
                        if let Some(pos) = skip_stack.iter().rposition(|t| t == "header") {
                            skip_stack.truncate(pos);
                        } else if skip_stack.is_empty() {
                            ensure_blank_line(&mut out);
                        }
                    }
                    continue;
                }

                if SKIP_TAGS.contains(&tag_name.as_str()) {
                    if !is_closing && !is_self_closing {
                        skip_stack.push(tag_name);
                    } else if is_closing
                        && let Some(pos) = skip_stack.iter().rposition(|t| t == &tag_name)
                    {
                        skip_stack.truncate(pos);
                    }
                    continue;
                }

                if !skip_stack.is_empty() {
                    continue;
                }

                match tag_name.as_str() {
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        let level = tag_name.as_bytes()[1].saturating_sub(b'0') as usize;
                        if !is_closing {
                            ensure_blank_line(&mut out);
                            for _ in 0..level.clamp(1, 6) {
                                out.push('#');
                            }
                            out.push(' ');
                        } else {
                            ensure_blank_line(&mut out);
                        }
                    }
                    "br" => {
                        if !is_closing {
                            out.push('\n');
                        }
                    }
                    "hr" => {
                        if !is_closing {
                            ensure_blank_line(&mut out);
                            out.push_str("---\n\n");
                        }
                    }
                    "pre" => {
                        if !is_closing {
                            ensure_blank_line(&mut out);
                            out.push_str("```\n");
                            in_pre = true;
                        } else if in_pre {
                            if !out.ends_with('\n') {
                                out.push('\n');
                            }
                            out.push_str("```\n\n");
                            in_pre = false;
                        }
                    }
                    "code" => {
                        if !in_pre {
                            out.push('`');
                        }
                    }
                    "strong" | "b" => {
                        out.push_str("**");
                    }
                    "em" | "i" => {
                        out.push('*');
                    }
                    "ul" => {
                        if !is_closing {
                            ensure_newline(&mut out);
                            list_stack.push(ListKind::Unordered);
                        } else {
                            list_stack.pop();
                            ensure_blank_line(&mut out);
                        }
                    }
                    "ol" => {
                        if !is_closing {
                            ensure_newline(&mut out);
                            list_stack.push(ListKind::Ordered(1));
                        } else {
                            list_stack.pop();
                            ensure_blank_line(&mut out);
                        }
                    }
                    "li" => {
                        if !is_closing {
                            ensure_newline(&mut out);
                            let indent = "  ".repeat(list_stack.len().saturating_sub(1));
                            out.push_str(&indent);
                            match list_stack.last_mut() {
                                Some(ListKind::Ordered(n)) => {
                                    out.push_str(&format!("{n}. "));
                                    *n += 1;
                                }
                                _ => out.push_str("- "),
                            }
                        } else {
                            ensure_newline(&mut out);
                        }
                    }
                    "blockquote" => {
                        if !is_closing {
                            ensure_blank_line(&mut out);
                            out.push_str("> ");
                        } else {
                            ensure_blank_line(&mut out);
                        }
                    }
                    "a" => {
                        if !is_closing {
                            let href = extract_attr(attrs_raw, "href")
                                .map(|h| decode_html_entities(&h))
                                .and_then(|h| resolve_link_href(&h, base_url));
                            active_link = Some(LinkState {
                                href,
                                text: String::new(),
                            });
                        } else if let Some(link) = active_link.take() {
                            let label = collapse_inline_whitespace(&link.text);
                            if !label.is_empty() {
                                match link.href {
                                    Some(url) => {
                                        out.push('[');
                                        out.push_str(&label);
                                        out.push_str("](");
                                        out.push_str(&url);
                                        out.push(')');
                                    }
                                    None => out.push_str(&label),
                                }
                            }
                        }
                    }
                    "img" => {
                        if !is_closing && let Some(alt_raw) = extract_attr(attrs_raw, "alt") {
                            let alt = collapse_inline_whitespace(&decode_html_entities(&alt_raw));
                            if !alt.is_empty() {
                                if let Some(link) = active_link.as_mut() {
                                    if !link.text.is_empty() && !link.text.ends_with(' ') {
                                        link.text.push(' ');
                                    }
                                    link.text.push_str(&alt);
                                } else {
                                    let src = extract_attr(attrs_raw, "src")
                                        .map(|s| decode_html_entities(&s))
                                        .and_then(|s| resolve_link_href(&s, base_url));
                                    if let Some(url) = src {
                                        out.push_str("![");
                                        out.push_str(&alt);
                                        out.push_str("](");
                                        out.push_str(&url);
                                        out.push(')');
                                    } else {
                                        out.push('[');
                                        out.push_str(&alt);
                                        out.push(']');
                                    }
                                }
                            }
                        }
                    }
                    "table" => {
                        if !is_closing {
                            table_row_count = 0;
                            current_row_cells = 0;
                        }
                        ensure_blank_line(&mut out);
                    }
                    "tr" => {
                        if !is_closing {
                            current_row_cells = 0;
                            ensure_newline(&mut out);
                        } else if current_row_cells > 0 {
                            while out.ends_with(' ') {
                                out.pop();
                            }
                            if !out.ends_with('|') {
                                out.push_str(" |");
                            }
                            out.push('\n');
                            table_row_count += 1;
                            if table_row_count == 1 {
                                out.push('|');
                                for _ in 0..current_row_cells {
                                    out.push_str(" --- |");
                                }
                                out.push('\n');
                            }
                            current_row_cells = 0;
                        }
                    }
                    "td" | "th" => {
                        if !is_closing {
                            if current_row_cells == 0 {
                                out.push_str("| ");
                            }
                            current_row_cells += 1;
                        } else {
                            while out.ends_with(' ') {
                                out.pop();
                            }
                            out.push_str(" | ");
                        }
                    }
                    tag if BLOCK_TAGS.contains(&tag) => {
                        ensure_blank_line(&mut out);
                    }
                    _ => {}
                }
                continue;
            } else {
                // Unclosed '<' (e.g. malformed HTML or output truncated mid-tag):
                // emit literal '<' and advance past it so the loop always makes progress.
                i += 1;
                if in_title {
                    title.push('<');
                } else if skip_stack.is_empty() {
                    if let Some(link) = active_link.as_mut() {
                        link.text.push('<');
                    } else {
                        out.push('<');
                    }
                }
                continue;
            }
        }

        // Plain text segment until next '<'
        let next_lt = html[i..].find('<').map(|rel| i + rel).unwrap_or(html.len());
        let text_raw = &html[i..next_lt];
        i = next_lt;

        if in_title {
            title.push_str(&decode_html_entities(text_raw));
            continue;
        }
        if !skip_stack.is_empty() {
            continue;
        }

        let decoded = decode_html_entities(text_raw);
        if let Some(link) = active_link.as_mut() {
            link.text.push_str(&decoded);
        } else if in_pre {
            out.push_str(&decoded);
        } else {
            append_normalized_inline(&mut out, &decoded);
        }
    }

    let cleaned_title = collapse_inline_whitespace(&title);
    ExtractedHtml {
        title: if cleaned_title.is_empty() {
            None
        } else {
            Some(cleaned_title)
        },
        markdown: normalize_markdown(&out),
    }
}

/// Strips HTML tags and decodes entities to produce plain single-line text (useful for snippets).
pub fn html_fragment_to_plain_text(fragment: &str) -> String {
    let mut out = String::with_capacity(fragment.len());
    let mut in_tag = false;
    for ch in fragment.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    collapse_inline_whitespace(&decode_html_entities(&out))
}

/// Decodes common named and numeric HTML entities (`&amp;`, `&quot;`, `&#39;`, `&#x...;`, etc.).
pub fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        rest = &rest[amp_idx + 1..];
        if let Some(semi_idx) = rest.find(';')
            && semi_idx <= 12
        {
            let entity = &rest[..semi_idx];
            if let Some(decoded) = decode_single_entity(entity) {
                out.push_str(&decoded);
                rest = &rest[semi_idx + 1..];
                continue;
            }
        }
        out.push('&');
    }
    out.push_str(rest);
    out
}

fn decode_single_entity(entity: &str) -> Option<String> {
    match entity {
        "amp" => Some("&".to_owned()),
        "lt" => Some("<".to_owned()),
        "gt" => Some(">".to_owned()),
        "quot" => Some("\"".to_owned()),
        "apos" => Some("'".to_owned()),
        "nbsp" => Some(" ".to_owned()),
        "mdash" => Some("—".to_owned()),
        "ndash" => Some("–".to_owned()),
        "hellip" => Some("…".to_owned()),
        "copy" => Some("©".to_owned()),
        "middot" => Some("·".to_owned()),
        _ => {
            if let Some(hex) = entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
            {
                let code = u32::from_str_radix(hex, 16).ok()?;
                char::from_u32(code).map(|c| c.to_string())
            } else if let Some(dec) = entity.strip_prefix('#') {
                let code = dec.parse::<u32>().ok()?;
                char::from_u32(code).map(|c| c.to_string())
            } else {
                None
            }
        }
    }
}

enum ListKind {
    Unordered,
    Ordered(usize),
}

struct LinkState {
    href: Option<String>,
    text: String,
}

fn find_tag_end(slice: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (idx, b) in slice.bytes().enumerate().skip(1) {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(idx),
            None => {}
        }
    }
    None
}

fn split_tag_name_and_attrs(body: &str) -> (&str, &str) {
    match body.find(|c: char| c.is_ascii_whitespace()) {
        Some(idx) => (&body[..idx], body[idx..].trim()),
        None => (body, ""),
    }
}

fn extract_attr(attrs: &str, target: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = &attrs[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let val = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            let v = &attrs[start..i];
            if i < bytes.len() {
                i += 1;
            }
            v
        } else {
            let start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            &attrs[start..i]
        };
        if name.eq_ignore_ascii_case(target) {
            return Some(val.to_owned());
        }
    }
    None
}

fn resolve_link_href(raw_href: &str, base_url: Option<&Url>) -> Option<String> {
    let trimmed = raw_href.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:")
    {
        return None;
    }
    if let Some(base) = base_url
        && let Ok(joined) = base.join(trimmed)
        && matches!(joined.scheme(), "http" | "https")
    {
        return Some(joined.to_string());
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(trimmed.to_owned());
    }
    None
}

fn append_normalized_inline(out: &mut String, text: &str) {
    let mut prev_ws = out.is_empty() || out.ends_with([' ', '\n', '\t']);
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
}

fn collapse_inline_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    append_normalized_inline(&mut out, text);
    out.trim().to_owned()
}

fn ensure_newline(out: &mut String) {
    while out.ends_with(' ') {
        out.pop();
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn ensure_blank_line(out: &mut String) {
    while out.ends_with(' ') {
        out.pop();
    }
    if out.is_empty() {
        return;
    }
    if !out.ends_with('\n') {
        out.push_str("\n\n");
    } else if !out.ends_with("\n\n") {
        out.push('\n');
    }
}

fn normalize_markdown(raw: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut blank_run = 0usize;
    let mut in_fence = false;

    for line in raw.lines() {
        let trimmed_end = line.trim_end();
        if trimmed_end.starts_with("```") {
            in_fence = !in_fence;
            blank_run = 0;
            lines.push(trimmed_end.to_owned());
            continue;
        }
        if in_fence {
            lines.push(line.to_owned());
            continue;
        }
        let cleaned = if trimmed_end.starts_with('|') {
            trimmed_end
        } else {
            trimmed_end.trim_end_matches(" |").trim_end()
        };
        if cleaned.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !lines.is_empty() {
                lines.push(String::new());
            }
        } else {
            blank_run = 0;
            lines.push(cleaned.to_owned());
        }
    }

    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::html_to_markdown;

    #[test]
    fn html_to_markdown_terminates_on_unclosed_tags_and_trailing_lt() {
        let truncated = html_to_markdown("<p>Hello</p><div class=\"truncated", None);
        assert!(truncated.markdown.contains("Hello"));
        assert!(truncated.markdown.contains("<div class=\"truncated"));

        let trailing_lt = html_to_markdown("<title>Hi</title><p>x <", None);
        assert_eq!(trailing_lt.title.as_deref(), Some("Hi"));
        assert!(trailing_lt.markdown.contains("x <"));
    }

    #[test]
    fn html_to_markdown_keeps_article_header_table_separator_and_img_alt() {
        let html = r#"
<html><body>
  <header><nav><a href="/nav">Site Nav</a></nav></header>
  <main>
    <article>
      <header><h1>Article Title</h1></header>
      <p>Diagram: <img src="https://example.com/a.png" alt="Architecture Flow" /></p>
      <table>
        <tr><th>Name</th><th>Role</th></tr>
        <tr><td>Alice</td><td>Admin</td></tr>
      </table>
    </article>
  </main>
</body></html>
"#;
        let extracted = html_to_markdown(html, None);
        assert!(!extracted.markdown.contains("Site Nav"));
        assert!(extracted.markdown.contains("# Article Title"));
        assert!(
            extracted
                .markdown
                .contains("![Architecture Flow](https://example.com/a.png)")
        );
        assert!(extracted.markdown.contains("| Name | Role |"));
        assert!(extracted.markdown.contains("| --- | --- |"));
        assert!(extracted.markdown.contains("| Alice | Admin |"));
    }
}
