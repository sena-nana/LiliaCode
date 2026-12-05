use std::collections::HashSet;

use lilia_contracts::{TerminalGridDelta, TerminalGridSnapshot};
use lilia_harness::{
    AgentMessage, AgentRole, BrowserControl, BrowserHostRequest, BrowserHostRequestKind,
    BrowserState, DiffLine, GitDiffResult, GitStatusSnapshot, LiliaTrajectoryView, SubagentNode,
    redact_url,
};
use nana_ui::runtime::view::Store;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct WorkspaceFileEntryRow {
    pub path: String,
    pub name: String,
    pub parent_path: String,
    pub is_dir: bool,
    pub depth: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct LspDiagnosticRow {
    pub path: String,
    pub line: u32,
    pub character: u32,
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
            BrowserHostRequestKind::Download { suggested_filename } => (
                String::from("下载"),
                format!("文件: {suggested_filename}"),
            ),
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

pub fn trajectory_rows_from_view(view: &LiliaTrajectoryView) -> Vec<TrajectoryRow> {
    let mut rows = Vec::new();
    let mut used_sequences = HashSet::new();
    let mut next_fallback = 1_u64;

    for group in &view.groups {
        for item in &group.items {
            let mut sequence = item.sequence.unwrap_or(next_fallback);
            while !used_sequences.insert(sequence) {
                sequence = sequence.saturating_add(1);
            }
            next_fallback = next_fallback.max(sequence.saturating_add(1));
            rows.push(TrajectoryRow {
                sequence,
                source_kind: group.source_kind.clone(),
                summary: item.summary.clone(),
            });
        }
    }

    rows.sort_by_key(|row| row.sequence);
    rows
}

const MAX_GIT_STATUS_ENTRIES: usize = 120;
const MAX_DIFF_FILES: usize = 60;
const MAX_DIFF_LINES_PER_FILE: usize = 200;

pub fn git_status_entries_from_snapshot(snapshot: &GitStatusSnapshot) -> Vec<GitStatusEntryRow> {
    let mut entries = Vec::new();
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
                return entries;
            }
            entries.push(GitStatusEntryRow {
                id: format!("{prefix}:{path}"),
                bucket: String::from(bucket),
                path: path.clone(),
            });
        }
    }
    entries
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

pub fn diff_file_rows_from_result(diff: &GitDiffResult) -> Vec<DiffFileRow> {
    diff.files
        .iter()
        .take(MAX_DIFF_FILES)
        .map(|file| {
            let mut remaining_lines = MAX_DIFF_LINES_PER_FILE;
            let mut hunks = Vec::new();
            for (hunk_idx, hunk) in file.hunks.iter().enumerate() {
                if remaining_lines == 0 {
                    break;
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
        .collect()
}

pub fn terminal_rows_from_task(
    messages: &[AgentMessage],
    trajectory_view: Option<&LiliaTrajectoryView>,
) -> Vec<TerminalRecordRow> {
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
        let call_summary = message
            .metadata
            .as_ref()
            .and_then(|meta| meta.get("call_id"))
            .and_then(serde_json::Value::as_str)
            .map(|call_id| format!("terminal.exec ({call_id})"))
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
    pub selected_file_path: String,
    pub selected_file_content: String,
    pub selected_file_truncated: bool,
    pub selected_file_dirty: bool,
    pub selected_file_readonly: bool,
    pub selected_file_language: String,
    pub new_file_form_open: bool,
    pub draft_new_file_path: String,
    pub lsp_diagnostics: Vec<LspDiagnosticRow>,
    pub git_is_repo: bool,
    pub git_branch: String,
    pub git_status_summary: String,
    pub git_diff_truncated: bool,
    pub git_entries: Vec<GitStatusEntryRow>,
    pub diff_files: Vec<DiffFileRow>,
    pub diff_view_staged: bool,
    pub staged_diff_truncated: bool,
    pub staged_diff_files: Vec<DiffFileRow>,
    pub draft_commit_message: String,
    pub terminal_records: Vec<TerminalRecordRow>,
    pub terminal_subtab: String,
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
    pub browser_tabs: Vec<BrowserTabRow>,
    pub browser_host_requests: Vec<BrowserHostRequestRow>,
    pub browser_address_input: String,
    pub active_browser_tab_key: String,
    pub browser_page_excerpt: String,
    pub browser_viewport_slot: String,
    pub browser_viewport_size: Option<(u32, u32)>,
    pub browser_image_preview_open: bool,
    pub browser_click_target: String,
    pub browser_type_target: String,
    pub browser_type_text: String,
    pub subagents: Vec<SubagentRow>,
    pub trajectory: Vec<TrajectoryRow>,
    pub subagents_subtab: String,
    pub expanded_subagent_id: String,
    pub active_subagent_transcript: Vec<SubagentTranscriptRow>,
}

impl ToolsStore {
    pub fn initial(git_status_summary: String) -> Self {
        Self {
            workspace_files: Vec::new(),
            selected_file_path: String::new(),
            selected_file_content: String::new(),
            selected_file_truncated: false,
            selected_file_dirty: false,
            selected_file_readonly: false,
            selected_file_language: String::new(),
            new_file_form_open: false,
            draft_new_file_path: String::new(),
            lsp_diagnostics: Vec::new(),
            git_is_repo: false,
            git_branch: String::new(),
            git_status_summary,
            git_diff_truncated: false,
            git_entries: Vec::new(),
            diff_files: Vec::new(),
            diff_view_staged: false,
            staged_diff_truncated: false,
            staged_diff_files: Vec::new(),
            draft_commit_message: String::new(),
            terminal_records: Vec::new(),
            terminal_subtab: String::from("interactive"),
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
            trajectory: Vec::new(),
            subagents_subtab: String::from("subagents"),
            expanded_subagent_id: String::new(),
            active_subagent_transcript: Vec::new(),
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
