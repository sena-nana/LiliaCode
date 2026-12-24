//! Text the way a person sees it, so that what is approved, stored and read back is the same.

use lilia_contracts::ProductTask;
pub(crate) use lilia_product::{visible_block as block, visible_line as line};

/// Tasks stored by others can hold anything, so none is shown without passing here.
pub(crate) fn shown(mut task: ProductTask) -> ProductTask {
    task.title = line(&task.title);
    task.description = task.description.as_deref().map(block);
    task.blocked_reason = task.blocked_reason.as_deref().map(line);
    for criterion in &mut task.completion_criteria {
        criterion.text = line(&criterion.text);
    }
    for tag in &mut task.tags {
        *tag = line(tag);
    }
    task
}
