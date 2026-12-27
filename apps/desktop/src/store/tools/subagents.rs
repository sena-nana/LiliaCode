use std::collections::HashSet;

use lilia_contracts::{ConversationId, SubagentEndCause};
use lilia_harness::{
    HarnessError, LiliaHarnessRuntime, LiliaTrajectoryView, SubagentNode, SubagentOverview,
    SubagentStepState, SubagentTranscriptEntry,
};
use nana_ui::runtime::view::Store;

use super::git::DiffFileRow;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct SubagentRow {
    pub subagent_id: String,
    pub name: String,
    pub status: String,
    pub summary: String,
    pub end_cause: Option<SubagentEndCause>,
    pub overview: SubagentOverview,
}

impl SubagentRow {
    pub fn is_open(&self) -> bool {
        matches!(self.status.as_str(), "running" | "queued")
    }

    pub fn is_unfinished(&self) -> bool {
        matches!(self.status.as_str(), "failed" | "cancelled")
    }

    pub fn can_continue(&self) -> bool {
        self.is_unfinished() && self.overview.refusal.is_none()
    }

    /// Empty where nothing is known.
    pub fn progress_line(&self) -> String {
        let progress = &self.overview.progress;
        let step = progress.steps + u32::from(self.status == "running");
        let mut parts = Vec::new();
        match progress.max_steps {
            _ if step == 0 => {}
            Some(max) => parts.push(format!("第 {} 步，共 {max} 步", step.min(max))),
            None => parts.push(format!("{step} 步")),
        }
        match progress.max_total_tokens {
            _ if progress.tokens == 0 => {}
            Some(max) => parts.push(format!(
                "{} / {}词元",
                short_count(progress.tokens).trim_end(),
                short_count(max)
            )),
            None => parts.push(format!("{}词元", short_count(progress.tokens))),
        }
        parts.join(" · ")
    }

    /// Why it did not finish, and why it stays so.
    pub fn reasons(&self) -> Vec<&'static str> {
        if !self.is_unfinished() {
            return Vec::new();
        }
        let cause = match (self.end_cause, self.status.as_str()) {
            (Some(cause), _) => cause,
            (None, "cancelled") => SubagentEndCause::Stopped,
            (None, _) => SubagentEndCause::Other,
        };
        let refusal = self.overview.refusal.map(|refusal| refusal.user_message());
        std::iter::once(cause.user_message())
            .chain(refusal)
            .collect()
    }

    /// What the program or the model said about the end, where the reason alone says too little.
    pub fn error_detail(&self) -> Option<&str> {
        let says_little = matches!(
            self.end_cause,
            None | Some(SubagentEndCause::ModelError | SubagentEndCause::Other)
        );
        let detail = self.summary.trim();
        (self.status == "failed" && says_little && !detail.is_empty()).then_some(detail)
    }
}

/// With the space that comes before the word that is counted.
fn short_count(count: u64) -> String {
    if count < 10_000 {
        return format!("{count} ");
    }
    let tenths = count / 1_000;
    match tenths % 10 {
        0 => format!("{} 万", tenths / 10),
        rest => format!("{}.{rest} 万", tenths / 10),
    }
}

pub fn subagent_rows(
    harness: &LiliaHarnessRuntime,
    conversation_id: &ConversationId,
) -> Result<Vec<SubagentRow>, HarnessError> {
    let nodes = harness.conversation_subagents(conversation_id)?;
    if nodes.is_empty() {
        return Ok(Vec::new());
    }
    let labels = harness.subagent_labels(conversation_id);
    let mut overviews = harness.subagent_overviews(conversation_id, &nodes);
    let row = |(index, node): (usize, SubagentNode)| {
        let overview = overviews.remove(&node.subagent_id).unwrap_or_default();
        let progress = &overview.progress;
        let of_role = progress.role.as_ref().map(|role| {
            let label = labels.get(&role.to_ascii_lowercase());
            label.unwrap_or(role).clone()
        });
        let name = progress.title.clone().or(of_role);
        SubagentRow {
            name: name.unwrap_or_else(|| format!("子代理 #{}", index + 1)),
            status: node.status_label().to_owned(),
            subagent_id: node.subagent_id,
            summary: node.summary,
            end_cause: node.end_cause,
            overview,
        }
    };
    Ok(nodes.into_iter().enumerate().map(row).collect())
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct SubagentTranscriptRow {
    pub id: String,
    pub text: String,
    /// `None` for what the subagent said.
    pub step: Option<SubagentStepState>,
}

pub fn transcript_rows(entries: Vec<SubagentTranscriptEntry>) -> Vec<SubagentTranscriptRow> {
    let row = |(index, entry): (usize, SubagentTranscriptEntry)| {
        let (text, step) = match entry {
            SubagentTranscriptEntry::Text(text) => (text, None),
            SubagentTranscriptEntry::Step { text, state } => (text, Some(state)),
        };
        SubagentTranscriptRow {
            id: index.to_string(),
            text,
            step,
        }
    };
    entries.into_iter().enumerate().map(row).collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct TrajectoryRow {
    pub sequence: u64,
    pub source_kind: String,
    pub summary: String,
    pub timestamp_label: String,
    pub offset_ms: u64,
    pub step_duration_ms: u64,
    pub step_duration_label: String,
    pub duration_ratio_bp: u16,
    pub start_offset_bp: u16,
    pub span_width_bp: u16,
    pub total_span_ms: u64,
    pub provenance_provider_id: String,
    pub provenance_source_kind: String,
    pub provenance_source_id: String,
    pub provenance_source_version: String,
    pub backend_cache_hit_bp: Option<u16>,
    pub turn_id: String,
    pub call_id: String,
    pub subagent_id: String,
    pub event_id: String,
    pub usage_label: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub total_tokens: u64,
}

pub fn format_duration_compact(ms: u64) -> String {
    if ms == 0 {
        String::new()
    } else if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        let total_secs = ms / 1_000;
        format!("{}m{:02}s", total_secs / 60, total_secs % 60)
    }
}

fn format_trajectory_offset(ts_ms: u64, base_ms: u64) -> String {
    let delta_ms = ts_ms.saturating_sub(base_ms);
    if delta_ms < 1_000 {
        format!("+{delta_ms}ms")
    } else if delta_ms < 60_000 {
        format!("+{:.1}s", delta_ms as f64 / 1_000.0)
    } else {
        let total_secs = delta_ms / 1_000;
        format!("+{}m{:02}s", total_secs / 60, total_secs % 60)
    }
}

pub fn trajectory_rows_from_view(view: &LiliaTrajectoryView) -> Vec<TrajectoryRow> {
    let min_ts_ms = view
        .groups
        .iter()
        .flat_map(|g| g.items.iter())
        .filter_map(|item| item.timestamp_unix_ms)
        .filter(|&ts| ts > 0)
        .min();

    let mut staged: Vec<(Option<u64>, TrajectoryRow)> = Vec::new();
    let mut used_sequences = HashSet::new();
    let mut next_fallback = 1_u64;

    let backend_cache_hit_bp = view
        .cache_hit_ratio()
        .map(|ratio| (ratio.clamp(0.0, 1.0) * 10_000.0).round() as u16);

    for group in &view.groups {
        let (prov_provider, prov_kind, prov_id, prov_version) = match group.provenance.as_ref() {
            Some(prov) => (
                prov.provider_id.clone(),
                prov.source_kind.clone(),
                prov.source_id.clone(),
                prov.source_version.clone(),
            ),
            None => (String::new(), String::new(), String::new(), String::new()),
        };
        for item in &group.items {
            let mut sequence = item.sequence.unwrap_or(next_fallback);
            while !used_sequences.insert(sequence) {
                sequence = sequence.saturating_add(1);
            }
            next_fallback = next_fallback.max(sequence.saturating_add(1));
            let raw_ts = item.timestamp_unix_ms.filter(|&ts| ts > 0);
            let (offset_ms, timestamp_label) = match (raw_ts, min_ts_ms) {
                (Some(ts), Some(base)) => {
                    (ts.saturating_sub(base), format_trajectory_offset(ts, base))
                }
                _ => (0, String::new()),
            };
            let (input_tokens, output_tokens, cache_read_tokens, total_tokens) = item
                .usage
                .as_ref()
                .map(|u| {
                    (
                        u.input_tokens,
                        u.output_tokens,
                        u.cache_read_tokens,
                        u.total_tokens,
                    )
                })
                .unwrap_or((0, 0, 0, 0));
            let usage_label = item
                .usage
                .as_ref()
                .filter(|u| u.total_tokens > 0 || u.input_tokens > 0 || u.output_tokens > 0)
                .map(|u| {
                    if u.cache_read_tokens > 0 {
                        format!(
                            "输入 {} / 输出 {} / 缓存命中 {}",
                            u.input_tokens, u.output_tokens, u.cache_read_tokens
                        )
                    } else {
                        format!("输入 {} / 输出 {}", u.input_tokens, u.output_tokens)
                    }
                })
                .unwrap_or_default();
            staged.push((
                raw_ts,
                TrajectoryRow {
                    sequence,
                    source_kind: group.source_kind.clone(),
                    summary: item.summary.clone(),
                    timestamp_label,
                    offset_ms,
                    step_duration_ms: u64::default(),
                    step_duration_label: String::new(),
                    duration_ratio_bp: 0,
                    start_offset_bp: 0,
                    span_width_bp: 0,
                    total_span_ms: 0,
                    provenance_provider_id: prov_provider.clone(),
                    provenance_source_kind: prov_kind.clone(),
                    provenance_source_id: prov_id.clone(),
                    provenance_source_version: prov_version.clone(),
                    backend_cache_hit_bp,
                    turn_id: item.turn_id.clone().unwrap_or_default(),
                    call_id: item.call_id.clone().unwrap_or_default(),
                    subagent_id: item.subagent_id.clone().unwrap_or_default(),
                    event_id: item.event_id.clone().unwrap_or_default(),
                    usage_label,
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    total_tokens,
                },
            ));
        }
    }

    staged.sort_by_key(|(_, row)| row.sequence);

    let mut prev_ts: Option<u64> = None;
    let mut max_step_ms: u64 = 0;
    let mut max_offset_ms: u64 = 0;
    for (raw_ts, row) in &mut staged {
        max_offset_ms = max_offset_ms.max(row.offset_ms);
        if let Some(ts) = *raw_ts {
            if let Some(prev) = prev_ts
                && ts >= prev
            {
                let delta = ts - prev;
                row.step_duration_ms = delta;
                row.step_duration_label = format_duration_compact(delta);
                max_step_ms = max_step_ms.max(delta);
            }
            prev_ts = Some(ts);
        }
    }

    let total_span_ms = view.total_duration_ms().unwrap_or(0).max(max_offset_ms);
    let mut rows: Vec<TrajectoryRow> = staged.into_iter().map(|(_, row)| row).collect();
    for row in &mut rows {
        row.total_span_ms = total_span_ms;
        if max_step_ms > 0 && row.step_duration_ms > 0 {
            let ratio = row
                .step_duration_ms
                .saturating_mul(10_000)
                .div_ceil(max_step_ms)
                .clamp(400, 10_000);
            row.duration_ratio_bp = ratio as u16;
        }
        if total_span_ms > 0 {
            if row.step_duration_ms > 0 {
                let start_ms = row.offset_ms.saturating_sub(row.step_duration_ms);
                if let Some(raw_start_bp) =
                    start_ms.saturating_mul(10_000).checked_div(total_span_ms)
                {
                    let start_bp = raw_start_bp.min(9_700) as u16;
                    let max_width = 10_000_u64.saturating_sub(start_bp as u64).max(300);
                    let width_bp = row
                        .step_duration_ms
                        .saturating_mul(10_000)
                        .div_ceil(total_span_ms)
                        .clamp(300, max_width) as u16;
                    row.start_offset_bp = start_bp;
                    row.span_width_bp = width_bp;
                }
            } else if row.offset_ms > 0
                && let Some(raw_start_bp) = row
                    .offset_ms
                    .saturating_mul(10_000)
                    .checked_div(total_span_ms)
            {
                row.start_offset_bp = raw_start_bp.min(9_800) as u16;
                row.span_width_bp = 200;
            }
        }
    }

    rows
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct SubagentsStore {
    pub subagents: Vec<SubagentRow>,
    /// The one that the user is asked about before it goes on.
    pub continuing_subagent_id: String,
    /// Those that the user let go on and that do not work yet.
    pub starting_subagent_ids: Vec<String>,
    pub subagent_worktree_diff_open: bool,
    pub subagent_worktree_diff_title: String,
    pub subagent_worktree_diff_text: String,
    pub subagent_worktree_diff_truncated: bool,
    pub trajectory: Vec<TrajectoryRow>,
    pub subagents_subtab: String,
    pub expanded_subagent_id: String,
    pub active_subagent_transcript: Vec<SubagentTranscriptRow>,
    pub subagent_transcript_failed: bool,
    pub subagent_worktree_diff_id: String,
    pub subagent_worktree_diff_files: Vec<DiffFileRow>,
}

impl SubagentsStore {
    pub fn initial() -> Self {
        Self {
            subagents: Vec::new(),
            continuing_subagent_id: String::new(),
            starting_subagent_ids: Vec::new(),
            subagent_worktree_diff_open: false,
            subagent_worktree_diff_title: String::new(),
            subagent_worktree_diff_text: String::new(),
            subagent_worktree_diff_truncated: false,
            trajectory: Vec::new(),
            subagents_subtab: String::from("subagents"),
            expanded_subagent_id: String::new(),
            active_subagent_transcript: Vec::new(),
            subagent_transcript_failed: false,
            subagent_worktree_diff_id: String::new(),
            subagent_worktree_diff_files: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lilia_contracts::SubagentContinueRefusal;
    use lilia_harness::SubagentProgress;
    use serde_json::json;

    #[test]
    fn a_row_says_how_far_a_subagent_is_and_why_it_stopped() {
        let mut row = SubagentRow {
            subagent_id: "sub".into(),
            name: "审查".into(),
            status: "running".into(),
            summary: String::new(),
            end_cause: None,
            overview: SubagentOverview {
                progress: SubagentProgress {
                    steps: 7,
                    max_steps: Some(24),
                    tokens: 123_456,
                    max_total_tokens: Some(4_000_000),
                    ..SubagentProgress::default()
                },
                ..SubagentOverview::default()
            },
        };
        assert_eq!(
            row.progress_line(),
            "第 8 步，共 24 步 · 12.3 万 / 400 万词元"
        );
        assert!(!row.can_continue());

        row.status = "failed".into();
        row.overview.progress.max_steps = None;
        row.overview.progress.max_total_tokens = None;
        row.overview.progress.tokens = 950;
        assert_eq!(row.progress_line(), "7 步 · 950 词元");
        assert_eq!(row.reasons(), ["没有完成，原因见详情"]);
        assert!(row.can_continue());

        row.end_cause = Some(SubagentEndCause::Interrupted);
        row.overview.refusal = Some(SubagentContinueRefusal::WorktreeGone);
        assert_eq!(row.reasons(), ["应用退出时没有做完", "独立工作树已不在"]);
        assert!(!row.can_continue());
    }

    #[test]
    fn trajectory_rows_compute_offsets_step_durations_and_ratios() {
        let raw = json!({
            "session_id": "sess-test",
            "total_events": 3,
            "last_sequence": 3,
            "groups": [
                {
                    "source_kind": "model",
                    "items": [
                        {
                            "sequence": 1,
                            "summary": "first prompt",
                            "timestamp_unix_ms": 1_000,
                            "turn_id": "turn-1",
                            "usage": {
                                "input_tokens": 200,
                                "output_tokens": 50,
                                "cache_read_tokens": 100,
                                "total_tokens": 250
                            }
                        },
                        {
                            "sequence": 3,
                            "summary": "final reply",
                            "timestamp_unix_ms": 3_400,
                            "turn_id": "turn-1",
                            "usage": {
                                "input_tokens": 100,
                                "output_tokens": 100,
                                "cache_read_tokens": 0,
                                "total_tokens": 200
                            }
                        }
                    ]
                },
                {
                    "source_kind": "tool",
                    "items": [
                        {
                            "sequence": 2,
                            "summary": "tool call",
                            "timestamp_unix_ms": 1_400,
                            "turn_id": "turn-1",
                            "call_id": "call-1"
                        }
                    ]
                }
            ],
            "pending_approvals": [],
            "metrics": lilia_harness::TrajectoryMetrics::default()
        });
        let view: LiliaTrajectoryView = serde_json::from_value(raw).expect("parse trajectory view");
        let rows = trajectory_rows_from_view(&view);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].sequence, 1);
        assert_eq!(rows[0].timestamp_label, "+0ms");
        assert_eq!(rows[0].step_duration_ms, 0);
        assert_eq!(rows[0].duration_ratio_bp, 0);
        assert_eq!(rows[0].input_tokens, 200);
        assert_eq!(rows[0].output_tokens, 50);
        assert_eq!(rows[0].cache_read_tokens, 100);

        assert_eq!(rows[1].sequence, 2);
        assert_eq!(rows[1].timestamp_label, "+400ms");
        assert_eq!(rows[1].step_duration_ms, 400);
        assert_eq!(rows[1].step_duration_label, "400ms");
        assert_eq!(rows[1].duration_ratio_bp, 2_000);

        assert_eq!(rows[2].sequence, 3);
        assert_eq!(rows[2].timestamp_label, "+2.4s");
        assert_eq!(rows[2].step_duration_ms, 2_000);
        assert_eq!(rows[2].step_duration_label, "2.0s");
        assert_eq!(rows[2].duration_ratio_bp, 10_000);
    }
}
