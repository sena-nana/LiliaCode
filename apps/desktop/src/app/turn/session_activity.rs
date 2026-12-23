use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use lilia_contracts::ConversationId;
use lilia_harness::{
    HarnessError, LiliaHarnessRuntime, LiliaMode, PermissionDecisionKind, ProcessInfo,
    SubagentApprovalQueue,
};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use crate::app::{DesktopError, LiliaDesktopApp};
use crate::messages::{ConversationMsg, DesktopMessage, SubagentApprovalChoice};
use crate::store::{
    AgentProcessRow, ConversationStoreStoreFields, SessionActivity, SessionStoreStoreFields,
    ShellStoreStoreFields, SubagentApprovalRow, TurnResults, WorkbenchStore,
    WorkbenchStoreStoreFields, load_turn_results,
};

const PROCESS_OUTPUT_TAIL_BYTES: usize = 4_000;
const TURN_POLL_INTERVAL: Duration = Duration::from_millis(250);
const PROCESS_POLL_INTERVAL: Duration = Duration::from_secs(1);

fn process_title(info: &ProcessInfo) -> String {
    match &info.label {
        Some(label) if !label.trim().is_empty() => label.trim().to_owned(),
        _ => std::iter::once(info.program.as_str())
            .chain(info.args.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" "),
    }
}

pub(in crate::app) fn collect_session_activity(
    harness: &LiliaHarnessRuntime,
    task_id: &ConversationId,
) -> SessionActivity {
    let processes = harness.agent_processes();
    SessionActivity {
        task_id: task_id.as_str().to_owned(),
        todos: harness.task_todos(task_id),
        processes: processes
            .list_all()
            .into_iter()
            .filter(|info| info.session_id.as_deref() == Some(task_id.as_str()))
            .map(|info| AgentProcessRow {
                output: processes
                    .tail_output(&info.process_id, PROCESS_OUTPUT_TAIL_BYTES)
                    .unwrap_or_default(),
                title: process_title(&info),
                process_id: info.process_id,
                running: info.running,
                stopped: info.stopped,
                exit_code: info.exit_code,
            })
            .collect(),
    }
}

/// The whole input, one field per line, with a command written the way it would be typed.
fn describe_tool_input(input: &serde_json::Value) -> String {
    let plain = |value: &serde_json::Value| match value.as_str() {
        Some(text) => text.to_owned(),
        None => value.to_string(),
    };
    let Some(fields) = input.as_object() else {
        return plain(input);
    };
    let args = fields.get("args").and_then(|args| args.as_array());
    let command = fields
        .get("program")
        .and_then(|program| program.as_str())
        .map(|program| {
            std::iter::once(program.to_owned())
                .chain(args.into_iter().flatten().map(plain))
                .map(|word| {
                    let is_bare = !word.is_empty()
                        && !word.contains(|c: char| {
                            c.is_whitespace() || c.is_control() || "\"'\\".contains(c)
                        });
                    if is_bare { word } else { format!("{word:?}") }
                })
                .collect::<Vec<_>>()
                .join(" ")
        });
    let hidden: &[&str] = match (&command, args) {
        (Some(_), Some(_)) => &["program", "args"],
        (Some(_), None) => &["program"],
        _ => &[],
    };
    command
        .into_iter()
        .chain(
            fields
                .iter()
                .filter(|(key, _)| !hidden.contains(&key.as_str()))
                .map(|(key, value)| format!("{key}: {}", plain(value))),
        )
        .collect::<Vec<_>>()
        .join("\n")
}

fn collect_subagent_approvals(
    harness: &LiliaHarnessRuntime,
    queue: &SubagentApprovalQueue,
) -> Vec<SubagentApprovalRow> {
    queue
        .pending()
        .into_iter()
        .filter_map(|pending| {
            Some(SubagentApprovalRow {
                id: pending.id,
                task_id: harness
                    .task_id_for_session(&pending.parent_session_id)?
                    .as_str()
                    .to_owned(),
                tool: pending.request.tool,
                detail: describe_tool_input(&pending.input),
            })
        })
        .collect()
}

/// Reports what a session's agent is doing until its turn and all its processes have ended.
pub(in crate::app) fn watch_session_activity(
    harness: &Arc<RwLock<LiliaHarnessRuntime>>,
    queue: &SubagentApprovalQueue,
    watched: &std::sync::Mutex<BTreeSet<String>>,
    context: &RuntimeProgramContext<DesktopMessage>,
    task_id: &ConversationId,
    turn_ended: &AtomicBool,
) {
    // Only the process watch outlives the turn, and one per session is enough.
    let harness = Arc::downgrade(harness);
    let mut last_activity = None;
    let mut last_approvals = Vec::new();
    let mut holds_watch = false;
    loop {
        let ended = turn_ended.load(Ordering::Acquire);
        let Some(shared) = harness.upgrade() else {
            break;
        };
        let snapshot = shared.try_read().ok().map(|guard| {
            (
                collect_session_activity(&guard, task_id),
                collect_subagent_approvals(&guard, queue),
            )
        });
        drop(shared);
        if let Some((activity, approvals)) = snapshot {
            let running = activity.processes.iter().any(|row| row.running);
            if last_approvals != approvals {
                last_approvals.clone_from(&approvals);
                context.dispatch(ConversationMsg::SubagentApprovalsSynced(approvals).into());
            }
            if last_activity.as_ref() != Some(&activity) {
                last_activity = Some(activity.clone());
                context.dispatch(ConversationMsg::SessionActivitySynced(Box::new(activity)).into());
            }
            if ended {
                if !running {
                    break;
                }
                if !holds_watch {
                    holds_watch = watched
                        .lock()
                        .is_ok_and(|mut tasks| tasks.insert(task_id.as_str().to_owned()));
                    if !holds_watch {
                        return;
                    }
                }
            }
        }
        std::thread::sleep(if ended {
            PROCESS_POLL_INTERVAL
        } else {
            TURN_POLL_INTERVAL
        });
    }
    if holds_watch && let Ok(mut tasks) = watched.lock() {
        tasks.remove(task_id.as_str());
    }
}

impl LiliaDesktopApp {
    /// Loads the session-scoped choices and agent state of `task_id` into the store.
    pub(in crate::app) fn sync_session_state(&self, store: Store<WorkbenchStore>, task_id: &str) {
        let session = store.conversation().session();
        let parsed = ConversationId::new(task_id)
            .ok()
            .filter(|_| !task_id.is_empty());
        let (mode, cost_limit, activity, results) = match &parsed {
            Some(task) => {
                let guard = self.harness_read();
                (
                    guard
                        .task_mode_override(task)
                        .map(|mode| mode.as_str().to_owned()),
                    guard.task_cost_limit_usd(task),
                    collect_session_activity(&guard, task),
                    load_turn_results(&guard, task),
                )
            }
            None => (None, None, SessionActivity::default(), TurnResults::new()),
        };
        let cents = cost_limit.map(|usd| (usd * 100.0).round() as u64);
        if session.mode_override().get_untracked() != mode {
            session.mode_override().set(mode);
        }
        if session.cost_limit_cents().get_untracked() != cents {
            session.cost_limit_cents().set(cents);
        }
        let turn_results = store.conversation().turn_results();
        if turn_results.get_untracked() != results {
            turn_results.set(results);
        }
        Self::apply_activity(store, activity);
    }

    fn apply_activity(store: Store<WorkbenchStore>, activity: SessionActivity) {
        let session = store.conversation().session();
        if session.todos().get_untracked() != activity.todos {
            session.todos().set(activity.todos);
        }
        if session.processes().get_untracked() != activity.processes {
            session.processes().set(activity.processes);
        }
    }

    pub(in crate::app) fn apply_session_activity(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        activity: SessionActivity,
    ) -> Result<(), DesktopError> {
        let Some(window) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = window.store;
        if store.shell().active_task_id().get_untracked() == activity.task_id {
            Self::apply_activity(store, activity);
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub(in crate::app) fn apply_subagent_approvals(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        rows: Vec<SubagentApprovalRow>,
    ) -> Result<(), DesktopError> {
        let Some(window) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = window.store;
        let approvals = store.conversation().session().subagent_approvals();
        let previous = approvals.get_untracked();
        if previous == rows {
            return Ok(());
        }
        let added = rows
            .iter()
            .find(|row| previous.iter().all(|old| old.id != row.id))
            .cloned();
        approvals.set(rows);
        if let Some(row) = added {
            let message = format!("子代理请求使用 `{}`", row.tool);
            if store.shell().active_task_id().get_untracked() != row.task_id {
                self.show_toast(store, "warning", message.clone());
                self.sync_window_toast(window_id, cx)?;
            }
            if !self.ui.window_focused {
                let _ = lilia_platform::send_desktop_notification_with_tag(
                    "子代理等待批准",
                    &message,
                    Some(&format!("subagent-approval-{}", row.id)),
                );
            }
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn decide_subagent_approval(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        id: u64,
        choice: SubagentApprovalChoice,
    ) -> Result<(), DesktopError> {
        let Some(window) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = window.store;
        let approvals = store.conversation().session().subagent_approvals();
        let mut rows = approvals.get_untracked();
        let Some(index) = rows.iter().position(|row| row.id == id) else {
            return Ok(());
        };
        let row = rows.remove(index);
        if choice == SubagentApprovalChoice::AllowForSession {
            let task = ConversationId::new(&row.task_id).map_err(HarnessError::from)?;
            self.harness_read()
                .allow_tool_for_session(&task, &row.tool)?;
        }
        let decision = match choice {
            SubagentApprovalChoice::Deny => PermissionDecisionKind::Rejected,
            SubagentApprovalChoice::AllowOnce | SubagentApprovalChoice::AllowForSession => {
                PermissionDecisionKind::Approved
            }
        };
        if !self.subagent_approvals.decide(id, decision) {
            self.show_toast(store, "info", "该子代理已结束，无需再处理");
            self.sync_window_toast(window_id, cx)?;
        }
        approvals.set(rows);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn stop_agent_process(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        process_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(window) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = window.store;
        self.harness_read()
            .agent_processes()
            .stop_process(process_id);
        let task_id = store.shell().active_task_id().get_untracked();
        self.sync_session_state(store, &task_id);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn set_session_cost_limit(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        cents: Option<u64>,
    ) -> Result<(), DesktopError> {
        let Some(window) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = window.store;
        let task_id = store.shell().active_task_id().get_untracked();
        if task_id.is_empty() {
            return Ok(());
        }
        let task = ConversationId::new(&task_id).map_err(HarnessError::from)?;
        self.harness_read()
            .set_task_cost_limit_usd(&task, cents.map(|cents| cents as f64 / 100.0))?;
        self.sync_session_state(store, &task_id);
        cx.flush_reactive()?;
        Ok(())
    }

    /// Switches the open session, or the app-wide default while no session is open.
    pub(in crate::app) fn switch_session_mode(
        &self,
        task_id: &str,
        mode: LiliaMode,
    ) -> Result<(), DesktopError> {
        if task_id.is_empty() {
            self.harness_write().switch_mode(mode)?;
            return Ok(());
        }
        let task = ConversationId::new(task_id).map_err(HarnessError::from)?;
        self.harness_read()
            .set_task_mode_override(&task, Some(mode))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::describe_tool_input;
    use serde_json::json;

    #[test]
    fn approval_details_show_the_whole_command_without_ambiguity() {
        assert_eq!(
            describe_tool_input(&json!({
                "program": "git",
                "args": ["commit", "-m", "two words", ""],
                "cwd": "docs"
            })),
            "git commit -m \"two words\" \"\"\ncwd: docs"
        );
        assert_eq!(
            describe_tool_input(&json!({ "path": "a.txt", "content": "x\ny" })),
            "content: x\ny\npath: a.txt"
        );
    }
}
