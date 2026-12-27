use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use lilia_contracts::ConversationId;
use lilia_harness::{
    HarnessError, LiliaHarnessRuntime, LiliaMode, PermissionDecisionKind, ProcessInfo,
    SubagentApprovalQueue, describe_tool_input,
};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use crate::app::settings::collect_mcp_elicitation_rows;
use crate::app::{DesktopError, LiliaDesktopApp};
use crate::messages::{CodingMsg, ConversationMsg, DesktopMessage, SubagentApprovalChoice};
use crate::store::{
    AgentProcessRow, ConversationStoreStoreFields, SessionActivity, SessionStoreStoreFields,
    ShellStoreStoreFields, SubagentApprovalRow, TurnResults, WorkbenchStore,
    WorkbenchStoreStoreFields, load_turn_results, subagent_rows,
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
    conversation_id: &ConversationId,
) -> SessionActivity {
    let processes = harness.agent_processes();
    SessionActivity {
        conversation_id: conversation_id.as_str().to_owned(),
        todos: harness.conversation_todos(conversation_id),
        processes: processes
            .list_all()
            .into_iter()
            .filter(|info| info.session_id.as_deref() == Some(conversation_id.as_str()))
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
                conversation_id: harness
                    .conversation_id_for_session(&pending.parent_session_id)?
                    .as_str()
                    .to_owned(),
                tool: pending.request.tool,
                detail: describe_tool_input(&pending.input),
            })
        })
        .collect()
}

/// The turn that watches the processes of a conversation, by what says that it has ended.
pub(in crate::app) type ProcessWatches = std::sync::Mutex<HashMap<ConversationId, Arc<AtomicBool>>>;

/// Reports what a session's agent is doing until its turn, its processes and its subagents have
/// ended.
pub(in crate::app) fn watch_session_activity(
    harness: &Arc<RwLock<LiliaHarnessRuntime>>,
    queue: &SubagentApprovalQueue,
    watches: &ProcessWatches,
    context: &RuntimeProgramContext<DesktopMessage>,
    conversation_id: &ConversationId,
    turn_ended: &Arc<AtomicBool>,
) {
    // What outlives the turn is watched until a later turn does so.
    let watch = || {
        watches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    watch().insert(conversation_id.clone(), Arc::clone(turn_ended));
    let is_latest = |watches: &HashMap<ConversationId, Arc<AtomicBool>>| {
        watches
            .get(conversation_id)
            .is_some_and(|latest| Arc::ptr_eq(latest, turn_ended))
    };
    let harness = Arc::downgrade(harness);
    let mut last_activity = None;
    // What another watch showed may be over.
    let mut last_approvals = None;
    let mut had_subagent = false;
    let mut subagents_shown: Option<Instant> = None;
    loop {
        let ended = turn_ended.load(Ordering::Acquire);
        let Some(shared) = harness.upgrade() else {
            break;
        };
        let snapshot = shared.try_read().ok().map(|guard| {
            let has_subagent = guard.has_working_subagent(conversation_id);
            let is_due = subagents_shown.is_none_or(|at| at.elapsed() >= PROCESS_POLL_INTERVAL);
            // Once more after the last one, for how it ended.
            let rows = (has_subagent != had_subagent || has_subagent && is_due)
                .then(|| subagent_rows(&guard, conversation_id).ok())
                .flatten();
            (
                collect_session_activity(&guard, conversation_id),
                collect_subagent_approvals(&guard, queue),
                has_subagent,
                rows,
            )
        });
        drop(shared);
        if let Some((activity, approvals, has_subagent, rows)) = snapshot {
            let running = has_subagent || activity.processes.iter().any(|row| row.running);
            had_subagent = has_subagent;
            if let Some(rows) = rows {
                subagents_shown = Some(Instant::now());
                context.dispatch(
                    CodingMsg::SubagentsSynced {
                        conversation_id: conversation_id.as_str().to_owned(),
                        rows,
                    }
                    .into(),
                );
            }
            if last_approvals.as_ref() != Some(&approvals) {
                last_approvals = Some(approvals.clone());
                context.dispatch(ConversationMsg::SubagentApprovalsSynced(approvals).into());
            }
            if last_activity.as_ref() != Some(&activity) {
                last_activity = Some(activity.clone());
                context.dispatch(ConversationMsg::SessionActivitySynced(Box::new(activity)).into());
            }
            if ended && !running {
                break;
            }
        }
        if ended && !is_latest(&watch()) {
            return;
        }
        std::thread::sleep(if ended {
            PROCESS_POLL_INTERVAL
        } else {
            TURN_POLL_INTERVAL
        });
    }
    let mut watches = watch();
    if is_latest(&watches) {
        watches.remove(conversation_id);
    }
}

impl LiliaDesktopApp {
    /// Its turn ended long ago, so nothing else tells of it.
    pub(in crate::app) fn watch_of_continued_subagent(
        &self,
        context: RuntimeProgramContext<DesktopMessage>,
        conversation_id: ConversationId,
    ) -> impl FnOnce() + Send + use<> {
        let harness = Arc::clone(&self.harness);
        let queue = self.subagent_approvals.clone();
        let watches = Arc::clone(&self.process_watches);
        move || {
            let turn_ended = Arc::new(AtomicBool::new(true));
            let conversation = &conversation_id;
            watch_session_activity(
                &harness,
                &queue,
                &watches,
                &context,
                conversation,
                &turn_ended,
            );
        }
    }

    /// Loads the session-scoped choices and agent state of `conversation_id` into the store.
    pub(in crate::app) fn sync_session_state(
        &self,
        store: Store<WorkbenchStore>,
        conversation_id: &str,
    ) {
        let session = store.conversation().session();
        let parsed = ConversationId::new(conversation_id)
            .ok()
            .filter(|_| !conversation_id.is_empty());
        let (mode, cost_limit, activity, results) = match &parsed {
            Some(conversation) => {
                let guard = self.harness_read();
                (
                    guard
                        .conversation_mode_override(conversation)
                        .map(|mode| mode.as_str().to_owned()),
                    guard.conversation_cost_limit_usd(conversation),
                    collect_session_activity(&guard, conversation),
                    load_turn_results(&guard, conversation),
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
        self.show_undos(store, conversation_id);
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
        if store.shell().active_conversation_id().get_untracked() == activity.conversation_id {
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
            let shown = self.windows.values().any(|window| {
                window
                    .store
                    .shell()
                    .active_conversation_id()
                    .get_untracked()
                    == row.conversation_id
            });
            if !shown {
                self.show_toast(store, "warning", message.clone());
                self.sync_window_toast(window_id, cx)?;
            }
            if !self.is_in_front() && self.is_first_window(window_id) {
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

    /// Shows a window that opens what is waiting for the user already.
    pub(in crate::app) fn show_waiting_requests(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|window| window.store) else {
            return Ok(());
        };
        let (approvals, elicitations) = {
            let harness = self.harness_read();
            (
                collect_subagent_approvals(&harness, &self.subagent_approvals),
                collect_mcp_elicitation_rows(&harness),
            )
        };
        self.apply_mcp_elicitations_update(window_id, store, elicitations);
        self.apply_subagent_approvals(window_id, cx, approvals)
    }

    /// The one window that does what is done once for all, or for a window that has closed.
    pub(in crate::app) fn is_first_window(&self, window_id: WindowId) -> bool {
        self.windows.keys().min() == Some(&window_id)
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
            let conversation =
                ConversationId::new(&row.conversation_id).map_err(HarnessError::from)?;
            self.harness_read()
                .allow_tool_for_session(&conversation, &row.tool)?;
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
        let conversation_id = store.shell().active_conversation_id().get_untracked();
        self.sync_session_state(store, &conversation_id);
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
        let conversation_id = store.shell().active_conversation_id().get_untracked();
        if conversation_id.is_empty() {
            return Ok(());
        }
        let conversation = ConversationId::new(&conversation_id).map_err(HarnessError::from)?;
        self.harness_read().set_conversation_cost_limit_usd(
            &conversation,
            cents.map(|cents| cents as f64 / 100.0),
        )?;
        self.sync_session_state(store, &conversation_id);
        cx.flush_reactive()?;
        Ok(())
    }

    /// Switches the open session, or the app-wide default while no session is open.
    pub(in crate::app) fn switch_session_mode(
        &self,
        conversation_id: &str,
        mode: LiliaMode,
    ) -> Result<(), DesktopError> {
        if conversation_id.is_empty() {
            self.harness_write().switch_mode(mode)?;
            return Ok(());
        }
        let conversation = ConversationId::new(conversation_id).map_err(HarnessError::from)?;
        self.harness_read()
            .set_conversation_mode_override(&conversation, Some(mode))?;
        Ok(())
    }
}
