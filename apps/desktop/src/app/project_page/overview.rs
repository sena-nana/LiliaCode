//! The overview of a project: reading it in the background, and which failures the user saw.

use std::collections::{HashMap, HashSet};
use std::sync::PoisonError;

use lilia_contracts::{ConversationId, ProjectId, WorkflowRunId};
use lilia_harness::{ConversationRunState, HarnessError};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath, untrack};
use nana_ui_platform::WindowId;

use crate::app::tasks::{Policy, Task, TaskKey, TaskOutcome};
use crate::app::{DesktopError, LiliaDesktopApp};
use crate::messages::{DesktopMessage, ProjectPageMsg, SettingsMsg};
use crate::store::{
    Answer, ProjectPageStoreStoreFields, SettingsSection, ShellStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, asked_elsewhere, overview_on_screen, today,
};

/// What the user looks at.
#[derive(Default)]
pub(super) struct Looks {
    unfocused: HashSet<WindowId>,
    /// The failure each window shows: its conversation and when that changed last.
    failures: HashMap<WindowId, (String, i64)>,
}

impl Looks {
    pub(super) fn forget(&mut self, window_id: WindowId) {
        self.unfocused.remove(&window_id);
        self.failures.remove(&window_id);
    }
}

fn failure_on_screen(
    store: Store<WorkbenchStore>,
    is_cut_off: impl Fn(&str) -> bool,
) -> Option<(String, i64)> {
    untrack(|| {
        let shell = store.shell();
        let is_loading = shell.selection_shown().get() != shell.selection_request().get();
        if is_loading || shell.active_tab().get().is_full_page() {
            return None;
        }
        let active = shell.active_conversation_id().get();
        shell.conversations().with(|rows| {
            rows.iter()
                .find(|row| row.id == active)
                .filter(|row| row.run_state == ConversationRunState::Failed || is_cut_off(&row.id))
                .map(|row| (row.id.clone(), row.updated_at_ms))
        })
    })
}

impl LiliaDesktopApp {
    pub(crate) fn note_window_focus(&mut self, window_id: WindowId, focused: bool) {
        let unfocused = &mut self.project_page.looks.unfocused;
        if focused {
            unfocused.remove(&window_id);
        } else {
            unfocused.insert(window_id);
        }
    }

    /// Remembers that the user saw how the last run of the conversation on screen failed.
    pub(in crate::app) fn see_failure_on_screen(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let harness = self.harness_arc();
        // It may have been cut off before its turn began.
        let is_cut_off = |id: &str| {
            let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
            let automations = harness.automation_service();
            ConversationId::new(id).is_ok_and(|id| automations.is_cut_off_in(&id))
        };
        let looks = &mut self.project_page.looks;
        let failure =
            failure_on_screen(store, is_cut_off).filter(|_| !looks.unfocused.contains(&window_id));
        let Some(failure) = failure else {
            looks.failures.remove(&window_id);
            return Ok(());
        };
        if looks.failures.get(&window_id) == Some(&failure) {
            return Ok(());
        }
        let id = ConversationId::new(&failure.0).map_err(HarnessError::from)?;
        looks.failures.insert(window_id, failure);
        let harness = self.harness_arc();
        let key = TaskKey::window(window_id, "overview.see_failure");
        let work = Task::new(window_id, key, Policy::Queue, move |_| {
            let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
            match harness.mark_failure_seen(&id) {
                Ok(true) => TaskOutcome::done(ProjectPageMsg::FailureSeen),
                // If it could not be stored the user is told of the failure again.
                Ok(false) | Err(_) => TaskOutcome::default(),
            }
        });
        self.run_task(cx, context, work)
    }

    /// Reads the overview and the usage again if the window shows them.
    pub(super) fn refresh_overview(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        if !overview_on_screen(store) {
            return Ok(());
        }
        let project = store.project_page().project_id().get_untracked();
        let id = ProjectId::new(&project).map_err(HarnessError::from)?;
        let (today, asked) = untrack(|| (today(store), asked_elsewhere(store)));
        let harness = self.harness_arc();
        let key = TaskKey::window(window_id, "overview.read");
        let work = Task::new(window_id, key, Policy::ReplacePrevious, move |_| {
            let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
            let found = harness.project_overview(&id, today, asked).ok();
            let answer = Box::new(Answer { of: project, found });
            TaskOutcome::done(ProjectPageMsg::OverviewRead(answer))
        });
        self.run_task(cx, context, work)?;
        self.read_usage(window_id, cx, context, store)
    }

    /// Shows where the run is: the conversation of its last step that has one, or else its
    /// automation.
    pub(super) fn open_run(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        store: Store<WorkbenchStore>,
        id: &str,
    ) -> Result<(), DesktopError> {
        let id = WorkflowRunId::new(id).map_err(HarnessError::from)?;
        let run = self.harness_read().product_store().get_workflow_run(&id);
        let Some(run) = run.map_err(HarnessError::from)? else {
            self.show_toast(store, "error", "这次运行已被删除");
            cx.flush_reactive()?;
            return Ok(());
        };
        let mut steps = run.steps.into_iter().rev();
        match steps.find_map(|step| step.conversation_id) {
            Some(conversation) => {
                self.open_automation_run_conversation_action(window_id, cx, conversation.as_str())
            }
            None => {
                let section = SettingsSection::MemoryAutomations;
                for message in [
                    SettingsMsg::SetMemoryAutoSubtab("automations"),
                    SettingsMsg::SelectSettingsSection(section),
                ] {
                    self.tasks.dispatch(window_id, message);
                }
                Ok(())
            }
        }
    }

    pub(super) fn read_usage(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let page = store.project_page();
        let project = page.project_id().get_untracked();
        let range = page.usage_range().get_untracked();
        let id = ProjectId::new(&project).map_err(HarnessError::from)?;
        let harness = self.harness_arc();
        let key = TaskKey::window(window_id, "overview.read_usage");
        let work = Task::new(window_id, key, Policy::ReplacePrevious, move |_| {
            let reader = {
                let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
                harness.project_usage_reader()
            };
            let answer = Box::new(Answer {
                of: (project, range),
                found: reader.read(&id, range).ok(),
            });
            TaskOutcome::done(ProjectPageMsg::UsageRead(answer))
        });
        self.run_task(cx, context, work)
    }
}
