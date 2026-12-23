//! Text the way a person sees it, so that what is approved, stored and read back is the same.

use lilia_contracts::ProductTask;

/// On one line, for everything but descriptions.
pub(crate) fn line(text: &str) -> String {
    let text = visible(text);
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Keeps line breaks and tabs.
pub(crate) fn block(text: &str) -> String {
    visible(text).trim().to_owned()
}

/// Tasks stored by others can hold anything, so none is shown without passing here.
pub(crate) fn shown(mut task: ProductTask) -> ProductTask {
    task.title = line(&task.title);
    task.description = task.description.as_deref().map(block);
    task.blocked_reason = task.blocked_reason.as_deref().map(line);
    for criterion in &mut task.completion_criteria {
        criterion.text = line(&criterion.text);
    }
    for tag in &mut task.tags {
        *tag = line(tag);
    }
    task
}

/// Without characters that cannot be seen or that change how the text around them is shown.
fn visible(text: &str) -> String {
    const JOINER: char = '\u{200d}';
    // Persian and Indic scripts need it inside words.
    const NON_JOINER: char = '\u{200c}';
    let mut kept = String::with_capacity(text.len());
    let mut rest = text.chars().peekable();
    while let Some(c) = rest.next() {
        match c {
            '\r' if rest.peek() == Some(&'\n') => {}
            '\r' | '\u{85}' | '\u{2028}' | '\u{2029}' => kept.push('\n'),
            JOINER => {
                let joins = kept.chars().rev().find(|c| !modifies_emoji(*c));
                if joins.is_some_and(is_emoji) && rest.peek().copied().is_some_and(is_emoji) {
                    kept.push(c);
                }
            }
            NON_JOINER => {
                let base = kept.chars().next_back();
                if base.is_some_and(|c| !c.is_whitespace() && c != JOINER && c != NON_JOINER) {
                    kept.push(c);
                }
            }
            c if is_selector(c) => {
                let base = kept.chars().next_back();
                if base.is_some_and(|c| is_emoji(c) || matches!(c, '0'..='9' | '#' | '*')) {
                    kept.push(c);
                }
            }
            '\n' | '\t' => kept.push(c),
            c if c.is_control() || is_hidden(c) => {}
            c => kept.push(c),
        }
    }
    kept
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
    matches!(
        c,
        // Direction marks, embeddings, overrides and isolates.
        '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        // No width.
        | '\u{ad}' | '\u{34f}' | '\u{180b}'..='\u{180f}' | '\u{200b}'
        | '\u{2060}'..='\u{2065}' | '\u{206a}'..='\u{206f}' | '\u{feff}'
        | '\u{fe00}'..='\u{fe0d}' | '\u{fff9}'..='\u{fffb}' | '\u{1d173}'..='\u{1d17a}'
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
    fn only_what_can_be_seen_is_kept() {
        assert_eq!(
            line(" a\u{202e}b\u{200f}c\u{61c} \n\u{2028}\td\u{7} "),
            "abc d"
        );
        assert_eq!(line("x\u{200b}y\u{200d}z\u{e0041}\u{feff}"), "xyz");
        assert_eq!(line("\u{200b}\u{3164}\u{fe0f} \u{200c}"), "");
        assert_eq!(line("a\u{fe0f}你\u{fe00}"), "a你");
        assert_eq!(line("❤\u{fe0f}\u{fe0f}\u{fe01}"), "❤\u{fe0f}");
        assert_eq!(line("می\u{200c}\u{200c}خواهم"), "می\u{200c}خواهم");
        assert_eq!(block("\na\r\n\tb\u{2029}c\rd\u{0}\n"), "a\n\tb\nc\nd");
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
            assert_eq!(line(emoji), emoji);
        }
        assert_eq!(line("👩\u{200d}a"), "👩a");
    }
}
