use std::collections::BTreeMap;

use lilia_contracts::ConversationId;
use lilia_harness::{CheckKind, CheckOutcome, LiliaHarnessRuntime, TurnCheck, TurnSummary};

use crate::timeline::{TimelineEntryRow, TimelineRole};

/// Commands shown before passed ones are folded into a count.
const MAX_CHECK_ROWS: usize = 5;

/// What one turn left behind, worded for the card below it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnResult {
    pub turn_id: String,
    /// Duration, and cost where known.
    pub meta: String,
    pub files_changed: usize,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub incomplete: bool,
    pub ran_tests: bool,
    pub took_screenshot: bool,
    pub lines: Vec<TurnResultLine>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnResultLine {
    pub state: ResultState,
    pub label: String,
    pub command: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ResultState {
    Failed,
    Unclear,
    Passed,
    Screenshot,
    NotRun,
    Open,
}

/// By turn id. A result does not change once its turn has ended.
pub type TurnResults = BTreeMap<String, TurnResult>;

pub fn load_turn_results(
    harness: &LiliaHarnessRuntime,
    conversation: &ConversationId,
) -> TurnResults {
    harness
        .turn_summaries(conversation)
        .unwrap_or_default()
        .into_iter()
        .map(|(turn_id, summary)| (turn_id, summary.into()))
        .collect()
}

/// The turn whose last row is `row_id`. Folded rows carry no turn, so they belong to the one above.
pub fn turn_ending_at<'a>(rows: &'a [TimelineEntryRow], row_id: &str) -> Option<&'a str> {
    let index = rows.iter().position(|row| row.id == row_id)?;
    let turn = rows[..=index]
        .iter()
        .rev()
        .find_map(|row| row.turn_id.as_deref())?;
    let ends = rows.get(index + 1).is_none_or(|next| {
        next.role == TimelineRole::User || next.turn_id.as_deref().is_some_and(|id| id != turn)
    });
    ends.then_some(turn)
}

impl From<TurnSummary> for TurnResult {
    fn from(summary: TurnSummary) -> Self {
        let mut meta = duration_label(summary.duration_ms);
        if let Some(cost) = summary.cost_usd {
            meta.push_str(" · ");
            meta.push_str(&if cost < 0.01 {
                String::from("不到 $0.01")
            } else {
                format!("${cost:.2}")
            });
        }

        let mut lines: Vec<TurnResultLine> = summary.checks.iter().map(check_line).collect();
        lines.sort_by_key(|line| line.state);
        let unsettled = lines
            .iter()
            .filter(|line| line.state != ResultState::Passed)
            .count();
        let folded = lines.len().saturating_sub(MAX_CHECK_ROWS.max(unsettled));
        if folded > 0 {
            lines.truncate(lines.len() - folded);
            lines.push(TurnResultLine {
                state: ResultState::Passed,
                label: format!("另有 {folded} 条命令通过"),
                command: None,
            });
        }
        let ran_tests = summary
            .checks
            .iter()
            .any(|check| check.kind != CheckKind::Checks);
        let only_took_screenshot = summary.took_screenshot
            && summary.files_changed == 0
            && !summary.incomplete
            && !summary.ran_commands
            && summary.checks.is_empty();
        if only_took_screenshot {
            lines.push(TurnResultLine {
                state: ResultState::Screenshot,
                label: String::from("已截图"),
                command: None,
            });
        } else if !ran_tests {
            lines.push(TurnResultLine {
                state: ResultState::NotRun,
                label: String::from("未运行测试"),
                command: None,
            });
        }
        if !summary.unfinished_todos.is_empty() {
            lines.push(TurnResultLine {
                state: ResultState::Open,
                label: format!(
                    "待办还剩 {} 项：{}",
                    summary.unfinished_todos.len(),
                    summary.unfinished_todos.join("、")
                ),
                command: None,
            });
        }
        Self {
            turn_id: summary.turn_id,
            meta,
            files_changed: summary.files_changed,
            added_lines: summary.added_lines,
            removed_lines: summary.removed_lines,
            incomplete: summary.incomplete,
            ran_tests,
            took_screenshot: summary.took_screenshot,
            lines,
        }
    }
}

fn check_line(check: &TurnCheck) -> TurnResultLine {
    let subject = match check.kind {
        CheckKind::Tests => "测试",
        CheckKind::Checks | CheckKind::Composite => "检查",
        CheckKind::TestsAndChecks => "测试与检查",
    };
    let count = check.count.filter(|_| check.kind == CheckKind::Tests);
    let (state, label) = match (check.outcome, count) {
        (CheckOutcome::Passed, Some(count)) => (
            ResultState::Passed,
            format!("{subject}通过，{} 项", count.passed),
        ),
        (CheckOutcome::Passed, None) => (ResultState::Passed, format!("{subject}通过")),
        (CheckOutcome::Failed, Some(count)) => (
            ResultState::Failed,
            format!("{subject}未通过，{} 项失败", count.failed),
        ),
        (CheckOutcome::Failed, None) => (ResultState::Failed, format!("{subject}未通过")),
        (CheckOutcome::Unfinished, _) => (ResultState::Unclear, format!("{subject}没有完成")),
        (CheckOutcome::Unknown, _) => (ResultState::Unclear, format!("{subject}结果未知")),
    };
    TurnResultLine {
        state,
        label,
        command: Some(check.command.clone()),
    }
}

fn duration_label(duration_ms: u64) -> String {
    let seconds = duration_ms.div_ceil(1000).max(1);
    match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, seconds) => format!("{seconds} 秒"),
        (0, minutes, 0) => format!("{minutes} 分"),
        (0, minutes, seconds) => format!("{minutes} 分 {seconds} 秒"),
        (hours, 0, _) => format!("{hours} 小时"),
        (hours, minutes, _) => format!("{hours} 小时 {minutes} 分"),
    }
}
