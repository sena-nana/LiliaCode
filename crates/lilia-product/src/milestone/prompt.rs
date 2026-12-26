use lilia_contracts::{ProductMilestone, ProductTask, ProductTaskStatus};

use crate::{visible_block, visible_line};

/// So that the text stays one that a person reads before sending it.
const LISTED_TASKS: usize = 20;

/// What a user would write to have an agent split `milestone` into tasks. It is put into the
/// composer for them to edit and send. `tasks` are those of the project.
pub fn milestone_prompt(milestone: &ProductMilestone, tasks: &[ProductTask]) -> String {
    let request = format!(
        "把里程碑“{}”拆成可以分别完成的任务，放进这个里程碑，并写明每项的完成条件。",
        visible_line(&milestone.title)
    );
    let description = visible_block(milestone.description.as_deref().unwrap_or_default());
    let dates = match (milestone.start_date, milestone.due_date) {
        (Some(start), Some(due)) => format!("日期：{start} 至 {due}"),
        (Some(start), None) => format!("开始日期：{start}"),
        (None, Some(due)) => format!("截止日期：{due}"),
        (None, None) => String::new(),
    };
    let inside: Vec<_> = tasks
        .iter()
        .filter(|task| task.milestone_id.as_ref() == Some(&milestone.id))
        .collect();
    let mut existing = String::new();
    if !inside.is_empty() {
        existing.push_str("已有任务：");
    }
    for task in inside.iter().take(LISTED_TASKS) {
        let (title, status) = (visible_line(&task.title), status_name(task.status));
        existing.push_str(&format!("\n- {title}（{status}）"));
    }
    if inside.len() > LISTED_TASKS {
        existing.push_str(&format!("\n等 {} 个", inside.len()));
    }
    [request, description, dates, existing]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// As [`milestone_prompt`], to have an agent write how `milestone` is going.
pub fn milestone_note_prompt(milestone: &ProductMilestone) -> String {
    format!(
        "看看里程碑“{}”和它的任务，说明现在的进展：完成了什么，还差什么，哪里受阻。\
         写好后保存为这个里程碑的进展说明。",
        visible_line(&milestone.title)
    )
}

fn status_name(status: ProductTaskStatus) -> &'static str {
    match status {
        ProductTaskStatus::Todo => "待开始",
        ProductTaskStatus::InProgress => "进行中",
        ProductTaskStatus::Blocked => "受阻",
        ProductTaskStatus::Done => "已完成",
        ProductTaskStatus::Cancelled => "已取消",
    }
}
