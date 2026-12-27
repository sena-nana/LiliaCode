//! What two memories have in common, judged by their words alone.

use std::collections::{BTreeSet, HashMap};

use lilia_contracts::MemoryContent;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryLikeness {
    /// They seem to say the same.
    Duplicate,
    /// They are about the same and seem to say the opposite or something else about it.
    Conflict,
}

/// A guess that the user has to check. It is the same in both directions.
pub fn memory_likeness(a: &MemoryContent, b: &MemoryContent) -> Option<MemoryLikeness> {
    let mut words = HashMap::new();
    let a = Compared::new(a, &mut words);
    a.likeness(&Compared::new(b, &mut words))
}

/// What of a memory is compared with others.
pub(super) struct Compared {
    /// The numbers of the words it is about, in order.
    topic: Vec<usize>,
    /// The text without anything but words.
    words: String,
    is_negative: bool,
    subject: Option<&'static str>,
    replaces: bool,
}

impl Compared {
    /// `numbers` has to be the same for all that are compared with each other.
    pub(super) fn new(content: &MemoryContent, numbers: &mut HashMap<String, usize>) -> Self {
        let text = content.text.to_ascii_lowercase();
        let topic = topic_words(&format!("{} {}", content.title, text));
        let mut topic: Vec<_> = topic
            .into_iter()
            .map(|word| {
                let next = numbers.len();
                *numbers.entry(word).or_insert(next)
            })
            .collect();
        topic.sort_unstable();
        Self {
            topic,
            words: plain_words(&text),
            is_negative: has_negative_polarity(&text),
            subject: extract_fact_subject_prefix(&text),
            replaces: text.contains("instead of ") || text.contains("rather than "),
        }
    }

    pub(super) fn likeness(&self, other: &Self) -> Option<MemoryLikeness> {
        let shared = shared(&self.topic, &other.topic);
        let all = self.topic.len() + other.topic.len() - shared;
        if self.is_negative != other.is_negative && shared >= 2 {
            return Some(MemoryLikeness::Conflict);
        }

        let (words_a, words_b) = (&self.words, &other.words);
        let contains = |long: &str, short: &str| short.len() >= 16 && long.contains(short);
        let is_same = !words_a.is_empty() && words_a == words_b;
        // At least 70 of 100 words, and not just because there are so few.
        let is_similar = shared >= 3 && shared * 100 / all >= 70;
        if is_same || contains(words_a, words_b) || contains(words_b, words_a) {
            return Some(MemoryLikeness::Duplicate);
        }

        let is_replaced = shared >= 2 && self.replaces != other.replaces;
        if self.subject.is_some() && self.subject == other.subject || is_replaced {
            return Some(MemoryLikeness::Conflict);
        }
        is_similar.then_some(MemoryLikeness::Duplicate)
    }
}

/// How many numbers are in both, which are in order.
fn shared(a: &[usize], b: &[usize]) -> usize {
    let (mut at, mut found) = (0, 0);
    for number in a {
        while b.get(at).is_some_and(|other| other < number) {
            at += 1;
        }
        found += usize::from(b.get(at) == Some(number));
    }
    found
}

/// Whether two texts differ at most in blanks and in how they end. A question is something else.
pub(crate) fn says_the_same(a: &str, b: &str) -> bool {
    let words = |text| {
        let is_end = |c: char| c.is_whitespace() || ".。!！;；".contains(c);
        str::trim_end_matches(text, is_end).split_whitespace()
    };
    words(a).eq(words(b))
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3040..=0x30FF // Hiragana & Katakana
            | 0x3400..=0x4DBF // CJK Extension A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xAC00..=0xD7AF // Hangul Syllables
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
    )
}

/// The words of a text that are worth comparing. Chinese, Japanese and Korean are cut into pairs of
/// characters.
pub fn memory_words(text: &str) -> BTreeSet<String> {
    let mut tokens = BTreeSet::new();
    let mut ascii_buf = String::new();
    let mut cjk_buf: Vec<char> = Vec::new();

    let flush_ascii = |buf: &mut String, out: &mut BTreeSet<String>| {
        if buf.chars().count() >= 2 {
            out.insert(buf.to_ascii_lowercase());
        }
        buf.clear();
    };
    let flush_cjk = |buf: &mut Vec<char>, out: &mut BTreeSet<String>| {
        if buf.len() == 1 {
            out.insert(buf[0].to_string());
        } else {
            for win in buf.windows(2) {
                let mut gram = String::with_capacity(8);
                gram.push(win[0]);
                gram.push(win[1]);
                out.insert(gram);
            }
        }
        buf.clear();
    };

    for ch in text.chars() {
        if is_cjk_char(ch) {
            flush_ascii(&mut ascii_buf, &mut tokens);
            cjk_buf.push(ch);
        } else if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            flush_cjk(&mut cjk_buf, &mut tokens);
            ascii_buf.push(ch);
        } else {
            flush_ascii(&mut ascii_buf, &mut tokens);
            flush_cjk(&mut cjk_buf, &mut tokens);
        }
    }
    flush_ascii(&mut ascii_buf, &mut tokens);
    flush_cjk(&mut cjk_buf, &mut tokens);
    tokens
}

fn plain_words(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || is_cjk_char(c) {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn has_negative_polarity(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "never use",
        "do not use",
        "don't use",
        "avoid using",
        "stop using",
        "no longer use",
        "不要使用",
        "禁止使用",
        "不再使用",
    ]
    .iter()
    .any(|pat| lower.contains(pat) || text.contains(pat))
}

/// [`memory_words`] without those that say nothing about the subject.
pub fn topic_words(text: &str) -> BTreeSet<String> {
    const STOP: &[&str] = &[
        // Polarity / directive / English stop words
        "always",
        "never",
        "use",
        "using",
        "used",
        "uses",
        "do",
        "does",
        "did",
        "not",
        "don",
        "dont",
        "prefer",
        "remember",
        "that",
        "this",
        "these",
        "those",
        "the",
        "our",
        "we",
        "you",
        "your",
        "they",
        "their",
        "should",
        "must",
        "can",
        "could",
        "will",
        "would",
        "shall",
        "may",
        "might",
        "instead",
        "rather",
        "than",
        "project",
        "please",
        "of",
        "for",
        "in",
        "to",
        "is",
        "are",
        "was",
        "were",
        "be",
        "been",
        "being",
        "on",
        "with",
        "by",
        "as",
        "at",
        "from",
        "into",
        "about",
        "an",
        "and",
        "or",
        "if",
        "so",
        "it",
        "its",
        "has",
        "have",
        "had",
        "all",
        "any",
        "when",
        "what",
        "which",
        "who",
        "how",
        "make",
        "sure",
        "keep",
        "mind",
        "note",
        "stack",
        "repo",
        "repository",
        "codebase",
        "app",
        "default",
        "mode",
        "avoid",
        "stop",
        "longer",
        // Chinese stop words (single chars and 2-char bigrams)
        "的",
        "了",
        "和",
        "与",
        "在",
        "是",
        "为",
        "对",
        "把",
        "将",
        "都",
        "请",
        "要",
        "用",
        "使用",
        "不要",
        "禁止",
        "不再",
        "记住",
        "请记",
        "我们",
        "以后",
        "默认",
        "习惯",
        "必须",
        "项目",
        "本项",
        "目使",
        "偏好",
        "约定",
        "决定",
    ];
    let mut words = memory_words(text);
    words.retain(|word| !STOP.contains(&word.as_str()));
    words
}

fn extract_fact_subject_prefix(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    for (pat, key) in [
        ("always respond in ", "reply_language"),
        ("always reply in ", "reply_language"),
        ("please reply in ", "reply_language"),
        ("database is ", "database"),
        ("default package manager is ", "package_manager"),
    ] {
        if lower.contains(pat) {
            return Some(key);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn likeness(a: &str, b: &str) -> Option<MemoryLikeness> {
        let content = |text: &str| MemoryContent {
            title: String::new(),
            text: text.into(),
            tags: Vec::new(),
        };
        let found = memory_likeness(&content(a), &content(b));
        assert_eq!(found, memory_likeness(&content(b), &content(a)));
        found
    }

    #[test]
    fn a_rephrasing_is_a_duplicate_and_its_opposite_a_conflict() {
        use MemoryLikeness::{Conflict, Duplicate};
        let rule = "Always use npm for frontend workspace builds";
        for (other, expected) in [
            ("always use npm for frontend workspace builds!", Duplicate),
            ("For frontend workspace builds use npm", Duplicate),
            ("Never use npm for frontend workspace builds", Conflict),
            (
                "Use pnpm instead of npm for frontend workspace builds",
                Conflict,
            ),
        ] {
            assert_eq!(likeness(rule, other), Some(expected), "{other}");
        }
        assert_eq!(
            likeness("Always respond in English", "Please reply in Chinese"),
            Some(Conflict)
        );
        assert_eq!(
            likeness("构建前端时不要使用旧脚本", "构建前端时使用旧脚本"),
            Some(Conflict)
        );
    }

    #[test]
    fn memories_about_different_things_are_neither() {
        for (a, b) in [
            ("This project uses Rust", "This project uses SQLite"),
            (
                "Always use tracing for logging in the backend",
                "Never use console for telemetry in the frontend",
            ),
            (
                "Always use tracing for logging in the backend",
                "Use structured logging instead of println",
            ),
            ("用中文回复", "文档放在 docs 目录"),
        ] {
            assert_eq!(likeness(a, b), None, "{a} / {b}");
        }
    }
}
