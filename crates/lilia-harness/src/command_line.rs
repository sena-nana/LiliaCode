//! Reads a command line as a shell does and tells which commands it starts and which of its words
//! make it destructive. What cannot be told from the text counts as destructive.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

const MAX_DEPTH: usize = 16;
const MAX_BRACES: usize = 1000;
/// Longer values of variables are kept as they are written.
const MAX_VALUE: usize = 1000;

/// The options in front of a subcommand of git whose value is the next word.
const GIT_VALUED: [&str; 6] = [
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--super-prefix",
    "--config-env",
    "--attr-source",
];

/// A command line, with the commands that its commands start in turn: `sudo env A=1 rm x` also
/// starts `env A=1 rm x`, `A=1 rm x` and `rm x`, and `sh -c 'ls; rm x'` starts `ls` and `rm x`.
///
/// The text of a here-document counts as a script too, read as a whole and line by line: rules that
/// forbid a command always find it there. What is destructive in it needs a person only if the line
/// may also run it, that is unless each of its commands is known to leave files alone. The shell
/// that reads the line itself does not count, nor does a quote or a bracket that stays open, which
/// is common in prose. Code that Python or Node reads from the text is not judged at all.
///
/// An argument that looks like a script, with spaces and `;`, `&&`, `|` or line breaks, is read as
/// one unless its program only shows, searches or stores text. This is a guess, so only what is
/// known to destroy something counts. So does what `echo` prints into a file or for a program, if
/// the line may run it; a download that it hands to an interpreter counts there as well.
#[derive(Default)]
pub(crate) struct CommandLine {
    /// The first one is the line itself, up to the first operator.
    commands: Vec<Command>,
    /// The line does more than run one command.
    compound: bool,
    /// The place of the last word that a person has to see before the line runs.
    risk: Option<usize>,
    /// What is being read is the text of a here-document, which only runs if something runs it.
    in_text: bool,
    /// What is being read may be no script at all, so that not everything has to be clear.
    guesses: bool,
    /// What `echo` and `printf` print, and the place of it.
    shown: Vec<(String, usize)>,
    /// A program that may run what it reads gets it from a pipe.
    feeds_program: bool,
    /// The line writes to a file.
    writes_file: bool,
    /// An interpreter runs what another command prints.
    runs_output: bool,
    /// A shell runs what a download within its script prints.
    runs_download: bool,
    /// Such a text has something destructive in it.
    has_risky_text: bool,
    /// The line writes where git looks for programs.
    writes_hook: bool,
    /// A command of the line itself may run what such a text leaves behind.
    may_run_text: bool,
    /// Variables that hold the output of a command.
    outputs: HashSet<String>,
    /// What the line itself puts into variables.
    values: HashMap<String, HashSet<String>>,
    /// How many characters may still be read, those of scripts within scripts included.
    budget: usize,
    /// How many words may still be looked at: every command looks at all that follow it.
    word_budget: usize,
    /// How many characters the values of variables may still take.
    value_budget: usize,
}

/// The words from `start` on.
struct Command {
    words: Rc<[Word]>,
    start: usize,
}

impl Command {
    fn words(&self) -> &[Word] {
        &self.words[self.start..]
    }
}

#[derive(Clone, Default)]
struct Word {
    text: String,
    /// The shell puts something else in place of a part of it.
    expands: bool,
    /// What it puts there is the output of a command.
    has_output: bool,
    /// One of these commands is a download.
    has_download: bool,
    quoted: bool,
    /// Another command may start behind it.
    ends_block: bool,
    /// The place in its command, or of the script that contains it.
    at: usize,
}

/// Whose rules decide where words and commands end.
#[derive(Clone, Copy, PartialEq)]
enum Shell {
    Posix,
    Cmd,
    Pwsh,
}

/// Where a part of a script is read.
#[derive(Clone, Copy)]
struct Scope {
    shell: Shell,
    /// The place of the word that contains the script.
    at: Option<usize>,
    /// The character that closes the part.
    end: Option<char>,
    /// A pipe leads to every command of it.
    is_fed: bool,
    depth: usize,
}

/// Whether a person has nothing to decide about the command line: it is not known to destroy
/// anything, and what it runs can be told from its text.
pub fn is_safe_bypass_command(command: &str) -> bool {
    !CommandLine::new(command).needs_person()
}

/// The command line that starts `program` with exactly `args`.
pub(crate) fn command_line_of<'a>(program: &'a str, args: impl Iterator<Item = &'a str>) -> String {
    std::iter::once(program)
        .chain(args)
        .map(quoted)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The words of the first command as a rule names them.
pub fn command_words(command: &str) -> Vec<String> {
    let line = CommandLine::new(command);
    let words = line.commands.first().map_or(&[][..], Command::words);
    words
        .iter()
        .map(|word| quoted(&word.text).into_owned())
        .collect()
}

fn quoted(word: &str) -> Cow<'_, str> {
    let is_plain = |c: char| c.is_alphanumeric() || "-_./=:,@%+~^".contains(c);
    if !word.is_empty() && word.chars().all(is_plain) {
        return word.into();
    }
    format!("'{}'", word.replace('\'', r"'\''")).into()
}

impl CommandLine {
    pub(crate) fn new(text: &str) -> Self {
        let mut line = Self {
            budget: (text.len() * 8).max(1000),
            word_budget: text.len() * 8 + 100_000,
            value_budget: 100_000,
            ..Self::default()
        };
        let scope = Scope {
            shell: Shell::Posix,
            at: None,
            end: None,
            is_fed: false,
            depth: 0,
        };
        line.script(text.trim(), scope);
        if line.feeds_program || line.writes_file {
            let risk = line.risk.take();
            let runs = line.feeds_program || line.may_run_text;
            for (text, at) in std::mem::take(&mut line.shown) {
                let start = line.commands.len();
                (line.runs_output, line.runs_download) = (false, false);
                line.guess(&text, at, 1);
                let is_piped = line.runs_output && line.commands[start..].iter().any(downloads);
                if is_piped || line.runs_download {
                    line.too_much();
                }
            }
            line.risk = line.risk.filter(|_| runs).max(risk);
        }
        if line.has_risky_text && line.may_run_text {
            line.unclear();
        }
        line
    }

    pub(crate) fn needs_person(&self) -> bool {
        self.risk.is_some()
    }

    /// Whether the line, or anything it starts, begins with the words of `prefix`.
    pub(crate) fn starts_any(&self, prefix: &str) -> bool {
        let prefix = Prefix::new(prefix);
        let mut commands = self.commands.iter();
        commands.any(|command| prefix.begins(command.words(), str::eq_ignore_ascii_case))
    }

    /// Whether the line is a single command that begins with the words of `prefix`. Where only
    /// `named` risks are covered, `prefix` has to contain every word that makes it destructive.
    /// Letter case counts then: `git branch -d` is not `git branch -D`.
    pub(crate) fn is_covered_by(&self, prefix: &str, named: bool) -> bool {
        let prefix = Prefix::new(prefix);
        let Some(command) = self.commands.first().filter(|_| !self.compound) else {
            return false;
        };
        match self.risk.filter(|_| named) {
            None => prefix.begins(command.words(), str::eq_ignore_ascii_case),
            Some(risk) => risk < prefix.0.len() && prefix.begins(command.words(), str::eq),
        }
    }

    /// Nobody can tell from the text what this runs.
    fn unclear(&mut self) {
        if !self.guesses {
            self.too_much();
        }
    }

    /// The rest is not read, so that anything may be in it.
    fn too_much(&mut self) {
        self.risk = Some(usize::MAX);
    }

    /// Something is open where the text ends. A line of prose or of another language may do that.
    fn unclosed(&mut self) {
        if !self.in_text {
            self.unclear();
        }
    }

    fn script(&mut self, text: &str, scope: Scope) {
        match self.budget.checked_sub(text.len()) {
            None => self.too_much(),
            Some(left) => {
                self.budget = left;
                let chars: Vec<char> = text.chars().collect();
                self.read(&chars, &mut 0, scope);
            }
        }
    }

    /// Reads up to the end of the part and returns the here-documents whose text comes later.
    fn read(&mut self, chars: &[char], i: &mut usize, scope: Scope) -> Vec<Input> {
        let mut reader = Reader::new(scope);
        if scope.depth > MAX_DEPTH {
            self.too_much();
            *i = chars.len();
        }
        while let Some(&c) = chars.get(*i) {
            let next = chars.get(*i + 1).copied();
            let before = i.checked_sub(1).map(|before| chars[before]);
            *i += 1;
            if c == ')' && scope.shell == Shell::Posix {
                self.end_command(&mut reader, false);
                // It ends a pattern as well.
                if scope.end == Some(c) && reader.cases == 0 {
                    return reader.inputs;
                }
                continue;
            }
            if scope.end == Some(c) {
                self.end_command(&mut reader, false);
                return reader.inputs;
            }
            match scope.shell {
                Shell::Posix => self.read_posix(chars, i, &mut reader, (before, c, next)),
                Shell::Cmd => self.read_cmd(chars, i, &mut reader, (c, next)),
                Shell::Pwsh => self.read_powershell(chars, i, &mut reader, (c, next)),
            }
        }
        if scope.end.is_some() {
            self.unclosed();
        }
        self.end_line(chars, i, &mut reader);
        reader.inputs
    }

    fn read_posix(
        &mut self,
        chars: &[char],
        i: &mut usize,
        reader: &mut Reader,
        (before, c, next): (Option<char>, char, Option<char>),
    ) {
        match c {
            '\\' => {
                *i += 1;
                match next {
                    Some('\r') if chars.get(*i) == Some(&'\n') => *i += 1,
                    Some('\n') | None => {}
                    Some(next) => {
                        reader.word().quoted = true;
                        reader.push(next);
                    }
                }
            }
            '\'' | '"' | '`' if self.in_text && !chars[*i..].contains(&c) => {}
            '\'' => self.single_quoted(chars, i, reader),
            '"' => self.double_quoted(chars, i, reader, reader.scope.depth),
            '$' if next == Some('\'') => self.escaped_quote(chars, i, reader),
            '$' if next == Some('"') => {}
            '$' | '`' => self.expansion(chars, i, reader, reader.scope.depth, false),
            '#' if reader.word.is_none()
                && before.is_none_or(|before| " \t\n;&|()".contains(before)) =>
            {
                skip_line(chars, i);
            }
            '\n' | '\r' => self.end_line(chars, i, reader),
            '<' | '>' if next == Some('(') => {
                self.compound = true;
                let sign = if c == '<' { "<()" } else { ">()" };
                reader.word().text.push_str(sign);
                *i += 1;
                let is_fed = c == '>' || reader.is_fed();
                let part = reader.part(')', is_fed);
                let inputs = self.read(chars, i, part);
                reader.inputs.extend(inputs);
            }
            '&' if next == Some('>') => self.redirect(chars, i, reader),
            '<' | '>' => self.redirect(chars, i, reader),
            '|' | ';' | '&' => self.operator(i, reader, c, next),
            // A subshell, a function, an array, or what another shell takes for a value.
            '(' => {
                self.compound = true;
                let word = reader.word();
                word.text.push_str("()");
                word.ends_block = true;
                let is_fork_bomb = word.text == ":()";
                let part = reader.part(')', reader.is_fed());
                let inputs = self.read(chars, i, part);
                reader.inputs.extend(inputs);
                reader.end_word();
                if is_fork_bomb {
                    self.unclear();
                }
            }
            '{' if next == Some('}') => {
                reader.word().text.push_str("{}");
                *i += 1;
            }
            '{' if is_brace_expansion(&chars[*i..]) => {
                self.compound = true;
                reader.word().expands = true;
                reader.push(c);
            }
            '{' if !reader.is_in_value()
                && (reader.word.is_none() || !is_closed_word(&chars[*i..])) =>
            {
                self.compound = true;
                reader.end_word();
                reader.open_block(c);
            }
            '}' if reader.open_blocks > 0 => reader.close_block(c),
            '{' | '}' => {
                self.compound = true;
                reader.push(c);
            }
            // The shell drops it.
            '\0' => {}
            c if c.is_whitespace() => reader.end_word(),
            c => reader.push(c),
        }
    }

    fn read_cmd(
        &mut self,
        chars: &[char],
        i: &mut usize,
        reader: &mut Reader,
        (c, next): (char, Option<char>),
    ) {
        let is_deletion = reader.word.as_ref().is_some_and(|word| {
            let name = program(&word.text);
            matches!(name.as_str(), "rd" | "rmdir" | "del" | "erase")
        });
        match c {
            '^' => {
                *i += 1;
                if let Some(next) = next.filter(|next| !matches!(next, '\r' | '\n')) {
                    reader.push(next);
                }
            }
            '"' => {
                reader.word();
                while let Some(&c) = chars.get(*i).filter(|c| **c != '\n') {
                    *i += 1;
                    if c == '"' {
                        break;
                    }
                    reader.word().expands |= c == '%';
                    reader.push(c);
                }
            }
            '\n' | '\r' => self.end_line(chars, i, reader),
            '|' | '&' => self.operator(i, reader, c, next),
            '<' | '>' => self.redirect(chars, i, reader),
            '(' if reader.word.is_none() => reader.open_block(c),
            ')' if reader.open_blocks > 0 => reader.close_block(c),
            '/' if is_deletion => {
                reader.end_word();
                reader.push(c);
            }
            ',' | ';' | '=' if is_deletion => reader.end_word(),
            c if c.is_whitespace() => reader.end_word(),
            c => {
                reader.word().expands |= matches!(c, '%' | '!');
                reader.push(c);
            }
        }
    }

    fn read_powershell(
        &mut self,
        chars: &[char],
        i: &mut usize,
        reader: &mut Reader,
        (c, next): (char, Option<char>),
    ) {
        match c {
            '`' => {
                *i += 1;
                match next {
                    Some('\r') if chars.get(*i) == Some(&'\n') => *i += 1,
                    Some('\n') | None => {}
                    Some(next) => reader.push(next),
                }
            }
            '@' if reader.word.is_none() && matches!(next, Some('\'' | '"')) => {
                let end = ['\n', next.unwrap_or_default(), '@'];
                let rest = &chars[*i..];
                let Some(length) = rest.windows(3).position(|part| part == end) else {
                    self.unclear();
                    *i = chars.len();
                    return;
                };
                if next == Some('"') && rest[..length].contains(&'$') {
                    self.unclear();
                }
                reader.word().text = rest[1..length.max(1)].iter().collect();
                *i += length + end.len();
            }
            '\'' => {
                reader.word();
                loop {
                    let Some(&c) = chars.get(*i) else {
                        return self.unclear();
                    };
                    *i += 1;
                    if c == '\'' {
                        if chars.get(*i) != Some(&'\'') {
                            break;
                        }
                        *i += 1;
                    }
                    reader.push(c);
                }
            }
            '"' => self.double_quoted(chars, i, reader, reader.scope.depth),
            // They quote as well.
            '\u{2018}'..='\u{201e}' => {
                self.unclear();
                reader.push(c);
            }
            '\u{2013}'..='\u{2015}' => reader.push('-'),
            '$' => self.expansion(chars, i, reader, reader.scope.depth, false),
            '<' if next == Some('#') => {
                reader.end_word();
                let end = chars[*i..].windows(2).position(|part| part == ['#', '>']);
                *i = end.map_or(chars.len(), |end| *i + end + 2);
            }
            '#' if reader.word.is_none() => skip_line(chars, i),
            '\n' | '\r' => self.end_line(chars, i, reader),
            '&' => {
                let callee = chars[*i..].iter().find(|c| !c.is_whitespace());
                if matches!(callee, Some('$' | '(')) {
                    self.unclear();
                }
                self.operator(i, reader, c, next);
            }
            '|' | ';' => self.operator(i, reader, c, next),
            '<' | '>' => self.redirect(chars, i, reader),
            '(' => {
                let is_name = |word: &mut Word| {
                    word.text.ends_with(char::is_alphanumeric) && !word.text.contains('.')
                };
                if !reader.is_expression() && reader.word.as_mut().is_some_and(is_name) {
                    reader.end_word();
                }
                self.output(chars, i, reader, ')', reader.scope.depth);
            }
            '{' => {
                reader.end_word();
                let word = reader.word();
                word.text.push_str("{}");
                word.ends_block = true;
                let part = reader.part('}', reader.is_fed());
                self.read(chars, i, part);
                reader.end_word();
            }
            '=' if reader.is_expression() => self.end_command(reader, false),
            ')' | '}' => self.end_command(reader, false),
            '\0' => {}
            c if c.is_whitespace() => reader.end_word(),
            c => reader.push(c),
        }
    }

    /// Continues behind the single quote before `i`, as a POSIX shell does.
    fn single_quoted(&mut self, chars: &[char], i: &mut usize, reader: &mut Reader) {
        reader.word().quoted = true;
        while let Some(&c) = chars.get(*i) {
            *i += 1;
            if c == '\'' {
                return;
            }
            reader.push(c);
        }
        self.unclosed();
    }

    /// Continues behind the double quote before `i`.
    fn double_quoted(&mut self, chars: &[char], i: &mut usize, reader: &mut Reader, depth: usize) {
        reader.word().quoted = true;
        let is_posix = reader.scope.shell == Shell::Posix;
        while let Some(&c) = chars.get(*i) {
            let next = chars.get(*i + 1).copied();
            *i += 1;
            match c {
                '"' if !is_posix && next == Some('"') => {
                    reader.push(c);
                    *i += 1;
                }
                '"' => return,
                '\\' if is_posix => {
                    *i += 1;
                    if !next.is_some_and(|next| "$`\"\\\n".contains(next)) {
                        reader.push(c);
                    }
                    if let Some(next) = next.filter(|next| *next != '\n') {
                        reader.push(next);
                    }
                }
                '`' if !is_posix => {
                    *i += 1;
                    next.into_iter().for_each(|next| reader.push(next));
                }
                '$' | '`' => self.expansion(chars, i, reader, depth, true),
                _ => reader.push(c),
            }
        }
        self.unclosed();
    }

    /// Continues behind `$'…'`, from before its quote.
    fn escaped_quote(&mut self, chars: &[char], i: &mut usize, reader: &mut Reader) {
        reader.word().quoted = true;
        *i += 1;
        while let Some(&c) = chars.get(*i) {
            *i += 1;
            match c {
                '\'' => return,
                '\\' => {
                    let escaped = chars.get(*i).copied();
                    *i += 1;
                    match escaped {
                        Some('n') => reader.push('\n'),
                        Some('t') => reader.push('\t'),
                        Some(escaped) if "\\'\"".contains(escaped) => reader.push(escaped),
                        _ => self.unclear(),
                    }
                }
                _ => reader.push(c),
            }
        }
        self.unclosed();
    }

    /// Continues behind the `$` or backquote before `i`.
    fn expansion(
        &mut self,
        chars: &[char],
        i: &mut usize,
        reader: &mut Reader,
        depth: usize,
        is_quoted: bool,
    ) {
        if chars[*i - 1] == '`' {
            let mut script = String::new();
            loop {
                let c = chars.get(*i).copied();
                *i += 1;
                match c {
                    None => {
                        self.unclosed();
                        break;
                    }
                    Some('`') => break,
                    Some('\\') if chars.get(*i).is_some_and(|c| "`\\$".contains(*c)) => {
                        script.push(chars[*i]);
                        *i += 1;
                    }
                    Some(c) => script.push(c),
                }
            }
            self.compound = true;
            reader.has_output();
            let part = Scope {
                end: None,
                depth: depth + 1,
                ..reader.part(')', reader.is_fed())
            };
            let start = self.commands.len();
            self.script(&script, part);
            reader.word().has_download |= self.commands[start..].iter().any(downloads);
            return;
        }
        match chars.get(*i) {
            Some('(') => {
                let (is_plain, inputs) = (!reader.word().has_output, reader.inputs.len());
                let is_nested = chars.get(*i + 1) == Some(&'(');
                *i += 1;
                self.output(chars, i, reader, ')', depth);
                // The result of `$((1 << 2))` is a number.
                if is_nested && chars[..chars.len().min(*i)].ends_with(&[')', ')']) {
                    reader.inputs.truncate(inputs);
                    reader.word().has_output = !is_plain;
                }
            }
            Some('{') => {
                *i += 1;
                reader.word().expands = true;
                reader.word().text.push_str("${");
                self.parameter(chars, i, reader, depth + 1, is_quoted);
            }
            // An old spelling of `$((`, in which `<<` starts no here-document.
            Some('[') if reader.scope.shell == Shell::Posix => {
                let mut inside = chars[*i..].iter().take_while(|c| **c != ']');
                if inside.any(|c| "<#".contains(*c)) {
                    self.unclear();
                }
                reader.push('$');
            }
            next => {
                let is_name = |c: &char| c.is_alphanumeric() || "_@*".contains(*c);
                reader.word().expands |= next.is_some_and(is_name);
                reader.push('$');
            }
        }
    }

    /// Reads the commands up to `end`, whose output becomes a part of the word.
    fn output(
        &mut self,
        chars: &[char],
        i: &mut usize,
        reader: &mut Reader,
        end: char,
        depth: usize,
    ) {
        self.compound = true;
        let had_output = reader.has_output();
        let start = self.commands.len();
        let part = Scope {
            depth: depth + 1,
            ..reader.part(end, reader.is_fed())
        };
        let inputs = self.read(chars, i, part);
        reader.inputs.extend(inputs);
        reader.word().has_download |= self.commands[start..].iter().any(downloads);
        if let [command] = &self.commands[start..] {
            reader.word().has_output = had_output || !prints_plain_word(command.words());
        }
    }

    /// Continues behind `${…}`, from within it.
    fn parameter(
        &mut self,
        chars: &[char],
        i: &mut usize,
        reader: &mut Reader,
        depth: usize,
        is_quoted: bool,
    ) {
        if depth > MAX_DEPTH {
            self.too_much();
            *i = chars.len();
        }
        // Within double quotes, single ones only count in a pattern: `"${x//'}'/}"`.
        let is_name = |c: &&char| c.is_alphanumeric() || "_@*![]".contains(**c);
        let is_pattern = |c: &char| "#%/^,".contains(*c);
        let mut behind_name = chars[(*i).min(chars.len())..].iter().skip_while(is_name);
        let quotes = reader.scope.shell == Shell::Posix
            && (!is_quoted || behind_name.next().is_some_and(is_pattern));
        while let Some(&c) = chars.get(*i) {
            *i += 1;
            match c {
                '}' => return reader.push(c),
                '\\' => *i += 1,
                '"' if reader.scope.shell == Shell::Posix => {
                    self.double_quoted(chars, i, reader, depth);
                }
                '$' if quotes && chars.get(*i) == Some(&'\'') => {
                    self.escaped_quote(chars, i, reader);
                }
                '\'' if quotes => self.single_quoted(chars, i, reader),
                '$' | '`' => self.expansion(chars, i, reader, depth, is_quoted),
                _ => reader.push(c),
            }
        }
        self.unclosed();
    }

    /// Continues behind an operator like `2>&1`, `&>` or `<<-`. The next word is its target.
    fn redirect(&mut self, chars: &[char], i: &mut usize, reader: &mut Reader) {
        self.compound = true;
        let start = *i - 1;
        let is_descriptor = |word: &mut Word| {
            !word.text.is_empty() && !word.quoted && word.text.chars().all(|c| c.is_ascii_digit())
        };
        reader.word.take_if(is_descriptor);
        reader.end_word();
        while chars.get(*i).is_some_and(|c| "<>&|".contains(*c)) {
            *i += 1;
        }
        // `>&-` has no target, not even without a space behind it.
        if chars[*i - 1] == '&' && chars.get(*i) == Some(&'-') {
            *i += 1;
            return;
        }
        reader.target = Some(match chars[start..*i] {
            ['<', '<'] => {
                let strips_tabs = chars.get(*i) == Some(&'-');
                *i += usize::from(strips_tabs);
                Target::Document { strips_tabs }
            }
            ['<', '<', '<'] => Target::Text,
            _ => Target::File {
                is_output: chars[start..*i].contains(&'>'),
            },
        });
        // A comment of PowerShell.
        if chars[start] == '<' && chars.get(*i) == Some(&'#') {
            self.unclear();
        }
    }

    /// Continues behind `|`, `&` or `;`, which may be doubled.
    fn operator(&mut self, i: &mut usize, reader: &mut Reader, c: char, next: Option<char>) {
        let is_pipe = c == '|' && next != Some('|');
        self.end_command(reader, is_pipe);
        *i += usize::from(next == Some(c) || (is_pipe && next == Some('&')));
    }

    fn end_command(&mut self, reader: &mut Reader, pipes: bool) {
        self.compound = true;
        reader.end_word();
        reader.target = None;
        let words = std::mem::take(&mut reader.words);
        let is_fed = reader.is_fed();
        reader.follow_groups(&words);
        reader.is_piped = pipes;
        self.writes_hook |= std::mem::take(&mut reader.names_hook);
        self.writes_file |= std::mem::take(&mut reader.writes_file);
        let start = self.commands.len();
        self.add(
            words,
            Scope {
                is_fed,
                ..reader.scope
            },
        );
        let is_code = read_own_language(&self.commands[start..]);
        for input in reader.inputs.iter_mut().skip(reader.known_inputs) {
            input.is_code = is_code;
        }
        reader.known_inputs = reader.inputs.len();
    }

    /// Ends the command, unless the line ends with a pipe, and reads what the here-documents hold.
    fn end_line(&mut self, chars: &[char], i: &mut usize, reader: &mut Reader) {
        reader.end_word();
        if *i < chars.len() {
            let pipes = reader.is_piped && reader.words.is_empty();
            self.end_command(reader, pipes);
        } else {
            let compound = self.compound;
            self.end_command(reader, false);
            self.compound = compound;
        }
        if i.checked_sub(1).and_then(|last| chars.get(last)) == Some(&'\r') {
            return;
        }
        reader.known_inputs = 0;
        for input in std::mem::take(&mut reader.inputs) {
            let (text, is_literal) = match input.source {
                Source::Text(text) => (text, true),
                Source::Document { .. } if *i >= chars.len() => continue,
                Source::Document {
                    end,
                    is_literal,
                    strips_tabs,
                } => (self.document(chars, i, &end, strips_tabs), is_literal),
            };
            let has_output = !is_literal && self.expands_document(&text, reader.scope);
            // A rule that forbids a command covers the text whoever reads it.
            let risk = self.risk.take();
            let at = reader.scope.at.unwrap_or(0);
            self.text(&text, at, reader.scope.depth + 1);
            self.has_risky_text |= !input.is_code && (has_output || self.risk.is_some());
            self.risk = risk;
        }
    }

    /// Reads what may be a script, as a whole and line by line: a quote in prose hides what follows
    /// from the whole, but not from the next line.
    fn text(&mut self, text: &str, at: usize, depth: usize) {
        let in_text = std::mem::replace(&mut self.in_text, true);
        let scope = Scope {
            shell: Shell::Posix,
            at: Some(at),
            end: None,
            is_fed: false,
            depth,
        };
        self.script(text, scope);
        if text.trim_end().contains('\n') {
            for line in text.replace("\\\n", "").lines() {
                self.script(line, scope);
            }
        }
        self.in_text = in_text;
    }

    /// Reads a text of which nobody knows whether it is a script.
    fn guess(&mut self, text: &str, at: usize, depth: usize) {
        let (guesses, compound) = (self.guesses, self.compound);
        self.guesses = true;
        self.text(text, at, depth);
        (self.guesses, self.compound) = (guesses, compound);
    }

    fn document(&mut self, chars: &[char], i: &mut usize, end: &str, strips_tabs: bool) -> String {
        let mut text = String::new();
        while *i < chars.len() {
            let rest = &chars[*i..];
            let length = rest.iter().position(|c| *c == '\n').unwrap_or(rest.len());
            let line: String = rest[..length].iter().collect();
            *i = (*i + length + 1).min(chars.len());
            let line = line.trim_end_matches('\r');
            let line = if strips_tabs {
                line.trim_start_matches('\t')
            } else {
                line
            };
            if line == end {
                return text;
            }
            text.push_str(line);
            text.push('\n');
        }
        self.unclosed();
        text
    }

    /// Reads the commands whose output becomes a part of a here-document; quotes mean nothing
    /// there. Returns whether there are any.
    fn expands_document(&mut self, text: &str, scope: Scope) -> bool {
        let chars: Vec<char> = text.chars().collect();
        let mut reader = Reader::new(scope);
        let mut i = 0;
        while let Some(&c) = chars.get(i) {
            i += 1;
            match c {
                '\\' => i += 1,
                '$' | '`' => self.expansion(&chars, &mut i, &mut reader, scope.depth, true),
                _ => {}
            }
        }
        reader.word().has_output
    }

    /// Whether the word contains a variable that holds the output of a command.
    fn is_output(&self, word: &Word) -> bool {
        let mut parts = word.text.split('$').skip(1);
        word.expands
            && parts.any(|part| {
                let part = part.trim_start_matches('{');
                let end = part.find(|c: char| !c.is_alphanumeric() && c != '_');
                let name = &part[..end.unwrap_or(part.len())];
                self.outputs.contains(name)
            })
    }

    /// Remembers what `X=a` or `for X in a b` puts into variables.
    fn keep_values(&mut self, words: &[Word]) {
        let mut found = Vec::new();
        let first = words[0].text.as_str();
        if let ("for", [_, name, _, values @ ..]) = (first, words) {
            found.extend(values.iter().map(|word| (name.text.as_str(), word.clone())));
        }
        let declares = ["export", "local", "readonly", "declare", "typeset"].contains(&first);
        for word in &words[usize::from(declares)..] {
            match word.text.split_once('=') {
                Some((name, value)) if is_assignment(&word.text) => {
                    let text = value.to_owned();
                    let name = name.split(['+', '[']).next().unwrap_or(name);
                    found.push((
                        name,
                        Word {
                            text,
                            ..word.clone()
                        },
                    ));
                }
                _ if declares => {}
                _ => break,
            }
        }
        for (name, value) in found {
            let values = self.values_of(&value);
            self.values
                .entry(name.to_owned())
                .or_default()
                .extend(values);
        }
    }

    /// What the word may become with the values that the line contains. Other variables stay.
    fn values_of(&mut self, word: &Word) -> Vec<String> {
        if !word.expands || word.text.len() > MAX_VALUE {
            return vec![word.text.clone()];
        }
        let mut values = Vec::new();
        let mut open = vec![(String::new(), word.text.clone())];
        while let Some((mut done, rest)) = open.pop() {
            let length = done.len() + rest.len() + 1;
            let left = self.value_budget.checked_sub(length);
            self.value_budget = left.unwrap_or_default();
            if left.is_none() {
                self.too_much();
                break;
            }
            let Some((before, behind)) = rest.split_once('$') else {
                values.push(done + &rest);
                continue;
            };
            done.push_str(before);
            let inside = behind.strip_prefix('{');
            let start = inside.unwrap_or(behind);
            let end = start.find(|c: char| !c.is_alphanumeric() && c != '_');
            let (name, mut behind) = start.split_at(end.unwrap_or(start.len()));
            let known = self.values.get(name);
            let mut default = None;
            if inside.is_some() {
                let (operation, after) = behind.split_once('}').unwrap_or((behind, ""));
                default = operation
                    .trim_start_matches(':')
                    .strip_prefix(['-', '=', '+']);
                behind = after;
            }
            if let Some(default) = default {
                open.push((done.clone(), format!("{default}{behind}")));
            }
            for value in known.into_iter().flatten() {
                open.push((format!("{done}{value}"), behind.to_owned()));
            }
            if default.is_none() && known.is_none() {
                done.push_str(&rest[before.len()..rest.len() - behind.len()]);
                open.push((done, behind.to_owned()));
            }
        }
        values
    }

    /// Adds the command with each value of the variable that its program comes from.
    fn add_known(&mut self, words: &[Word], scope: Scope) {
        if scope.depth > MAX_DEPTH {
            return self.too_much();
        }
        let scope = Scope {
            depth: scope.depth + 1,
            ..scope
        };
        for value in self.values_of(&words[0]) {
            if value == words[0].text {
                continue;
            }
            let own = value.split_whitespace().enumerate().map(|(at, part)| Word {
                text: part.to_owned(),
                expands: at > 0 && part.contains('$'),
                has_output: part.contains("$()"),
                ..words[0].clone()
            });
            let command: Vec<Word> = own.chain(words[1..].iter().cloned()).collect();
            if !command.is_empty() {
                self.add(command, scope);
            }
        }
    }

    /// Adds a command and what it starts.
    fn add(&mut self, words: Vec<Word>, scope: Scope) {
        let words: Rc<[Word]> = words.into();
        let blocks = words.iter().enumerate().filter(|(_, word)| word.ends_block);
        // Where a command starts, and how many started one another to get there.
        let mut starts = vec![(0, 0)];
        starts.extend(blocks.map(|(at, _)| (at + 1, 0)));
        let mut seen = vec![false; words.len()];
        let mut first_unread = 0;
        // It may be the shell that reads the line.
        let is_first = self.commands.is_empty() && scope.depth == 0;
        let mut next = 0;
        while let Some(&(start, nesting)) = starts.get(next) {
            next += 1;
            if start >= words.len() || std::mem::replace(&mut seen[start], true) {
                continue;
            }
            let left = self.word_budget.checked_sub(words.len() - start);
            let Some(left) = left.filter(|_| nesting <= MAX_DEPTH) else {
                return self.too_much();
            };
            self.word_budget = left;
            let command = Command {
                words: words.clone(),
                start,
            };
            self.commands.push(command);
            let own = &words[start..];
            self.writes_hook |= !self.in_text && own.iter().any(names_hook);
            let risk = destructive_words(own).iter().map(|word| word.at).max();
            self.risk = self.risk.max(risk);
            // A value is not run in PowerShell unless something asks for it.
            let is_value = (scope.shell == Shell::Pwsh && nesting == 0)
                || own.get(1).is_some_and(|word| word.text == "=");
            // Most words of `if` and `for` are no commands.
            let is_guess = scope.shell == Shell::Cmd
                && nesting > 0
                && !words[start - 1].text.eq_ignore_ascii_case("do");
            let is_unknown = own[0].expands
                && !is_guess
                && !is_assignment(&own[0].text)
                && (program(&own[0].text).contains(['$', '{', '}', '%', '!'])
                    || holds_words(&own[0].text));
            let runs_output = (scope.is_fed && runs_input(own)) || runs_output(own);
            self.runs_output |= runs_output;
            // Text of any kind may start with a variable.
            let is_unknown_program = is_unknown && !is_value && !self.in_text;
            let is_variable = scope.shell == Shell::Cmd || own[0].text.contains('$');
            if is_unknown_program && is_variable {
                self.add_known(own, scope);
            }
            if (is_unknown_program && !is_variable) || runs_output {
                self.unclear();
            }
            if !self.in_text {
                self.keep_values(own);
            }
            let has_output = |words: &[Word]| words.iter().any(|word| word.has_output);
            if takes_options_from_words(own) && own.iter().any(|word| self.is_output(word)) {
                self.unclear();
            }
            self.outputs.extend(output_name(own));
            let started = started_by(own, scope.shell);
            let reader = program(&own[0].text);
            let script = match &started {
                Started::Script(script, _) => script,
                _ if reader == "eval" || is_sourcing(&reader) => own,
                _ => &[],
            };
            self.runs_download |= script.iter().any(|word| word.has_download);
            let is_outermost = is_first
                && matches!(started, Started::Script(..))
                && is_any_shell(&program(&own[0].text));
            self.may_run_text |= !self.in_text
                && (is_assignment(&own[0].text) || !matches!(started, Started::At(_)))
                && !is_outermost
                && !leaves_files_alone(own, self.writes_hook);
            if matches!(started, Started::Nothing | Started::Among(_)) && !handles_text(own) {
                for word in &words[first_unread.max(start + 1)..] {
                    if let Some(script) = possible_script(&word.text) {
                        self.guess(script, word.at, scope.depth + 1);
                    }
                }
                first_unread = words.len();
            }
            if !self.in_text || self.guesses {
                self.shown.extend(shown_text(own));
                self.writes_file |= own[0].text == "tee";
                self.feeds_program |= scope.is_fed
                    && matches!(started, Started::Nothing)
                    && !handles_text(own)
                    && !leaves_files_alone(own, false);
            }
            match started {
                Started::Nothing => {
                    let is_harmless = (is_unknown && is_value) || takes_output(own, scope.shell);
                    if has_output(own) && !is_harmless {
                        self.unclear();
                    }
                }
                Started::Unclear => self.unclear(),
                Started::At(places) | Started::Among(places) => {
                    let skipped = places.first().map_or(own.len(), |at| (*at).min(own.len()));
                    if has_output(&own[..skipped]) && !is_assignment(&own[0].text) {
                        self.unclear();
                    }
                    starts.extend(places.iter().map(|at| (start + at, nesting + 1)));
                }
                Started::Script(script, shell) => {
                    // A script that is part of a longer command cannot be told from it.
                    let at = script.last().map(|word| word.at);
                    let texts: Vec<&str> = script.iter().map(|word| word.text.as_str()).collect();
                    let text = texts.join(" ");
                    let is_variable = shell == Shell::Posix
                        && script.iter().all(|word| word.expands)
                        && !text.contains(char::is_whitespace)
                        && program(&text).starts_with('$');
                    if text.trim().is_empty() || is_variable || has_output(&script) {
                        self.unclear();
                    }
                    let compound = self.compound;
                    let scope = Scope {
                        shell,
                        at,
                        end: None,
                        is_fed: scope.is_fed,
                        depth: scope.depth + 1,
                    };
                    self.script(&text, scope);
                    self.compound = compound;
                }
            }
        }
    }
}

/// What a command reads from the text itself.
struct Input {
    source: Source,
    /// It is written in the language of the program that reads it.
    is_code: bool,
}

enum Source {
    /// `<<< text`
    Text(String),
    /// `<< end`
    Document {
        end: String,
        is_literal: bool,
        strips_tabs: bool,
    },
}

/// What the word behind a redirection is.
enum Target {
    File { is_output: bool },
    Text,
    Document { strips_tabs: bool },
}

/// The command that is being read.
struct Reader {
    scope: Scope,
    words: Vec<Word>,
    word: Option<Word>,
    target: Option<Target>,
    inputs: Vec<Input>,
    /// How many of the inputs belong to earlier commands of the line.
    known_inputs: usize,
    is_piped: bool,
    /// The command writes where git looks for programs.
    names_hook: bool,
    writes_file: bool,
    /// How many `{`, `if` or `while` are open that a pipe leads to.
    fed_groups: usize,
    /// How many `case` are open.
    cases: usize,
    /// How many blocks are open whose brackets are words of their own.
    open_blocks: usize,
}

impl Reader {
    fn new(scope: Scope) -> Self {
        Self {
            scope,
            words: Vec::new(),
            word: None,
            target: None,
            inputs: Vec::new(),
            known_inputs: 0,
            is_piped: false,
            names_hook: false,
            writes_file: false,
            fed_groups: 0,
            cases: 0,
            open_blocks: 0,
        }
    }

    fn is_fed(&self) -> bool {
        self.scope.is_fed || self.is_piped || self.fed_groups > 0
    }

    /// The scope of a part up to `end`.
    fn part(&self, end: char, is_fed: bool) -> Scope {
        Scope {
            at: self.scope.at.or(Some(0)),
            end: Some(end),
            is_fed,
            depth: self.scope.depth + 1,
            ..self.scope
        }
    }

    fn word(&mut self) -> &mut Word {
        let at = self.scope.at.unwrap_or(self.words.len());
        self.word.get_or_insert_with(|| Word {
            at,
            ..Word::default()
        })
    }

    fn push(&mut self, c: char) {
        self.word().text.push(c);
    }

    /// Notes that the output of a command stands here. Returns whether that of another one did.
    fn has_output(&mut self) -> bool {
        let word = self.word();
        word.expands = true;
        word.text.push_str("$()");
        std::mem::replace(&mut word.has_output, true)
    }

    /// Whether the word is a value, in which a brace opens no block.
    fn is_in_value(&self) -> bool {
        let word = self.word.as_ref();
        self.target.is_some() || word.is_some_and(|word| word.text.contains('='))
    }

    fn open_block(&mut self, c: char) {
        self.push(c);
        self.word().ends_block = true;
        self.end_word();
        self.open_blocks += 1;
    }

    fn close_block(&mut self, c: char) {
        self.end_word();
        self.push(c);
        self.end_word();
        self.open_blocks -= 1;
    }

    /// Whether the PowerShell command starts with a variable or a type.
    fn is_expression(&self) -> bool {
        let first = self.words.first().or(self.word.as_ref());
        first.is_some_and(|word| word.text.starts_with(['$', '[']))
    }

    fn end_word(&mut self) {
        let Some(word) = self.word.take() else {
            return;
        };
        match self.target.take() {
            None => self.words.push(word),
            Some(Target::File { is_output }) => {
                let is_stream =
                    word.text.starts_with("/dev/") || word.text.chars().all(|c| c.is_ascii_digit());
                self.writes_file |= is_output && !is_stream;
                self.is_piped |= word.text.starts_with("<()");
                self.names_hook |= names_hook(&word);
            }
            Some(Target::Text) => self.read_from(Source::Text(word.text)),
            Some(Target::Document { strips_tabs }) => self.read_from(Source::Document {
                end: word.text,
                is_literal: word.quoted,
                strips_tabs,
            }),
        }
    }

    fn read_from(&mut self, source: Source) {
        let is_code = false;
        self.inputs.push(Input { source, is_code });
    }

    /// Notes the groups that `words`, a whole command, open and close.
    fn follow_groups(&mut self, words: &[Word]) {
        for word in words {
            let is_fed = self.is_piped || self.fed_groups > 0;
            match word.text.as_str() {
                "{" | "if" | "while" | "until" | "for" | "select" => {
                    self.fed_groups += usize::from(is_fed);
                }
                "case" => {
                    self.fed_groups += usize::from(is_fed);
                    self.cases += 1;
                }
                "}" | "fi" | "done" => self.fed_groups = self.fed_groups.saturating_sub(1),
                "esac" => {
                    self.fed_groups = self.fed_groups.saturating_sub(1);
                    self.cases = self.cases.saturating_sub(1);
                }
                "!" | "then" | "else" | "elif" | "do" => {}
                _ => return,
            }
        }
    }
}

struct Prefix(Vec<Word>);

impl Prefix {
    /// A rule may have a Windows path without quotes.
    fn new(prefix: &str) -> Self {
        let line = CommandLine::new(&prefix.replace('\\', "/"));
        Self(
            line.commands
                .first()
                .map_or(Vec::new(), |command| command.words().to_vec()),
        )
    }

    fn begins(&self, command: &[Word], same: fn(&str, &str) -> bool) -> bool {
        let Some((first, rest)) = self.0.split_first() else {
            return false;
        };
        command.len() >= self.0.len()
            && program(&first.text) == program(&command[0].text)
            && rest
                .iter()
                .zip(&command[1..])
                .all(|(own, other)| same(&own.text, &other.text.replace('\\', "/")))
    }
}

fn skip_line(chars: &[char], i: &mut usize) {
    while chars.get(*i).is_some_and(|c| *c != '\n') {
        *i += 1;
    }
}

/// Whether `}` follows before the word ends.
fn is_closed_word(rest: &[char]) -> bool {
    let mut rest = rest.iter().take(MAX_BRACES);
    let end = rest.find(|c| **c == '}' || c.is_whitespace());
    end == Some(&'}')
}

/// Whether the `{` in front of `rest` starts something like `{a,b}` or `{1..9}`.
fn is_brace_expansion(rest: &[char]) -> bool {
    let mut start = rest.iter().take(MAX_BRACES);
    let length = start.position(|c| *c == '}' || c.is_whitespace());
    length.is_some_and(|length| {
        let inside = &rest[..length];
        rest[length] == '}' && (inside.contains(&',') || inside.windows(2).any(|c| c == ['.', '.']))
    })
}

/// The name of a program without its directory.
fn program(word: &str) -> String {
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
    let name = name.trim_start_matches('@').to_ascii_lowercase();
    name.strip_suffix(".exe").map(str::to_owned).unwrap_or(name)
}

/// The name of a program without a version: `python3.12` is `python`.
fn unversioned(name: &str) -> &str {
    name.trim_end_matches(|c: char| c == '.' || c.is_ascii_digit())
}

fn is_shell(name: &str) -> bool {
    matches!(
        name,
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "ash" | "fish"
    )
}

fn is_any_shell(name: &str) -> bool {
    is_shell(name) || matches!(name, "pwsh" | "powershell" | "cmd")
}

/// Whether the command runs what a pipe brings.
fn runs_input(words: &[Word]) -> bool {
    let name = program(&words[0].text);
    let args = &words[1..];
    match unversioned(&name) {
        "python" => matches!(python_code(args), PythonCode::Input),
        "node" | "nodejs" | "php" | "lua" => args.iter().all(|arg| arg.text.starts_with('-')),
        "perl" => !is_plain_perl(args),
        "pwsh" | "powershell" | "cmd" | "ruby" => true,
        // The commands of `sh -c` get it instead.
        _ if is_shell(&name) => matches!(shell_script(args), Started::Nothing),
        _ => is_sourcing(&name),
    }
}

/// Whether the word contains something like `${x:-rm -rf y}`, which becomes several words.
fn holds_words(word: &str) -> bool {
    let inside = word
        .split_once("${")
        .and_then(|(_, rest)| rest.rsplit_once('}'));
    inside.is_some_and(|(inside, _)| inside.contains(char::is_whitespace))
}

/// The variable that gets the output of a command: `X=$(ls)` or `for X in $(ls)`.
fn output_name(words: &[Word]) -> Option<String> {
    let first = &words[0].text;
    let name = match first.split_once('=') {
        Some((name, _)) if words[0].has_output && is_assignment(first) => name,
        None if first == "for" && words.iter().any(|word| word.has_output) => &words.get(1)?.text,
        _ => return None,
    };
    Some(name.trim_end_matches('+').to_owned())
}

/// Whether what a word of the command turns out to be decides if it destroys something.
fn takes_options_from_words(words: &[Word]) -> bool {
    match program(&words[0].text).as_str() {
        "rm" => true,
        "git" => words.get(1).is_some_and(|word| word.text == "push"),
        _ => false,
    }
}

/// Whether the command runs what another one prints for it: `bash <(curl x)`.
fn runs_output(words: &[Word]) -> bool {
    let name = program(&words[0].text);
    let is_interpreter = matches!(
        unversioned(&name),
        "python" | "node" | "nodejs" | "php" | "lua" | "perl" | "ruby"
    );
    let mut args = words[1..].iter();
    (is_interpreter || is_shell(&name) || is_sourcing(&name))
        && args
            .find(|arg| !arg.text.starts_with(['-', '+']))
            .is_some_and(|script| script.text.starts_with("<()"))
}

/// Whether the command fetches what it prints.
fn downloads(command: &Command) -> bool {
    let name = command.words().first().map(|word| program(&word.text));
    matches!(name.as_deref(), Some("curl" | "wget"))
}

fn is_sourcing(name: &str) -> bool {
    matches!(name, "." | "source")
}

/// Whether what the commands read is code that no shell can run.
fn read_own_language(commands: &[Command]) -> bool {
    let is = |names: fn(&str) -> bool| {
        let mut words = commands.iter().map(Command::words);
        words.any(|words| names(&program(&words[0].text)))
    };
    is(|name| matches!(unversioned(name), "python" | "node" | "nodejs")) && !is(is_shell)
}

/// Whether the word names a place where git looks for programs.
fn names_hook(word: &Word) -> bool {
    let text = word.text.to_ascii_lowercase();
    let hooks = [
        "applypatch-msg",
        "pre-applypatch",
        "post-applypatch",
        "pre-commit",
        "pre-merge-commit",
        "prepare-commit-msg",
        "commit-msg",
        "post-commit",
        "pre-push",
        "post-index-change",
        "reference-transaction",
    ];
    let is_hook = |path: &str| {
        hooks
            .iter()
            .any(|hook| path.ends_with(&format!("hooks/{hook}")))
    };
    text.contains("core.hookspath")
        || is_hook(&text.replace('\\', "/"))
        || text.split(['/', '\\']).any(|part| match part {
            ".git" | ".husky" | ".githooks" => true,
            // `$(git rev-parse --git-dir)/hooks`
            "hooks" => word.expands,
            _ => false,
        })
}

/// Whether the program only shows, searches, changes or stores the text it gets.
fn handles_text(words: &[Word]) -> bool {
    let name = program(&words[0].text);
    name.starts_with("write-")
        || matches!(
            name.as_str(),
            "echo"
                | "printf"
                | "grep"
                | "egrep"
                | "rg"
                | "ag"
                | "sed"
                | "awk"
                | "jq"
                | "sort"
                | "uniq"
                | "tr"
                | "cut"
                | "base64"
                | "less"
                | "read"
                | "git"
                | "gh"
                | "glab"
                | "test"
                | "["
                | "[["
                | "for"
                | "case"
        )
}

/// The part of an argument that may be a script: `cd a && ls` in `--command='cd a && ls'`.
fn possible_script(word: &str) -> Option<&str> {
    let has_space = |text: &str| text.contains(char::is_whitespace);
    let has_operator = word.contains([';', '|', '\n']) || word.contains("&&");
    let value = word.split_once('=').filter(|(name, _)| !has_space(name));
    let script = value.map_or(word, |(_, value)| value);
    (has_operator && has_space(script)).then_some(script)
}

/// What `echo` or `printf` prints, line breaks written as `\n` included.
fn shown_text(words: &[Word]) -> Vec<(String, usize)> {
    let args = &words[1..];
    let Some(last) = args.last() else {
        return Vec::new();
    };
    // The shell has filled in the variables before.
    let texts = args.iter().map(|word| {
        let text = word.text.replace("\\n", "\n");
        if word.expands {
            text.replace('$', "_")
        } else {
            text
        }
    });
    match program(&words[0].text).as_str() {
        "echo" => {
            let texts =
                texts.skip_while(|text| matches!(text.as_str(), "-e" | "-n" | "-en" | "-ne"));
            vec![(texts.collect::<Vec<_>>().join(" "), last.at)]
        }
        "printf" => texts.map(|text| (text, last.at)).collect(),
        _ => Vec::new(),
    }
}

/// Whether the command cannot run a file that was just written. Whatever is missing here counts as
/// able to.
fn leaves_files_alone(words: &[Word], writes_hook: bool) -> bool {
    let argument = |at: usize| words.get(at).map_or("", |word| word.text.as_str());
    match argument(0) {
        "cat" | "tee" | "echo" | "printf" | "mkdir" | "touch" | "chmod" | "cp" | "mv" | "rm"
        | "cd" | "pwd" | "ls" | "grep" | "head" | "tail" | "wc" | "diff" | "true" | "false"
        | "test" | "[" | "[[" | "for" | "case" | "esac" | "fi" | "done" | "set" | "exit" | "()" => {
            true
        }
        "git" => {
            !writes_hook
                && matches!(
                    argument(1),
                    "add" | "apply" | "status" | "diff" | "log" | "show" | "commit" | "push"
                )
        }
        "gh" => matches!(argument(1), "pr" | "issue") && argument(2) == "create",
        _ => false,
    }
}

/// Whether the command prints a number, a path or the name of a commit, never an option.
fn prints_plain_word(words: &[Word]) -> bool {
    let argument = |at: usize| words.get(at).map_or("", |word| word.text.as_str());
    match argument(0) {
        "nproc" | "pwd" => words.len() == 1,
        "mktemp" => true,
        "git" => match argument(1) {
            "merge-base" => true,
            "branch" => argument(2) == "--show-current",
            // It repeats what it does not know.
            "rev-parse" => words[2..].iter().all(|word| {
                let text = word.text.as_str();
                text.starts_with("HEAD")
                    || matches!(text, "--short" | "--abbrev-ref" | "--show-toplevel")
            }),
            _ => false,
        },
        _ => false,
    }
}

/// Whether any arguments are harmless to the command, so that the output of another one may stand
/// for them.
fn takes_output(words: &[Word], shell: Shell) -> bool {
    let name = program(&words[0].text);
    match name.as_str() {
        "cd" | "pushd" | "echo" | "printf" | "cat" | "ls" | "mkdir" | "test" | "[" | "[["
        | "export" | "local" | "readonly" | "for" | "case" | "basename" | "dirname" | "wc"
        | "head" | "tail" | "grep" | "file" | "stat" => true,
        "git" => words.get(1).is_some_and(|word| word.text == "commit"),
        "gh" => {
            let is = |at: usize, name: &str| words.get(at).is_some_and(|word| word.text == name);
            (is(1, "pr") || is(1, "issue")) && is(2, "create")
        }
        // A value does not become a switch.
        _ => {
            shell == Shell::Pwsh
                && (name.contains('-')
                    || matches!(
                        name.as_str(),
                        "rm" | "ri"
                            | "rd"
                            | "del"
                            | "if"
                            | "elseif"
                            | "foreach"
                            | "while"
                            | "switch"
                            | "until"
                            | "function"
                            | "catch"
                            | "param"
                            | "return"
                    ))
        }
    }
}

enum Started {
    Nothing,
    Unclear,
    /// Commands at these places, which it only wraps.
    At(Vec<usize>),
    /// The same, but it is a program that nobody knows here.
    Among(Vec<usize>),
    /// Text that a shell reads.
    Script(Vec<Word>, Shell),
}

/// What a command makes out of its arguments.
fn started_by(words: &[Word], shell: Shell) -> Started {
    let (name, args) = (program(&words[0].text), &words[1..]);
    let after = |skipped: usize| Started::At(vec![skipped + 1]);
    if is_assignment(&words[0].text) {
        let names = words.iter().take_while(|word| is_assignment(&word.text));
        return Started::At(vec![names.count()]);
    }
    if is_shell(&name) {
        return shell_script(args);
    }
    match name.as_str() {
        // An assignment of PowerShell.
        name if name.starts_with('$') && args.first().is_some_and(|arg| arg.text == "=") => {
            after(1)
        }
        "if" | "for" | "else" if shell == Shell::Cmd => Started::At((1..words.len()).collect()),
        "call" | "start" => Started::At((1..words.len()).collect()),
        "." if shell == Shell::Pwsh => after(0),
        // What stands in their brackets is read on its own.
        "if" | "while" | "until" | "function" if shell == Shell::Pwsh => Started::Nothing,
        "!" | "{" | "}" | "if" | "then" | "else" | "elif" | "while" | "until" | "do" => after(0),
        "function" => after(1),
        "command"
            if args
                .first()
                .is_some_and(|arg| has_letter(&arg.text, "vV", "")) =>
        {
            Started::Nothing
        }
        "ssh" => {
            // Options may stand on both sides of the host.
            let skip = |at: usize| {
                let rest = args.get(at..).unwrap_or_default();
                at + options(rest, "BbcDEeFIiJLlmOoPpQRSWw", &[])
            };
            script_of(args.get(skip(skip(0) + 1)..).unwrap_or_default())
        }
        "adb" => {
            let at = options(args, "sHPLt", &[]);
            match args.get(at) {
                Some(sub) if sub.text == "shell" => {
                    let args = &args[at + 1..];
                    script_of(&args[options(args, "e", &[])..])
                }
                _ => Started::Nothing,
            }
        }
        "wsl" => {
            let valued = ["--distribution", "--user", "--cd", "--shell-type"];
            script_of(&args[options(args, "du", &valued)..])
        }
        "caffeinate" => after(options(args, "tw", &[])),
        "npx" => {
            let own = &args[..options(args, "pcw", &["--package", "--call", "--workspace"])];
            option_script(own, "--call").unwrap_or_else(|| shells_among(args))
        }
        "npm"
            if args
                .first()
                .is_some_and(|sub| matches!(sub.text.as_str(), "exec" | "x")) =>
        {
            let valued = ["--package", "--call", "--workspace"];
            let own = &args[1..][..options(&args[1..], "pcw", &valued)];
            option_script(own, "--call").unwrap_or_else(|| shells_among(args))
        }
        "vagrant" | "script" => {
            option_script(args, "--command").unwrap_or_else(|| shells_among(args))
        }
        "nix-shell" => option_script(args, "--run")
            .or_else(|| option_script(args, "--command"))
            .unwrap_or_else(|| shells_among(args)),
        "coproc" | "builtin" | "busybox" | "toybox" => after(0),
        "ionice" => after(options(args, "cnpPu", &["--class", "--classdata"])),
        "strace" => after(options(args, "aeEIoOpPsSuUXb", &["--output", "--trace"])),
        "flock" => lock_command(args),
        "watch" => {
            let skipped = options(args, "nq", &["--interval", "--equexit"]);
            script_of(&args[skipped..])
        }
        "trap" => {
            let skipped = usize::from(args.first().is_some_and(|arg| arg.text == "--"));
            let action = args[skipped..].iter().take(1);
            script_of(
                &action
                    .filter(|word| word.text != "-")
                    .cloned()
                    .collect::<Vec<_>>(),
            )
        }
        "git" => script_of(&git_scripts(args)),
        "command" | "nohup" | "setsid" => after(options(args, "", &[])),
        "exec" => after(options(args, "a", &[])),
        "time" => after(options(args, "fo", &["--format", "--output"])),
        "nice" => after(options(args, "n", &["--adjustment"])),
        "stdbuf" => after(options(args, "ioe", &["--input", "--output", "--error"])),
        "timeout" => after(options(args, "ks", &["--kill-after", "--signal"]) + 1),
        "sudo" | "doas" => {
            let valued = ["--user", "--group", "--chdir", "--host", "--prompt"];
            after(options(args, "ughpCDRTUrta", &valued))
        }
        "xargs" => {
            let valued = ["--max-args", "--max-procs", "--delimiter", "--arg-file"];
            after(options(args, "InPLsdaE", &valued))
        }
        "env" => environment_command(args),
        "find" => {
            let runs = |arg: &Word| arg.text.starts_with("-exec") || arg.text.starts_with("-ok");
            let places = (0..args.len()).filter(|at| runs(&args[*at]));
            let places: Vec<usize> = places.map(|at| at + 2).collect();
            if places.is_empty() {
                Started::Nothing
            } else {
                Started::At(places)
            }
        }
        "eval" if args.iter().any(|arg| arg.expands) => Started::Unclear,
        "eval" => {
            let skipped = usize::from(args.first().is_some_and(|arg| arg.text == "--"));
            script_of(&args[skipped..])
        }
        "cmd" => cmd_script(args),
        "pwsh" | "powershell" => powershell_script(args),
        _ if handles_text(words) => Started::Nothing,
        _ => entrypoint_script(args).unwrap_or_else(|| shells_among(args)),
    }
}

/// The shells that an unknown program starts with a script: `docker exec app sh -c 'ls'`.
fn shells_among(args: &[Word]) -> Started {
    let is_start = |at: &usize| {
        let rest = &args[at + 1..];
        let option = rest.first().map_or("", |word| word.text.as_str());
        if !option.starts_with(['-', '+', '/']) {
            return false;
        }
        let name = program(&args[*at].text);
        if is_shell(&name) {
            option.starts_with(['-', '+']) && !matches!(shell_script(rest), Started::Nothing)
        } else {
            is_any_shell(&name) && option.starts_with(['-', '/'])
        }
    };
    let places: Vec<usize> = (0..args.len()).filter(is_start).map(|at| at + 1).collect();
    if places.is_empty() {
        Started::Nothing
    } else {
        Started::Among(places)
    }
}

/// The script of `docker run --entrypoint sh image -c 'ls'`.
fn entrypoint_script(args: &[Word]) -> Option<Started> {
    let at = args
        .iter()
        .position(|arg| arg.text.starts_with("--entrypoint"))?;
    let (shell, rest) = match args[at].text.split_once('=') {
        Some((_, shell)) => (shell, &args[at + 1..]),
        None => (args.get(at + 1)?.text.as_str(), &args[at + 2..]),
    };
    is_shell(&program(shell)).then(|| option_script(rest, "--command"))?
}

/// The script behind `-c` or the option `full`.
fn option_script(args: &[Word], full: &str) -> Option<Started> {
    args.iter().enumerate().find_map(|(at, arg)| {
        let next = args.get(at + 1..=at + 1).unwrap_or_default();
        let value = |text: &str| {
            let text = text.to_owned();
            script_of(&[Word {
                text,
                ..arg.clone()
            }])
        };
        if let Some((letters, takes_next)) = letters(&arg.text, "c")
            && letters.ends_with('c')
        {
            return Some(if takes_next {
                script_of(next)
            } else {
                value(&arg.text[letters.len() + 1..])
            });
        }
        if !is_long(&arg.text, full) {
            return None;
        }
        let own = arg.text.split_once('=');
        Some(own.map_or_else(|| script_of(next), |(_, text)| value(text)))
    })
}

/// The words as a script, if there are any.
fn script_of(words: &[Word]) -> Started {
    if words.iter().all(|word| word.text.trim().is_empty()) {
        return Started::Nothing;
    }
    Started::Script(words.to_vec(), Shell::Posix)
}

/// `flock file command` or `flock file -c 'script'`.
fn lock_command(args: &[Word]) -> Started {
    let valued = ["--timeout", "--wait", "--conflict-exit-code"];
    let at = options(args, "wE", &valued) + 1;
    match args.get(at) {
        Some(word) if matches!(word.text.as_str(), "-c" | "--command") => {
            script_of(&args[at + 1..])
        }
        _ => Started::At(vec![at + 1]),
    }
}

/// What git runs besides itself: aliases that the line defines and the commands of
/// `submodule foreach`, `rebase -x` and `bisect run`, one after another.
fn git_scripts(args: &[Word]) -> Vec<Word> {
    let mut scripts = Vec::new();
    let mut add = |word: &Word, text: &str| {
        let text = format!("{text};");
        scripts.push(Word {
            text,
            ..word.clone()
        });
    };
    let (own, args) = args.split_at(options(args, "cC", &GIT_VALUED));
    for word in own {
        let setting = word.text.strip_prefix("-c").unwrap_or(&word.text);
        if let Some((name, value)) = setting.split_once('=')
            && name.to_ascii_lowercase().starts_with("alias.")
        {
            match value.strip_prefix('!') {
                Some(command) => add(word, command),
                None => add(word, &format!("git {value}")),
            }
        }
    }
    let Some((sub, args)) = args.split_first() else {
        return scripts;
    };
    let command = |name: &str| {
        let at = args.iter().position(|arg| arg.text == name);
        at.map_or(&[][..], |at| {
            let args = &args[at + 1..];
            &args[options(args, "", &[])..]
        })
    };
    match sub.text.as_str() {
        "submodule" => scripts.extend_from_slice(command("foreach")),
        "bisect" => scripts.extend_from_slice(command("run")),
        "rebase" => {
            for (at, arg) in args.iter().enumerate() {
                let next = args.get(at + 1);
                if let Some((letters, takes_next)) = letters(&arg.text, "xsXC")
                    && letters.ends_with('x')
                {
                    match next.filter(|_| takes_next) {
                        Some(next) => add(next, &next.text),
                        None => add(arg, &arg.text[letters.len() + 1..]),
                    }
                } else if is_long(&arg.text, "--exec") {
                    match arg.text.split_once('=') {
                        Some((_, script)) => add(arg, script),
                        None => next.into_iter().for_each(|next| add(next, &next.text)),
                    }
                }
            }
        }
        _ => {}
    }
    scripts
}

fn environment_command(args: &[Word]) -> Started {
    let mut count = 0;
    // `-` alone clears the environment.
    while args.get(count).is_some_and(|arg| arg.text.starts_with('-')) {
        let rest = &args[count..];
        let is_split =
            |arg: &Word| has_letter(&arg.text, "S", "uCa") || is_long(&arg.text, "--split-string");
        let skipped = options(rest, "uCaS", &["--unset", "--chdir", "--argv0"]);
        if rest[..skipped].iter().any(is_split) {
            return Started::Unclear;
        }
        count += skipped.max(1);
    }
    let variables = args[count..]
        .iter()
        .take_while(|arg| arg.text.contains('='));
    Started::At(vec![count + 1, count + variables.count() + 1])
}

/// The script of `cmd /c`, with switches such as `/d/c` or `/cdir`.
fn cmd_script(args: &[Word]) -> Started {
    let start = |arg: &Word| {
        let text = arg.text.to_ascii_lowercase();
        let start = ["/c", "/k", "/r"]
            .iter()
            .filter_map(|full| text.find(full))
            .min();
        start.filter(|_| text.starts_with('/'))
    };
    let found = args
        .iter()
        .enumerate()
        .find_map(|(at, arg)| Some((at, start(arg)?)));
    found.map_or(Started::Nothing, |(at, start)| {
        let mut script = args[at..].to_vec();
        script[0].text = script[0].text[start + 2..]
            .trim_start_matches(':')
            .to_owned();
        Started::Script(script, Shell::Cmd)
    })
}

/// The name of an option of PowerShell itself, which takes `-c`, `--c` and `/c`.
fn powershell_option(word: &str) -> Option<String> {
    let name = word
        .strip_prefix("--")
        .or_else(|| word.strip_prefix(['-', '/']))?;
    let is_name = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphabetic());
    is_name.then(|| name.to_ascii_lowercase())
}

/// The script of PowerShell, which needs no option in front of it.
fn powershell_script(args: &[Word]) -> Started {
    let mut at = 0;
    while let Some(arg) = args.get(at) {
        let Some(option) = powershell_option(&arg.text) else {
            break;
        };
        at += 1;
        let is = |full: &str, least: usize| option.len() >= least && full.starts_with(&option);
        if is("command", 1) || is("commandwithargs", 8) || option == "cwa" {
            break;
        }
        if is("file", 1) {
            return Started::Nothing;
        }
        let valued = [
            ("executionpolicy", 2),
            ("inputformat", 3),
            ("outputformat", 1),
            ("windowstyle", 1),
            ("workingdirectory", 2),
            ("version", 1),
            ("configurationname", 3),
            ("configurationfile", 3),
            ("custompipename", 2),
            ("settingsfile", 3),
            ("psconsolefile", 1),
        ];
        at += usize::from(
            valued.iter().any(|(full, least)| is(full, *least))
                || matches!(option.as_str(), "ep" | "if" | "of" | "wd"),
        );
    }
    match args.get(at..) {
        None | Some([]) => Started::Nothing,
        Some(script) => Started::Script(script.to_vec(), Shell::Pwsh),
    }
}

/// The script of `sh -c`, which follows all options: `bash -ce -o pipefail -- 'ls'`.
fn shell_script(args: &[Word]) -> Started {
    let mut inline = false;
    let mut words = args.iter();
    let mut script = None;
    while let Some(word) = words.next() {
        let text = word.text.as_str();
        if matches!(text, "-" | "--") {
            script = words.next();
            break;
        }
        if let Some(long) = text.strip_prefix("--") {
            inline |= long == "command";
            if matches!(long, "rcfile" | "init-file") {
                words.next();
            }
        } else if text.len() > 1 && text.starts_with(['-', '+']) {
            if text.contains(char::is_whitespace) {
                let mut word = word.clone();
                word.text = text.split_once('c').unwrap_or_default().1.to_owned();
                return Started::Script(vec![word], Shell::Posix);
            }
            inline |= has_letter(text, "c", "");
            if text.contains(['o', 'O']) {
                words.next();
            }
        } else {
            script = Some(word);
            break;
        }
    }
    match (inline, script) {
        (false, _) => Started::Nothing,
        (true, Some(script)) => {
            let mut script = script.clone();
            // `$1` or `$@` in it stand for the words behind it.
            script.has_output |= script.text.contains('$') && words.next().is_some();
            Started::Script(vec![script], Shell::Posix)
        }
        (true, None) => Started::Unclear,
    }
}

/// `A=1`, `A+=1` or `A[0]=1`.
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        let name = name.strip_suffix('+').unwrap_or(name);
        let name = name.split_once('[').map_or(name, |(name, _)| name);
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// The letters of `-abc` up to the first of `valued`, whose value follows, and whether that value
/// is the next word.
fn letters<'a>(word: &'a str, valued: &str) -> Option<(&'a str, bool)> {
    let letters = word.strip_prefix('-')?;
    if letters.is_empty() || letters.starts_with('-') {
        return None;
    }
    Some(match letters.find(|c| valued.contains(c)) {
        Some(at) => (&letters[..=at], at + 1 == letters.len()),
        None => (letters, false),
    })
}

/// Whether `word` is a group of short options with one of `wanted`.
fn has_letter(word: &str, wanted: &str, valued: &str) -> bool {
    letters(word, valued).is_some_and(|(letters, _)| letters.contains(|c| wanted.contains(c)))
}

/// Whether `word` is the option `full`, which may be cut short and have a value behind `=` or `:`.
/// A start that several options share is an error of the program, so it does not matter here.
fn is_long(word: &str, full: &str) -> bool {
    let name = word.split_once(['=', ':']).map_or(word, |(name, _)| name);
    let dashes = full.len() - full.trim_start_matches('-').len();
    name.len() > dashes && full.starts_with(name)
}

/// Whether `word` has the Windows switch `letter`, as in `/s` or `/s/q`.
fn has_switch(word: &str, letter: char) -> bool {
    word.strip_prefix('/').is_some_and(|switches| {
        let mut switches = switches.split('/').map(str::to_ascii_lowercase);
        switches.any(|switch| switch.starts_with(letter) && switch.len() == 1)
    })
}

/// How many words the options in front of the operands take.
fn options(args: &[Word], valued: &str, valued_long: &[&str]) -> usize {
    let mut count = 0;
    while let Some(word) = args.get(count).map(|word| word.text.as_str()) {
        if !word.starts_with('-') || word == "-" {
            break;
        }
        count += 1;
        if word == "--" {
            break;
        }
        let takes_next = letters(word, valued).is_some_and(|(_, takes_next)| takes_next)
            || (!word.contains('=') && valued_long.iter().any(|full| is_long(word, full)));
        count += usize::from(takes_next);
    }
    count.min(args.len())
}

/// The words that make this command, apart from what it starts, one that a person has to allow.
fn destructive_words(words: &[Word]) -> Vec<&Word> {
    let (first, args) = (&words[0], &words[1..]);
    let name = program(&first.text);
    let any = |is: &dyn Fn(&str) -> bool| -> Vec<&Word> {
        args.iter().filter(|arg| is(&arg.text)).collect()
    };
    let any_lower =
        |is: &dyn Fn(&str) -> bool| -> Vec<&Word> { any(&|arg| is(&arg.to_ascii_lowercase())) };

    // PowerShell runs the text it is given.
    let is_iex = |word: &str| matches!(word, "iex" | "invoke-expression");
    if is_iex(&name) {
        return vec![first];
    }
    let iex = any_lower(&is_iex);
    if !iex.is_empty() {
        return iex;
    }
    match unversioned(&name) {
        "sudo" | "doas" | "shutdown" | "reboot" | "halt" | "poweroff" | "fdisk" | "parted"
        | "diskpart" | "format" | "mkfs" | "chmod" | "chown" | "truncate" | "xargs" => vec![first],
        name if name.starts_with("mkfs.") => vec![first],
        // It takes a command as text, but where depends on the system.
        "su" => words.last().into_iter().collect(),
        // Both replace every job.
        "crontab" => any(&|arg| arg == "-" || has_letter(arg, "r", "u")),
        "dd" => any(&|arg| {
            arg.starts_with("if=") || arg.starts_with("of=/dev/") || arg.starts_with(r"of=\\.\")
        }),
        "rm" => {
            let recursive = any(&|arg| is_long(arg, "--recursive") || has_letter(arg, "rR", ""));
            let force = any(&|arg| is_long(arg, "--force") || has_letter(arg, "fF", ""));
            // PowerShell deletes hidden and read-only files with it.
            let windows = any_lower(&|arg| arg != "-f" && is_long(arg, "-force"));
            let everything = any_lower(&is_everything);
            if !recursive.is_empty() {
                recursive
            } else if !windows.is_empty() {
                windows
            } else if !force.is_empty() {
                everything
            } else {
                Vec::new()
            }
        }
        "del" | "erase" | "rd" | "rmdir" | "remove-item" | "ri" => {
            let powershell = any_lower(&|arg| {
                is_long(arg, "-recurse") || (arg != "-f" && is_long(arg, "-force"))
            });
            if !powershell.is_empty() {
                return powershell;
            }
            let recursive = any(&|arg| has_switch(arg, 's'));
            let quiet = any(&|arg| has_switch(arg, 'q'));
            let force = any(&|arg| has_switch(arg, 'f'));
            match name.as_str() {
                "del" | "erase" if quiet.is_empty() && force.is_empty() => Vec::new(),
                "rd" | "rmdir" if recursive.is_empty() => quiet,
                _ => recursive,
            }
        }
        "python" | "py" => match python_code(args) {
            PythonCode::Argument(word) => vec![word],
            PythonCode::Input | PythonCode::File => Vec::new(),
        },
        "node" | "nodejs" | "bun" => inline_code(args, |arg| {
            let long = arg.split_once('=').map_or(arg, |(name, _)| name);
            matches!(long, "--eval" | "--print") || has_letter(arg, "ep", "rC")
        }),
        "deno" => {
            let sub = args.iter().find(|arg| !arg.text.starts_with('-'));
            sub.filter(|sub| sub.text == "eval").into_iter().collect()
        }
        "perl" => perl_code(args),
        "ruby" => inline_code(args, |arg| has_letter(arg, "eE", "IrCFKx")),
        "php" => inline_code(args, |arg| {
            arg == "--run" || has_letter(arg, "rBRE", "cdzS")
        }),
        "find" => any(&|arg| matches!(arg, "-exec" | "-execdir" | "-ok" | "-okdir" | "-delete")),
        "pwsh" | "powershell" => any(&|arg| {
            powershell_option(arg)
                .is_some_and(|option| option == "ec" || "encodedcommand".starts_with(&option))
        }),
        "git" => destructive_git_words(args),
        _ => Vec::new(),
    }
}

/// Whether nothing is left if `rm` deletes the path.
fn is_everything(path: &str) -> bool {
    let path = path.trim_start_matches("./").trim_end_matches('/');
    matches!(path, "" | "." | "*" | "/*" | "~" | "~/*")
        || matches!(path, "$home" | "${home}" | "$home/*" | "${home}/*")
        || path == "$()/*"
}

/// The options for which `is_code` holds and which belong to the interpreter itself. What follows
/// its script belongs to that; the word behind an option may be its value.
fn inline_code(args: &[Word], is_code: impl Fn(&str) -> bool) -> Vec<&Word> {
    let is_option = |at: usize| args[at].text.starts_with('-');
    let script = (0..args.len()).find(|at| !is_option(*at) && (*at == 0 || !is_option(at - 1)));
    let own = &args[..script.unwrap_or(args.len())];
    own.iter().filter(|arg| is_code(&arg.text)).collect()
}

fn perl_code(args: &[Word]) -> Vec<&Word> {
    if is_plain_perl(args) {
        return Vec::new();
    }
    let has = |wanted| {
        let options = inline_code(args, |arg| has_letter(arg, wanted, "eEiImMxFDCV"));
        !options.is_empty()
    };
    // A filter like `perl -ne` leaves its files alone, as far as anyone can tell.
    let is_filter = has("pn") && !has("i");
    inline_code(args, |arg| {
        arg.starts_with("-e")
            || arg.starts_with("-E")
            || (!is_filter && has_letter(arg, "eE", "ImMxFDCV"))
    })
}

/// Whether all that `perl` gets is code that only edits text, and files.
fn is_plain_perl(args: &[Word]) -> bool {
    let mut has_code = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let is_plain = match letters(&arg.text, "eEi") {
            Some((letters, _)) if letters.contains(|c| !"0123456789pnlaweEi".contains(c)) => false,
            Some((letters, takes_next)) if letters.ends_with(['e', 'E']) => {
                has_code = true;
                let code = args.next().filter(|code| takes_next && !code.expands);
                code.is_some_and(|code| only_edits_text(&code.text))
            }
            Some(_) => true,
            // Perl runs a file name with `|` as a command.
            None => !arg.text.starts_with('-') && !arg.text.contains('|'),
        };
        if !is_plain {
            return false;
        }
    }
    has_code
}

/// Whether Perl code is nothing but `s/a/b/g`, `tr/a/b/`, `print` and `print if /a/`, without
/// anything that may hold more code.
fn only_edits_text(code: &str) -> bool {
    let mut rest = code.trim();
    while !rest.is_empty() {
        let start = rest.find(|c: char| !c.is_ascii_alphabetic() && c != ' ');
        let (name, text) = rest.split_at(start.unwrap_or(rest.len()));
        let parts = match name {
            "s" | "tr" | "y" => 2,
            "print if " => 1,
            "print" => 0,
            _ => return false,
        };
        rest = text;
        if parts > 0 {
            let mark = text.chars().next().filter(|c| "/|!#%:~,".contains(*c));
            let mut pieces = text.splitn(parts + 2, |c| Some(c) == mark).skip(1);
            // `$` is the end of a line only at the end.
            let is_text = |part: &str| {
                !part.ends_with('\\')
                    && !part.contains(['(', '@', '`', '\''])
                    && !part.strip_suffix('$').unwrap_or(part).contains('$')
            };
            if !pieces.by_ref().take(parts).all(is_text) {
                return false;
            }
            let Some(behind) = pieces.next() else {
                return false;
            };
            rest = behind.trim_start_matches(|c| "gimsxr".contains(c));
        }
        rest = rest.trim_start();
        if !rest.is_empty() && !rest.starts_with(';') {
            return false;
        }
        rest = rest.trim_start_matches(';').trim_start();
    }
    true
}

enum PythonCode<'a> {
    Argument(&'a Word),
    Input,
    File,
}

/// Where Python takes its code from. What follows a script or `-m` belongs to that.
fn python_code(args: &[Word]) -> PythonCode<'_> {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg.text.starts_with("--") {
            continue;
        }
        match letters(&arg.text, "cmWX") {
            None if arg.text == "-" => return PythonCode::Input,
            None => return PythonCode::File,
            Some((letters, _)) if letters.ends_with('c') => return PythonCode::Argument(arg),
            Some((letters, _)) if letters.ends_with('m') => return PythonCode::File,
            Some((_, true)) => {
                args.next();
            }
            Some(_) => {}
        }
    }
    PythonCode::Input
}

fn destructive_git_words(args: &[Word]) -> Vec<&Word> {
    let Some((sub, args)) = args[options(args, "cC", &GIT_VALUED)..].split_first() else {
        return Vec::new();
    };
    let any = |is: &dyn Fn(&str) -> bool| -> Vec<&Word> {
        args.iter().filter(|arg| is(&arg.text)).collect()
    };
    let is_force = |arg: &str| is_long(arg, "--force") || arg.starts_with("--force");
    match sub.text.as_str() {
        // Rewrites or removes what others may have fetched. A refspec does so with `+` or `:`.
        "push" => any(&|arg| {
            is_force(arg)
                || has_letter(arg, "fd", "o")
                || ["--delete", "--mirror", "--prune"]
                    .iter()
                    .any(|full| is_long(arg, full))
                || arg.starts_with(['+', ':'])
        }),
        "branch" => {
            let destroys = |arg: &str| {
                is_force(arg) || has_letter(arg, "fdDC", "u") || is_long(arg, "--delete")
            };
            // With one name, it is the current branch that gets the name.
            let names = args.iter().filter(|arg| !arg.text.starts_with('-'));
            let renames_other = names.count() > 1;
            any(&|arg| destroys(arg) || (renames_other && has_letter(arg, "M", "u")))
        }
        "tag" => any(&|arg| has_letter(arg, "d", "mFu") || is_long(arg, "--delete")),
        "stash" => {
            let removes = |arg: &&Word| matches!(arg.text.as_str(), "drop" | "clear");
            let sub = args.iter().find(|arg| !arg.text.starts_with('-'));
            sub.filter(removes).into_iter().collect()
        }
        "worktree" if args.iter().any(|arg| arg.text == "remove") => {
            any(&|arg| is_force(arg) || has_letter(arg, "f", ""))
        }
        "reset" => any(&|arg| is_long(arg, "--hard")),
        "clean" => any(&|arg| is_force(arg) || has_letter(arg, "f", "e")),
        "checkout" => {
            let is_all = |arg: &str| {
                matches!(arg.trim_end_matches('/'), "." | ":" | "*" | ":(top)") || arg == "--"
            };
            any(&|arg| is_all(arg) || is_force(arg) || has_letter(arg, "fB", "bB"))
        }
        "switch" => any(&|arg| {
            is_force(arg) || is_long(arg, "--discard-changes") || has_letter(arg, "fC", "cC")
        }),
        // Only the index changes unless the files are named as well.
        "restore" => {
            let has = |letter, full| {
                !any(&|arg| is_long(arg, full) || has_letter(arg, letter, "s")).is_empty()
            };
            if args.is_empty() || (has("S", "--staged") && !has("W", "--worktree")) {
                Vec::new()
            } else {
                vec![sub]
            }
        }
        _ => Vec::new(),
    }
}
