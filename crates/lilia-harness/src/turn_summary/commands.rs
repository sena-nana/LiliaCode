//! Recognizes test and check commands and what their exit code proves.

use lilia_plugin_terminal::TerminalExecRequest;

use super::{CheckKind, TestCount};

const MAX_COMMAND_CHARS: usize = 300;
const MAX_KEPT_COMMAND_CHARS: usize = 4_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Separator {
    And,
    /// Ends the script when the command before it fails, as `;` does after `set -e`.
    Stop,
    Or,
    Semicolon,
    Pipe,
    Background,
}

pub(super) struct CheckCommand {
    pub(super) kind: CheckKind,
    /// Exit code 0 means that every recognized part ran and passed.
    pub(super) success_is_proof: bool,
    /// Another exit code can only come from a recognized part.
    pub(super) failure_is_proof: bool,
}

/// The command as the user would type it, without the shell that wraps it.
pub(super) fn display(request: &TerminalExecRequest) -> String {
    shortened(request, MAX_COMMAND_CHARS)
}

/// [`display`] with much more of a long command.
pub(super) fn full(request: &TerminalExecRequest) -> String {
    shortened(request, MAX_KEPT_COMMAND_CHARS)
}

fn shortened(request: &TerminalExecRequest, max_chars: usize) -> String {
    let words = words_of(request);
    let text = shell_script(&words).unwrap_or_else(|| {
        words
            .iter()
            .map(|word| {
                if word.is_empty() || word.contains(char::is_whitespace) {
                    format!("{word:?}")
                } else {
                    word.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    });
    let mut line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((end, _)) = line.char_indices().nth(max_chars) {
        line.truncate(end);
        line.push('…');
    }
    line
}

pub(super) fn recognize(request: &TerminalExecRequest) -> Option<CheckCommand> {
    let mut found = Vec::new();
    collect(&words_of(request), true, 0, &mut found);
    let kind = found.iter().filter_map(|step| step.kind).reduce(merge)?;
    let mut recognized = found.iter().filter(|step| step.kind.is_some());
    Some(CheckCommand {
        kind,
        success_is_proof: recognized.clone().all(|step| step.decisive),
        failure_is_proof: recognized.any(|step| step.decisive)
            && !found
                .iter()
                .any(|step| step.kind.is_none() && step.decisive),
    })
}

fn words_of(request: &TerminalExecRequest) -> Vec<String> {
    std::iter::once(&request.program)
        .chain(&request.args)
        .cloned()
        .collect()
}

struct Step {
    /// `None` for a command that is not recognized but may fail.
    kind: Option<CheckKind>,
    /// The exit code of the step becomes the exit code of the whole command.
    decisive: bool,
}

fn collect(words: &[String], decisive: bool, depth: usize, found: &mut Vec<Step>) {
    if depth > 4 {
        return;
    }
    let (words, negated) = strip_prefixes(words);
    let decisive = decisive && !negated;
    if let Some(script) = shell_script(words) {
        for (command, command_decisive) in split_script(&script) {
            collect(&command, decisive && command_decisive, depth + 1, found);
        }
    } else if let Some(kind) = classify(words) {
        found.push(Step {
            kind: Some(kind),
            decisive: decisive && !succeeds_regardless(words),
        });
    } else if words
        .first()
        .is_some_and(|program| !rarely_fails(&base_name(program)))
    {
        found.push(Step {
            kind: None,
            decisive,
        });
    }
}

/// Whether the command may succeed without running tests or although some failed.
fn succeeds_regardless(words: &[String]) -> bool {
    let make = words
        .first()
        .is_some_and(|program| base_name(program).ends_with("make"));
    words.iter().any(|word| {
        let set = |name: &str| word.starts_with(name) && !word.ends_with("=false");
        matches!(
            word.as_str(),
            "--if-present" | "--ignore-errors" | "--passWithNoTests" | "--continue-on-error"
        ) || (make && word == "-i")
            || set("-Dmaven.test.failure.ignore")
            // Named after tests, but more likely to prepare them.
            || (!word.starts_with('-')
                && word.split([':', '-', '_', '.']).any(|part| {
                    matches!(
                        part,
                        "deps" | "setup" | "build" | "install" | "prepare" | "pre" | "clean"
                            | "compile" | "image" | "fixtures" | "data" | "env"
                    )
                })
                && script_kind(word) == Some(CheckKind::Tests))
    })
}

/// Steps that usually surround a test run and are not what made it fail. A failing `cd` is told
/// apart by [`cannot_change_directory`].
fn rarely_fails(program: &str) -> bool {
    matches!(
        program,
        "cd" | "pushd"
            | "popd"
            | "echo"
            | "printf"
            | "export"
            | "set"
            | "true"
            | ":"
            | "cat"
            | "head"
            | "tail"
            | "tee"
            | "sort"
            | "write-host"
            | "write-output"
            | "set-location"
    )
}

pub(super) fn cannot_change_directory(output: &str) -> bool {
    output.lines().any(|line| {
        let mut parts = line.split(": ");
        parts.any(|part| part == "cd" || part == "pushd") || line.starts_with("Set-Location")
    })
}

fn merge(a: CheckKind, b: CheckKind) -> CheckKind {
    use CheckKind::{Checks, Composite, Tests, TestsAndChecks};
    match (a, b) {
        _ if a == b => a,
        (Tests | TestsAndChecks, _) | (_, Tests | TestsAndChecks) => TestsAndChecks,
        (Checks | Composite, _) => Composite,
    }
}

fn base_name(program: &str) -> String {
    let name = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    [".exe", ".cmd", ".bat", ".ps1"]
        .iter()
        .find_map(|extension| name.strip_suffix(extension))
        .map_or(name.clone(), str::to_owned)
}

fn shell_script(words: &[String]) -> Option<String> {
    let (program, args) = words.split_first()?;
    let flag_at = |matches: fn(&str) -> bool| {
        args.iter()
            .position(|arg| matches(&arg.to_ascii_lowercase()))
    };
    match base_name(program).as_str() {
        "sh" | "bash" | "zsh" | "dash" | "ksh" => {
            let flag =
                flag_at(|arg| arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c'))?;
            let script = args.get(flag + 1)?;
            Some(if args[flag].contains('e') {
                format!("set -e; {script}")
            } else {
                script.clone()
            })
        }
        "cmd" => Some(args[flag_at(|arg| matches!(arg, "/c" | "/k"))? + 1..].join(" ")),
        "powershell" | "pwsh" => {
            Some(args[flag_at(|arg| matches!(arg, "-command" | "-c"))? + 1..].join(" "))
        }
        _ => None,
    }
    .filter(|script| !script.trim().is_empty())
}

/// Drops what only changes how the command runs. The flag tells whether its exit code is used up.
fn strip_prefixes(mut words: &[String]) -> (&[String], bool) {
    let mut negated = false;
    while let Some((first, rest)) = words.split_first() {
        let second = rest.first().map(String::as_str);
        let skip = match base_name(first).as_str() {
            "!" | "if" | "while" | "until" => {
                negated = true;
                1
            }
            "then" | "do" | "else" | "{" | "time" | "nohup" | "command" | "exec" | "call" => 1,
            "env" | "sudo" | "nice" | "npx" | "bunx" | "pnpx" | "uvx" | "xvfb-run" => {
                1 + leading_options(rest)
            }
            "timeout" => 2 + leading_options(rest),
            "uv" | "poetry" | "pipenv" | "pdm" | "hatch" if second == Some("run") => 2,
            "bundle" if second == Some("exec") => 2,
            "python" | "python3" | "py" if second == Some("-m") => 2,
            _ if is_assignment(first) => 1,
            _ => break,
        };
        words = &words[skip.min(words.len())..];
    }
    (words, negated)
}

fn leading_options(args: &[String]) -> usize {
    args.iter().take_while(|arg| arg.starts_with('-')).count()
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

fn classify(words: &[String]) -> Option<CheckKind> {
    use CheckKind::{Checks, Composite, Tests};
    let (program, args) = words.split_first()?;
    let program = base_name(program);
    let options = args.split(|arg| arg == "--").next().unwrap_or_default();
    let has = |flag: &str| options.iter().any(|arg| arg == flag);
    if has("--help") || has("-h") || has("--version") {
        return None;
    }
    // These name the tests without running them. Some follow a `--`.
    if args.iter().any(|arg| {
        matches!(
            arg.as_str(),
            "--list"
                | "-list"
                | "--listTests"
                | "--list-tests"
                | "--collect-only"
                | "--co"
                | "--dry-run"
                | "--fixtures"
                | "--markers"
                | "--show-only"
                | "--listenvs"
        ) || arg.starts_with("-list=")
    }) {
        return None;
    }
    let targets = positionals(options);
    let first = targets.first().copied();
    match program.as_str() {
        "cargo" => match first? {
            "nextest" if targets.get(1) == Some(&"list") => None,
            "test" | "t" | "nextest" if has("--no-run") => Some(Checks),
            "test" | "t" | "nextest" => Some(Tests),
            "clippy" | "check" | "c" | "build" | "b" => Some(Checks),
            "fmt" if has("--check") => Some(Checks),
            "xtask" | "make" => targets[1..]
                .iter()
                .filter_map(|target| script_kind(target))
                .reduce(merge),
            _ => None,
        },
        "npm" | "pnpm" | "yarn" | "bun" => {
            let skipped = usize::from(matches!(
                first?,
                "run" | "run-script" | "exec" | "x" | "dlx"
            ));
            let script = *targets.get(skipped)?;
            if script == "t" {
                return Some(Tests);
            }
            script_kind(script).or_else(|| {
                let at = args.iter().position(|arg| arg == script)?;
                classify(&args[at..])
            })
        }
        "make" | "gmake" | "mingw32-make" | "just" if has("-n") || has("--just-print") => None,
        "just" if has("--show") || has("-s") => None,
        "rake" if ["-T", "-P", "-n", "-D"].into_iter().any(has) => None,
        "make" | "gmake" | "nmake" | "mingw32-make" | "just" | "task" | "rake" | "turbo" | "nx" => {
            targets.into_iter().filter_map(script_kind).reduce(merge)
        }
        "go" | "dotnet" | "swift" | "zig" | "flutter" | "dart" | "deno" | "bazel" | "mix" => {
            match first? {
                "test" if targets.get(1) == Some(&"list") => None,
                "test" if has("-c") && program == "go" => Some(Checks),
                "test" if has("--no-run") => Some(Checks),
                "test" => Some(Tests),
                "build" | "vet" | "analyze" | "check" | "lint" => Some(Checks),
                _ => None,
            }
        }
        "gradle" | "gradlew" => {
            if has("-m") {
                return None;
            }
            let excluded = |task: &str| {
                options.windows(2).any(|pair| {
                    matches!(pair[0].as_str(), "-x" | "--exclude-task") && pair[1] == task
                })
            };
            let mut skips_tests = false;
            let kind = targets
                .into_iter()
                .filter_map(|task| {
                    let skipped = excluded(task);
                    let task = task.rsplit(':').next()?.to_ascii_lowercase();
                    let prepares = task.ends_with("classes")
                        || ["assemble", "compile", "process", "generate", "clean"]
                            .iter()
                            .any(|prefix| task.starts_with(prefix));
                    let tests = !prepares
                        && (task.starts_with("test")
                            || task.ends_with("test")
                            || task.ends_with("tests"));
                    if skipped {
                        skips_tests |= tests;
                        None
                    } else if tests {
                        Some(Tests)
                    } else if matches!(task.as_str(), "check" | "build") {
                        Some(Composite)
                    } else {
                        (task.ends_with("classes")
                            || ["lint", "assemble", "compile", "ktlint", "detekt"]
                                .iter()
                                .any(|prefix| task.starts_with(prefix)))
                        .then_some(Checks)
                    }
                })
                .reduce(merge);
            without_tests(kind, skips_tests)
        }
        "mvn" | "mvnw" => {
            let skips_tests = options.iter().any(|arg| {
                (arg.starts_with("-DskipTests") || arg.starts_with("-Dmaven.test.skip"))
                    && !arg.ends_with("=false")
            });
            let kind = targets
                .into_iter()
                .filter_map(|goal| match goal {
                    "test" | "integration-test" => (!skips_tests).then_some(Tests),
                    "verify" | "package" | "install" => Some(Composite),
                    "compile" | "test-compile" => Some(Checks),
                    _ => None,
                })
                .reduce(merge);
            without_tests(kind, skips_tests)
        }
        "ctest" if has("-N") => None,
        "tox" | "nox" if has("-l") || has("-a") || first == Some("list") => None,
        "vitest" if first == Some("list") => None,
        "pytest" | "py.test" | "jest" | "vitest" | "mocha" | "ava" | "phpunit" | "rspec"
        | "ctest" | "tox" | "nox" | "unittest" => Some(Tests),
        "playwright" | "cypress" => matches!(first?, "test" | "run").then_some(Tests),
        "node" => has("--test").then_some(Tests),
        "tsc" | "vue-tsc" | "eslint" | "biome" | "oxlint" | "stylelint" | "ruff" | "mypy"
        | "pyright" | "flake8" | "pylint" | "golangci-lint" | "shellcheck" => Some(Checks),
        "prettier" | "black" | "rustfmt" => has("--check").then_some(Checks),
        "cmake" => has("--build").then_some(Checks),
        _ => None,
    }
}

/// A build that usually includes tests is only a check when they were left out.
fn without_tests(kind: Option<CheckKind>, skips_tests: bool) -> Option<CheckKind> {
    match kind {
        Some(CheckKind::Composite) if skips_tests => Some(CheckKind::Checks),
        kind => kind,
    }
}

/// The kind of a task that the project names itself.
fn script_kind(name: &str) -> Option<CheckKind> {
    let is = |names: &[&str]| {
        name.split([':', '-', '_', '.'])
            .any(|part| names.contains(&part))
    };
    if is(&["test", "tests", "spec", "e2e", "unittest"]) {
        Some(CheckKind::Tests)
    } else if is(&["verify", "check", "validate"]) {
        Some(CheckKind::Composite)
    } else {
        is(&[
            "lint",
            "typecheck",
            "types",
            "tsc",
            "build",
            "clippy",
            "vet",
        ])
        .then_some(CheckKind::Checks)
    }
}

/// Arguments that are neither options nor the values of common ones.
fn positionals(args: &[String]) -> Vec<&str> {
    let mut targets = Vec::new();
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if matches!(
            arg,
            "-C" | "-F"
                | "-f"
                | "-p"
                | "-w"
                | "--prefix"
                | "--filter"
                | "--cwd"
                | "--dir"
                | "--directory"
                | "--manifest-path"
                | "--project-dir"
                | "--workspace"
        ) && !matches!(arg, "--workspace" if targets.is_empty())
        {
            args.next();
        } else if !arg.starts_with(['-', '+']) && !is_assignment(arg) {
            targets.push(arg);
        }
    }
    targets
}

/// The simple commands of `script`, each with whether its exit code ends up as the script's.
fn split_script(script: &str) -> Vec<(Vec<String>, bool)> {
    let mut commands = tokenize(script);
    while commands
        .last()
        .is_some_and(|(words, _)| words.is_empty() || passes_exit_code_on(words))
    {
        commands.pop();
    }
    // The last command decides unless something before the end of a chain can hide its result.
    if let Some((_, separator)) = commands.last_mut()
        && *separator != Separator::Background
    {
        *separator = Separator::And;
    }
    // What a branch, loop, group or function runs depends on more than exit codes.
    let compound = commands.iter().any(|(words, _)| {
        words.first().is_some_and(|word| {
            matches!(
                word.as_str(),
                "if" | "then"
                    | "elif"
                    | "else"
                    | "fi"
                    | "for"
                    | "while"
                    | "until"
                    | "do"
                    | "done"
                    | "case"
                    | "esac"
                    | "select"
                    | "function"
                    | "{"
                    | "}"
            )
        })
    });
    // `set -e` in a subshell ends only that one, and the parentheses are gone here.
    let one_shell = !script.contains('(');
    let (mut stops_on_error, mut pipe_fails) = (false, false);
    for (words, separator) in &mut commands {
        if words.first().is_some_and(|word| word == "set") {
            for (at, word) in words.iter().enumerate() {
                let on = word.starts_with('-');
                if !on && !word.starts_with('+') {
                    continue;
                }
                let option = words.get(at + 1).map(String::as_str);
                if word.contains('e') || (word.ends_with('o') && option == Some("errexit")) {
                    stops_on_error = on;
                }
                if word.ends_with('o') && option == Some("pipefail") {
                    pipe_fails = on;
                }
            }
        }
        if *separator == Separator::Semicolon && stops_on_error && one_shell {
            *separator = Separator::Stop;
        }
        if *separator == Separator::Pipe && pipe_fails {
            *separator = Separator::And;
        }
    }
    // Whether a failure becomes the result of the script, and whether it does so by being the
    // result of the chain it is part of. `set -e` ignores all but the last command of a chain.
    let mut ends_script = true;
    let mut result = Vec::with_capacity(commands.len());
    for index in (0..commands.len()).rev() {
        let reaches_end = match commands[index].1 {
            Separator::And => ends_script,
            Separator::Stop => {
                ends_script = false;
                true
            }
            _ => {
                ends_script = false;
                false
            }
        };
        let optional = index > 0 && commands[index - 1].1 == Separator::Or;
        result.push((
            std::mem::take(&mut commands[index].0),
            reaches_end && !optional && !compound,
        ));
    }
    result.reverse();
    // After a possible earlier end of the script it is open whether the rest ran at all.
    let mut may_have_ended = false;
    for (words, decisive) in &mut result {
        *decisive &= !may_have_ended;
        may_have_ended |= words
            .first()
            .is_some_and(|word| matches!(word.as_str(), "exit" | "return" | "trap" | "exec"));
    }
    result
}

fn passes_exit_code_on(words: &[String]) -> bool {
    matches!(words, [exit, code] if exit == "exit"
        && matches!(code.to_ascii_lowercase().as_str(), "$?" | "$lastexitcode"))
}

fn tokenize(script: &str) -> Vec<(Vec<String>, Separator)> {
    let chars: Vec<char> = script.chars().collect();
    let mut commands = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word: Option<String> = None;
    let mut redirect_target = false;
    let mut heredoc: Option<String> = None;
    let mut heredoc_target = false;
    let mut at = 0;

    macro_rules! end_word {
        () => {
            if let Some(done) = word.take() {
                if std::mem::take(&mut heredoc_target) {
                    heredoc = Some(done);
                } else if !std::mem::take(&mut redirect_target) {
                    words.push(done);
                }
            }
        };
    }

    while at < chars.len() {
        let c = chars[at];
        let next = chars.get(at + 1).copied();
        at += 1;
        match c {
            '\'' | '"' => {
                let text = word.get_or_insert_default();
                while let Some(&inner) = chars.get(at) {
                    at += 1;
                    if inner == c {
                        break;
                    }
                    if inner == '\\' && c == '"' && matches!(chars.get(at), Some('"' | '\\')) {
                        text.push(chars[at]);
                        at += 1;
                    } else {
                        text.push(inner);
                    }
                }
            }
            // Other backslashes are kept because they separate Windows paths.
            '\\' if next == Some('\n') => at += 1,
            '\\' if next.is_some_and(|c| c.is_whitespace() || "'\"\\;&|<>()#$".contains(c)) => {
                word.get_or_insert_default().extend(next);
                at += 1;
            }
            '#' if word.is_none() => {
                while chars.get(at).is_some_and(|c| *c != '\n') {
                    at += 1;
                }
            }
            '<' | '>' | '&' if c != '&' || next == Some('>') => {
                if word
                    .as_ref()
                    .is_some_and(|text| text.chars().all(|c| c.is_ascii_digit()))
                {
                    word = None;
                }
                end_word!();
                let start = at - 1;
                while chars.get(at).is_some_and(|c| "<>&|".contains(*c)) {
                    at += 1;
                }
                if chars[start..at] == ['<', '<'] {
                    at += usize::from(chars.get(at) == Some(&'-'));
                    heredoc_target = true;
                } else {
                    redirect_target = true;
                }
            }
            '&' | '|' | ';' | '\n' => {
                end_word!();
                redirect_target = false;
                let separator = match (c, next) {
                    ('&', Some('&')) => Separator::And,
                    ('|', Some('|')) => Separator::Or,
                    ('&', _) => Separator::Background,
                    ('|', _) => Separator::Pipe,
                    _ => Separator::Semicolon,
                };
                at += usize::from(matches!(separator, Separator::And | Separator::Or));
                if c == '\n'
                    && let Some(end) = heredoc.take()
                {
                    while at < chars.len() {
                        let line_end = chars[at..]
                            .iter()
                            .position(|c| *c == '\n')
                            .map_or(chars.len(), |offset| at + offset);
                        let line: String = chars[at..line_end].iter().collect();
                        at = (line_end + 1).min(chars.len());
                        if line.trim() == end {
                            break;
                        }
                    }
                }
                // A line may end after `&&`, `||` or `|`.
                if !words.is_empty() {
                    commands.push((std::mem::take(&mut words), separator));
                }
            }
            '(' | ')' => end_word!(),
            c if c.is_whitespace() => end_word!(),
            c => word.get_or_insert_default().push(c),
        }
    }
    if !redirect_target && !heredoc_target {
        words.extend(word);
    }
    if !words.is_empty() {
        commands.push((words, Separator::Semicolon));
    }
    commands
}

/// How many tests a run reports, read only from summary lines with a known shape.
pub(super) fn test_count(output: &str) -> Option<TestCount> {
    let output = strip_ansi(output);
    let mut cargo: Option<TestCount> = None;
    let mut others = Vec::new();
    for line in output.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("test result: ") {
            let (_, counts) = rest.split_once(". ")?;
            let count = numbers_before(counts.split("; finished in").next()?)?;
            let total = cargo.get_or_insert_default();
            total.passed += count.passed;
            total.failed += count.failed;
        } else if let Some(counts) = summary_counts(line) {
            others.push(counts);
        }
    }
    match (cargo, others.as_slice()) {
        (Some(count), []) => Some(count),
        (None, [count]) => Some(*count),
        _ => None,
    }
}

fn summary_counts(line: &str) -> Option<TestCount> {
    // cargo-nextest
    if line.starts_with("Summary [") {
        return numbers_before(line.split_once("tests run:")?.1);
    }
    // jest, vitest
    if let Some(rest) = line.strip_prefix("Tests")
        && rest.starts_with([':', ' '])
    {
        return numbers_before(rest.trim_start_matches(':'));
    }
    // dotnet test
    if let Some((_, rest)) = line.split_once("- Failed:") {
        let mut fields = rest.split(',').map(str::trim);
        return Some(TestCount {
            failed: fields.next()?.parse().ok()?,
            passed: fields
                .next()?
                .strip_prefix("Passed:")?
                .trim()
                .parse()
                .ok()?,
        });
    }
    // pytest
    let (counts, duration) = line.trim_matches(['=', ' ']).rsplit_once(" in ")?;
    let is_duration = duration.starts_with(|c: char| c.is_ascii_digit())
        && duration.split(' ').next()?.ends_with('s');
    is_duration.then(|| numbers_before(counts)).flatten()
}

/// Reads lists such as `1 failed, 41 passed, 42 total`.
fn numbers_before(list: &str) -> Option<TestCount> {
    let mut count = None;
    for part in list.split([',', ';', '|']) {
        let mut words = part.split_whitespace();
        let number: u64 = words.next()?.parse().ok()?;
        let word = words.next()?;
        let total: &mut TestCount = count.get_or_insert_default();
        match word {
            "passed" => total.passed = number,
            "failed" | "error" | "errors" => total.failed += number,
            _ => {}
        }
    }
    count.filter(|count| count.passed + count.failed > 0 || list.contains("passed"))
}

fn strip_ansi(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            plain.push(c);
        } else if chars.next() == Some('[') {
            for code in chars.by_ref() {
                if ('@'..='~').contains(&code) {
                    break;
                }
            }
        }
    }
    plain
}

#[cfg(test)]
mod tests {
    use super::*;
    use CheckKind::{Checks, Composite, Tests, TestsAndChecks};

    fn command(program: &str, args: &[&str]) -> TerminalExecRequest {
        TerminalExecRequest {
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            ..TerminalExecRequest::new(program)
        }
    }

    /// The kind and what an exit code of zero and of another value prove.
    fn shell(script: &str) -> Option<(CheckKind, bool, bool)> {
        recognize(&command("bash", &["-lc", script]))
            .map(|found| (found.kind, found.success_is_proof, found.failure_is_proof))
    }

    #[test]
    fn common_toolchains_are_told_apart_from_other_commands() {
        for (line, kind) in [
            ("cargo test -p lilia-storage", Some(Tests)),
            ("cargo +nightly t --all", Some(Tests)),
            ("cargo nextest run", Some(Tests)),
            ("cargo test --no-run", Some(Checks)),
            ("cargo clippy --all-targets", Some(Checks)),
            ("cargo xtask verify", Some(Composite)),
            ("cargo xtask android test", Some(Tests)),
            ("cargo test -- --list", None),
            ("cargo nextest list", None),
            ("pytest --collect-only", None),
            ("go test -list . ./...", None),
            ("make -n test", None),
            ("./gradlew build -x test", Some(Checks)),
            ("mvn -DskipTests package", Some(Checks)),
            ("./gradlew assembleDebugAndroidTest", Some(Checks)),
            ("./gradlew testClasses", Some(Checks)),
            ("go test -c", Some(Checks)),
            ("deno test --no-run", Some(Checks)),
            ("ctest -N", None),
            ("vitest list", None),
            ("swift test list", None),
            ("tox -l", None),
            ("pytest --fixtures", None),
            ("just --show test", None),
            ("rake -T test", None),
            ("cargo run", None),
            ("cargo test --help", None),
            ("cargo run -- test", None),
            ("npm test", Some(Tests)),
            ("npm run test:unit", Some(Tests)),
            ("npm run dev", None),
            ("npm install jest", None),
            ("pnpm --filter web lint", Some(Checks)),
            ("pnpm exec vitest run", Some(Tests)),
            ("yarn --cwd web tsc --noEmit", Some(Checks)),
            ("bun test", Some(Tests)),
            ("npx --yes jest", Some(Tests)),
            ("uv run pytest -q", Some(Tests)),
            ("python3 -m pytest tests", Some(Tests)),
            ("python3 test.py", None),
            ("go test ./...", Some(Tests)),
            ("./gradlew :app:testDebugUnitTest", Some(Tests)),
            ("gradle check", Some(Composite)),
            ("gradle lint test", Some(TestsAndChecks)),
            ("dotnet test", Some(Tests)),
            ("make -C sub test", Some(Tests)),
            ("make install", None),
            ("RUST_LOG=debug timeout 60 cargo test", Some(Tests)),
            ("grep -rn 'cargo test' docs", None),
            ("echo cargo test", None),
            ("git status", None),
        ] {
            assert_eq!(shell(line).map(|found| found.0), kind, "{line}");
        }
    }

    #[test]
    fn an_exit_code_only_counts_where_it_reaches_the_end() {
        for (script, success, failure) in [
            ("cargo test", true, true),
            ("cd app && cargo test", true, true),
            ("cd app; cargo test", true, true),
            ("cargo test && echo ok", true, true),
            ("cargo test 2>&1 >log.txt", true, true),
            ("cargo test; exit $?", true, true),
            ("cargo test | tail -5", false, false),
            ("set -o pipefail; cargo test | tail -5", true, true),
            ("cargo test || true", false, false),
            ("cargo test; echo done", false, false),
            ("cargo test\necho done", false, false),
            ("set -e\ncargo test\necho done", true, true),
            ("cargo test &", false, false),
            ("! cargo test", false, false),
            ("cargo test; cargo clippy", false, true),
            ("npm test --if-present", false, false),
            ("git diff --quiet && exit 0; cargo test", false, false),
            ("make -i test", false, false),
            ("make test-deps", false, false),
            ("npm run test:setup", false, false),
            ("mvn test -Dmaven.test.failure.ignore=true", false, false),
            ("cargo test && git push", true, false),
            ("set -e; git pull; cargo test", true, false),
            ("set -e; cargo test && echo ok; echo done", false, false),
            ("set -e; if false; then cargo test; fi", false, false),
            ("set -e; set +e; cargo test; echo done", false, false),
            ("(set -e; cargo test; echo a); echo b", false, false),
            ("for i in 1 2; do cargo test; done", false, false),
        ] {
            let (_, on_success, on_failure) = shell(script).expect(script);
            assert_eq!((on_success, on_failure), (success, failure), "{script}");
        }
    }

    #[test]
    fn wrapping_shells_are_looked_through() {
        for request in [
            command("cmd.exe", &["/d", "/c", "cargo", "test"]),
            command("powershell", &["-NoProfile", "-Command", "cargo test"]),
            command(
                "C:\\Program Files\\PowerShell\\pwsh.exe",
                &["-c", "cargo test"],
            ),
            command("bash", &["-lc", "sh -c 'cargo test'"]),
        ] {
            let found = recognize(&request).expect("recognized");
            assert!(found.kind == Tests && found.success_is_proof);
        }
        let script = "cat > run.sh <<'END'\ncargo test\nEND\necho written";
        assert!(
            shell(script).is_none(),
            "text of a here-document does not run"
        );
        assert_eq!(
            display(&command("sh", &["-c", "cd app &&\n  cargo test"])),
            "cd app && cargo test"
        );
    }

    #[test]
    fn counts_come_from_summary_lines_of_test_runners() {
        for (output, count) in [
            (
                "test result: ok. 40 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.10s\n\
                 test result: FAILED. 1 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s",
                Some((41, 2)),
            ),
            (
                "     Summary [   0.5s] 42 tests run: 40 passed (1 slow), 2 failed, 3 skipped",
                Some((40, 2)),
            ),
            (
                "\u{1b}[32m==== 42 passed, 1 warning in 0.12s ====\u{1b}[0m",
                Some((42, 0)),
            ),
            ("1 failed, 3 passed in 62.10s (0:01:02)", Some((3, 1))),
            ("Tests:       1 failed, 41 passed, 42 total", Some((41, 1))),
            (
                " Test Files  2 passed (2)\n      Tests  1 failed | 41 passed (42)",
                Some((41, 1)),
            ),
            (
                "Passed!  - Failed:     0, Passed:    42, Skipped:     0, Total:    42",
                Some((42, 0)),
            ),
            ("I ran the tests and 42 passed", None),
            ("3 passed in 0.1s\n4 passed in 0.2s", None),
        ] {
            let found = test_count(output).map(|count| (count.passed, count.failed));
            assert_eq!(found, count, "{output}");
        }
    }
}
