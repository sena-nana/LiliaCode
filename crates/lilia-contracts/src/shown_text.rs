//! Text from others, shown so that it hides nothing.

/// Stands for a value that is not shown.
pub const HIDDEN: &str = "•••";

/// Spells out characters that would be invisible, change the order of the others or pass for the
/// Latin letters around them.
pub fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let looks_hidden = text.contains(HIDDEN);
    for word in text.split_inclusive(|ch: char| !ch.is_alphanumeric()) {
        let latin = word.contains(|ch: char| ch.is_ascii_alphabetic());
        for ch in word.chars() {
            match ch {
                '\n' => out.push_str("\\n"),
                '\t' => out.push_str("\\t"),
                '•' if looks_hidden => out.push_str(&spelled(ch)),
                // Greek and Cyrillic.
                '\u{370}'..='\u{52f}' if latin => out.push_str(&spelled(ch)),
                _ if is_unseen(ch) => out.push_str(&spelled(ch)),
                _ => out.push(ch),
            }
        }
    }
    out
}

fn spelled(ch: char) -> String {
    format!("\\u{{{:x}}}", u32::from(ch))
}

pub(crate) fn is_unseen(ch: char) -> bool {
    ch.is_control() || (ch.is_whitespace() && ch != ' ') || is_unseen_format(ch)
}

/// Whether `c` is no control character and still cannot be seen, or changes how the text around it
/// is shown.
pub fn is_unseen_format(c: char) -> bool {
    matches!(
        c,
        // Direction marks, embeddings, overrides and isolates.
        '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        // Line breaks that not everything shows as one.
        | '\u{2028}' | '\u{2029}'
        // No width.
        | '\u{ad}' | '\u{34f}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200d}'
        | '\u{2060}'..='\u{2065}' | '\u{206a}'..='\u{206f}' | '\u{feff}'
        | '\u{fe00}'..='\u{fe0f}' | '\u{fff0}'..='\u{fffb}' | '\u{1bca0}'..='\u{1bca3}'
        | '\u{1d173}'..='\u{1d17a}'
        // Width but nothing to see.
        | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{2800}' | '\u{3164}' | '\u{ffa0}'
        // Tags and further selectors, which can carry a whole hidden text.
        | '\u{e0000}'..='\u{e0fff}'
    )
}

/// Like [`visible`], but keeps the lines of `text`.
pub fn visible_lines(text: &str) -> String {
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| visible(line.strip_suffix('\r').unwrap_or(line)))
        .collect();
    lines.join("\n")
}
