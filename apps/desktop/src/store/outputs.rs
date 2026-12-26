//! What a task or a conversation left behind, as the right panel shows it.

use std::path::PathBuf;

use lilia_contracts::{ConversationId, TaskId};
use lilia_harness::{CheckKind, CheckOutcome, OutputsOf, TaskOutputs, TurnCheck};
use nana_ui::runtime::view::{Store, StorePath, untrack};

use super::{
    Answer, ProjectPageStoreStoreFields, ProjectPageView, ShellStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab, project_view,
};

/// How many of a group are listed at first.
pub const OUTPUTS_AT_FIRST: usize = 20;

pub type OutputsAnswer = Answer<OutputsOf, TaskOutputs>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputGroup {
    Files,
    Screenshots,
    Tests,
}

impl OutputGroup {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::Screenshots => "screenshots",
            Self::Tests => "tests",
        }
    }
}

/// What the user wants with an output.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum OutputAct {
    /// Goes to a row of the timeline.
    ShowStep(String),
    OpenFile(PathBuf),
    QuoteFile(PathBuf),
    QuoteScreenshot(PathBuf),
    QuoteTest(String),
}

#[derive(Clone, Debug, PartialEq, Store)]
pub struct OutputsStore {
    /// The panel is open beside the conversation. It follows the conversation that is shown.
    pub beside_conversation: bool,
    /// The task whose detail made room for the panel.
    pub in_task: Option<String>,
    /// There is no room beside the panel, so it covers what it belongs to.
    pub covers: bool,
    pub answer: Option<OutputsAnswer>,
    pub whole_groups: Vec<OutputGroup>,
    /// Done as soon as its conversation is shown.
    pub awaited: Option<(String, OutputAct)>,
    /// The row of the timeline to go to, until it is on screen.
    pub step_to_show: Option<String>,
}

impl OutputsStore {
    pub fn initial() -> Self {
        Self {
            beside_conversation: false,
            in_task: None,
            covers: false,
            answer: None,
            whole_groups: Vec::new(),
            awaited: None,
            step_to_show: None,
        }
    }
}

/// Whose outputs the window needs now.
pub fn wanted_outputs(store: Store<WorkbenchStore>) -> Option<OutputsOf> {
    let page = store.project_page();
    match store.shell().active_tab().get() {
        WorkbenchTab::Settings => None,
        WorkbenchTab::Tasks => {
            let is_list = project_view(store) == ProjectPageView::Tasks;
            let selected = is_list.then(|| page.selected().get())?;
            TaskId::new(selected).ok().map(OutputsOf::Task)
        }
        _ if !store.outputs().beside_conversation().get() => None,
        _ => {
            let active = store.shell().active_conversation_id().get();
            let task = page
                .conversation_tasks()
                .with(|links| links.get(&active).cloned());
            match task {
                Some(task) => TaskId::new(task).ok().map(OutputsOf::Task),
                None => ConversationId::new(active)
                    .ok()
                    .map(OutputsOf::Conversation),
            }
        }
    }
}

pub fn wanted_outputs_untracked(store: Store<WorkbenchStore>) -> Option<OutputsOf> {
    untrack(|| wanted_outputs(store))
}

pub fn close_outputs(store: Store<WorkbenchStore>) {
    let outputs = store.outputs();
    if store.shell().active_tab().get_untracked() == WorkbenchTab::Tasks {
        outputs.in_task().set(None);
    } else {
        outputs.beside_conversation().set(false);
    }
}

pub fn test_result_text(check: &TurnCheck) -> String {
    let count = check.count.filter(|_| check.kind == CheckKind::Tests);
    match (check.outcome, count) {
        (CheckOutcome::Passed, Some(count)) => format!("{} 项通过", count.passed),
        (CheckOutcome::Passed, None) => String::from("通过"),
        (CheckOutcome::Failed, Some(count)) => format!("{} 项失败", count.failed),
        (CheckOutcome::Failed, None) => String::from("未通过"),
        (CheckOutcome::Unfinished, _) => String::from("没有完成"),
        (CheckOutcome::Unknown, _) => String::from("结果未知"),
    }
}
