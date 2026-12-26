use std::collections::{BTreeMap, HashSet};

use lilia_harness::{LiliaTrajectoryView, SubagentNode};
use nana_ui::runtime::view::Store;

use super::git::DiffFileRow;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct SubagentRow {
    pub subagent_id: String,
    pub parent_event_id: String,
    pub status: String,
    pub summary: String,
    pub event_count: usize,
}

impl SubagentRow {
    pub fn from_node(node: &SubagentNode) -> Self {
        Self {
            subagent_id: node.subagent_id.clone(),
            parent_event_id: node.parent_event_id.clone().unwrap_or_default(),
            status: node.status_label().to_owned(),
            summary: node.summary.clone(),
            event_count: node.event_count,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct SubagentTranscriptRow {
    pub id: String,
    pub role: String,
    pub content: String,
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

pub fn extract_subagent_role_from_summary(summary: &str) -> Option<String> {
    let trimmed = summary.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed
        .strip_prefix("Queued ")
        .or_else(|| trimmed.strip_prefix("Running "))
        && let Some((role, _)) = rest.split_once(" subagent")
    {
        let r = role.trim();
        if !r.is_empty() {
            return Some(r.to_owned());
        }
    }
    if let Some((role, _)) = trimmed.split_once(" subagent") {
        let r = role.trim();
        if !r.is_empty() && !r.contains(' ') {
            return Some(r.to_owned());
        }
    }
    None
}

pub fn subagent_rows_from_nodes(nodes: &[SubagentNode]) -> Vec<SubagentRow> {
    nodes.iter().map(SubagentRow::from_node).collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct SubagentsStore {
    pub subagents: Vec<SubagentRow>,
    pub subagent_roles: BTreeMap<String, String>,
    /// What to call the agents behind the roles, by role in lower case.
    pub subagent_labels: BTreeMap<String, String>,
    pub subagent_worktree_ids: Vec<String>,
    pub subagent_worktree_diff_open: bool,
    pub subagent_worktree_diff_title: String,
    pub subagent_worktree_diff_text: String,
    pub subagent_worktree_diff_truncated: bool,
    pub trajectory: Vec<TrajectoryRow>,
    pub subagents_subtab: String,
    pub expanded_subagent_id: String,
    pub active_subagent_transcript: Vec<SubagentTranscriptRow>,
    pub subagent_worktree_diff_id: String,
    pub subagent_worktree_diff_files: Vec<DiffFileRow>,
}

impl SubagentsStore {
    pub fn initial() -> Self {
        Self {
            subagents: Vec::new(),
            subagent_roles: BTreeMap::new(),
            subagent_labels: BTreeMap::new(),
            subagent_worktree_ids: Vec::new(),
            subagent_worktree_diff_open: false,
            subagent_worktree_diff_title: String::new(),
            subagent_worktree_diff_text: String::new(),
            subagent_worktree_diff_truncated: false,
            trajectory: Vec::new(),
            subagents_subtab: String::from("subagents"),
            expanded_subagent_id: String::new(),
            active_subagent_transcript: Vec::new(),
            subagent_worktree_diff_id: String::new(),
            subagent_worktree_diff_files: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
