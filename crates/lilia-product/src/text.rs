//! Characters that cannot be seen or that change how the text around them is shown.

const JOINER: char = '\u{200d}';
/// Persian and Indic scripts need it inside words.
const NON_JOINER: char = '\u{200c}';

/// On one line and without hidden characters.
pub fn visible_line(text: &str) -> String {
    let text = visible(text);
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Like [`visible_line`], cut after `max_chars` characters. Of a long text only the start is read.
pub fn visible_excerpt(text: &str, max_chars: usize) -> String {
    let text = text.trim_start();
    let read = text.char_indices().nth(max_chars.saturating_mul(4));
    let (start, rest) = text.split_at(read.map_or(text.len(), |(end, _)| end));
    let line = visible_line(start);
    match line.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None if rest.trim_start().is_empty() => line,
        None => line + "…",
    }
}

/// Without hidden characters. Keeps line breaks and tabs.
pub fn visible_block(text: &str) -> String {
    visible(text).trim().to_owned()
}

/// Spells out every character that a person could not see or that would change how the text around
/// it is shown. Line breaks, tabs and whole emoji stay as they are.
pub fn show_hidden_characters(text: &str) -> String {
    replace_hidden(text, |shown, c, _| {
        if c.is_control() {
            shown.extend(c.escape_debug());
        } else {
            shown.extend(c.escape_unicode());
        }
    })
}

fn visible(text: &str) -> String {
    replace_hidden(text, |kept, c, next| match c {
        '\r' if next == Some('\n') => {}
        '\r' | '\u{85}' | '\u{2028}' | '\u{2029}' => kept.push('\n'),
        NON_JOINER => {
            let base = kept.chars().next_back();
            if base.is_some_and(|c| !c.is_whitespace() && c != JOINER && c != NON_JOINER) {
                kept.push(c);
            }
        }
        _ => {}
    })
}

/// Hands every hidden character that is no part of an emoji to `replace`, with the text before it
/// and the character after it.
fn replace_hidden(text: &str, replace: impl Fn(&mut String, char, Option<char>)) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut rest = text.chars().peekable();
    while let Some(c) = rest.next() {
        let next = rest.peek().copied();
        if is_hidden(c) && !completes_emoji(&kept, c, next) {
            replace(&mut kept, c, next);
        } else {
            kept.push(c);
        }
    }
    kept
}

fn completes_emoji(before: &str, c: char, next: Option<char>) -> bool {
    const KEYCAP: char = '\u{20e3}';
    let mut before = before.chars().rev();
    if c == JOINER {
        let joins = before.find(|c| !modifies_emoji(*c));
        return joins.is_some_and(is_emoji) && next.is_some_and(is_emoji);
    }
    is_selector(c)
        && before.next().is_some_and(|c| {
            is_emoji(c) || matches!(c, '0'..='9' | '#' | '*') && next == Some(KEYCAP)
        })
}

/// Chooses between the text and the picture form of an emoji.
fn is_selector(c: char) -> bool {
    matches!(c, '\u{fe0e}' | '\u{fe0f}')
}

/// Stands between an emoji and the joiner after it.
fn modifies_emoji(c: char) -> bool {
    is_selector(c) || matches!(c, '\u{1f3fb}'..='\u{1f3ff}')
}

fn is_emoji(c: char) -> bool {
    matches!(
        c,
        '©' | '®' | '\u{203c}' | '\u{2049}' | '™' | '\u{2139}' | '\u{24c2}' | '\u{3030}'
            | '\u{303d}' | '\u{3297}' | '\u{3299}'
            | '\u{2190}'..='\u{21ff}'
            | '\u{2300}'..='\u{23ff}'
            | '\u{25a0}'..='\u{27bf}'
            | '\u{2934}'..='\u{2935}'
            | '\u{2b00}'..='\u{2bff}'
            | '\u{1f000}'..='\u{1faff}'
    )
}

fn is_hidden(c: char) -> bool {
    if c.is_control() {
        return !matches!(c, '\n' | '\t');
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_excerpt_says_that_it_was_cut() {
        assert_eq!(visible_excerpt("一二三", 3), "一二三");
        assert_eq!(visible_excerpt("一二三\n四", 3), "一二三…");
        assert_eq!(
            visible_excerpt(&format!("  一二{}", " ".repeat(99)), 3),
            "一二"
        );
        assert_eq!(
            visible_excerpt(&format!("一二{}三", " ".repeat(99)), 3),
            "一二…"
        );
    }

    #[test]
    fn only_what_can_be_seen_is_kept() {
        assert_eq!(
            visible_line(" a\u{202e}b\u{200f}c\u{61c} \n\u{2028}\td\u{7} "),
            "abc d"
        );
        assert_eq!(visible_line("x\u{200b}y\u{200d}z\u{e0041}\u{feff}"), "xyz");
        assert_eq!(visible_line("\u{200b}\u{3164}\u{fe0f} \u{200c}"), "");
        assert_eq!(visible_line("a\u{fe0f}你\u{fe00}"), "a你");
        assert_eq!(visible_line("❤\u{fe0f}\u{fe0f}\u{fe01}"), "❤\u{fe0f}");
        assert_eq!(visible_line("می\u{200c}\u{200c}خواهم"), "می\u{200c}خواهم");
        assert_eq!(
            visible_block("\na\r\n\tb\u{2029}c\rd\u{0}\n"),
            "a\n\tb\nc\nd"
        );
    }

    #[test]
    fn emoji_stay_whole() {
        for emoji in [
            "👩🏽\u{200d}💻",
            "🏳\u{fe0f}\u{200d}🌈",
            "❤\u{fe0f}",
            "1\u{fe0f}\u{20e3}",
            "#\u{fe0f}\u{20e3}",
            "*\u{fe0f}\u{20e3}",
            "☎\u{fe0e}",
            "▶\u{fe0f}",
            "©\u{fe0f}",
        ] {
            assert_eq!(visible_line(emoji), emoji);
            assert_eq!(show_hidden_characters(emoji), emoji);
        }
        assert_eq!(visible_line("👩\u{200d}a"), "👩a");
    }

    #[test]
    fn what_hides_next_to_an_emoji_is_spelled_out() {
        for (text, shown) in [
            ("a\u{200d}b1\u{fe0f}", "a\\u{200d}b1\\u{fe0f}"),
            ("⚠\u{fe0f}\u{fe0f}\u{202e}x", "⚠\u{fe0f}\\u{fe0f}\\u{202e}x"),
            ("👩\u{200d}a\u{200c}\r\n", "👩\\u{200d}a\\u{200c}\\r\n"),
        ] {
            assert_eq!(show_hidden_characters(text), shown);
        }
    }
}
