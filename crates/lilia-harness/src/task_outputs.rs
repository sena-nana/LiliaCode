//! What the conversations of a task left behind: files, screenshots and test results. Nothing of it
//! is stored: it follows from the logs, the records of the turns and the files that are there. See
//! `docs/design/product-domain-architecture.md`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use lilia_contracts::{
    AgentSessionRef, ConversationId, ProductConversation, TaskId, TimelineProjectionEvent,
};
use lilia_plugin_coding::git_ignored_paths;
use lilia_plugin_workspace::WorkspaceSandbox;
use lilia_product::visible_line;
use lilia_storage::SqliteProductStore;
use mutsuki_agent_contracts::{AgentEvent, AgentMessage, AgentRole, AgentSession};
use serde_json::Value;

use crate::checkpoint::{LeftFile, tool_targets};
use crate::compact::compacted_from;
use crate::engine::LiliaAgentEngine;
use crate::runtime::LiliaHarnessRuntime;
use crate::session_store::SessionSince;
use crate::subagent::project_subagent_tree;
use crate::turn_summary::{TestRun, command_identity, program_identity};
use crate::{HarnessError, LiliaTrajectoryView, TurnCheck, project_trajectory_to_timeline_events};

const SCREENSHOT_PREFIX: &str = "resource://browser/screenshots/";
const PROGRAM_TOOL: &str = "run_tool_program";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum OutputsOf {
    Task(TaskId),
    /// If it belongs to a task, all that the task left behind.
    Conversation(ConversationId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskOutputs {
    /// `None` for a conversation without a task.
    pub task: Option<TaskId>,
    /// Of the task or the conversation.
    pub title: String,
    /// Each group has the newest first.
    pub files: Vec<OutputFile>,
    pub screenshots: Vec<OutputScreenshot>,
    pub tests: Vec<OutputTest>,
    /// Conversations of which not everything could be read, so that something may be missing.
    pub unreadable: usize,
}

impl TaskOutputs {
    pub fn count(&self) -> usize {
        self.files.len() + self.screenshots.len() + self.tests.len()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct OutputOrigin {
    pub conversation_id: ConversationId,
    pub conversation_title: String,
    /// Unix epoch milliseconds, 0 if it was not recorded.
    pub at_ms: i64,
    /// The id that the step has in the timeline of the conversation. `None` if it cannot be told
    /// which one it was, or if the timeline does not show it any more.
    pub step: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputFile {
    /// In the directory that the conversation worked in.
    pub path: String,
    pub location: PathBuf,
    /// The task created it.
    pub is_new: bool,
    pub is_missing: bool,
    pub origin: OutputOrigin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputScreenshot {
    /// `resource://browser/screenshots/…`
    pub reference: String,
    /// The title of the page, or its address if it has none. Can be empty.
    pub title: String,
    pub location: PathBuf,
    /// Old screenshots are cleaned up.
    pub is_missing: bool,
    pub origin: OutputOrigin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputTest {
    pub check: TurnCheck,
    /// Where it ran, unless that is the directory that the conversation works in.
    pub directory: Option<String>,
    pub origin: OutputOrigin,
}

/// By session, with the sequence of the last event that is in it.
type KnownLogs = HashMap<String, (i64, Arc<Log>)>;

/// Reads what a task left behind. Keeps what it needs of the logs, so that later only those that
/// grew are read again. Not for the UI thread.
#[derive(Clone)]
pub struct TaskOutputsReader {
    store: Arc<SqliteProductStore>,
    engine: Arc<LiliaAgentEngine>,
    logs: Arc<Mutex<KnownLogs>>,
}

struct Command {
    /// See [`command_identity`].
    identity: String,
    /// See [`program_identity`].
    program: String,
    /// Where it was told to run.
    directory: String,
}

impl Command {
    fn of(input: &Value) -> Self {
        Self {
            identity: command_identity(input),
            program: program_identity(input),
            directory: input["cwd"].as_str().unwrap_or_default().trim().to_owned(),
        }
    }
}

struct Call {
    turn_id: String,
    name: String,
    /// Which paths it was told to change.
    targets: Vec<String>,
    command: Option<Command>,
    /// Unix epoch milliseconds, 0 if it was not recorded.
    started_at: u64,
    /// `None` if it did not end.
    ended_at: Option<u64>,
    step: String,
}

impl Call {
    fn is_running_at(&self, at: u64) -> bool {
        self.started_at > 0 && self.started_at <= at && self.ended_at.is_none_or(|end| at <= end)
    }

    /// Whether it can have done more than its name and input say.
    fn runs_others(&self) -> bool {
        const OWN: [&str; 6] = [
            "workspace.",
            "browser.",
            "task.",
            "todo.",
            "coding.",
            "terminal.",
        ];
        matches!(self.name.as_str(), "terminal.exec" | "terminal.start")
            || !OWN.iter().any(|prefix| self.name.starts_with(prefix))
    }

    fn at_ms(&self) -> i64 {
        let at = self.ended_at.unwrap_or(self.started_at);
        i64::try_from(at).unwrap_or_default()
    }
}

struct Shot {
    reference: String,
    title: String,
    call: Option<usize>,
}

/// The little that is needed of a session, whose log can be megabytes.
#[derive(Default)]
struct Log {
    /// In their order.
    calls: Vec<Call>,
    /// Those that no earlier call of the session told of.
    shots: Vec<Shot>,
    /// The ids of the steps in the timeline.
    steps: HashSet<String>,
    earlier_sessions: Vec<String>,
    subagent_sessions: Vec<String>,
}

impl Log {
    fn of(session: &AgentSession) -> Result<Self, HarnessError> {
        let mut log = Self {
            steps: shown_steps(session)?,
            earlier_sessions: compacted_from(&session.events).map(str::to_owned).collect(),
            subagent_sessions: project_subagent_tree(&session.events)
                .into_iter()
                .filter_map(|node| node.child_session_id)
                .collect(),
            ..Self::default()
        };
        let mut open: HashMap<(&str, &str), usize> = HashMap::new();
        let mut shown_as: HashMap<&str, String> = HashMap::new();
        for envelope in &session.events {
            let at = envelope.meta.timestamp_unix_ms;
            // A step has the id of what ended it, or of its start while it runs.
            let own = format!("step:{}", envelope.meta.event_id);
            match &envelope.event {
                AgentEvent::ToolCallStarted {
                    turn_id,
                    call_id,
                    name,
                    input,
                } => {
                    if log.steps.contains(&own) {
                        shown_as.insert(call_id, own.clone());
                    }
                    let is_command = matches!(name.as_str(), "terminal.exec" | "terminal.start");
                    open.insert((turn_id, call_id), log.calls.len());
                    log.calls.push(Call {
                        turn_id: turn_id.clone(),
                        name: name.clone(),
                        targets: tool_targets(name, input)
                            .into_iter()
                            .map(str::to_owned)
                            .collect(),
                        command: is_command.then(|| Command::of(input)),
                        started_at: at,
                        ended_at: None,
                        step: own,
                    });
                }
                AgentEvent::ToolCallCompleted {
                    turn_id, call_id, ..
                } => {
                    if log.steps.contains(&own) {
                        shown_as.insert(call_id, own);
                    }
                    let Some(call) = open.remove(&(turn_id.as_str(), call_id.as_str())) else {
                        continue;
                    };
                    let call = &mut log.calls[call];
                    call.ended_at = Some(at);
                    // Calls with the same id can share one step.
                    if let Some(shown) = shown_as.get(call_id.as_str()) {
                        call.step.clone_from(shown);
                    }
                }
                _ => {}
            }
        }
        log.shots = shots(session);
        Ok(log)
    }

    /// The only call that can have done something at that time. `is_told` says which calls were told
    /// to do it.
    fn call_at(
        &self,
        turn_id: &str,
        at: Option<u64>,
        is_told: impl Fn(&Call) -> bool,
    ) -> Option<&Call> {
        let of_turn = || self.calls.iter().filter(|call| call.turn_id == turn_id);
        let last_told = || of_turn().rfind(|call| is_told(call));
        let Some(at) = at else {
            return last_told();
        };
        let running = || of_turn().filter(|call| call.is_running_at(at));
        let told: Vec<_> = running().filter(|call| is_told(call)).collect();
        let others: Vec<_> = running().filter(|call| call.runs_others()).collect();
        match (told.as_slice(), others.as_slice()) {
            ([], []) => last_told(),
            ([only], _) | ([], [only]) => Some(only),
            _ => None,
        }
    }

    /// `None` if the timeline does not show it.
    fn step_of(&self, call: &Call) -> Option<String> {
        self.steps.contains(&call.step).then(|| call.step.clone())
    }
}

fn shown_steps(session: &AgentSession) -> Result<HashSet<String>, HarnessError> {
    let trajectory = LiliaTrajectoryView::from_events(&session.session_id, &session.events);
    let events = project_trajectory_to_timeline_events(
        &ConversationId::new("outputs")?,
        &AgentSessionRef::new(session.session_id.clone())?,
        &[],
        Some(&trajectory),
    );
    let is_step = |event: &TimelineProjectionEvent| event.payload.get("callId").is_some();
    let steps = events.into_iter().filter(is_step);
    Ok(steps.map(|event| event.id.as_str().to_owned()).collect())
}

fn shots(session: &AgentSession) -> Vec<Shot> {
    // Compaction leaves the last messages, and a model may use an id again.
    let mut calls: HashMap<&str, Vec<usize>> = HashMap::new();
    let started = session
        .events
        .iter()
        .filter_map(|envelope| match &envelope.event {
            AgentEvent::ToolCallStarted { call_id, .. } => Some(call_id.as_str()),
            _ => None,
        });
    for (at, call_id) in started.enumerate() {
        calls.entry(call_id).or_default().push(at);
    }
    let results = session
        .messages
        .iter()
        .filter(|message| message.role == AgentRole::Tool);
    let mut paired: VecDeque<(&AgentMessage, Option<usize>)> = VecDeque::new();
    for message in results.rev() {
        let metadata = message.metadata.as_ref();
        let call_id = metadata.and_then(|metadata| metadata.get("call_id")?.as_str());
        let call = call_id.and_then(|id| calls.get_mut(id)?.pop());
        paired.push_front((message, call));
    }
    let mut seen = HashSet::new();
    let mut shots = Vec::new();
    for (message, call) in paired {
        let is_from_browser = message
            .name
            .as_deref()
            .is_some_and(|name| name.starts_with("browser.") || name == PROGRAM_TOOL);
        if !is_from_browser {
            continue;
        }
        for reference in references(&message.content) {
            // Later states of a page keep naming its last screenshot.
            if seen.insert(reference.to_owned()) {
                shots.push(Shot {
                    reference: reference.to_owned(),
                    title: page_title(&message.content, reference),
                    call,
                });
            }
        }
    }
    shots
}

fn references(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices(SCREENSHOT_PREFIX).filter_map(|(at, _)| {
        const NAME_LEN: usize = 64 + ".png".len();
        let reference = text.get(at..at + SCREENSHOT_PREFIX.len() + NAME_LEN)?;
        let name = reference.strip_prefix(SCREENSHOT_PREFIX)?;
        let hash = name.strip_suffix(".png")?;
        hash.bytes()
            .all(|byte| byte.is_ascii_hexdigit())
            .then_some(reference)
    })
}

fn page_title(output: &str, reference: &str) -> String {
    let output: Value = serde_json::from_str(output).unwrap_or_default();
    let field = |name: &str| {
        let page = &output["page"];
        let is_same = page["screenshotArtifact"] == reference;
        let text = page[name].as_str().filter(|_| is_same)?;
        Some(visible_line(text)).filter(|text| !text.is_empty())
    };
    field("title").or_else(|| field("url")).unwrap_or_default()
}

/// Whose log it is, seen from a conversation.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum LogOf {
    Conversation,
    Subagent,
    /// An answer that was replaced. The timeline does not show it.
    Replaced,
}

/// Everything of one conversation.
struct Left {
    is_whole: bool,
    /// With whether the conversation removed them.
    files: Vec<(OutputFile, bool)>,
    screenshots: Vec<OutputScreenshot>,
    /// With what makes two runs the same.
    tests: HashMap<(PathBuf, String), OutputTest>,
}

impl TaskOutputsReader {
    pub fn read(&self, of: &OutputsOf) -> Result<TaskOutputs, HarnessError> {
        let task = match of {
            OutputsOf::Task(task) => Ok(task.clone()),
            OutputsOf::Conversation(id) => {
                let conversation = self.store.get_conversation(id)?;
                conversation.task_id.clone().ok_or(conversation)
            }
        };
        let (task, title, mut conversations) = match task {
            Ok(id) => {
                let title = self.store.get_task(&id)?.title;
                let mut all = self.store.list_conversations()?;
                all.retain(|conversation| conversation.task_id.as_ref() == Some(&id));
                (Some(id), title, all)
            }
            Err(conversation) => (None, conversation.title.clone(), vec![conversation]),
        };
        // A fork copies what its source did; the source comes first.
        conversations.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));

        let mut sessions: HashMap<String, Vec<String>> = HashMap::new();
        let projects: HashSet<_> = conversations.iter().map(|own| &own.project_id).collect();
        for project in projects {
            for (conversation, session) in self.store.sessions_in_project(project)? {
                sessions.entry(conversation).or_default().push(session);
            }
        }

        let mut unreadable = 0;
        let mut made: HashSet<PathBuf> = HashSet::new();
        let mut files: HashMap<PathBuf, (OutputFile, bool)> = HashMap::new();
        let mut screenshots: BTreeMap<String, OutputScreenshot> = BTreeMap::new();
        let mut tests: HashMap<(PathBuf, String), OutputTest> = HashMap::new();
        for conversation in &conversations {
            let sessions = sessions.remove(conversation.id.as_str());
            let Ok(left) = self.left_by(conversation, sessions.unwrap_or_default()) else {
                unreadable += 1;
                continue;
            };
            unreadable += usize::from(!left.is_whole);
            for (file, is_removed) in left.files {
                if file.is_new {
                    made.insert(file.location.clone());
                }
                let known = files.get(&file.location);
                if known.is_none_or(|(known, _)| known.origin.at_ms < file.origin.at_ms) {
                    files.insert(file.location.clone(), (file, is_removed));
                }
            }
            for screenshot in left.screenshots {
                let known = screenshots.get(&screenshot.reference);
                let at = screenshot.origin.at_ms;
                if known.is_none_or(|known| at > 0 && at < known.origin.at_ms) {
                    screenshots.insert(screenshot.reference.clone(), screenshot);
                }
            }
            for (same, test) in left.tests {
                let known = tests.get(&same);
                if known.is_none_or(|known| known.origin.at_ms < test.origin.at_ms) {
                    tests.insert(same, test);
                }
            }
        }

        let mut outputs = TaskOutputs {
            task,
            title: visible_line(&title),
            files: files
                .into_values()
                .filter(|(_, is_removed)| !is_removed)
                .map(|(file, _)| OutputFile {
                    is_new: made.contains(&file.location),
                    ..file
                })
                .collect(),
            screenshots: screenshots.into_values().collect(),
            tests: tests.into_values().collect(),
            unreadable,
        };
        outputs
            .files
            .sort_by(|a, b| newest(&a.origin, &b.origin).then_with(|| a.path.cmp(&b.path)));
        outputs.screenshots.sort_by(|a, b| {
            newest(&a.origin, &b.origin).then_with(|| a.reference.cmp(&b.reference))
        });
        outputs.tests.sort_by(|a, b| {
            newest(&a.origin, &b.origin).then_with(|| a.check.command.cmp(&b.check.command))
        });
        Ok(outputs)
    }

    /// `sessions` are all that it works or worked in.
    fn left_by(
        &self,
        conversation: &ProductConversation,
        mut sessions: Vec<String>,
    ) -> Result<Left, HarnessError> {
        let mut left = Left {
            is_whole: true,
            files: Vec::new(),
            screenshots: Vec::new(),
            tests: HashMap::new(),
        };
        let bindings = self
            .store
            .list_bindings_for_conversation(&conversation.id)?;
        let Some(session) = bindings.first() else {
            return Ok(left);
        };
        let session = session.agent_session.as_str();
        sessions.retain(|replaced| replaced != session);
        let log = self.log(session).unwrap_or_default();
        let logs;
        (logs, left.is_whole) = self.related_logs(session, &sessions);
        let mut sessions: Vec<&str> = sessions.iter().map(String::as_str).collect();
        sessions.insert(0, session);
        let origin = |at_ms: Option<i64>, call: Option<&Call>| OutputOrigin {
            conversation_id: conversation.id.clone(),
            conversation_title: visible_line(&conversation.title),
            at_ms: call
                .map(Call::at_ms)
                .filter(|at| *at > 0)
                .or(at_ms)
                .unwrap_or_default(),
            step: call.and_then(|call| log.step_of(call)),
        };
        let workspace = self.workspace_of(conversation, session);
        let store = self.engine.checkpoint_store();

        let (mut found, is_whole) = store.left_files(&sessions, workspace.as_deref())?;
        left.is_whole &= is_whole;
        drop_ignored(&mut found, &logs);
        for file in found {
            let is_told = |call: &Call| is_target(call, &file);
            let call = log.call_at(&file.turn_id, file.changed_at_unix_ms, is_told);
            let at = file.changed_at_unix_ms.unwrap_or(file.turn_at_unix_ms);
            let output = OutputFile {
                is_missing: !file.location.is_file(),
                location: file.location,
                is_new: file.is_new,
                origin: origin(i64::try_from(at).ok(), call),
                path: visible_line(&file.path),
            };
            left.files.push((output, file.is_removed));
        }

        let browser = self.engine.browser_sessions();
        for (log_of, related) in &logs {
            for shot in &related.shots {
                let Ok(location) = browser.artifacts().resolve_screenshot_path(&shot.reference)
                else {
                    continue;
                };
                let taken_by = shot.call.and_then(|at| related.calls.get(at));
                let at = taken_by.map(Call::at_ms).filter(|at| *at > 0);
                let call = match log_of {
                    LogOf::Conversation => taken_by,
                    // What it does happens during a call of the conversation.
                    LogOf::Subagent => {
                        let at = at.and_then(|at| u64::try_from(at).ok());
                        at.and_then(|at| log.call_running_others(at))
                    }
                    LogOf::Replaced => None,
                };
                let mut origin = origin(at, call);
                origin.at_ms = at.unwrap_or(origin.at_ms);
                left.screenshots.push(OutputScreenshot {
                    is_missing: !location.is_file(),
                    location,
                    reference: shot.reference.clone(),
                    title: shot.title.clone(),
                    origin,
                });
            }
        }

        let commands: HashMap<&str, &Command> = logs
            .iter()
            .flat_map(|(_, log)| log.calls.iter().filter_map(|call| call.command.as_ref()))
            .map(|command| (command.identity.as_str(), command))
            .collect();
        let root = workspace.clone().unwrap_or_default();
        let (runs, is_whole) = store.test_runs(&sessions)?;
        left.is_whole &= is_whole;
        for run in runs {
            let started_at = run.at_unix_ms.filter(|_| run.is_start_known);
            let is_told = |call: &Call| {
                let command = call.command.as_ref();
                command.is_some_and(|command| command.identity == run.identity)
            };
            let call = log.call_at(&run.turn_id, started_at, is_told);
            let origin = origin(run.at_unix_ms.and_then(|at| i64::try_from(at).ok()), call);
            let TestRun {
                identity, check, ..
            } = run;
            let (place, program) = match commands.get(identity.as_str()) {
                Some(command) => (
                    directory_in(&root, &command.directory),
                    command.program.clone(),
                ),
                None => (root.clone(), identity),
            };
            let directory = place.strip_prefix(&root).unwrap_or(&place);
            let directory = visible_line(&directory.display().to_string());
            let same = (place.clone(), program);
            let known = left.tests.get(&same);
            if known.is_none_or(|known| known.origin.at_ms <= origin.at_ms) {
                let test = OutputTest {
                    check,
                    directory: Some(directory).filter(|directory| !directory.is_empty()),
                    origin,
                };
                left.tests.insert(same, test);
            }
        }
        Ok(left)
    }

    /// The oldest first, and whether all were read. A session that is gone tells nothing.
    fn related_logs(&self, session: &str, replaced: &[String]) -> (Vec<(LogOf, Arc<Log>)>, bool) {
        let mut is_whole = true;
        let mut visited = HashSet::new();
        let mut logs = Vec::new();
        let own = VecDeque::from([(LogOf::Conversation, session.to_owned())]);
        let replaced = replaced.iter().map(|id| (LogOf::Replaced, id.clone()));
        // What the conversation still shows says more about where something came from.
        for mut queue in [own, replaced.collect()] {
            while let Some((log_of, id)) = queue.pop_front() {
                if !visited.insert(id.clone()) {
                    continue;
                }
                let Ok(log) = self.log(&id) else {
                    is_whole = false;
                    continue;
                };
                let earlier = log.earlier_sessions.iter().map(|id| (log_of, id));
                let subagents = log.subagent_sessions.iter();
                let subagents = subagents.map(|id| (log_of.max(LogOf::Subagent), id));
                queue.extend(earlier.chain(subagents).map(|(of, id)| (of, id.clone())));
                logs.push((log_of, log));
            }
        }
        logs.reverse();
        logs.sort_by_key(|(log_of, _)| *log_of);
        (logs, is_whole)
    }

    fn log(&self, session_id: &str) -> Result<Arc<Log>, HarnessError> {
        let logs = || self.logs.lock().unwrap_or_else(PoisonError::into_inner);
        let known = logs().get(session_id).cloned();
        let sequence = known.as_ref().map(|(sequence, _)| *sequence);
        let persistence = self.engine.persistence();
        let (sequence, session) = match persistence.session_after(session_id, sequence)? {
            SessionSince::Missing => return Ok(Arc::default()),
            SessionSince::Same => return Ok(known.map(|(_, log)| log).unwrap_or_default()),
            SessionSince::Changed { sequence, session } => (sequence, session),
        };
        let log = Arc::new(Log::of(&session)?);
        logs().insert(session_id.to_owned(), (sequence, Arc::clone(&log)));
        Ok(log)
    }

    fn workspace_of(&self, conversation: &ProductConversation, session: &str) -> Option<PathBuf> {
        if let Ok(sandbox) = self.engine.resolve_workspace_sandbox(Some(session)) {
            return Some(sandbox.root().to_path_buf());
        }
        let project = self.store.get_project(&conversation.project_id).ok()?;
        Some(PathBuf::from(project.workspace_path?))
    }
}

impl Log {
    fn call_running_others(&self, at: u64) -> Option<&Call> {
        let mut calls = self
            .calls
            .iter()
            .filter(|call| call.is_running_at(at) && call.runs_others());
        calls.next().filter(|_| calls.next().is_none())
    }
}

/// Two spellings of a directory give the same path.
fn directory_in(root: &Path, directory: &str) -> PathBuf {
    let place = root.join(directory);
    if let (Ok(place), Ok(real_root)) = (place.canonicalize(), root.canonicalize()) {
        return match place.strip_prefix(&real_root) {
            Ok(inside) => root.components().chain(inside.components()).collect(),
            Err(_) => place,
        };
    }
    let mut plain = PathBuf::new();
    for part in place.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                plain.pop();
            }
            part => plain.push(part),
        }
    }
    plain
}

fn newest(a: &OutputOrigin, b: &OutputOrigin) -> std::cmp::Ordering {
    b.at_ms.cmp(&a.at_ms)
}

fn is_target(call: &Call, file: &LeftFile) -> bool {
    call.targets.iter().any(|target| {
        let target = Path::new(target);
        let target = target.strip_prefix(&file.root).unwrap_or(target);
        target.components().eq(Path::new(&file.path).components())
            || target
                .strip_prefix(".")
                .is_ok_and(|target| target == Path::new(&file.path))
    })
}

/// What a command generated under an ignored path is not a result, unless the agent was to write it.
fn drop_ignored(files: &mut Vec<LeftFile>, logs: &[(LogOf, Arc<Log>)]) {
    let is_told = |file: &LeftFile| {
        let mut calls = logs.iter().flat_map(|(_, log)| &log.calls);
        calls.any(|call| is_target(call, file))
    };
    let mut made: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
    for file in files.iter().filter(|file| file.is_new && !is_told(file)) {
        let paths = made.entry(file.root.clone()).or_default();
        paths.push(file.path.clone());
    }
    let mut ignored = HashSet::new();
    for (root, paths) in made {
        let Ok(sandbox) = WorkspaceSandbox::new(&root) else {
            continue;
        };
        let paths = git_ignored_paths(&sandbox, paths.iter().map(String::as_str));
        let paths = paths.unwrap_or_default().into_iter();
        ignored.extend(paths.map(|path| (root.clone(), path)));
    }
    files.retain(|file| !ignored.contains(&(file.root.clone(), file.path.clone())));
}

impl LiliaHarnessRuntime {
    pub fn task_outputs_reader(&self) -> TaskOutputsReader {
        TaskOutputsReader {
            store: self.shared_product_store(),
            engine: self.shared_engine(),
            logs: Arc::default(),
        }
    }
}
