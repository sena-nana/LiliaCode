//! What a turn left behind, fixed at its end. See `docs/design/v1-product-plan.md` section 3.4.

mod commands;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, SystemTime};

use lilia_contracts::ConversationId;
use lilia_plugin_coding::{DiffLine, git_ignored_paths, parse_unified_diff};
use lilia_plugin_terminal::{TerminalExecOutput, TerminalExecRequest};
use lilia_storage::SqliteProductStore;
use mutsuki_agent_contracts::{
    AgentEvent, AgentEventEnvelope, AgentRunRequest, AgentRunResult, AgentRunStatus, AgentUsage,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::answered_by::{AnsweredBy, PricedModel, by_answering_model};
use crate::checkpoint::{
    WorkspaceCheckpointStore, render_unified_diff, sha256_hex, unix_ms, write_file_atomic,
};
use crate::conversation_changes::read_current;
use crate::engine::LiliaAgentEngine;
use crate::session_digest::UsageIncreases;
use crate::subagent::{SubagentModel, project_subagent_tree};
use crate::todo::TodoStatus;
use crate::usage_stats::usage_cost_usd;
use crate::{HarnessError, LiliaHarnessRuntime};

const RECORD_FILE_NAME: &str = "summary.json";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TurnSummary {
    pub turn_id: String,
    /// Time the turn was running, without waiting for the user.
    pub duration_ms: u64,
    /// `None` when the usage or a price is not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    pub files_changed: usize,
    pub added_lines: usize,
    pub removed_lines: usize,
    /// Some files could not be compared, so more may have changed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
    /// Test and check commands in the order they ran. A repeated command keeps its newest result.
    pub checks: Vec<TurnCheck>,
    /// Any command, also one that is not in `checks`. Older records do not tell.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ran_commands: bool,
    /// Older records do not tell.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub took_screenshot: bool,
    pub unfinished_todos: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheck {
    pub command: String,
    pub kind: CheckKind,
    pub outcome: CheckOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<TestCount>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    Tests,
    /// Linting, type checking or building.
    Checks,
    TestsAndChecks,
    /// A task of the project such as `verify`, which may include tests.
    Composite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckOutcome {
    Passed,
    Failed,
    /// Stopped, timed out or still running when the turn ended.
    Unfinished,
    /// It ended, but its exit code does not tell the result, as in `cargo test | tail`.
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestCount {
    pub passed: u64,
    pub failed: u64,
}

/// Kept from the first command on, so a turn that waits for the user survives a restart.
#[derive(Default, Serialize, Deserialize)]
struct TurnRecord {
    turn_id: String,
    active_ms: u64,
    /// Older records do not tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended_at_unix_ms: Option<u64>,
    commands: Vec<CommandRecord>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    took_screenshot: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summary: Option<TurnSummary>,
}

#[derive(Serialize, Deserialize)]
struct CommandRecord {
    call: String,
    /// The same for a repeated command.
    identity: String,
    /// Empty in records made before it was kept.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    text: String,
    /// Ran in the directory of a subagent, not in the one of the turn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    elsewhere: bool,
    running: bool,
    /// Older records do not tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    started_at_unix_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    process_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    check: Option<TurnCheck>,
    success_is_proof: bool,
    failure_is_proof: bool,
}

/// `terminal.exec` and `terminal.start` share these fields and differ in others.
fn requested_command(input: &Value) -> TerminalExecRequest {
    let field = |name: &str| input.get(name).cloned().unwrap_or_default();
    TerminalExecRequest {
        args: serde_json::from_value(field("args")).unwrap_or_default(),
        ..TerminalExecRequest::new(field("program").as_str().unwrap_or_default())
    }
}

/// The same for calls that are told the same command and directory.
pub(crate) fn command_identity(input: &Value) -> String {
    let field = |name: &str| input.get(name).cloned().unwrap_or_default();
    let identity = Value::from(vec![field("program"), field("args"), field("cwd")]);
    sha256_hex(identity.to_string().as_bytes())
}

/// The same for calls that run the same command, in any directory.
pub(crate) fn program_identity(input: &Value) -> String {
    let request = requested_command(input);
    let identity = Value::from(vec![Value::from(request.program), request.args.into()]);
    sha256_hex(identity.to_string().as_bytes())
}

/// A command with tests that a turn ran in its own directory.
pub(crate) struct TestRun {
    pub(crate) turn_id: String,
    /// See [`command_identity`].
    pub(crate) identity: String,
    pub(crate) check: TurnCheck,
    /// When it started, or when its turn ended in older records.
    pub(crate) at_unix_ms: Option<u64>,
    pub(crate) is_start_known: bool,
}

/// The command a tool call would run, as the user would type it.
pub(crate) fn command_of_call(tool: &str, input: &Value) -> Option<String> {
    let runs_program = matches!(tool, "terminal.exec" | "terminal.start");
    let request = runs_program.then(|| requested_command(input))?;
    (!request.program.is_empty()).then(|| commands::display(&request))
}

impl CommandRecord {
    fn finish(&mut self, exit_code: Option<i32>, output: Option<&str>) {
        self.running = false;
        let Some(check) = &mut self.check else {
            return;
        };
        let count = output
            .filter(|_| matches!(check.kind, CheckKind::Tests | CheckKind::TestsAndChecks))
            .and_then(commands::test_count);
        let failure_is_proof = count.is_some_and(|count| count.failed > 0)
            || (self.failure_is_proof && !output.is_some_and(commands::cannot_change_directory));
        // A filter that matches nothing also succeeds.
        let ran_nothing = count.is_some_and(|count| count.passed + count.failed == 0);
        check.outcome = match exit_code {
            None => CheckOutcome::Unfinished,
            Some(0) if ran_nothing => CheckOutcome::Unknown,
            Some(0) if self.success_is_proof => CheckOutcome::Passed,
            Some(code) if code != 0 && failure_is_proof => CheckOutcome::Failed,
            Some(_) => CheckOutcome::Unknown,
        };
        check.count = count.filter(|count| match check.outcome {
            CheckOutcome::Passed => count.failed == 0,
            CheckOutcome::Failed => count.failed > 0,
            CheckOutcome::Unfinished | CheckOutcome::Unknown => false,
        });
    }
}

impl WorkspaceCheckpointStore {
    /// `call` identifies the tool call until [`Self::record_command_end`].
    pub(crate) fn record_command_start(
        &self,
        session_id: &str,
        turn_id: &str,
        call: &str,
        tool_name: &str,
        input: &Value,
        elsewhere: bool,
    ) {
        if !matches!(tool_name, "terminal.exec" | "terminal.start") {
            return;
        }
        let request = requested_command(input);
        let recognized = commands::recognize(&request);
        let command = CommandRecord {
            call: call.to_owned(),
            identity: command_identity(input),
            text: commands::full(&request),
            elsewhere,
            running: true,
            started_at_unix_ms: Some(unix_ms(SystemTime::now())),
            process_id: None,
            success_is_proof: recognized.as_ref().is_some_and(|c| c.success_is_proof),
            failure_is_proof: recognized.as_ref().is_some_and(|c| c.failure_is_proof),
            check: recognized.map(|recognized| TurnCheck {
                command: commands::display(&request),
                kind: recognized.kind,
                outcome: CheckOutcome::Unfinished,
                count: None,
            }),
        };
        self.update_record(session_id, turn_id, |record| {
            record.commands.push(command);
            true
        });
    }

    /// `output` is `None` when the tool failed, which means that the command did not run.
    pub(crate) fn record_command_end(
        &self,
        session_id: &str,
        turn_id: &str,
        call: &str,
        tool_name: &str,
        output: Option<&Value>,
    ) {
        if !matches!(
            tool_name,
            "terminal.exec" | "terminal.start" | "terminal.read" | "terminal.stop"
        ) {
            return;
        }
        let text = |name: &str| output.and_then(|o| o.get(name)).and_then(Value::as_str);
        let flag = |name: &str| {
            output
                .and_then(|o| o.get(name))
                .is_some_and(|value| value == true)
        };
        let process_id = text("process_id");
        self.update_record(session_id, turn_id, |record| {
            let Some(index) = record.commands.iter().rposition(|command| {
                command.running
                    && match tool_name {
                        "terminal.read" | "terminal.stop" => {
                            process_id.is_some() && command.process_id.as_deref() == process_id
                        }
                        _ => command.call == call,
                    }
            }) else {
                return false;
            };
            let Some(output) = output else {
                record.commands.remove(index);
                return true;
            };
            let command = &mut record.commands[index];
            if tool_name == "terminal.exec" {
                match TerminalExecOutput::deserialize(output) {
                    Ok(done) => command.finish(
                        done.exit_code
                            .filter(|_| !done.timed_out && !done.cancelled),
                        (!done.truncated)
                            .then(|| format!("{}\n{}", done.stdout, done.stderr))
                            .as_deref(),
                    ),
                    Err(_) => command.finish(None, None),
                }
            } else {
                command.process_id = process_id.map(str::to_owned);
                if !flag("running") {
                    let exit_code = output
                        .get("exit_code")
                        .and_then(Value::as_i64)
                        .and_then(|code| i32::try_from(code).ok());
                    command.finish(exit_code.filter(|_| !flag("stopped")), None);
                }
            }
            true
        });
    }

    /// What a turn and its subagents ran, repeated commands once. An error when that is not known.
    pub(crate) fn commands_of_turn(
        &self,
        session_id: &str,
        turn_id: &str,
    ) -> Result<Vec<String>, HarnessError> {
        let path = self.turn_dir(session_id, turn_id)?.join(RECORD_FILE_NAME);
        let commands = read_record(&path)?.map_or_else(Vec::new, |record| record.commands);
        let mut texts: Vec<String> = Vec::new();
        for command in commands {
            let text = match command.check {
                Some(check) if command.text.is_empty() => check.command,
                _ => command.text,
            };
            if text.is_empty() || !texts.contains(&text) {
                texts.push(text);
            }
        }
        Ok(texts)
    }

    pub(crate) fn turn_ended_at(&self, session_id: &str, turn_id: &str) -> Option<u64> {
        let dir = self.turn_dir(session_id, turn_id).ok()?;
        read_record(&dir.join(RECORD_FILE_NAME))
            .ok()??
            .ended_at_unix_ms
    }

    fn update_record(
        &self,
        session_id: &str,
        turn_id: &str,
        change: impl FnOnce(&mut TurnRecord) -> bool,
    ) {
        let Ok(dir) = self.turn_dir(session_id, turn_id) else {
            return;
        };
        let Ok(_guard) = self.lock_io() else {
            return;
        };
        let path = dir.join(RECORD_FILE_NAME);
        // Starting anew would claim that nothing ran before.
        let Ok(known) = read_record(&path) else {
            return;
        };
        let mut record = known.unwrap_or_else(|| TurnRecord {
            turn_id: turn_id.to_owned(),
            ..TurnRecord::default()
        });
        if change(&mut record)
            && let Ok(encoded) = serde_json::to_vec(&record)
            && fs::create_dir_all(&dir).is_ok()
        {
            // The turn must not fail because its summary cannot be written.
            let _ = write_file_atomic(&path, &encoded);
        }
    }

    fn read_records(
        &self,
        session_id: &str,
    ) -> Result<Vec<Result<TurnRecord, HarnessError>>, HarnessError> {
        let entries = match fs::read_dir(self.session_dir(session_id)?) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut records = Vec::new();
        for entry in entries {
            records.extend(read_record(&entry?.path().join(RECORD_FILE_NAME)).transpose());
        }
        Ok(records)
    }

    /// A screenshot stays the one of its page, so later calls name it as well.
    pub(crate) fn record_screenshot(
        &self,
        session_id: &str,
        turn_id: &str,
        (tool_name, input): (&str, &Value),
        output: Option<&Value>,
    ) {
        let is_taken = tool_name == "browser.act"
            && input["action"] == "screenshot"
            && output.is_some_and(|output| output["page"]["screenshotArtifact"].is_string());
        if is_taken {
            self.update_record(session_id, turn_id, |record| {
                !std::mem::replace(&mut record.took_screenshot, true)
            });
        }
    }

    /// The commands with tests that have ended, or whose turn has. `sessions` are those of one
    /// conversation: the one it works in now comes first, and the replaced ones hold copies of the
    /// same turns. Also returns whether all records were read.
    pub(crate) fn test_runs(
        &self,
        sessions: &[&str],
    ) -> Result<(Vec<TestRun>, bool), HarnessError> {
        let mut records = BTreeMap::new();
        let mut is_whole = true;
        for session in sessions {
            for record in self.read_records(session)? {
                match record {
                    Ok(record) => {
                        records.entry(record.turn_id.clone()).or_insert(record);
                    }
                    Err(_) => is_whole = false,
                }
            }
        }
        let mut runs = Vec::new();
        for record in records.into_values() {
            for command in record.commands {
                let is_going_on = command.running && record.ended_at_unix_ms.is_none();
                let has_tests = |check: &TurnCheck| check.kind != CheckKind::Checks;
                if let Some(check) = command.check.filter(has_tests)
                    && !command.elsewhere
                    && !is_going_on
                {
                    runs.push(TestRun {
                        turn_id: record.turn_id.clone(),
                        identity: command.identity,
                        check,
                        at_unix_ms: command.started_at_unix_ms.or(record.ended_at_unix_ms),
                        is_start_known: command.started_at_unix_ms.is_some(),
                    });
                }
            }
        }
        Ok((runs, is_whole))
    }

    fn turn_summaries(
        &self,
        session_id: &str,
    ) -> Result<BTreeMap<String, TurnSummary>, HarnessError> {
        let mut summaries = BTreeMap::new();
        for record in self.read_records(session_id)? {
            if let Ok(TurnRecord {
                summary: Some(summary),
                ..
            }) = record
            {
                summaries.insert(summary.turn_id.clone(), summary);
            }
        }
        Ok(summaries)
    }
}

/// Copies the record of one turn. The caller holds the store lock.
pub(crate) fn clone_turn_record(
    store: &WorkspaceCheckpointStore,
    source_turn_dir: &Path,
    target_session_id: &str,
    allowed_turn_ids: Option<&BTreeSet<String>>,
) -> Result<(), HarnessError> {
    let source = source_turn_dir.join(RECORD_FILE_NAME);
    let Some(name) = source_turn_dir.file_name().filter(|_| source.is_file()) else {
        return Ok(());
    };
    let session_dir = store.session_dir(target_session_id)?;
    let target_dir = session_dir.join(name);
    let is_allowed = |allowed: &BTreeSet<String>| {
        let dirs = allowed
            .iter()
            .map(|id| store.turn_dir(target_session_id, id));
        dirs.flatten().any(|dir| dir == target_dir)
    };
    if !allowed_turn_ids.is_none_or(is_allowed) {
        return Ok(());
    }
    let target = target_dir.join(RECORD_FILE_NAME);
    if !target.exists() {
        fs::create_dir_all(&target_dir)?;
        write_file_atomic(&target, &fs::read(source)?)?;
    }
    Ok(())
}

fn read_record(path: &Path) -> Result<Option<TurnRecord>, HarnessError> {
    match fs::read(path) {
        Ok(record) => Ok(Some(serde_json::from_slice(&record)?)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[derive(Default)]
struct TurnChangeTotals {
    files: usize,
    added_lines: usize,
    removed_lines: usize,
    incomplete: bool,
}

impl LiliaAgentEngine {
    /// Runs when `run_turn` returns. A turn that waits for the user has not ended yet.
    pub(crate) fn settle_turn_summary(
        &self,
        request: &AgentRunRequest,
        ran_for: Duration,
        result: &Result<AgentRunResult, HarnessError>,
    ) {
        let (Some(session_id), Some(turn_id)) =
            (request.session_id.as_deref(), request.turn_id.as_deref())
        else {
            return;
        };
        let waits_for_user = result.as_ref().is_ok_and(|run| {
            matches!(
                run.status,
                AgentRunStatus::WaitingApproval | AgentRunStatus::WaitingInteraction
            )
        });
        let changes = if waits_for_user {
            TurnChangeTotals::default()
        } else {
            self.turn_change_totals(session_id, turn_id)
                .unwrap_or(TurnChangeTotals {
                    incomplete: true,
                    ..TurnChangeTotals::default()
                })
        };
        // Usage of the last request is missing when the turn was cut short.
        let cost_usd = match result {
            Ok(run)
                if matches!(
                    run.status,
                    AgentRunStatus::Completed | AgentRunStatus::BudgetExceeded
                ) =>
            {
                self.turn_cost_usd(request, session_id, turn_id)
            }
            _ => None,
        };
        let ran_ms = u64::try_from(ran_for.as_millis()).unwrap_or(u64::MAX);
        self.checkpoint_store()
            .update_record(session_id, turn_id, |record| {
                record.active_ms = record.active_ms.saturating_add(ran_ms);
                if waits_for_user {
                    return true;
                }
                record.ended_at_unix_ms = Some(unix_ms(SystemTime::now()));
                let mut commands = record.commands.iter().filter(|c| !c.elsewhere).peekable();
                let ran_commands = commands.peek().is_some();
                if changes.files == 0
                    && !changes.incomplete
                    && !ran_commands
                    && !record.took_screenshot
                {
                    return false;
                }
                let mut checks: Vec<(&str, TurnCheck)> = Vec::new();
                for command in commands {
                    if let Some(check) = &command.check {
                        checks.retain(|(identity, _)| *identity != command.identity);
                        checks.push((&command.identity, check.clone()));
                    }
                }
                let checks = checks.into_iter().map(|(_, check)| check).collect();
                record.summary = Some(TurnSummary {
                    turn_id: turn_id.to_owned(),
                    duration_ms: record.active_ms,
                    cost_usd,
                    files_changed: changes.files,
                    added_lines: changes.added_lines,
                    removed_lines: changes.removed_lines,
                    incomplete: changes.incomplete,
                    checks,
                    ran_commands,
                    took_screenshot: record.took_screenshot,
                    unfinished_todos: self.unfinished_todos(session_id),
                });
                true
            });
    }

    /// Files that differ from before the turn, with their added and removed lines.
    fn turn_change_totals(
        &self,
        session_id: &str,
        turn_id: &str,
    ) -> Result<TurnChangeTotals, HarnessError> {
        let (touches, mut incomplete) = self
            .checkpoint_store()
            .first_touches(session_id, Some(turn_id))?;
        if touches.is_empty() {
            return Ok(TurnChangeTotals {
                incomplete,
                ..TurnChangeTotals::default()
            });
        }
        let sandbox = self.resolve_workspace_sandbox(Some(session_id))?;
        let mut changed = Vec::new();
        for (path, touch) in touches {
            match read_current(&sandbox, &path) {
                Ok(after) if touch.before != after => changed.push((path, touch.before, after)),
                Ok(_) => {}
                Err(_) => incomplete = true,
            }
        }
        let created = changed
            .iter()
            .filter(|(_, before, _)| before.is_none())
            .map(|(path, ..)| path.as_str());
        let ignored = git_ignored_paths(&sandbox, created).unwrap_or_default();
        changed.retain(|(path, ..)| !ignored.contains(path));

        // The same content under another name is one file, and no line of it changed.
        let mut new_files: Vec<_> = changed
            .extract_if(.., |(_, before, _)| before.is_none())
            .collect();
        let mut renamed = 0;
        changed.retain(|(_, before, after)| {
            let is_gone = after.is_none() && before.as_ref().is_some_and(|b| !b.is_empty());
            let same = is_gone.then(|| {
                let is_same = |new: &(String, _, _)| new.2 == *before;
                new_files.iter().position(is_same)
            });
            if let Some(index) = same.flatten() {
                new_files.swap_remove(index);
                renamed += 1;
                return false;
            }
            true
        });
        changed.append(&mut new_files);

        let (mut added, mut removed) = (0, 0);
        for (path, before, after) in &changed {
            let diff = render_unified_diff(path, before.as_deref(), after.as_deref());
            for line in parse_unified_diff(&diff)
                .iter()
                .flat_map(|file| &file.hunks)
                .flat_map(|hunk| &hunk.lines)
            {
                match line {
                    DiffLine::Added(_) => added += 1,
                    DiffLine::Removed(_) => removed += 1,
                    _ => {}
                }
            }
        }
        Ok(TurnChangeTotals {
            files: changed.len() + renamed,
            added_lines: added,
            removed_lines: removed,
            incomplete,
        })
    }

    fn unfinished_todos(&self, session_id: &str) -> Vec<String> {
        self.conversation_id_for_session(session_id)
            .map(|conversation| self.todos().list(&conversation))
            .unwrap_or_default()
            .into_iter()
            .filter(|item| item.status != TodoStatus::Completed)
            .map(|item| item.content)
            .collect()
    }

    fn turn_cost_usd(
        &self,
        request: &AgentRunRequest,
        session_id: &str,
        turn_id: &str,
    ) -> Option<f64> {
        let events = self.get_session(session_id).ok()?.events;
        let conversation = self.conversation_id_for_session(session_id);
        let (provider, model) = self.resolve_effective_provider_and_model(
            &request.profile_id,
            conversation.as_ref(),
            request.provider_hint.as_deref(),
            request.model.as_deref(),
        );
        let protocol = provider
            .as_deref()
            .and_then(|provider| self.protocol_for_provider(provider));
        let model = (model, protocol);
        let mut cost = self.cost_of(usage_by_turn(&events).get(turn_id)?, &model)?;

        let (own, other): (Vec<_>, Vec<_>) = events
            .into_iter()
            .filter(|envelope| matches!(envelope.event, AgentEvent::SubAgentStatus { .. }))
            .partition(|envelope| {
                matches!(&envelope.event, AgentEvent::SubAgentStatus { turn_id: turn, .. }
                    if turn == turn_id)
            });
        let children = |events: &[AgentEventEnvelope]| -> BTreeSet<Option<String>> {
            project_subagent_tree(events)
                .into_iter()
                .map(|node| node.child_session_id)
                .collect()
        };
        let earlier = children(&other);
        for child in children(&own) {
            // Which part of a continued subagent belongs to this turn is not recorded.
            if earlier.contains(&child) {
                return None;
            }
            let child = self.get_session(&child?).ok()?;
            let complete = !child.events.iter().any(|envelope| {
                matches!(
                    envelope.event,
                    AgentEvent::Failed { .. } | AgentEvent::Cancelled { .. }
                )
            });
            let usage = usage_by_turn(&child.events);
            if usage.is_empty() || !complete {
                return None;
            }
            let child_model = self.priced_subagent_model(&SubagentModel::of(&child), model.clone());
            for usage in usage.values() {
                cost += self.cost_of(usage, &child_model)?;
            }
        }
        Some(cost)
    }

    fn cost_of(&self, usage: &[AnsweredUsage], otherwise: &PricedModel) -> Option<f64> {
        let shares = usage.iter().map(|(answered_by, usage)| {
            let (model, protocol) = self.answering_model(answered_by.as_ref(), otherwise);
            usage_cost_usd(protocol.as_deref(), model.as_deref(), usage)
        });
        shares.sum::<Option<f64>>().filter(|cost| *cost > 0.0)
    }
}

type AnsweredUsage = (Option<AnsweredBy>, AgentUsage);

fn usage_by_turn(events: &[AgentEventEnvelope]) -> BTreeMap<&str, Vec<AnsweredUsage>> {
    let mut increases = UsageIncreases::default();
    let mut usage: BTreeMap<&str, Vec<AnsweredUsage>> = BTreeMap::new();
    for envelope in events {
        if let AgentEvent::Usage { turn_id, .. } = &envelope.event
            && let Some(increase) = increases.next(envelope)
        {
            let shares = by_answering_model(envelope, increase);
            usage.entry(turn_id).or_default().extend(shares);
        }
    }
    usage
}

impl LiliaHarnessRuntime {
    /// Summaries of the turns of `conversation` that changed files, ran commands or took
    /// screenshots, by turn.
    pub fn turn_summaries(
        &self,
        conversation: &ConversationId,
    ) -> Result<BTreeMap<String, TurnSummary>, HarnessError> {
        turn_summaries(self.product_store(), self.engine(), conversation)
    }
}

pub(crate) fn turn_summaries(
    store: &SqliteProductStore,
    engine: &LiliaAgentEngine,
    conversation: &ConversationId,
) -> Result<BTreeMap<String, TurnSummary>, HarnessError> {
    match store.list_bindings_for_conversation(conversation)?.first() {
        Some(binding) => engine
            .checkpoint_store()
            .turn_summaries(binding.agent_session.as_str()),
        None => Ok(BTreeMap::new()),
    }
}
