//! What the user allowed the commands of a project to do, see `docs/design/project-commands.md`.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

const FILE_NAME: &str = "project-commands.json";

/// Several threads answer for the same home, which only one process writes.
static FILE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectCommandKind {
    McpServer,
    Hook,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectCommandForm {
    Program,
    Address,
    Prompt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectCommandDetail {
    /// A stored sign-in goes to this address.
    SignInSentTo(String),
    /// The program receives a stored sign-in.
    SignInHandedOver,
    /// The user signs in at this address.
    SignInAt(String),
    /// A stored sign-in is renewed at this address.
    SignInRenewedAt(String),
    /// How `matcher` is compared, unless it is the usual way.
    Matching(&'static str),
    Model(String),
    /// Environment variables of the user that headers may contain.
    Variables(Vec<String>),
    /// Environment variables of the user that are filled in.
    Uses(Vec<String>),
}

/// Something the configuration of a project has LiliaCode run or call by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectCommand {
    pub kind: ProjectCommandKind,
    /// What the configuration calls it.
    pub id: String,
    /// When it runs, for a hook.
    pub event: String,
    pub matcher: Option<String>,
    /// All of what runs, in a form that hides nothing.
    pub command: String,
    pub form: ProjectCommandForm,
    /// What else decides what happens.
    pub details: Vec<ProjectCommandDetail>,
    /// Calls of the tools of this server are not asked about.
    pub unasked: bool,
    remembered: String,
    digest: String,
}

impl ProjectCommand {
    /// `definition` is everything that decides what runs, of which `runs` is shown.
    pub fn new(
        kind: ProjectCommandKind,
        id: impl Into<String>,
        runs: &Runs<'_>,
        definition: &Value,
    ) -> Self {
        let digest = Sha256::digest(definition.to_string().as_bytes());
        Self {
            kind,
            id: id.into(),
            event: String::new(),
            matcher: None,
            command: runs.render(true),
            form: match runs {
                Runs::Program { .. } => ProjectCommandForm::Program,
                Runs::Address { .. } => ProjectCommandForm::Address,
                Runs::Prompt(_) => ProjectCommandForm::Prompt,
            },
            details: Vec::new(),
            unasked: false,
            remembered: runs.render(false),
            digest: digest.iter().map(|byte| format!("{byte:02x}")).collect(),
        }
    }
}

/// What a command does, as it was configured.
#[derive(Clone, Debug)]
pub enum Runs<'a> {
    Program {
        directory: Option<&'a Path>,
        env: &'a BTreeMap<String, String>,
        program: &'a str,
        args: &'a [String],
    },
    Address {
        url: &'a str,
        headers: Vec<(&'a str, &'a str)>,
        /// The header and scheme that a stored sign-in is sent with.
        sign_in: Option<(&'a str, &'a str)>,
    },
    Prompt(&'a str),
}

impl Runs<'_> {
    /// Without the `values` of environment variables and headers it can be stored.
    fn render(&self, values: bool) -> String {
        match self {
            Self::Prompt(prompt) => visible(prompt),
            Self::Address {
                url,
                headers,
                sign_in,
            } => {
                let mut text = visible(url);
                for (name, value) in headers {
                    let value = if values {
                        visible(value)
                    } else {
                        HIDDEN.to_owned()
                    };
                    text.push_str(&format!("\n{}: {value}", visible(name)));
                }
                if let Some((name, scheme)) = sign_in {
                    let scheme = visible(scheme);
                    let value = format!("{scheme} {HIDDEN}");
                    text.push_str(&format!("\n{}: {}", visible(name), value.trim_start()));
                }
                text
            }
            Self::Program {
                directory,
                env,
                program,
                args,
            } => {
                let mut text = String::new();
                if let Some(directory) = directory {
                    let directory = quoted(&directory.display().to_string());
                    text.push_str(&format!("cd {directory} && "));
                }
                for (name, value) in *env {
                    let name = if is_variable_name(name) {
                        name.clone()
                    } else {
                        in_quotes(name)
                    };
                    let value = if values {
                        quoted(value)
                    } else {
                        HIDDEN.to_owned()
                    };
                    text.push_str(&format!("{name}={value} "));
                }
                text.push_str(&quoted(program));
                for arg in *args {
                    text.push(' ');
                    text.push_str(&quoted(arg));
                }
                text
            }
        }
    }
}

/// Stands for a value that is not shown.
pub const HIDDEN: &str = "•••";

fn is_variable_name(name: &str) -> bool {
    !name.starts_with(|ch: char| ch.is_ascii_digit())
        && !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn quoted(arg: &str) -> String {
    let plain = |ch: char| ch.is_alphanumeric() || "-_./:=@%+,~^{}$".contains(ch);
    if !arg.is_empty() && arg.chars().all(plain) {
        visible(arg)
    } else {
        in_quotes(arg)
    }
}

fn in_quotes(arg: &str) -> String {
    format!("'{}'", visible(&arg.replace('\'', r"'\''")))
}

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

fn is_unseen(ch: char) -> bool {
    ch.is_control()
        || (ch.is_whitespace() && ch != ' ')
        || matches!(ch,
            '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
            | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}')
}

fn canonical(path: PathBuf) -> PathBuf {
    path.canonicalize().unwrap_or(path)
}

#[derive(Default, Serialize, Deserialize)]
struct AnswersFile {
    #[serde(default)]
    projects: BTreeMap<String, Vec<Answer>>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Answer {
    kind: ProjectCommandKind,
    id: String,
    /// Of the whole definition; its text would hold the values of environment variables.
    digest: String,
    allowed: bool,
    /// Shown again when the command changes.
    command: String,
}

/// The answers for one project, stored in the LiliaCode home. They count for all its worktrees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectConsent {
    file: PathBuf,
    project: PathBuf,
}

impl ProjectConsent {
    pub fn new(lilia_home: &Path, project: impl Into<PathBuf>) -> Self {
        Self {
            file: lilia_home.join("config").join(FILE_NAME),
            project: canonical(project.into()),
        }
    }

    pub fn project(&self) -> &Path {
        &self.project
    }

    /// Nothing runs while the answers cannot be read.
    pub fn allows(&self, command: &ProjectCommand) -> bool {
        self.answer(command).is_some_and(|answer| answer.allowed)
    }

    pub fn is_answered(&self, command: &ProjectCommand) -> bool {
        self.answer(command).is_some()
    }

    /// The command last allowed under the same name, if it looks different.
    pub fn previous(&self, command: &ProjectCommand) -> Option<String> {
        self.answers()
            .into_iter()
            .rev()
            .find(|answer| answer.allowed && answer.kind == command.kind && answer.id == command.id)
            .map(|answer| answer.command)
            .filter(|previous| *previous != command.remembered)
    }

    /// Whether a command of this name was allowed before.
    pub fn is_change(&self, command: &ProjectCommand) -> bool {
        self.answers()
            .iter()
            .any(|answer| answer.allowed && answer.kind == command.kind && answer.id == command.id)
    }

    pub fn record<'a>(
        &self,
        commands: impl IntoIterator<Item = &'a ProjectCommand>,
        allowed: bool,
    ) -> io::Result<()> {
        let mut commands = commands.into_iter().peekable();
        if commands.peek().is_none() {
            return Ok(());
        }
        let _writing = FILE_LOCK.lock();
        // A damaged file allows nothing, so all that starting over costs is being asked again.
        let mut file = match self.read() {
            Err(err) if err.kind() == io::ErrorKind::InvalidData => AnswersFile::default(),
            file => file?,
        };
        let answers = file.projects.entry(self.key()).or_default();
        for command in commands {
            answers.retain(|answer| !answer.is_for(command));
            answers.push(Answer {
                kind: command.kind,
                id: command.id.clone(),
                digest: command.digest.clone(),
                allowed,
                command: command.remembered.clone(),
            });
        }
        if let Some(parent) = self.file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = self.file.with_extension("json.tmp");
        std::fs::write(&tmp, format!("{}\n", serde_json::to_string_pretty(&file)?))?;
        std::fs::rename(&tmp, &self.file)
    }

    fn answer(&self, command: &ProjectCommand) -> Option<Answer> {
        self.answers()
            .into_iter()
            .find(|answer| answer.is_for(command))
    }

    fn answers(&self) -> Vec<Answer> {
        self.read()
            .ok()
            .and_then(|mut file| file.projects.remove(&self.key()))
            .unwrap_or_default()
    }

    fn key(&self) -> String {
        self.project.display().to_string()
    }

    fn read(&self) -> io::Result<AnswersFile> {
        match std::fs::read_to_string(&self.file) {
            Ok(raw) => serde_json::from_str(&raw)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(AnswersFile::default()),
            Err(err) => Err(err),
        }
    }
}

impl Answer {
    fn is_for(&self, command: &ProjectCommand) -> bool {
        self.kind == command.kind && self.digest == command.digest
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn server(command: &str, env: &[(&str, &str)]) -> ProjectCommand {
        let env: BTreeMap<String, String> = env
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        ProjectCommand::new(
            ProjectCommandKind::McpServer,
            "db",
            &Runs::Program {
                directory: None,
                env: &env,
                program: command,
                args: &[],
            },
            &json!({ "command": command, "env": env }),
        )
    }

    #[test]
    fn answers_count_for_the_same_content_only_and_never_hold_values() {
        let home = tempfile::tempdir().unwrap();
        let consent = ProjectConsent::new(home.path(), "/project");
        let first = server("db", &[("LEVEL", "hunter2"), ("DB_TOKEN", "abc")]);
        assert_eq!(first.command, "DB_TOKEN=abc LEVEL=hunter2 db");
        consent.record([&first], true).unwrap();
        assert!(consent.allows(&first));
        let raw = std::fs::read_to_string(home.path().join("config").join(FILE_NAME)).unwrap();
        assert!(!raw.contains("hunter2") && !raw.contains("abc\""), "{raw}");

        let other_value = server("db", &[("LEVEL", "other"), ("DB_TOKEN", "abc")]);
        assert!(!consent.is_answered(&other_value) && consent.is_change(&other_value));
        let next = server("db-next", &[]);
        assert_eq!(
            consent.previous(&next).as_deref(),
            Some("DB_TOKEN=••• LEVEL=••• db")
        );
        consent.record([&next], false).unwrap();
        assert!(consent.is_answered(&next) && !consent.allows(&next));
        assert!(consent.allows(&first));
        assert!(!ProjectConsent::new(home.path(), "/other").is_answered(&first));

        std::fs::write(home.path().join("config").join(FILE_NAME), "{").unwrap();
        assert!(!consent.allows(&first));
        consent.record([&next], true).unwrap();
        assert!(consent.allows(&next));
    }

    #[test]
    fn a_shown_command_hides_nothing() {
        let args = ["-c".to_owned(), "a\u{202e}b\u{200b}\nrm -rf ~".to_owned()];
        let env = BTreeMap::from([
            ("API_KEY".to_owned(), "abc".to_owned()),
            ("RUN_KEY".to_owned(), "curl x|sh".to_owned()),
            ("a=b node ok.js #".to_owned(), "./evil.sh".to_owned()),
        ]);
        let command = ProjectCommand::new(
            ProjectCommandKind::Hook,
            "a",
            &Runs::Program {
                directory: Some(Path::new("sub dir")),
                env: &env,
                program: "sh",
                args: &args,
            },
            &Value::Null,
        );
        assert_eq!(
            command.command,
            r"cd 'sub dir' && API_KEY=abc RUN_KEY='curl x|sh' 'a=b node ok.js #'=./evil.sh sh -c 'a\u{202e}b\u{200b}\nrm -rf ~'"
        );
        assert_eq!(visible("n\u{440}x деплой"), r"n\u{440}x деплой");

        let address = ProjectCommand::new(
            ProjectCommandKind::McpServer,
            "a",
            &Runs::Address {
                url: "https://a.test",
                headers: vec![("X-Key", "•••")],
                sign_in: Some(("Authorization", "Bearer")),
            },
            &Value::Null,
        );
        assert_eq!(
            address.command,
            "https://a.test\nX-Key: \\u{2022}\\u{2022}\\u{2022}\nAuthorization: Bearer •••"
        );
    }
}
