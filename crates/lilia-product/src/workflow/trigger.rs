//! Which events start workflows. The event log is read once with a cursor of its own, and what an
//! event is to start is stored together with the cursor.

use lilia_contracts::{
    PageRequest, ProductResult, ProductTask, ProductWorkflow, ProductWorkflowStatus, TaskSignal,
};
use lilia_storage::{ProductTx, WorkflowTrigger};

/// How many runs can lead to one another through the events they cause.
pub const MOST_CHAINED_RUNS: u32 = 3;
/// How many runs can go back to the same event, or to the same run started without one.
pub const MOST_RUNS_OF_ORIGIN: u32 = 10;
const PAGE: u32 = 200;

/// Reads the next events and stores what they are to start. `starts` says whether a workflow waits
/// for this. Returns whether more events follow.
pub fn read_trigger_events(
    tx: &ProductTx<'_>,
    starts: impl Fn(&ProductWorkflow, &TaskSignal, &ProductTask) -> bool,
) -> ProductResult<bool> {
    let page = tx.events_after(&PageRequest {
        after: Some(tx.trigger_cursor()?),
        limit: PAGE,
    })?;
    let Some(last) = page.items.last() else {
        return Ok(false);
    };
    let mut workflows = tx.workflows()?;
    workflows.retain(|workflow| workflow.status == ProductWorkflowStatus::Published);
    for event in page.items.iter().filter(|event| !event.signals.is_empty()) {
        let (chain_depth, origin) = match &event.caused_by_run {
            Some(run) => (
                tx.workflow_run(run)?.map_or(1, |run| run.chain_depth + 1),
                match tx.trigger_of(run)? {
                    Some(trigger) => trigger.origin,
                    None => run.as_str().to_owned(),
                },
            ),
            None => (0, event.sequence.get().to_string()),
        };
        if chain_depth > MOST_CHAINED_RUNS {
            continue;
        }
        for signal in &event.signals {
            // One that was deleted since or cannot be read is not worked on.
            let Ok(Some(task)) = tx.task(&signal.task_id) else {
                continue;
            };
            for workflow in &workflows {
                if starts(workflow, signal, &task) {
                    let started = tx.count_triggers_of_origin(&origin)?;
                    if started > MOST_RUNS_OF_ORIGIN {
                        continue;
                    }
                    tx.insert_trigger(&WorkflowTrigger {
                        workflow_id: workflow.id.clone(),
                        event: event.sequence,
                        task_id: task.id.clone(),
                        chain_depth,
                        origin: origin.clone(),
                        is_refused: started == MOST_RUNS_OF_ORIGIN,
                    })?;
                }
            }
        }
    }
    tx.set_trigger_cursor(last.sequence)?;
    Ok(page.next.is_some())
}
