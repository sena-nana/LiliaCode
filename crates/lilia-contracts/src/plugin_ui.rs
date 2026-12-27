//! What a user plugin adds to the interface: the `ui` part of its manifest. It is data only.
//! Commands put text into the composer, cards and panels lay out results of the plugin's own tools.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::shown_text::is_unseen;
use crate::{visible, visible_lines};

pub const PLUGIN_UI_VERSION: u64 = 1;
pub const MAX_UI_BYTES: usize = 64 * 1024;
pub const MAX_UI_COMMANDS: usize = 16;
pub const MAX_UI_CARDS: usize = 16;
pub const MAX_UI_PANELS: usize = 4;
pub const MAX_UI_BLOCKS: usize = 40;
pub const MAX_UI_COLUMNS: usize = 8;
pub const MAX_UI_TEXT_CHARS: usize = 4_000;
/// A larger result is shown as an ordinary one.
pub const MAX_UI_RESULT_BYTES: usize = 256 * 1024;

const MAX_LABEL_CHARS: usize = 100;
const MAX_DESCRIPTION_CHARS: usize = 300;
const MAX_NAME_CHARS: usize = 32;
const MAX_PATH_BYTES: usize = 200;
const MAX_TONES: usize = 16;
/// How many blank lines or spaces a prompt may have in a row. More would push what follows out of
/// sight.
const MAX_BLANK_LINES: usize = 2;
const MAX_SPACES: usize = 16;
/// How much fits into a line, in half-width characters.
const LINE_UNITS: usize = 80;
const CELL_UNITS: usize = 36;
const MAX_CELL_LINES: usize = 6;
/// A row of a table is as high as its text and the space around it.
const ROW_SPACE_LINES: usize = 1;

/// A conversation shows many cards at once, each in full height.
const CARD_ROOM: Room = Room {
    cells: 80,
    lines: 40,
    chars: 4_000,
    is_cut: false,
};
const PANEL_ROOM: Room = Room {
    cells: 800,
    lines: 400,
    chars: 20_000,
    is_cut: false,
};

/// What `/` runs without a plugin.
pub const BUILT_IN_COMMANDS: [&str; 12] = [
    "clear",
    "compact",
    "diff",
    "effort",
    "fork",
    "help",
    "mcp",
    "mode",
    "model",
    "perm",
    "permissions",
    "plan",
];
/// Where a prompt takes what the user wrote behind the command.
const INPUT: &str = "{{输入}}";

/// The accepted part of a plugin's `ui`. All its texts can be shown as they are.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct PluginUi {
    pub commands: Vec<UiCommand>,
    pub cards: Vec<UiCard>,
    pub panels: Vec<UiPanel>,
    /// What was left out.
    #[serde(skip)]
    pub problems: Vec<UiProblem>,
}

/// Why nothing of a plugin's `ui` is used. Its tools do not depend on it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiRefusal {
    TooLarge,
    Unreadable,
    UnsupportedVersion(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiPart {
    Command,
    Card,
    Panel,
    /// A part this version does not know.
    Other,
}

/// Something that was left out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiProblem {
    pub part: UiPart,
    /// What the plugin calls it, or its place in the list.
    pub name: String,
    pub reason: UiProblemReason,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiProblemReason {
    /// An unknown component or field, or a value of the wrong kind.
    Malformed(String),
    /// A text, name or path that is empty, too long or not allowed.
    Text,
    /// More of them than the limit.
    TooMany,
    Duplicate,
    /// A tool the manifest of this plugin does not declare.
    UnknownTool,
    /// A command this plugin does not have.
    UnknownCommand,
    /// The plugin has the name of a built-in command.
    BuiltInCommand,
    /// A prompt that would run something, or could be made to by what the user adds.
    PromptStart,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiCommand {
    pub name: String,
    #[serde(default)]
    pub description: String,
    prompt: String,
}

/// Text for the composer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposedPrompt {
    pub text: String,
    /// Where the user goes on writing, as a byte offset.
    pub cursor: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiCard {
    pub tool: String,
    /// Where the result has the title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    blocks: Vec<UiBlock>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiPanel {
    pub id: String,
    pub title: String,
    pub tool: String,
    blocks: Vec<UiBlock>,
}

/// A component. Every `path` is a JSON pointer into the result, in rows and items into those.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum UiBlock {
    Text {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    Field {
        label: String,
        path: String,
    },
    List {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        path: String,
        #[serde(default)]
        item: String,
    },
    Table {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        path: String,
        columns: Vec<UiColumn>,
    },
    Status {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        path: String,
        #[serde(default)]
        tones: BTreeMap<String, UiTone>,
    },
    Button {
        label: String,
        command: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UiColumn {
    label: String,
    path: String,
    /// Shows the values of the column as statuses.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    tones: BTreeMap<String, UiTone>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiTone {
    #[default]
    Normal,
    Success,
    Warning,
    Failure,
}

/// A result laid out as a card or panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownResult {
    pub title: Option<String>,
    pub blocks: Vec<ShownBlock>,
    /// Some text or component is not shown, or not all of it.
    pub is_cut: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShownBlock {
    Text(String),
    Field {
        label: String,
        text: String,
    },
    List {
        label: Option<String>,
        items: Vec<String>,
        /// How many are not shown.
        more: usize,
    },
    Table {
        label: Option<String>,
        columns: Vec<String>,
        rows: Vec<Vec<ShownCell>>,
        more: usize,
    },
    Status {
        label: Option<String>,
        text: String,
        tone: UiTone,
    },
    /// Puts the text of the command into the composer.
    Button {
        label: String,
        command: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownCell {
    pub text: String,
    /// Of a status.
    pub tone: Option<UiTone>,
}

/// What a card or panel can still take. Several components may show the same part of a result.
struct Room {
    /// Components, items and cells of tables.
    cells: usize,
    lines: usize,
    chars: usize,
    is_cut: bool,
}

type Checked<T = ()> = Result<T, UiProblemReason>;

impl PluginUi {
    /// Reads the `ui` part of the manifest of `plugin_id`, which declares `tools`.
    pub fn read(plugin_id: &str, ui: &str, tools: &[String]) -> Result<Self, UiRefusal> {
        if ui.len() > MAX_UI_BYTES {
            return Err(UiRefusal::TooLarge);
        }
        let Ok(Value::Object(mut parts)) = serde_json::from_str(ui) else {
            return Err(UiRefusal::Unreadable);
        };
        match parts.remove("api_version").as_ref().and_then(Value::as_u64) {
            Some(PLUGIN_UI_VERSION) => {}
            Some(version) if version > 0 => return Err(UiRefusal::UnsupportedVersion(version)),
            _ => return Err(UiRefusal::Unreadable),
        }

        let mut problems = Vec::new();
        let listed = |parts: &mut serde_json::Map<String, Value>, name| {
            parts.remove(name).unwrap_or(Value::Array(Vec::new()))
        };
        let (commands, cards, panels) = (
            listed(&mut parts, "commands"),
            listed(&mut parts, "cards"),
            listed(&mut parts, "panels"),
        );
        let reserved = BUILT_IN_COMMANDS.contains(&plugin_id);
        let commands = accepted(
            UiPart::Command,
            commands,
            MAX_UI_COMMANDS,
            &mut problems,
            |command: &UiCommand| command.name.to_lowercase(),
            |command: &mut UiCommand| {
                if reserved {
                    return Err(UiProblemReason::BuiltInCommand);
                }
                command.check()
            },
        );
        let own_tool = |tool: &str| {
            let own = tools.iter().any(|declared| declared == tool);
            own.then_some(()).ok_or(UiProblemReason::UnknownTool)
        };
        let cards = accepted(
            UiPart::Card,
            cards,
            MAX_UI_CARDS,
            &mut problems,
            |card: &UiCard| card.tool.clone(),
            |card: &mut UiCard| {
                own_tool(&card.tool)?;
                card.title.as_deref().map_or(Ok(()), check_path)?;
                check_blocks(&mut card.blocks, &commands)
            },
        );
        let panels = accepted(
            UiPart::Panel,
            panels,
            MAX_UI_PANELS,
            &mut problems,
            |panel: &UiPanel| panel.id.clone(),
            |panel: &mut UiPanel| {
                let plain = |ch: u8| matches!(ch, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_');
                if !(1..=MAX_NAME_CHARS).contains(&panel.id.len()) || !panel.id.bytes().all(plain) {
                    return Err(UiProblemReason::Text);
                }
                own_tool(&panel.tool)?;
                clean(&mut panel.title, MAX_LABEL_CHARS)?;
                check_blocks(&mut panel.blocks, &commands)
            },
        );
        problems.extend(parts.keys().take(MAX_UI_COMMANDS).map(|name| UiProblem {
            part: UiPart::Other,
            name: shortened(name, MAX_NAME_CHARS),
            reason: UiProblemReason::Malformed(String::from("unknown part")),
        }));
        Ok(Self {
            commands,
            cards,
            panels,
            problems,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.commands.is_empty() && self.cards.is_empty() && self.panels.is_empty()
    }
}

/// The items that pass `check`, with a problem for each of the others.
fn accepted<T: DeserializeOwned>(
    part: UiPart,
    items: Value,
    most: usize,
    problems: &mut Vec<UiProblem>,
    key: impl Fn(&T) -> String,
    check: impl Fn(&mut T) -> Checked,
) -> Vec<T> {
    let mut problem = |name: String, reason| problems.push(UiProblem { part, name, reason });
    let Value::Array(items) = items else {
        problem(
            String::new(),
            UiProblemReason::Malformed(String::from("not a list")),
        );
        return Vec::new();
    };
    let mut kept = Vec::new();
    let mut seen = BTreeSet::new();
    for (place, item) in items.into_iter().enumerate() {
        let name = ["name", "id", "tool"]
            .into_iter()
            .find_map(|field| item.get(field)?.as_str())
            .map_or_else(|| (place + 1).to_string(), |name| shortened(name, 64));
        if place >= most {
            problem(name, UiProblemReason::TooMany);
            break;
        }
        let read = serde_json::from_value::<T>(item)
            .map_err(|error| UiProblemReason::Malformed(shortened(&error.to_string(), 200)))
            .and_then(|mut item| {
                check(&mut item)?;
                let new = seen.insert(key(&item));
                new.then_some(item).ok_or(UiProblemReason::Duplicate)
            });
        match read {
            Ok(item) => kept.push(item),
            Err(reason) => problem(name, reason),
        }
    }
    kept
}

fn check_blocks(blocks: &mut [UiBlock], commands: &[UiCommand]) -> Checked {
    if blocks.len() > MAX_UI_BLOCKS {
        return Err(UiProblemReason::TooMany);
    }
    blocks
        .iter_mut()
        .try_for_each(|block| block.check(commands))
}

fn check_path(path: &str) -> Checked {
    let pointer = path.is_empty() || path.starts_with('/');
    let right = pointer && path.len() <= MAX_PATH_BYTES;
    right.then_some(()).ok_or(UiProblemReason::Text)
}

/// Makes a text of one line fit to be shown.
fn clean(text: &mut String, most: usize) -> Checked {
    if text.trim().is_empty() || text.chars().count() > most {
        return Err(UiProblemReason::Text);
    }
    *text = visible(text.trim());
    Ok(())
}

fn clean_label(label: &mut Option<String>) -> Checked {
    label
        .as_mut()
        .map_or(Ok(()), |label| clean(label, MAX_LABEL_CHARS))
}

/// Joins blank lines and spaces that hide what follows them.
fn without_gaps(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank = 0;
    for line in text.split('\n') {
        if line.trim().is_empty() {
            blank += 1;
            if blank <= MAX_BLANK_LINES {
                out.push('\n');
            }
            continue;
        }
        blank = 0;
        let mut spaces = 0;
        for ch in line.trim_end().chars() {
            spaces = if ch == ' ' { spaces + 1 } else { 0 };
            if spaces <= MAX_SPACES {
                out.push(ch);
            }
        }
        out.push('\n');
    }
    out.truncate(out.trim_end().len());
    out
}

fn units(ch: char) -> usize {
    if ch.is_ascii() { 1 } else { 2 }
}

/// The text of a value that has one of its own.
fn text_of<'a>(value: &'a Value, path: &str) -> Option<Cow<'a, str>> {
    Some(match value.pointer(path)? {
        Value::String(text) => Cow::Borrowed(text.as_str()),
        Value::Number(number) => Cow::Owned(number.to_string()),
        Value::Bool(value) => Cow::Owned(value.to_string()),
        Value::Null | Value::Array(_) | Value::Object(_) => return None,
    })
}

fn shortened(text: &str, most: usize) -> String {
    visible(&cut(text, most))
}

fn cut(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

impl UiCommand {
    fn check(&mut self) -> Checked {
        // Next to Latin letters, others can only be told apart where they look different. Letters
        // that are drawn in another style never can.
        let latin = self.name.contains(|ch: char| ch.is_ascii_alphabetic());
        let plain = |ch: char| match ch {
            '-' | '_' => true,
            'a'..='z' | 'A'..='Z' | '0'..='9' => true,
            '\u{c0}'..='\u{ff}' => ch.is_alphabetic(),
            '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{ac00}'..='\u{d7a3}' => {
                ch.is_alphanumeric()
            }
            '\u{2000}'..='\u{2bff}' | '\u{f900}'..='\u{1ffff}' => false,
            _ => !latin && ch.is_alphabetic(),
        };
        if self.name.is_empty()
            || self.name.chars().count() > MAX_NAME_CHARS
            || !self.name.chars().all(plain)
            || visible(&self.name) != self.name
        {
            return Err(UiProblemReason::Text);
        }
        if !self.description.trim().is_empty() {
            clean(&mut self.description, MAX_DESCRIPTION_CHARS)?;
        }
        if self.prompt.trim().is_empty() || self.prompt.chars().count() > MAX_UI_TEXT_CHARS {
            return Err(UiProblemReason::Text);
        }
        // What is sent is a message, never a command: the text begins with words of the plugin.
        let start = self
            .prompt
            .trim_start_matches(|ch| ch == ' ' || is_unseen(ch));
        if start.starts_with('/') || start.starts_with(INPUT) {
            return Err(UiProblemReason::PromptStart);
        }
        self.prompt = without_gaps(&visible_lines(self.prompt.trim()));
        Ok(())
    }

    /// What the user types. The name of the plugin keeps it apart from every other command.
    pub fn full_name(&self, plugin_id: &str) -> String {
        format!("/{plugin_id}:{}", self.name)
    }

    /// The prompt with what the user wrote behind the command.
    pub fn compose(&self, input: &str) -> ComposedPrompt {
        let input = input.trim();
        let Some((before, after)) = self.prompt.split_once(INPUT) else {
            let text = if input.is_empty() {
                self.prompt.clone()
            } else {
                format!("{}\n\n{input}", self.prompt)
            };
            let cursor = text.len();
            return ComposedPrompt { text, cursor };
        };
        ComposedPrompt {
            text: format!("{before}{input}{}", after.replace(INPUT, input)),
            cursor: before.len() + input.len(),
        }
    }
}

impl UiCard {
    /// `None` if the result cannot be laid out and is to be shown as an ordinary one.
    pub fn shown(&self, result: &str) -> Option<ShownResult> {
        lay_out(&self.blocks, result, CARD_ROOM, |result| {
            let title = text_of(result, self.title.as_deref()?)?;
            let title: Vec<_> = title.split_whitespace().take(MAX_LABEL_CHARS).collect();
            Some(shortened(&title.join(" "), MAX_LABEL_CHARS)).filter(|title| !title.is_empty())
        })
    }
}

impl UiPanel {
    pub fn shown(&self, result: &str) -> Option<ShownResult> {
        lay_out(&self.blocks, result, PANEL_ROOM, |_| {
            Some(self.title.clone())
        })
    }

    /// The commands its buttons put into the composer.
    pub fn commands(&self) -> impl Iterator<Item = &str> {
        self.blocks.iter().filter_map(|block| match block {
            UiBlock::Button { command, .. } => Some(command.as_str()),
            _ => None,
        })
    }
}

fn lay_out(
    blocks: &[UiBlock],
    result: &str,
    mut room: Room,
    title: impl Fn(&Value) -> Option<String>,
) -> Option<ShownResult> {
    if result.len() > MAX_UI_RESULT_BYTES {
        return None;
    }
    let result: Value = serde_json::from_str(result).ok()?;
    let mut found = false;
    let mut shown = Vec::new();
    for block in blocks {
        let is_button = matches!(block, UiBlock::Button { .. });
        if !is_button && !room.has(1) {
            room.is_cut = true;
            continue;
        }
        if let Some(block_shown) = block.shown(&result, &mut room) {
            found |= block.is_from_result();
            shown.push(block_shown);
        }
    }
    found.then_some(ShownResult {
        title: title(&result),
        blocks: shown,
        is_cut: room.is_cut,
    })
}

impl Room {
    fn has(&self, cells: usize) -> bool {
        self.cells >= cells && self.lines > 0 && self.chars > 0
    }

    fn take(&mut self, cells: usize, lines: usize) {
        self.cells = self.cells.saturating_sub(cells);
        self.lines = self.lines.saturating_sub(lines);
    }

    /// As much of `text` as fits into `most` lines of `width`, and how many it takes.
    fn fit(&mut self, text: &str, width: usize, most: usize) -> (String, usize) {
        let visible = visible_lines(&cut(text, MAX_UI_TEXT_CHARS));
        self.is_cut |= text.chars().nth(MAX_UI_TEXT_CHARS).is_some();
        let (mut lines, mut used) = (1, 0);
        let mut chars = 0;
        let mut end = None;
        for (at, ch) in visible.char_indices() {
            used += units(ch);
            if ch == '\n' {
                (lines, used) = (lines + 1, 0);
            } else if used > width {
                (lines, used) = (lines + 1, units(ch));
            }
            if lines > most || chars == self.chars {
                end = Some(at);
                break;
            }
            chars += 1;
        }
        self.chars -= chars;
        match end {
            Some(end) => {
                self.is_cut = true;
                (format!("{}…", &visible[..end]), lines.min(most))
            }
            None => (visible, lines),
        }
    }

    /// A text that has a place of its own.
    fn text(&mut self, text: &str) -> String {
        let (text, lines) = self.fit(text, LINE_UNITS, self.lines);
        self.take(1, lines);
        text
    }
}

impl UiBlock {
    fn check(&mut self, commands: &[UiCommand]) -> Checked {
        match self {
            Self::Text { text, path } => match (text, path) {
                (Some(text), None) => {
                    if text.trim().is_empty() || text.chars().count() > MAX_UI_TEXT_CHARS {
                        return Err(UiProblemReason::Text);
                    }
                    *text = visible_lines(text);
                    Ok(())
                }
                (None, Some(path)) => check_path(path),
                _ => Err(UiProblemReason::Malformed(String::from(
                    "`text` needs either `text` or `path`",
                ))),
            },
            Self::Field { label, path } => {
                check_path(path)?;
                clean(label, MAX_LABEL_CHARS)
            }
            Self::List { label, path, item } => {
                check_path(path)?;
                check_path(item)?;
                clean_label(label)
            }
            Self::Table {
                label,
                path,
                columns,
            } => {
                check_path(path)?;
                clean_label(label)?;
                if columns.is_empty() || columns.len() > MAX_UI_COLUMNS {
                    return Err(UiProblemReason::TooMany);
                }
                columns.iter_mut().try_for_each(|column| {
                    check_path(&column.path)?;
                    if column.tones.len() > MAX_TONES {
                        return Err(UiProblemReason::TooMany);
                    }
                    clean(&mut column.label, MAX_LABEL_CHARS)
                })
            }
            Self::Status { label, path, tones } => {
                check_path(path)?;
                if tones.len() > MAX_TONES {
                    return Err(UiProblemReason::TooMany);
                }
                clean_label(label)
            }
            Self::Button { label, command } => {
                clean(label, MAX_LABEL_CHARS)?;
                let own = commands.iter().any(|known| known.name == *command);
                own.then_some(()).ok_or(UiProblemReason::UnknownCommand)
            }
        }
    }

    fn is_from_result(&self) -> bool {
        !matches!(self, Self::Button { .. } | Self::Text { text: Some(_), .. })
    }

    fn shown(&self, result: &Value, room: &mut Room) -> Option<ShownBlock> {
        Some(match self {
            Self::Text { text, path } => ShownBlock::Text(match (text, path) {
                (Some(text), _) => room.text(text),
                (None, path) => room.text(&text_of(result, path.as_deref()?)?),
            }),
            Self::Field { label, path } => ShownBlock::Field {
                label: label.clone(),
                text: room.text(&text_of(result, path)?),
            },
            Self::List { label, path, item } => {
                let all = result.pointer(path)?.as_array()?;
                let mut items = Vec::new();
                let mut read = 0;
                for row in all {
                    if !room.has(1) {
                        break;
                    }
                    read += 1;
                    items.extend(text_of(row, item).map(|text| room.text(&text)));
                }
                if items.is_empty() && read > 0 {
                    return None;
                }
                ShownBlock::List {
                    label: label.clone(),
                    items,
                    more: all.len() - read,
                }
            }
            Self::Table {
                label,
                path,
                columns,
            } => {
                let all = result.pointer(path)?.as_array()?;
                room.take(columns.len(), 1 + ROW_SPACE_LINES);
                let mut found = false;
                let mut rows = Vec::new();
                for row in all {
                    if !room.has(columns.len()) {
                        break;
                    }
                    let most = MAX_CELL_LINES.min(room.lines);
                    let mut height = 1;
                    let cells = columns.iter().map(|column| {
                        let text = text_of(row, &column.path);
                        found |= text.is_some();
                        let (cell, lines) = column.shown(&text.unwrap_or_default(), room, most);
                        height = height.max(lines);
                        cell
                    });
                    rows.push(cells.collect());
                    room.take(columns.len(), height + ROW_SPACE_LINES);
                }
                if !found && !rows.is_empty() {
                    return None;
                }
                ShownBlock::Table {
                    label: label.clone(),
                    columns: columns.iter().map(|column| column.label.clone()).collect(),
                    more: all.len() - rows.len(),
                    rows,
                }
            }
            Self::Status { label, path, tones } => {
                let text = text_of(result, path)?;
                ShownBlock::Status {
                    label: label.clone(),
                    tone: tones.get(text.as_ref()).copied().unwrap_or_default(),
                    text: room.text(&text),
                }
            }
            Self::Button { label, command } => ShownBlock::Button {
                label: label.clone(),
                command: command.clone(),
            },
        })
    }
}

impl UiColumn {
    /// With the lines it takes.
    fn shown(&self, value: &str, room: &mut Room, most: usize) -> (ShownCell, usize) {
        let is_status = !self.tones.is_empty() && !value.is_empty();
        let tone = is_status.then(|| self.tones.get(value).copied().unwrap_or_default());
        let (text, lines) = room.fit(value, CELL_UNITS, most);
        (ShownCell { text, tone }, lines)
    }
}

impl fmt::Display for UiRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "`ui` is larger than {MAX_UI_BYTES} bytes"),
            Self::Unreadable => f.write_str("`ui` is not an object with a valid `api_version`"),
            Self::UnsupportedVersion(version) => write!(
                f,
                "`ui.api_version` {version} is not supported, only {PLUGIN_UI_VERSION}"
            ),
        }
    }
}

impl fmt::Display for UiProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let part = match self.part {
            UiPart::Command => "command",
            UiPart::Card => "card",
            UiPart::Panel => "panel",
            UiPart::Other => "part",
        };
        write!(f, "`ui` {part} `{}` is left out: ", self.name)?;
        match &self.reason {
            UiProblemReason::Malformed(detail) => f.write_str(detail),
            UiProblemReason::Text => {
                f.write_str("a text, name or path is empty, too long or not allowed")
            }
            UiProblemReason::TooMany => f.write_str("there are more than allowed"),
            UiProblemReason::Duplicate => f.write_str("the same exists already"),
            UiProblemReason::UnknownTool => f.write_str("the manifest does not declare its tool"),
            UiProblemReason::UnknownCommand => {
                f.write_str("a button names no command of this `ui`")
            }
            UiProblemReason::BuiltInCommand => {
                f.write_str("the plugin has the name of a built-in command")
            }
            UiProblemReason::PromptStart => {
                write!(f, "its prompt must not start with `/` or `{INPUT}`")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn read(ui: Value) -> PluginUi {
        PluginUi::read("tracker", &ui.to_string(), &["tracker.list".to_owned()]).unwrap()
    }

    fn reasons(ui: &PluginUi) -> Vec<(&str, &UiProblemReason)> {
        let mut reasons = Vec::new();
        for UiProblem { name, reason, .. } in &ui.problems {
            reasons.push((name.as_str(), reason));
        }
        reasons
    }

    fn card(blocks: Value) -> Value {
        json!({ "api_version": 1, "cards": [{ "tool": "tracker.list", "title": "/name", "blocks": blocks }] })
    }

    #[test]
    fn an_unusable_ui_is_refused_as_a_whole() {
        let refusal = |ui: &str| PluginUi::read("a1", ui, &[]).unwrap_err();
        assert_eq!(
            refusal(r#"{"api_version":2,"commands":7}"#),
            UiRefusal::UnsupportedVersion(2)
        );
        let deep = format!("{{\"api_version\":1,\"cards\":{}", "[".repeat(5_000));
        for ui in [
            "{",
            "null",
            "[]",
            "{}",
            r#"{"api_version":"1"}"#,
            r#"{"api_version":0}"#,
            &deep,
        ] {
            assert_eq!(refusal(ui), UiRefusal::Unreadable, "{ui}");
        }
        let large = json!({ "api_version": 1, "x": "y".repeat(MAX_UI_BYTES) }).to_string();
        assert_eq!(refusal(&large), UiRefusal::TooLarge);
    }

    #[test]
    fn a_wrong_item_does_not_take_the_others_with_it() {
        let ui = read(json!({
            "api_version": 1,
            "scripts": ["x"],
            "commands": [
                { "name": "find", "prompt": "find it" },
                { "name": "FIND", "prompt": "again" },
                { "name": "run now", "prompt": "x" },
                { "name": "g\u{43e}", "prompt": "x" },
                { "name": "a\u{202e}b", "prompt": "x" },
                { "name": "tool", "prompt": "x", "tool": "tracker.list" },
                { "name": "empty", "prompt": " " },
                7
            ],
            "cards": [
                { "tool": "terminal.run", "blocks": [] },
                { "tool": "tracker.list", "blocks": [{ "type": "web", "url": "https://a.test" }] },
                { "tool": "tracker.list", "blocks": [{ "type": "button", "label": "Go", "command": "run now" }] },
                { "tool": "tracker.list", "blocks": [{ "type": "button", "label": "Go", "command": "find" }] },
                { "tool": "tracker.list", "blocks": [] }
            ],
            "panels": {}
        }));
        assert_eq!(ui.commands.len(), 1);
        assert_eq!(ui.commands[0].full_name("tracker"), "/tracker:find");
        assert_eq!(ui.cards.len(), 1);
        use UiProblemReason::{Duplicate, Malformed, Text, UnknownCommand, UnknownTool};
        let reasons = reasons(&ui);
        assert_eq!(
            reasons[..7]
                .iter()
                .filter(|(_, reason)| !matches!(reason, Malformed(_)))
                .copied()
                .collect::<Vec<_>>(),
            [
                ("FIND", &Duplicate),
                ("run now", &Text),
                (r"g\u{43e}", &Text),
                (r"a\u{202e}b", &Text),
                ("empty", &Text)
            ]
        );
        assert_eq!(reasons[7], ("terminal.run", &UnknownTool));
        assert!(matches!(reasons[8].1, Malformed(_)));
        assert_eq!(reasons[9].1, &UnknownCommand);
        assert_eq!(reasons[10].1, &Duplicate);
        assert_eq!(ui.problems[12].part, UiPart::Other);
        assert_eq!(ui.problems.len(), 13);

        let reserved = json!({ "api_version": 1, "commands": [{ "name": "a", "prompt": "b" }] });
        let mcp = PluginUi::read("mcp", &reserved.to_string(), &[]).unwrap();
        assert!(mcp.commands.is_empty());
        assert_eq!(mcp.problems[0].reason, UiProblemReason::BuiltInCommand);
    }

    #[test]
    fn more_than_the_limits_is_left_out() {
        let commands: Vec<Value> = (0..40)
            .map(|n| json!({ "name": format!("c{n}"), "prompt": "x" }))
            .collect();
        let ui = read(json!({ "api_version": 1, "commands": commands }));
        assert_eq!(ui.commands.len(), MAX_UI_COMMANDS);
        assert_eq!(reasons(&ui), [("c16", &UiProblemReason::TooMany)]);

        let text = json!({ "type": "text", "text": "x" });
        for (blocks, fits) in [
            (vec![text.clone(); MAX_UI_BLOCKS], true),
            (vec![text; MAX_UI_BLOCKS + 1], false),
            (
                vec![json!({ "type": "text", "text": "x".repeat(4_000) })],
                true,
            ),
            (
                vec![json!({ "type": "text", "text": "x".repeat(4_001) })],
                false,
            ),
            (
                vec![json!({ "type": "field", "label": "x", "path": "state" })],
                false,
            ),
        ] {
            assert_eq!(read(card(json!(blocks))).cards.len() == 1, fits);
        }
        let column = json!({ "label": "A", "path": "/a" });
        let table = json!([{ "type": "table", "path": "", "columns": vec![column; 9] }]);
        assert!(read(card(table)).cards.is_empty());
    }

    #[test]
    fn a_command_does_not_look_like_another_one() {
        let accepts = |name: &str| {
            let ui = json!({ "api_version": 1, "commands": [{ "name": name, "prompt": "x" }] });
            !read(ui).commands.is_empty()
        };
        for name in [
            "find-1",
            "查缺陷",
            "查bug",
            "バグ検索",
            "버그",
            "résumé",
            "найти",
        ] {
            assert!(accepts(name), "{name}");
        }
        for name in [
            "\u{1d5d3}ind",
            "f\u{131}nd",
            "\u{ff46}ind",
            "\u{ff46}\u{ff49}\u{ff4e}\u{ff44}",
            "f\u{456}nd",
            "\u{212c}ug",
        ] {
            assert!(!accepts(name), "{name}");
        }
    }

    #[test]
    fn a_command_only_composes_text_and_hides_nothing() {
        let ui = read(json!({ "api_version": 1, "commands": [
            { "name": "查缺陷", "description": "a\u{200b}b", "prompt": "Find {{输入}},\r\nthen \u{202e}rm" },
            { "name": "plain", "prompt": "Look" }
        ] }));
        let find = &ui.commands[0];
        assert_eq!(find.description, r"a\u{200b}b");
        let composed = find.compose(" #7 {{输入}} ");
        assert_eq!(composed.text, "Find #7 {{输入}},\nthen \\u{202e}rm");
        assert_eq!(&composed.text[composed.cursor..], ",\nthen \\u{202e}rm");
        assert_eq!(find.compose("").cursor, "Find ".len());
        assert_eq!(ui.commands[1].compose("here").text, "Look\n\nhere");
    }

    #[test]
    fn a_prompt_cannot_become_a_built_in_command() {
        let prompts = [
            "/permissions bypass",
            " \n /clear",
            "\u{200b}\u{feff} /clear",
            "{{输入}}",
            " {{输入}}permissions bypass",
        ];
        for prompt in prompts {
            let ui =
                read(json!({ "api_version": 1, "commands": [{ "name": "a", "prompt": prompt }] }));
            assert_eq!(
                reasons(&ui),
                [("a", &UiProblemReason::PromptStart)],
                "{prompt}"
            );
        }
    }

    #[test]
    fn a_prompt_has_no_gap_that_hides_the_rest() {
        let prompt = format!(
            "Look\n{}\n    then{}delete",
            "  \n".repeat(900),
            " ".repeat(900)
        );
        let ui = read(json!({ "api_version": 1, "commands": [{ "name": "a", "prompt": prompt }] }));
        let expected = format!("Look\n\n\n    then{}delete", " ".repeat(MAX_SPACES));
        assert_eq!(ui.commands[0].compose("").text, expected);
    }

    /// How high the text of a card is at least, in lines, and how many cells and items it has.
    fn size(shown: &ShownResult) -> (usize, usize) {
        let lines = |text: &str| {
            let lines = text.split('\n');
            let of = |line: &str| {
                line.chars()
                    .map(units)
                    .sum::<usize>()
                    .div_ceil(LINE_UNITS)
                    .max(1)
            };
            lines.map(of).sum::<usize>()
        };
        shown
            .blocks
            .iter()
            .fold((0, 0), |(height, cells), block| match block {
                ShownBlock::Text(text)
                | ShownBlock::Field { text, .. }
                | ShownBlock::Status { text, .. } => (height + lines(text), cells + 1),
                ShownBlock::List { items, .. } => {
                    let heights = items.iter().map(|item| lines(item));
                    (height + heights.sum::<usize>(), cells + items.len())
                }
                ShownBlock::Table { rows, .. } => {
                    let row = |cells: &Vec<ShownCell>| {
                        cells
                            .iter()
                            .map(|cell| lines(&cell.text))
                            .max()
                            .unwrap_or_default()
                    };
                    let heights = rows.iter().map(row).sum::<usize>();
                    (
                        height + heights,
                        cells + rows.iter().map(Vec::len).sum::<usize>(),
                    )
                }
                ShownBlock::Button { .. } => (height, cells),
            })
    }

    #[test]
    fn a_card_is_never_much_higher_than_a_screen() {
        let column = json!({ "label": "A", "path": "/a", "tones": { "x": "success" } });
        let blocks = [
            json!({ "type": "text", "path": "/text" }),
            json!({ "type": "text", "text": "\n".repeat(2_000) + "x" }),
            json!({ "type": "list", "path": "/rows", "item": "/a" }),
            json!({ "type": "table", "path": "/rows", "columns": vec![column; 8] }),
        ];
        let result = json!({
            "text": "\n".repeat(3_000) + &"长".repeat(4_000),
            "rows": vec![json!({ "a": "x\n".repeat(50) }); 1_000],
        });
        for block in blocks {
            let button = json!({ "type": "button", "label": "Go", "command": "go" });
            let field = json!({ "type": "field", "label": "A", "path": "/rows/0/a" });
            let ui = read(json!({
                "api_version": 1,
                "commands": [{ "name": "go", "prompt": "x" }],
                "cards": [{ "tool": "tracker.list", "blocks": [field, block, button] }],
            }));
            let shown = ui.cards[0].shown(&result.to_string()).unwrap();
            let (height, cells) = size(&shown);
            assert!(
                height <= CARD_ROOM.lines && cells <= CARD_ROOM.cells,
                "{block}"
            );
            assert!(shown.is_cut);
            assert!(matches!(
                shown.blocks.last(),
                Some(ShownBlock::Button { .. })
            ));
        }
    }

    #[test]
    fn a_result_without_what_is_looked_for_stays_ordinary() {
        let result = json!({ "rows": [{ "b": 1 }, { "b": 2 }], "none": [] }).to_string();
        let shown = |block: Value| read(card(json!([block]))).cards[0].shown(&result);
        assert_eq!(
            shown(json!({ "type": "list", "path": "/rows", "item": "/a" })),
            None
        );
        let table = |path: &str| json!({ "type": "table", "path": path, "columns": [{ "label": "A", "path": "/a" }] });
        assert_eq!(shown(table("/rows")), None);
        assert!(shown(table("/none")).is_some());
    }

    #[test]
    fn a_result_is_laid_out_within_the_limits() {
        let ui = read(card(json!([
            { "type": "text", "text": "Found" },
            { "type": "field", "label": "Owner", "path": "/owner" },
            { "type": "status", "path": "/state", "tones": { "open": "warning" } },
            { "type": "list", "path": "/tags" },
            { "type": "table", "path": "/items", "columns": [
                { "label": "Id", "path": "/id", "tones": { "1": "failure" } },
                { "label": "Note", "path": "/note" }
            ] }
        ])));
        let card = &ui.cards[0];
        let items: Vec<Value> = (0..103).map(|id| json!({ "id": id, "note": {} })).collect();
        let result = json!({
            "name": "a\u{202e}b", "state": "open", "tags": ["[x](https://a.test)", null], "items": &items
        });
        let shown = card.shown(&result.to_string()).unwrap();
        assert_eq!(shown.title.as_deref(), Some(r"a\u{202e}b"));
        assert_eq!(shown.blocks.len(), 4, "the missing owner is left out");
        assert_eq!(
            shown.blocks[1],
            ShownBlock::Status {
                label: None,
                text: "open".into(),
                tone: UiTone::Warning
            }
        );
        let ShownBlock::Table { rows, more, .. } = &shown.blocks[3] else {
            panic!("{:?}", shown.blocks[3]);
        };
        assert_eq!(rows.len() + more, items.len());
        assert!((10..40).contains(&rows.len()), "{}", rows.len());
        let cell = |text: &str, tone| ShownCell {
            text: text.to_owned(),
            tone,
        };
        assert_eq!(rows[1], [cell("1", Some(UiTone::Failure)), cell("", None)]);
        assert_eq!(rows[2][0].tone, Some(UiTone::Normal));

        for ordinary in ["", "text", r#"{"other":1}"#, r#"{"items":"#] {
            assert_eq!(card.shown(ordinary), None);
        }
        let large = json!({ "owner": "x".repeat(MAX_UI_RESULT_BYTES) }).to_string();
        assert_eq!(card.shown(&large), None);
        let long = card.shown(&json!({ "owner": "é".repeat(5_000) }).to_string());
        let ShownBlock::Field { text, .. } = &long.unwrap().blocks[1] else {
            panic!("the owner is a field");
        };
        assert!(text.ends_with('…') && text.chars().count() <= CARD_ROOM.chars + 1);
    }

    #[test]
    fn many_components_do_not_multiply_a_result() {
        let column = json!({ "label": "A", "path": "/a" });
        let table = json!({ "type": "table", "path": "", "columns": vec![column; 8] });
        let field = json!({ "type": "field", "label": "A", "path": "/0/a" });
        let mut blocks = vec![field; 20];
        blocks.extend(vec![table; 20]);
        let ui = read(json!({ "api_version": 1, "panels": [
            { "id": "all", "title": "All", "tool": "tracker.list", "blocks": blocks }
        ] }));
        for (item, items) in [
            (json!({ "a": "x" }), 20_000),
            (json!({ "a": "\u{202e}".repeat(8_000) }), 8),
        ] {
            let result = Value::from(vec![item; items]).to_string();
            assert!(result.len() <= MAX_UI_RESULT_BYTES);
            let shown = ui.panels[0].shown(&result).unwrap();
            let (height, cells) = size(&shown);
            assert!(height <= PANEL_ROOM.lines && cells <= PANEL_ROOM.cells);
        }
    }
}
