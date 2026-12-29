use std::collections::{HashMap, HashSet};

use lilia_contracts::{TerminalGridDelta, TerminalGridSnapshot};
use lilia_harness::{AgentMessage, AgentRole, LiliaTrajectoryView};
use nana_ui::runtime::view::Store;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct PtyDetectedLinkRow {
    pub label: String,
    pub target: String,
    pub is_url: bool,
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
    pub exit_code: Option<i32>,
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
            if name.is_some_and(|n| !matches!(n, "terminal.exec" | "terminal.start")) {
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

pub fn terminal_rows_from_conversation(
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

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct TerminalStore {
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
    pub right_terminal_dock_open: bool,
    pub pty_scrollback_offset: usize,
    pub pty_scrollback_len: usize,
    pub pty_search_open: bool,
    pub pty_search_query: String,
    pub pty_search_matches: Vec<usize>,
    pub pty_search_current: usize,
    pub pty_detected_links: Vec<PtyDetectedLinkRow>,
    pub right_terminal_dock_height_px: u32,
}

impl TerminalStore {
    pub fn initial() -> Self {
        Self {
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
            right_terminal_dock_open: false,
            pty_scrollback_offset: 0,
            pty_scrollback_len: 0,
            pty_search_open: false,
            pty_search_query: String::new(),
            pty_search_matches: Vec::new(),
            pty_search_current: 0,
            pty_detected_links: Vec::new(),
            right_terminal_dock_height_px: 260,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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

        let rows = terminal_rows_from_conversation(&messages, None);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].call_summary, "[apps/desktop] cargo test --locked");
        assert_eq!(rows[0].exit_label, "exit 0");
        assert!(!rows[0].is_error);
    }
}
