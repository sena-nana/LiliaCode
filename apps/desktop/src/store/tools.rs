use std::collections::{BTreeMap, HashMap, HashSet};

use lilia_contracts::{TerminalGridDelta, TerminalGridSnapshot};
use lilia_harness::{
    AgentMessage, AgentRole, BrowserControl, BrowserHostRequest, BrowserHostRequestKind,
    BrowserState, DiffLine, GitDetailedStatusSnapshot, GitDiffResult, GitStatusSnapshot,
    LiliaTrajectoryView, SubagentNode, redact_url,
};
use nana_ui::runtime::view::Store;

pub const WORKSPACE_SEARCH_PAGE_SIZE: usize = 50;
pub const WORKSPACE_SEARCH_MAX_FILE_BYTES: usize = 256 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct OpenFileTab {
    pub path: String,
    pub content: String,
    pub language: String,
    pub truncated: bool,
    pub readonly: bool,
    pub dirty: bool,
    pub is_image: bool,
    pub image_slot: String,
    pub image_size: Option<[u32; 2]>,
    pub disk_mtime_nanos: u128,
    pub disk_hash: u64,
    pub conflict_detected: bool,
    pub conflict_disk_content: String,
    pub conflict_disk_mtime_nanos: u128,
    pub conflict_disk_hash: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct StashedProjectTabs {
    pub project_id: String,
    pub active_path: String,
    pub tabs: Vec<OpenFileTab>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct LspLocationRow {
    pub path: String,
    pub line: u32,
    pub character: u32,
    pub preview: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct GitConflictEntryRow {
    pub path: String,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct GitBranchDetailRow {
    pub name: String,
    pub is_current: bool,
    pub upstream: String,
    pub ahead: usize,
    pub behind: usize,
    pub gone: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct GitRemoteBranchRow {
    pub name: String,
    pub remote: String,
    pub branch: String,
    pub commit: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct PtyDetectedLinkRow {
    pub label: String,
    pub target: String,
    pub is_url: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct BrowserConsoleRow {
    pub level: String,
    pub text: String,
    pub url: String,
    pub line: Option<u32>,
    pub timestamp_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct BrowserNetworkRow {
    pub request_id: String,
    pub method: String,
    pub url: String,
    pub status: Option<u16>,
    pub mime_type: String,
    pub failed: bool,
    pub error_text: String,
    pub request_headers: Vec<(String, String)>,
    pub response_headers: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct WorkspaceFileEntryRow {
    pub path: String,
    pub name: String,
    pub parent_path: String,
    pub is_dir: bool,
    pub depth: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct FileOutlineRow {
    pub name: String,
    pub kind: String,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct LspCompletionOptionRow {
    pub label: String,
    pub detail: String,
    pub kind: String,
    pub insert_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct LspDiagnosticRow {
    pub path: String,
    pub line: u32,
    pub character: u32,
    pub end_line: u32,
    pub end_character: u32,
    pub severity: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct GitStatusEntryRow {
    pub id: String,
    pub bucket: String,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct DiffLineRow {
    pub id: String,
    pub kind: String,
    pub prefix: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct DiffHunkRow {
    pub id: String,
    pub header: String,
    pub lines: Vec<DiffLineRow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct DiffFileRow {
    pub path: String,
    pub is_binary: bool,
    pub hunk_count: usize,
    pub hunks: Vec<DiffHunkRow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct TerminalRecordRow {
    pub id: String,
    pub call_summary: String,
    pub exit_label: String,
    pub is_error: bool,
    pub stdout: String,
    pub stderr: String,
    pub duration_label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct PtyTabRow {
    pub session_id: String,
    pub title: String,
    pub cwd: String,
    pub shell: String,
    pub alive: bool,
}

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

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct BrowserTargetRow {
    pub id: String,
    pub role: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct BrowserTabRow {
    pub key: String,
    pub project_id: String,
    pub task_id: String,
    pub tab_id: String,
    pub control_label: String,
    pub is_human_control: bool,
    pub title: String,
    pub safe_url: String,
    pub lifecycle: u64,
    pub page_version: u64,
    pub target_count: usize,
    pub targets: Vec<BrowserTargetRow>,
    pub screenshot_artifact: String,
}

impl BrowserTabRow {
    pub fn from_state(state: &BrowserState) -> Self {
        let project_id = state.scope.project_id.as_str().to_owned();
        let task_id = state.scope.task_id.as_str().to_owned();
        let tab_id = state.scope.tab_id.clone();
        let (control_label, is_human_control) = match state.control {
            BrowserControl::Agent => (String::from("代理控制"), false),
            BrowserControl::Human => (String::from("人工接管"), true),
        };
        let title = if state.page.title.trim().is_empty() {
            tab_id.clone()
        } else {
            state.page.title.clone()
        };
        let safe_url = redact_url(&state.page.url);
        let targets: Vec<BrowserTargetRow> = state
            .page
            .targets
            .iter()
            .take(16)
            .map(|target| {
                let label = if target.name.trim().is_empty() {
                    target.id.clone()
                } else {
                    target.name.clone()
                };
                BrowserTargetRow {
                    id: target.id.clone(),
                    role: target.role.clone(),
                    label,
                }
            })
            .collect();
        Self {
            key: format!("{project_id}:{task_id}:{tab_id}"),
            project_id,
            task_id,
            tab_id,
            control_label,
            is_human_control,
            title,
            safe_url,
            lifecycle: state.lifecycle,
            page_version: state.page_version,
            target_count: state.page.targets.len(),
            targets,
            screenshot_artifact: state.page.screenshot_artifact.clone().unwrap_or_default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct BrowserHostRequestRow {
    pub id: u64,
    pub scope_label: String,
    pub kind_label: String,
    pub detail: String,
    pub lifecycle: u64,
    pub page_version: u64,
}

impl BrowserHostRequestRow {
    pub fn from_request(request: &BrowserHostRequest) -> Self {
        let scope_label = format!(
            "{}:{}:{}",
            request.scope.project_id.as_str(),
            request.scope.task_id.as_str(),
            request.scope.tab_id
        );
        let (kind_label, detail) = match &request.kind {
            BrowserHostRequestKind::Download { suggested_filename } => {
                (String::from("下载"), format!("文件: {suggested_filename}"))
            }
            BrowserHostRequestKind::Upload { multiple } => (
                String::from("上传"),
                if *multiple {
                    String::from("请求选择多个文件")
                } else {
                    String::from("请求选择单个文件")
                },
            ),
            BrowserHostRequestKind::NewWindow { url } => (
                String::from("新窗口"),
                format!("目标地址: {}", redact_url(url)),
            ),
        };
        Self {
            id: request.id,
            scope_label,
            kind_label,
            detail,
            lifecycle: request.lifecycle,
            page_version: request.page_version,
        }
    }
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
        if row.step_duration_ms > 0 {
            let start_ms = row.offset_ms.saturating_sub(row.step_duration_ms);
            if let Some(raw_start_bp) = start_ms.saturating_mul(10_000).checked_div(total_span_ms)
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

    rows
}

const MAX_GIT_STATUS_ENTRIES: usize = 120;
const MAX_DIFF_FILES: usize = 60;
const MAX_DIFF_LINES_PER_FILE: usize = 200;

pub fn git_status_entries_from_snapshot(snapshot: &GitStatusSnapshot) -> Vec<GitStatusEntryRow> {
    git_status_entries_from_snapshot_with_truncated(snapshot).0
}

pub fn git_status_entries_from_snapshot_with_truncated(
    snapshot: &GitStatusSnapshot,
) -> (Vec<GitStatusEntryRow>, bool) {
    let mut entries = Vec::new();
    let mut truncated = false;
    for (bucket, paths) in [
        ("Staged", &snapshot.staged),
        ("Unstaged", &snapshot.unstaged),
        ("Untracked", &snapshot.untracked),
    ] {
        let prefix = match bucket {
            "Staged" => "staged",
            "Unstaged" => "unstaged",
            _ => "untracked",
        };
        for path in paths {
            if entries.len() >= MAX_GIT_STATUS_ENTRIES {
                truncated = true;
                return (entries, truncated);
            }
            entries.push(GitStatusEntryRow {
                id: format!("{prefix}:{path}"),
                bucket: String::from(bucket),
                path: path.clone(),
            });
        }
    }
    (entries, truncated)
}

pub fn git_status_summary_text(snapshot: &GitStatusSnapshot) -> String {
    if !snapshot.is_git_repo {
        return String::from("非 Git 仓库");
    }
    let branch = snapshot.branch.as_deref().unwrap_or("游离指针");
    format!(
        "分支 {branch} · {} 已暂存 · {} 未暂存 · {} 未跟踪",
        snapshot.staged.len(),
        snapshot.unstaged.len(),
        snapshot.untracked.len()
    )
}

pub fn git_detailed_status_entries_from_snapshot_with_truncated(
    snapshot: &GitDetailedStatusSnapshot,
) -> (Vec<GitStatusEntryRow>, bool) {
    let basic = GitStatusSnapshot {
        branch: snapshot.branch.clone(),
        staged: snapshot.staged.clone(),
        unstaged: snapshot.unstaged.clone(),
        untracked: snapshot.untracked.clone(),
        is_git_repo: snapshot.is_git_repo,
    };
    git_status_entries_from_snapshot_with_truncated(&basic)
}

pub fn git_detailed_status_summary_text(snapshot: &GitDetailedStatusSnapshot) -> String {
    if !snapshot.is_git_repo {
        return String::from("非 Git 仓库");
    }
    let branch = snapshot.branch.as_deref().unwrap_or("游离指针");
    let tracking = match (snapshot.ahead, snapshot.behind) {
        (0, 0) => String::new(),
        (a, 0) => format!(" · ↑{a}"),
        (0, b) => format!(" · ↓{b}"),
        (a, b) => format!(" · ↑{a} ↓{b}"),
    };
    let conflict_part = if snapshot.unmerged.is_empty() {
        String::new()
    } else {
        format!(" · {} 冲突", snapshot.unmerged.len())
    };
    format!(
        "分支 {branch}{tracking}{conflict_part} · {} 已暂存 · {} 未暂存 · {} 未跟踪",
        snapshot.staged.len(),
        snapshot.unstaged.len(),
        snapshot.untracked.len()
    )
}

pub fn extract_terminal_links(text: &str) -> Vec<PtyDetectedLinkRow> {
    let mut seen = HashSet::new();
    let mut links = Vec::new();
    for raw_token in text.split_whitespace() {
        let token = raw_token
            .trim_end_matches('.')
            .trim_matches(|ch: char| {
                matches!(
                    ch,
                    '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '"' | '\'' | ',' | ';'
                )
            })
            .trim_end_matches('.');
        if token.len() < 4 {
            continue;
        }
        let is_url = token.starts_with("http://") || token.starts_with("https://");
        let is_path = !is_url
            && !token.starts_with("http")
            && (token.contains('/') || token.contains('\\'))
            && token
                .chars()
                .all(|ch| !ch.is_control() && ch != '=' && ch != '*');
        if !is_url && !is_path {
            continue;
        }
        if !seen.insert(token.to_owned()) {
            continue;
        }
        let label = if token.chars().count() > 48 {
            let tail: String = token
                .chars()
                .rev()
                .take(44)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            format!("...{tail}")
        } else {
            token.to_owned()
        };
        links.push(PtyDetectedLinkRow {
            label,
            target: token.to_owned(),
            is_url,
        });
        if links.len() >= 12 {
            break;
        }
    }
    links
}

pub fn diff_file_rows_from_result(diff: &GitDiffResult) -> Vec<DiffFileRow> {
    diff_file_rows_from_result_with_truncated(diff).0
}

pub fn diff_file_rows_from_result_with_truncated(diff: &GitDiffResult) -> (Vec<DiffFileRow>, bool) {
    let mut truncated = diff.files.len() > MAX_DIFF_FILES;
    let rows = diff
        .files
        .iter()
        .take(MAX_DIFF_FILES)
        .map(|file| {
            let mut remaining_lines = MAX_DIFF_LINES_PER_FILE;
            let mut hunks = Vec::new();
            for (hunk_idx, hunk) in file.hunks.iter().enumerate() {
                if remaining_lines == 0 {
                    truncated = true;
                    break;
                }
                if hunk.lines.len() > remaining_lines {
                    truncated = true;
                }
                let take_count = hunk.lines.len().min(remaining_lines);
                remaining_lines -= take_count;
                let lines = hunk
                    .lines
                    .iter()
                    .take(take_count)
                    .enumerate()
                    .map(|(line_idx, line)| {
                        let (kind, prefix, text) = match line {
                            DiffLine::Context(text) => ("context", " ", text.as_str()),
                            DiffLine::Added(text) => ("added", "+", text.as_str()),
                            DiffLine::Removed(text) => ("removed", "-", text.as_str()),
                        };
                        DiffLineRow {
                            id: format!("{}:{hunk_idx}:{line_idx}", file.path),
                            kind: kind.to_owned(),
                            prefix: prefix.to_owned(),
                            text: text.to_owned(),
                        }
                    })
                    .collect();
                hunks.push(DiffHunkRow {
                    id: format!("{}:{hunk_idx}", file.path),
                    header: hunk.header.clone(),
                    lines,
                });
            }
            DiffFileRow {
                path: file.path.clone(),
                is_binary: file.is_binary,
                hunk_count: hunks.len(),
                hunks,
            }
        })
        .collect();
    (rows, truncated)
}

pub fn parse_unified_diff_to_rows(raw: &str) -> (Vec<DiffFileRow>, bool) {
    let mut files: Vec<DiffFileRow> = Vec::new();
    let mut cur_path = String::new();
    let mut cur_binary = false;
    let mut cur_hunks: Vec<DiffHunkRow> = Vec::new();
    let mut cur_hunk_header = String::new();
    let mut cur_lines: Vec<DiffLineRow> = Vec::new();
    let mut truncated = false;
    let mut total_lines = 0usize;

    let flush_hunk = |path: &str,
                      hunks: &mut Vec<DiffHunkRow>,
                      header: &mut String,
                      lines: &mut Vec<DiffLineRow>| {
        if !header.is_empty() || !lines.is_empty() {
            let idx = hunks.len();
            hunks.push(DiffHunkRow {
                id: format!("{path}:{idx}"),
                header: std::mem::take(header),
                lines: std::mem::take(lines),
            });
        }
    };

    let flush_file = |files: &mut Vec<DiffFileRow>,
                      path: &mut String,
                      binary: &mut bool,
                      hunks: &mut Vec<DiffHunkRow>,
                      header: &mut String,
                      lines: &mut Vec<DiffLineRow>| {
        flush_hunk(path, hunks, header, lines);
        if !path.is_empty() {
            let p = std::mem::take(path);
            let h = std::mem::take(hunks);
            let b = *binary;
            *binary = false;
            files.push(DiffFileRow {
                path: p,
                is_binary: b,
                hunk_count: h.len(),
                hunks: h,
            });
        }
    };

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush_file(
                &mut files,
                &mut cur_path,
                &mut cur_binary,
                &mut cur_hunks,
                &mut cur_hunk_header,
                &mut cur_lines,
            );
            if files.len() >= MAX_DIFF_FILES {
                truncated = true;
                break;
            }
            cur_path = rest
                .split_whitespace()
                .last()
                .map(|s| s.strip_prefix("b/").unwrap_or(s))
                .unwrap_or("unknown")
                .to_owned();
            total_lines = 0;
        } else if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
            cur_binary = true;
        } else if let Some(p) = line.strip_prefix("+++ b/") {
            if cur_path.is_empty() {
                cur_path = p.to_owned();
            }
        } else if line.starts_with("@@") {
            flush_hunk(
                &cur_path,
                &mut cur_hunks,
                &mut cur_hunk_header,
                &mut cur_lines,
            );
            cur_hunk_header = line.to_owned();
        } else if !cur_hunk_header.is_empty() {
            if total_lines >= MAX_DIFF_LINES_PER_FILE {
                truncated = true;
                continue;
            }
            let hunk_idx = cur_hunks.len();
            let line_idx = cur_lines.len();
            let (kind, prefix, text) = if let Some(t) = line.strip_prefix('+') {
                ("added", "+", t)
            } else if let Some(t) = line.strip_prefix('-') {
                ("removed", "-", t)
            } else {
                let t = line.strip_prefix(' ').unwrap_or(line);
                ("context", " ", t)
            };
            cur_lines.push(DiffLineRow {
                id: format!("{cur_path}:{hunk_idx}:{line_idx}"),
                kind: kind.to_owned(),
                prefix: prefix.to_owned(),
                text: text.to_owned(),
            });
            total_lines += 1;
        }
    }

    if files.len() < MAX_DIFF_FILES {
        flush_file(
            &mut files,
            &mut cur_path,
            &mut cur_binary,
            &mut cur_hunks,
            &mut cur_hunk_header,
            &mut cur_lines,
        );
    }

    (files, truncated)
}

fn format_terminal_command_from_input(input: &serde_json::Value) -> Option<String> {
    let obj = input.as_object()?;
    let cmd_str = if let Some(program) = obj
        .get("program")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let args: Vec<&str> = obj
            .get("args")
            .and_then(serde_json::Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(serde_json::Value::as_str)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if args.is_empty() {
            program.to_owned()
        } else {
            format!("{program} {}", args.join(" "))
        }
    } else {
        let command = obj
            .get("command")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        command.to_owned()
    };

    let cwd = obj
        .get("cwd")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != ".");
    Some(match cwd {
        Some(dir) => format!("[{dir}] {cmd_str}"),
        None => cmd_str,
    })
}

fn extract_terminal_commands_by_call_id(messages: &[AgentMessage]) -> HashMap<String, String> {
    let mut commands = HashMap::new();
    for message in messages {
        if message.role != AgentRole::Assistant {
            continue;
        }
        let Some(calls) = message
            .metadata
            .as_ref()
            .and_then(|meta| meta.get("tool_calls"))
            .and_then(serde_json::Value::as_array)
        else {
            continue;
        };
        for call in calls {
            let call_id = call
                .get("call_id")
                .or_else(|| call.get("id"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let name = call
                .get("name")
                .or_else(|| call.get("function").and_then(|f| f.get("name")))
                .and_then(serde_json::Value::as_str);
            if name.is_some_and(|n| n != "terminal.exec") {
                continue;
            }
            let Some(cid) = call_id else {
                continue;
            };
            let input_val = call.get("input").cloned().or_else(|| {
                call.get("function")
                    .and_then(|f| f.get("arguments"))
                    .and_then(|args| match args {
                        serde_json::Value::String(s) => serde_json::from_str(s).ok(),
                        other => Some(other.clone()),
                    })
            });
            if let Some(cmd) = input_val
                .as_ref()
                .and_then(format_terminal_command_from_input)
            {
                commands.insert(cid.to_owned(), cmd);
            }
        }
    }
    commands
}

pub fn terminal_rows_from_task(
    messages: &[AgentMessage],
    trajectory_view: Option<&LiliaTrajectoryView>,
) -> Vec<TerminalRecordRow> {
    let commands_by_call_id = extract_terminal_commands_by_call_id(messages);
    let mut rows = Vec::new();
    let mut seen_calls = 0usize;

    for (index, message) in messages.iter().enumerate() {
        if message.role != AgentRole::Tool {
            continue;
        }
        let is_named_terminal = message.name.as_deref() == Some("terminal.exec")
            || message
                .metadata
                .as_ref()
                .and_then(|meta| meta.get("tool"))
                .and_then(serde_json::Value::as_str)
                == Some("terminal.exec");

        let parsed_json = serde_json::from_str::<serde_json::Value>(&message.content).ok();
        let looks_like_terminal_json = parsed_json.as_ref().is_some_and(|val| {
            val.get("exit_code").is_some()
                && val.get("stdout").is_some()
                && val.get("stderr").is_some()
                && val.get("timed_out").is_some()
        });

        if !is_named_terminal && !looks_like_terminal_json {
            continue;
        }

        seen_calls += 1;
        let call_id = message
            .metadata
            .as_ref()
            .and_then(|meta| meta.get("call_id"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let call_summary = call_id
            .and_then(|cid| commands_by_call_id.get(cid).cloned())
            .or_else(|| {
                message
                    .metadata
                    .as_ref()
                    .and_then(format_terminal_command_from_input)
            })
            .or_else(|| call_id.map(|cid| format!("terminal.exec ({cid})")))
            .unwrap_or_else(|| format!("terminal.exec #{seen_calls}"));

        if let Some(json_out) = parsed_json.filter(|_| looks_like_terminal_json) {
            let exit_code = json_out
                .get("exit_code")
                .and_then(serde_json::Value::as_i64);
            let timed_out = json_out
                .get("timed_out")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let truncated = json_out
                .get("truncated")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let stdout = json_out
                .get("stdout")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let stderr = json_out
                .get("stderr")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let duration_ms = json_out
                .get("duration_ms")
                .and_then(serde_json::Value::as_u64);

            let exit_label = if timed_out {
                String::from("Timed out")
            } else if let Some(code) = exit_code {
                format!("exit {code}")
            } else {
                String::from("exit --")
            };
            let is_error =
                timed_out || exit_code.is_some_and(|code| code != 0) || !stderr.trim().is_empty();
            let duration_label = match (duration_ms, truncated) {
                (Some(ms), true) => format!("{ms} ms · truncated"),
                (Some(ms), false) => format!("{ms} ms"),
                (None, true) => String::from("truncated"),
                (None, false) => String::new(),
            };

            rows.push(TerminalRecordRow {
                id: format!("term-msg-{index}"),
                call_summary,
                exit_label,
                is_error,
                stdout,
                stderr,
                duration_label,
            });
        } else {
            rows.push(TerminalRecordRow {
                id: format!("term-msg-{index}"),
                call_summary,
                exit_label: String::from("recorded"),
                is_error: false,
                stdout: message.content.clone(),
                stderr: String::new(),
                duration_label: String::new(),
            });
        }
    }

    if rows.is_empty()
        && let Some(view) = trajectory_view
    {
        for group in &view.groups {
            if group.source_kind != "tool" {
                continue;
            }
            for (idx, item) in group.items.iter().enumerate() {
                if item.summary.contains("terminal.exec") {
                    rows.push(TerminalRecordRow {
                        id: format!("term-traj-{}-{idx}", item.sequence.unwrap_or(idx as u64)),
                        call_summary: item.summary.clone(),
                        exit_label: String::from("trajectory"),
                        is_error: false,
                        stdout: String::new(),
                        stderr: String::new(),
                        duration_label: item.call_id.clone().unwrap_or_default(),
                    });
                }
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

pub fn browser_tab_rows_from_states(states: &[BrowserState]) -> Vec<BrowserTabRow> {
    states.iter().map(BrowserTabRow::from_state).collect()
}

pub fn browser_host_request_rows_from_requests(
    requests: &[BrowserHostRequest],
) -> Vec<BrowserHostRequestRow> {
    requests
        .iter()
        .map(BrowserHostRequestRow::from_request)
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ToolsStore {
    pub workspace_files: Vec<WorkspaceFileEntryRow>,
    pub workspace_files_truncated: bool,
    pub files_sidebar_mode: String,
    pub workspace_search_query: String,
    pub workspace_search_offset: usize,
    pub workspace_search_hits: Vec<super::WorkspaceSearchHitRow>,
    pub workspace_search_has_more: bool,
    pub workspace_search_skipped_files: usize,
    pub workspace_search_loading: bool,
    pub workspace_search_error: String,
    pub pending_editor_jump: Option<(String, u32, u32, u64)>,
    pub selected_file_path: String,
    pub selected_file_content: String,
    pub selected_file_truncated: bool,
    pub selected_file_dirty: bool,
    pub selected_file_readonly: bool,
    pub selected_file_language: String,
    pub selected_dir_path: String,
    pub new_file_form_open: bool,
    pub draft_new_file_path: String,
    pub new_dir_form_open: bool,
    pub draft_new_dir_path: String,
    pub rename_path_target: String,
    pub draft_rename_path: String,
    pub lsp_diagnostics: Vec<LspDiagnosticRow>,
    pub git_is_repo: bool,
    pub git_branch: String,
    pub git_branches: Vec<String>,
    pub new_branch_form_open: bool,
    pub draft_new_branch_name: String,
    pub git_status_summary: String,
    pub git_diff_truncated: bool,
    pub git_entries: Vec<GitStatusEntryRow>,
    pub diff_files: Vec<DiffFileRow>,
    pub diff_view_staged: bool,
    pub staged_diff_truncated: bool,
    pub staged_diff_files: Vec<DiffFileRow>,
    pub untracked_preview_path: String,
    pub untracked_preview_lines: Vec<String>,
    pub untracked_preview_binary: bool,
    pub untracked_preview_truncated: bool,
    pub draft_commit_message: String,
    pub diff_subtab: String,
    pub git_stashes: Vec<super::GitStashEntryRow>,
    pub git_log_entries: Vec<super::GitLogEntryRow>,
    pub git_worktrees: Vec<super::GitWorktreeRow>,
    pub draft_worktree_path: String,
    pub draft_worktree_branch: String,
    pub terminal_records: Vec<TerminalRecordRow>,
    pub terminal_subtab: String,
    pub available_shells: Vec<(String, String)>,
    pub pty_auto_spawned_for_project: String,
    pub pty_tabs: Vec<PtyTabRow>,
    pub active_pty_id: String,
    pub pty_screen: TerminalGridSnapshot,
    pub pty_cols: u16,
    pub pty_rows: u16,
    pub agent_terminal_running: bool,
    pub live_terminal_stdout: String,
    pub live_terminal_stderr: String,
    pub live_terminal_elapsed_ms: u64,
    pub browser_available: bool,
    pub browser_visible_window: bool,
    pub browser_visible_window_busy: bool,
    pub browser_tabs: Vec<BrowserTabRow>,
    pub browser_host_requests: Vec<BrowserHostRequestRow>,
    pub browser_address_input: String,
    pub active_browser_tab_key: String,
    pub browser_page_excerpt: String,
    pub browser_viewport_slot: String,
    pub browser_viewport_size: Option<[u32; 2]>,
    pub browser_image_preview_open: bool,
    pub browser_click_target: String,
    pub browser_type_target: String,
    pub browser_type_text: String,
    pub subagents: Vec<SubagentRow>,
    pub subagent_roles: BTreeMap<String, String>,
    pub subagent_worktree_ids: Vec<String>,
    pub subagent_worktree_diff_open: bool,
    pub subagent_worktree_diff_title: String,
    pub subagent_worktree_diff_text: String,
    pub subagent_worktree_diff_truncated: bool,
    pub trajectory: Vec<TrajectoryRow>,
    pub subagents_subtab: String,
    pub expanded_subagent_id: String,
    pub active_subagent_transcript: Vec<SubagentTranscriptRow>,
    // Wave 2 desktop-workbench extensions:
    pub open_files_project_id: String,
    pub open_files: Vec<OpenFileTab>,
    pub stashed_open_files: Vec<StashedProjectTabs>,
    pub pending_close_dirty_tab: String,
    pub pending_close_panel_confirm: bool,
    pub selected_file_is_image: bool,
    pub selected_file_image_slot: String,
    pub selected_file_image_size: Option<[u32; 2]>,
    pub selected_file_disk_conflict: bool,
    pub workspace_search_case_sensitive: bool,
    pub workspace_search_use_regex: bool,
    pub workspace_search_file_glob: String,
    pub files_find_open_seq: u64,
    pub lsp_status_label: String,
    pub selected_file_outline: Vec<FileOutlineRow>,
    pub lsp_completions_path: String,
    pub lsp_completions: Vec<LspCompletionOptionRow>,
    pub lsp_hover_location: String,
    pub lsp_hover_contents: String,
    pub lsp_references_query: String,
    pub lsp_references: Vec<LspLocationRow>,
    pub diff_full_expanded: bool,
    pub git_commit_preview_hash: String,
    pub git_commit_preview_text: String,
    pub git_commit_preview_truncated: bool,
    pub git_upstream: String,
    pub git_ahead: usize,
    pub git_behind: usize,
    pub git_conflicts: Vec<GitConflictEntryRow>,
    pub git_branch_details: Vec<GitBranchDetailRow>,
    pub git_remote_branches: Vec<GitRemoteBranchRow>,
    pub git_commit_amend: bool,
    pub git_commit_generating: bool,
    pub git_stash_preview_ref: String,
    pub git_stash_preview_files: Vec<DiffFileRow>,
    pub git_stash_preview_truncated: bool,
    pub git_worktree_force_remove: bool,
    pub pending_git_confirm_kind: String,
    pub pending_git_confirm_target: String,
    pub right_terminal_dock_open: bool,
    pub pty_scrollback_offset: usize,
    pub pty_scrollback_len: usize,
    pub pty_search_open: bool,
    pub pty_search_query: String,
    pub pty_search_matches: Vec<usize>,
    pub pty_search_current: usize,
    pub pty_detected_links: Vec<PtyDetectedLinkRow>,
    pub browser_allow_localhost: bool,
    pub browser_binary_hint: String,
    pub browser_inspector_subtab: String,
    pub browser_console_input: String,
    pub browser_console_logs: Vec<BrowserConsoleRow>,
    pub browser_network_logs: Vec<BrowserNetworkRow>,
    pub subagent_worktree_diff_id: String,
    pub subagent_worktree_diff_files: Vec<DiffFileRow>,
    pub diff_commit_expanded: bool,
    pub files_expanded_dirs: Vec<String>,
    pub files_tree_filter: String,
    pub files_show_all_diagnostics: bool,
    pub right_terminal_dock_height_px: u32,
}

impl ToolsStore {
    pub fn initial(git_status_summary: String) -> Self {
        Self {
            workspace_files: Vec::new(),
            workspace_files_truncated: false,
            files_sidebar_mode: String::from("tree"),
            workspace_search_query: String::new(),
            workspace_search_offset: 0,
            workspace_search_hits: Vec::new(),
            workspace_search_has_more: false,
            workspace_search_skipped_files: 0,
            workspace_search_loading: false,
            workspace_search_error: String::new(),
            pending_editor_jump: None,
            selected_file_path: String::new(),
            selected_file_content: String::new(),
            selected_file_truncated: false,
            selected_file_dirty: false,
            selected_file_readonly: false,
            selected_file_language: String::new(),
            selected_dir_path: String::new(),
            new_file_form_open: false,
            draft_new_file_path: String::new(),
            new_dir_form_open: false,
            draft_new_dir_path: String::new(),
            rename_path_target: String::new(),
            draft_rename_path: String::new(),
            lsp_diagnostics: Vec::new(),
            git_is_repo: false,
            git_branch: String::new(),
            git_branches: Vec::new(),
            new_branch_form_open: false,
            draft_new_branch_name: String::new(),
            git_status_summary,
            git_diff_truncated: false,
            git_entries: Vec::new(),
            diff_files: Vec::new(),
            diff_view_staged: false,
            staged_diff_truncated: false,
            staged_diff_files: Vec::new(),
            untracked_preview_path: String::new(),
            untracked_preview_lines: Vec::new(),
            untracked_preview_binary: false,
            untracked_preview_truncated: false,
            draft_commit_message: String::new(),
            diff_subtab: String::from("changes"),
            git_stashes: Vec::new(),
            git_log_entries: Vec::new(),
            git_worktrees: Vec::new(),
            draft_worktree_path: String::new(),
            draft_worktree_branch: String::new(),
            terminal_records: Vec::new(),
            terminal_subtab: String::from("interactive"),
            available_shells: Vec::new(),
            pty_auto_spawned_for_project: String::new(),
            pty_tabs: Vec::new(),
            active_pty_id: String::new(),
            pty_screen: TerminalGridSnapshot::blank(96, 24),
            pty_cols: 96,
            pty_rows: 24,
            agent_terminal_running: false,
            live_terminal_stdout: String::new(),
            live_terminal_stderr: String::new(),
            live_terminal_elapsed_ms: 0,
            browser_available: false,
            browser_visible_window: false,
            browser_visible_window_busy: false,
            browser_tabs: Vec::new(),
            browser_host_requests: Vec::new(),
            browser_address_input: String::from("https://"),
            active_browser_tab_key: String::new(),
            browser_page_excerpt: String::new(),
            browser_viewport_slot: String::new(),
            browser_viewport_size: None,
            browser_image_preview_open: false,
            browser_click_target: String::new(),
            browser_type_target: String::new(),
            browser_type_text: String::new(),
            subagents: Vec::new(),
            subagent_roles: BTreeMap::new(),
            subagent_worktree_ids: Vec::new(),
            subagent_worktree_diff_open: false,
            subagent_worktree_diff_title: String::new(),
            subagent_worktree_diff_text: String::new(),
            subagent_worktree_diff_truncated: false,
            trajectory: Vec::new(),
            subagents_subtab: String::from("subagents"),
            expanded_subagent_id: String::new(),
            active_subagent_transcript: Vec::new(),
            open_files_project_id: String::new(),
            open_files: Vec::new(),
            stashed_open_files: Vec::new(),
            pending_close_dirty_tab: String::new(),
            pending_close_panel_confirm: false,
            selected_file_is_image: false,
            selected_file_image_slot: String::new(),
            selected_file_image_size: None,
            selected_file_disk_conflict: false,
            workspace_search_case_sensitive: false,
            workspace_search_use_regex: false,
            workspace_search_file_glob: String::new(),
            files_find_open_seq: 0,
            lsp_status_label: String::from("语言服务：未检测"),
            selected_file_outline: Vec::new(),
            lsp_completions_path: String::new(),
            lsp_completions: Vec::new(),
            lsp_hover_location: String::new(),
            lsp_hover_contents: String::new(),
            lsp_references_query: String::new(),
            lsp_references: Vec::new(),
            diff_full_expanded: false,
            git_commit_preview_hash: String::new(),
            git_commit_preview_text: String::new(),
            git_commit_preview_truncated: false,
            git_upstream: String::new(),
            git_ahead: 0,
            git_behind: 0,
            git_conflicts: Vec::new(),
            git_branch_details: Vec::new(),
            git_remote_branches: Vec::new(),
            git_commit_amend: false,
            git_commit_generating: false,
            git_stash_preview_ref: String::new(),
            git_stash_preview_files: Vec::new(),
            git_stash_preview_truncated: false,
            git_worktree_force_remove: false,
            pending_git_confirm_kind: String::new(),
            pending_git_confirm_target: String::new(),
            right_terminal_dock_open: false,
            pty_scrollback_offset: 0,
            pty_scrollback_len: 0,
            pty_search_open: false,
            pty_search_query: String::new(),
            pty_search_matches: Vec::new(),
            pty_search_current: 0,
            pty_detected_links: Vec::new(),
            browser_allow_localhost: false,
            browser_binary_hint: String::new(),
            browser_inspector_subtab: String::from("details"),
            browser_console_input: String::new(),
            browser_console_logs: Vec::new(),
            browser_network_logs: Vec::new(),
            subagent_worktree_diff_id: String::new(),
            subagent_worktree_diff_files: Vec::new(),
            diff_commit_expanded: false,
            files_expanded_dirs: Vec::new(),
            files_tree_filter: String::new(),
            files_show_all_diagnostics: false,
            right_terminal_dock_height_px: 260,
        }
    }
}

pub fn apply_grid_delta_to_snapshot(
    snapshot: &mut TerminalGridSnapshot,
    delta: TerminalGridDelta,
) -> bool {
    if delta.full_reset
        || snapshot.columns != delta.columns
        || snapshot.rows != delta.rows
        || snapshot.cells.len() != usize::from(delta.columns) * usize::from(delta.rows)
    {
        return false;
    }
    let cols = usize::from(delta.columns);
    for row_delta in delta.changed_rows {
        let start = usize::from(row_delta.row) * cols;
        let end = start + cols;
        if row_delta.cells.len() == cols && end <= snapshot.cells.len() {
            snapshot.cells[start..end].clone_from_slice(&row_delta.cells);
        } else {
            return false;
        }
    }
    snapshot.revision = delta.revision;
    snapshot.cursor = delta.cursor;
    snapshot.application_cursor = delta.application_cursor;
    snapshot.bracketed_paste = delta.bracketed_paste;
    snapshot.alternate_screen = delta.alternate_screen;
    true
}

pub fn terminal_snapshot_plain_text(snapshot: &TerminalGridSnapshot) -> String {
    let mut out = String::new();
    for row in 0..snapshot.rows {
        if let Some(cells) = snapshot.row_cells(row) {
            let mut line = String::new();
            for cell in cells {
                if cell.width > 0 {
                    line.push_str(&cell.text);
                }
            }
            let trimmed = line.trim_end();
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(trimmed);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lilia_harness::{DiffFile, DiffHunk};
    use serde_json::json;

    #[test]
    fn terminal_rows_extract_command_from_assistant_tool_calls() {
        let messages = vec![
            AgentMessage {
                role: AgentRole::Assistant,
                content: String::new(),
                name: None,
                metadata: Some(json!({
                    "tool_calls": [
                        {
                            "call_id": "call-42",
                            "name": "terminal.exec",
                            "input": {
                                "program": "cargo",
                                "args": ["test", "--locked"],
                                "cwd": "apps/desktop"
                            }
                        }
                    ]
                })),
                parts: Vec::new(),
            },
            AgentMessage {
                role: AgentRole::Tool,
                content: json!({
                    "exit_code": 0,
                    "timed_out": false,
                    "truncated": false,
                    "stdout": "ok",
                    "stderr": "",
                    "duration_ms": 120
                })
                .to_string(),
                name: Some(String::from("terminal.exec")),
                metadata: Some(json!({ "call_id": "call-42" })),
                parts: Vec::new(),
            },
        ];

        let rows = terminal_rows_from_task(&messages, None);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].call_summary, "[apps/desktop] cargo test --locked");
        assert_eq!(rows[0].exit_label, "exit 0");
        assert!(!rows[0].is_error);
    }

    #[test]
    fn git_status_and_diff_truncation_flags_are_reported_honestly() {
        let mut snapshot = GitStatusSnapshot {
            is_git_repo: true,
            branch: Some(String::from("main")),
            staged: Vec::new(),
            unstaged: Vec::new(),
            untracked: Vec::new(),
        };
        for i in 0..(MAX_GIT_STATUS_ENTRIES + 5) {
            snapshot.untracked.push(format!("file_{i}.txt"));
        }
        let (entries, entries_truncated) =
            git_status_entries_from_snapshot_with_truncated(&snapshot);
        assert_eq!(entries.len(), MAX_GIT_STATUS_ENTRIES);
        assert!(entries_truncated);

        let lines = (0..(MAX_DIFF_LINES_PER_FILE + 10))
            .map(|i| DiffLine::Added(format!("line {i}")))
            .collect();
        let diff = GitDiffResult {
            is_git_repo: true,
            raw_diff: String::new(),
            truncated: false,
            files: vec![DiffFile {
                old_path: None,
                new_path: Some(String::from("big.rs")),
                path: String::from("big.rs"),
                is_binary: false,
                hunks: vec![DiffHunk {
                    header: String::from("@@ -0,0 +1,210 @@"),
                    old_start: 0,
                    old_lines: 0,
                    new_start: 1,
                    new_lines: MAX_DIFF_LINES_PER_FILE + 10,
                    lines,
                }],
            }],
        };
        let (diff_rows, diff_truncated) = diff_file_rows_from_result_with_truncated(&diff);
        assert_eq!(diff_rows.len(), 1);
        assert_eq!(diff_rows[0].hunks[0].lines.len(), MAX_DIFF_LINES_PER_FILE);
        assert!(diff_truncated);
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
