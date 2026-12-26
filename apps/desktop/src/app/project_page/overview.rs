//! The overview of a project: reading it in the background, and which failures the user saw.

use std::collections::{HashMap, HashSet};
use std::sync::PoisonError;

use lilia_contracts::{ConversationId, ProjectId, WorkflowRunId};
use lilia_harness::{ConversationRunState, HarnessError, ProductWorkflowRunStatus};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath, untrack};
use nana_ui_platform::WindowId;

use crate::app::tasks::{Policy, Task, TaskKey, TaskOutcome};
use crate::app::{DesktopError, LiliaDesktopApp};
use crate::messages::{AutomationMsg, DesktopMessage, ProjectPageMsg};
use crate::store::{
    Answer, AutomationsStoreStoreFields, ProjectPageStoreStoreFields, ProjectPageView,
    ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
    asked_elsewhere, find_run, last_run, overview_on_screen, project_view, show_project_view,
    show_run, today,
};

/// What the user looks at.
#[derive(Default)]
pub(super) struct Looks {
    unfocused: HashSet<WindowId>,
    /// The failure each window shows: its conversation and when that changed last.
    failures: HashMap<WindowId, (String, i64)>,
    /// The run each window shows that was cut off.
    runs: HashMap<WindowId, String>,
}

impl Looks {
    pub(super) fn forget(&mut self, window_id: WindowId) {
        self.unfocused.remove(&window_id);
        self.failures.remove(&window_id);
        self.runs.remove(&window_id);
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

/// A run of one step that was cut off and that nobody looked at before.
fn cut_off_run_on_screen(store: Store<WorkbenchStore>) -> Option<String> {
    untrack(|| {
        let is_tab = store.shell().active_tab().get() == WorkbenchTab::Tasks
            && project_view(store) == ProjectPageView::Automations;
        if !is_tab {
            return None;
        }
        let automations = store.project_page().automations();
        let run = find_run(store, &automations.shown_run().get())
            .or_else(|| last_run(store, &automations.selected().get()))?;
        let is_news = run.status == ProductWorkflowRunStatus::Interrupted
            && run.steps.len() <= 1
            && automations
                .active()
                .with(|active| active.iter().any(|id| id == run.id.as_str()));
        is_news.then(|| run.id.as_str().to_owned())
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

    fn is_looked_at(&self, window_id: WindowId) -> bool {
        !self.project_page.looks.unfocused.contains(&window_id)
            && !self.ui.hidden_windows.contains(&window_id)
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
        let is_looked_at = self.is_looked_at(window_id);
        let looks = &mut self.project_page.looks;
        let failure = failure_on_screen(store, is_cut_off).filter(|_| is_looked_at);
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

    /// Remembers that the user saw that the run on screen was cut off.
    pub(in crate::app) fn see_run_on_screen(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let is_looked_at = self.is_looked_at(window_id);
        let looks = &mut self.project_page.looks;
        let run = cut_off_run_on_screen(store).filter(|_| is_looked_at);
        let Some(run) = run else {
            looks.runs.remove(&window_id);
            return Ok(());
        };
        if looks.runs.get(&window_id) == Some(&run) {
            return Ok(());
        }
        let id = WorkflowRunId::new(&run).map_err(HarnessError::from)?;
        looks.runs.insert(window_id, run);
        let harness = self.harness_arc();
        let key = TaskKey::window(window_id, "overview.see_run");
        let work = Task::new(window_id, key, Policy::Queue, move |_| {
            let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
            match harness.mark_run_seen(&id) {
                Ok(true) => TaskOutcome::done(AutomationMsg::RunSeen),
                // If it could not be stored the user is told of it again.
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

    /// Shows the run in the tab.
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
        show_project_view(store, ProjectPageView::Automations);
        show_run(store, run.id.as_str().to_owned());
        self.load_automations(window_id, cx, None)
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
