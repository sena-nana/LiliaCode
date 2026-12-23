//! Runs an agent against small tasks in throwaway workspaces and checks what it left behind.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use lilia_storage::{HomeWriter, LiliaDataPaths, WriterRole};
use mutsuki_agent_contracts::{AgentRole, AgentRunStatus};
use serde::{Deserialize, Serialize};

use crate::{
    CommandIsolationPrefs, HarnessError, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode,
    LiliaPermissionMode, LiliaProviderConfig, isolation_support,
};

const COMMAND_CHECK_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvalCase {
    pub id: String,
    pub prompt: String,
    /// Workspace before the run, by relative path.
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    /// Files added after the run and before the checks, such as acceptance tests.
    #[serde(default)]
    pub after: BTreeMap<String, String>,
    pub checks: Vec<EvalCheck>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum EvalCheck {
    FileContains(FileText),
    FileLacks(FileText),
    FileEquals(FileText),
    /// The file still has its initial content.
    Unchanged(String),
    /// The command succeeds in the workspace.
    Command(CommandCheck),
    /// The final answer mentions the text.
    ReplyContains(String),
    MaxToolCalls(usize),
}

#[derive(Clone, Debug, Deserialize)]
pub struct FileText {
    pub path: String,
    pub text: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct CommandCheck {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct EvalOutcome {
    pub case_id: String,
    pub passed: bool,
    pub failures: Vec<String>,
    pub tool_calls: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: Option<f64>,
    pub duration_ms: u64,
}

impl EvalCase {
    pub fn load(path: &Path) -> Result<Self, HarnessError> {
        serde_json::from_str(&std::fs::read_to_string(path)?).map_err(|err| {
            HarnessError::Agent(format!("invalid eval case {}: {err}", path.display()))
        })
    }

    /// Runs the case once. `scratch` must be an empty directory the caller cleans up.
    pub fn run(
        &self,
        scratch: &Path,
        provider: LiliaProviderConfig,
        provider_id: &str,
        cost_limit_usd: Option<f64>,
    ) -> Result<EvalOutcome, HarnessError> {
        let workspace = scratch.join("workspace");
        std::fs::create_dir_all(&workspace)?;
        write_files(&workspace, &self.files)?;
        let home = LiliaDataPaths::from_home(scratch.join("home"));
        let runtime = LiliaHarnessRuntime::open_with_options(
            HomeWriter::acquire(&home, WriterRole::Command)?,
            LiliaMode::Code,
            LiliaHarnessOptions {
                workspace_root: Some(workspace.clone()),
                providers: vec![provider],
                default_provider_id: Some(provider_id.to_owned()),
                ..Default::default()
            },
        )?;
        if isolation_support().is_available() {
            runtime.set_command_isolation(CommandIsolationPrefs {
                enabled: true,
                ..Default::default()
            })?;
        }
        let conversation = runtime.create_conversation(None, &self.id)?;
        runtime.set_conversation_lilia_permission_mode(
            &conversation.id,
            LiliaPermissionMode::Bypass,
        )?;
        runtime.set_conversation_cost_limit_usd(&conversation.id, cost_limit_usd)?;

        let started = Instant::now();
        let run = runtime.run_conversation_prompt(&conversation.id, &self.prompt);
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut failures = Vec::new();
        match &run {
            Ok(result) if result.status == AgentRunStatus::Completed => {}
            Ok(result) => failures.push(format!("run ended as {:?}", result.status)),
            Err(err) => failures.push(format!("run failed: {err}")),
        }

        let messages = runtime
            .conversation_messages(&conversation.id)
            .unwrap_or_default();
        let trajectory = runtime.conversation_trajectory(&conversation.id)?;
        let reply = messages
            .iter()
            .rev()
            .find(|message| message.role == AgentRole::Assistant)
            .map(|message| message.content.as_str())
            .unwrap_or_default();
        let tool_calls = messages
            .iter()
            .filter(|message| message.role == AgentRole::Tool)
            .count();
        write_files(&workspace, &self.after)?;
        failures.extend(
            self.checks
                .iter()
                .filter_map(|check| self.failure(check, &workspace, reply, tool_calls)),
        );
        Ok(EvalOutcome {
            case_id: self.id.clone(),
            passed: failures.is_empty(),
            failures,
            tool_calls,
            input_tokens: trajectory.metrics.usage.input_tokens,
            output_tokens: trajectory.metrics.usage.output_tokens,
            cost_usd: trajectory.total_cost_usd(),
            duration_ms,
        })
    }

    fn failure(
        &self,
        check: &EvalCheck,
        workspace: &Path,
        reply: &str,
        tool_calls: usize,
    ) -> Option<String> {
        let read = |path: &str| std::fs::read_to_string(workspace.join(path)).unwrap_or_default();
        match check {
            EvalCheck::FileContains(want) => (!read(&want.path).contains(&want.text))
                .then(|| format!("{} lacks `{}`", want.path, want.text)),
            EvalCheck::FileLacks(want) => (!workspace.join(&want.path).exists()
                || read(&want.path).contains(&want.text))
            .then(|| format!("{} is gone or still has `{}`", want.path, want.text)),
            EvalCheck::FileEquals(want) => (normalize(&read(&want.path)) != normalize(&want.text))
                .then(|| format!("{} differs from the expected content", want.path)),
            EvalCheck::Unchanged(path) => {
                (self.files.get(path) != Some(&read(path))).then(|| format!("{path} was changed"))
            }
            EvalCheck::Command(command) => run_command_check(command, workspace).err(),
            EvalCheck::ReplyContains(text) => {
                (!reply.contains(text)).then(|| format!("the answer does not mention `{text}`"))
            }
            EvalCheck::MaxToolCalls(limit) => (tool_calls > *limit)
                .then(|| format!("{tool_calls} tool calls, expected at most {limit}")),
        }
    }
}

fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n").trim_end().to_owned()
}

fn write_files(workspace: &Path, files: &BTreeMap<String, String>) -> Result<(), HarnessError> {
    for (relative, content) in files {
        let path = PathBuf::from(relative);
        if !path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(HarnessError::Agent(format!(
                "eval file `{relative}` must stay inside the workspace"
            )));
        }
        let target = workspace.join(path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(target, content)?;
    }
    Ok(())
}

fn run_command_check(check: &CommandCheck, workspace: &Path) -> Result<(), String> {
    let name = &check.program;
    let mut child = Command::new(name)
        .args(&check.args)
        .current_dir(workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("`{name}` did not start: {err}"))?;
    let deadline = Instant::now() + COMMAND_CHECK_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("`{name}` ended with {status}")),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("`{name}` timed out"));
            }
            Err(err) => return Err(format!("`{name}` could not be awaited: {err}")),
        }
    }
}
