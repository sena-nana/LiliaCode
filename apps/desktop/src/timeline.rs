use std::collections::HashSet;

use lilia_contracts::{AgentSessionRef, TaskId, TimelineProjectionEvent};
use lilia_harness::{
    AgentMessage, LiliaTrajectoryView, TimelineStepKind, project_trajectory_to_timeline_events,
};
use nana_ui::Icon;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::SemanticColorRole;
use nana_ui::runtime::view::Store;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TimelineRole {
    User,
    Reply,
    Step(StepKind),
    Group,
}

impl TimelineRole {
    pub fn icon(self) -> Icon {
        match self {
            Self::User => tabler::MESSAGE,
            Self::Reply => tabler::SPARKLES,
            Self::Step(kind) => kind.icon(),
            Self::Group => tabler::LIST_DETAILS,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Reply => "reply",
            Self::Step(_) => "step",
            Self::Group => "group",
        }
    }

    pub fn from_parts(role_kind: &str, step_kind: &str) -> Self {
        match role_kind {
            "user" => Self::User,
            "reply" => Self::Reply,
            "group" => Self::Group,
            _ => Self::Step(StepKind::from_key(step_kind)),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TimelineTone {
    #[default]
    Settled,
    Running,
    Waiting,
    Failed,
}

impl TimelineTone {
    pub fn from_status(status: &str) -> Self {
        match status {
            "running" | "started" | "in_progress" | "streaming" | "starting" => Self::Running,
            "pending" | "requires_action" | "waiting" | "waiting_approval" | "queued" => {
                Self::Waiting
            }
            "failed" | "error" | "cancelled" | "interrupted" => Self::Failed,
            _ => Self::Settled,
        }
    }

    pub fn icon_role(self) -> SemanticColorRole {
        match self {
            Self::Settled => SemanticColorRole::Faint,
            Self::Running => SemanticColorRole::Accent,
            Self::Waiting => SemanticColorRole::Warning,
            Self::Failed => SemanticColorRole::Danger,
        }
    }

    pub fn title_role(self) -> SemanticColorRole {
        match self {
            Self::Settled => SemanticColorRole::Muted,
            Self::Running => SemanticColorRole::Text,
            Self::Waiting => SemanticColorRole::Warning,
            Self::Failed => SemanticColorRole::Danger,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Settled => "settled",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Failed => "failed",
        }
    }

    pub fn from_key(value: &str) -> Self {
        match value {
            "running" => Self::Running,
            "waiting" => Self::Waiting,
            "failed" => Self::Failed,
            _ => Self::Settled,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StepKind {
    Thinking,
    Run,
    Read,
    Edit,
    Search,
    Web,
    Agent,
    Plan,
    Todo,
    Ask,
    Tool,
    FileChange,
    Context,
    Usage,
    Status,
    Error,
    Note,
}

impl StepKind {
    pub fn classify(kind: &str, tool: Option<&str>, status: &str) -> Self {
        Self::from_harness(TimelineStepKind::classify(kind, tool, status))
    }

    pub fn from_tool(name: &str) -> Self {
        Self::from_harness(TimelineStepKind::from_tool(name))
    }

    pub fn from_harness(kind: TimelineStepKind) -> Self {
        match kind {
            TimelineStepKind::Thinking => Self::Thinking,
            TimelineStepKind::Run => Self::Run,
            TimelineStepKind::Read => Self::Read,
            TimelineStepKind::Edit => Self::Edit,
            TimelineStepKind::Search => Self::Search,
            TimelineStepKind::Web => Self::Web,
            TimelineStepKind::Agent => Self::Agent,
            TimelineStepKind::Plan => Self::Plan,
            TimelineStepKind::Todo => Self::Todo,
            TimelineStepKind::Ask => Self::Ask,
            TimelineStepKind::Tool => Self::Tool,
            TimelineStepKind::FileChange => Self::FileChange,
            TimelineStepKind::Context => Self::Context,
            TimelineStepKind::Usage => Self::Usage,
            TimelineStepKind::Status => Self::Status,
            TimelineStepKind::Error => Self::Error,
            TimelineStepKind::Note => Self::Note,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Thinking => "思考",
            Self::Run => "运行",
            Self::Read => "读取",
            Self::Edit => "修改",
            Self::Search => "搜索",
            Self::Web => "抓取网页",
            Self::Agent => "调用子代理",
            Self::Plan => "制定计划",
            Self::Todo => "更新待办",
            Self::Ask => "提问",
            Self::Tool => "调用工具",
            Self::FileChange => "修改文件",
            Self::Context => "上下文",
            Self::Usage => "用量",
            Self::Status => "执行状态",
            Self::Error => "发生错误",
            Self::Note => "事件",
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Self::Thinking => tabler::BULB,
            Self::Run => tabler::TERMINAL_2,
            Self::Read => tabler::BOOK,
            Self::Edit => tabler::FILE_PENCIL,
            Self::Search => tabler::SEARCH,
            Self::Web => tabler::WORLD,
            Self::Agent => tabler::ROBOT,
            Self::Plan => tabler::LIST_NUMBERS,
            Self::Todo => tabler::LIST_CHECK,
            Self::Ask => tabler::HELP_CIRCLE,
            Self::Tool => tabler::TOOL,
            Self::FileChange => tabler::FILE_DIFF,
            Self::Context => tabler::DATABASE,
            Self::Usage => tabler::GAUGE,
            Self::Status => tabler::CIRCLE_DOT,
            Self::Error => tabler::ALERT_TRIANGLE,
            Self::Note => tabler::POINT,
        }
    }

    /// Process steps fold into a group when consecutive; `Error` and `Ask` stay standalone.
    pub fn is_process(self) -> bool {
        !matches!(self, Self::Error | Self::Ask)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Thinking => "thinking",
            Self::Run => "run",
            Self::Read => "read",
            Self::Edit => "edit",
            Self::Search => "search",
            Self::Web => "web",
            Self::Agent => "agent",
            Self::Plan => "plan",
            Self::Todo => "todo",
            Self::Ask => "ask",
            Self::Tool => "tool",
            Self::FileChange => "file_change",
            Self::Context => "context",
            Self::Usage => "usage",
            Self::Status => "status",
            Self::Error => "error",
            Self::Note => "note",
        }
    }

    pub fn from_key(value: &str) -> Self {
        match value {
            "thinking" => Self::Thinking,
            "run" => Self::Run,
            "read" => Self::Read,
            "edit" => Self::Edit,
            "search" => Self::Search,
            "web" => Self::Web,
            "agent" => Self::Agent,
            "plan" => Self::Plan,
            "todo" => Self::Todo,
            "ask" => Self::Ask,
            "tool" => Self::Tool,
            "file_change" => Self::FileChange,
            "context" => Self::Context,
            "usage" => Self::Usage,
            "status" => Self::Status,
            "error" => Self::Error,
            _ => Self::Note,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RecalledMemoryPill {
    pub scope: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct TimelineEntryRow {
    pub id: String,
    pub role_kind: String,
    pub step_kind: String,
    pub tone: String,
    pub title: String,
    pub detail: String,
    pub markdown: String,
    pub expanded: bool,
    pub can_expand: bool,
    pub can_retry: bool,
    pub can_copy: bool,
    pub can_branch: bool,
    pub key_node: bool,
    pub user_turn_index: Option<usize>,
    pub turn_id: Option<String>,
    pub checkpoint_turn_id: Option<String>,
    pub checkpoint_file_count: usize,
    pub recalled_memories: Vec<RecalledMemoryPill>,
}

impl TimelineEntryRow {
    pub fn role(&self) -> TimelineRole {
        TimelineRole::from_parts(&self.role_kind, &self.step_kind)
    }

    pub fn tone(&self) -> TimelineTone {
        TimelineTone::from_key(&self.tone)
    }

    pub fn is_step(&self) -> bool {
        matches!(self.role(), TimelineRole::Step(_) | TimelineRole::Group)
    }

    pub fn can_regenerate(&self) -> bool {
        self.role() == TimelineRole::Reply
            && !self.markdown.trim().is_empty()
            && self.user_turn_index.is_some()
    }

    pub fn can_edit(&self) -> bool {
        self.role() == TimelineRole::User && self.user_turn_index.is_some()
    }

    pub fn can_restore_checkpoint(&self) -> bool {
        self.checkpoint_turn_id
            .as_deref()
            .is_some_and(|id| !id.is_empty())
            && self.checkpoint_file_count > 0
    }

    pub fn inspect_target_tab(&self) -> Option<crate::store::WorkbenchTab> {
        match self.role() {
            TimelineRole::Step(StepKind::Edit | StepKind::FileChange) => {
                Some(crate::store::WorkbenchTab::Diff)
            }
            TimelineRole::Step(StepKind::Read | StepKind::Search) => {
                Some(crate::store::WorkbenchTab::Files)
            }
            TimelineRole::Step(StepKind::Run) => Some(crate::store::WorkbenchTab::Terminal),
            TimelineRole::Step(StepKind::Agent) => Some(crate::store::WorkbenchTab::Subagents),
            TimelineRole::Step(StepKind::Web) => Some(crate::store::WorkbenchTab::Browser),
            _ => None,
        }
    }

    pub fn body_visible(&self) -> bool {
        !self.markdown.trim().is_empty() && (self.expanded || !self.can_expand)
    }

    pub fn can_retry_error(&self) -> bool {
        self.can_retry && self.role() == TimelineRole::Step(StepKind::Error)
    }

    pub fn has_actions(&self) -> bool {
        self.can_copy
            || self.can_branch
            || (self.can_retry && !self.is_step())
            || self.can_retry_error()
            || self.can_regenerate()
            || self.can_edit()
            || self.can_restore_checkpoint()
    }

    pub fn copy_text(&self) -> String {
        if !self.markdown.trim().is_empty() {
            self.markdown.clone()
        } else if !self.detail.trim().is_empty() {
            format!("{} {}", self.title, self.detail)
        } else {
            self.title.clone()
        }
    }

    pub fn quote_text(&self) -> String {
        self.copy_text()
    }

    pub fn user(id: impl Into<String>, markdown: impl Into<String>) -> Self {
        let markdown = markdown.into();
        let has_text = !markdown.trim().is_empty();
        Self {
            id: id.into(),
            role_kind: TimelineRole::User.as_str().to_owned(),
            step_kind: String::new(),
            tone: TimelineTone::Settled.as_str().to_owned(),
            title: String::from("我"),
            detail: String::new(),
            markdown,
            expanded: true,
            can_expand: false,
            can_retry: false,
            can_copy: has_text,
            can_branch: false,
            key_node: true,
            user_turn_index: None,
            turn_id: None,
            checkpoint_turn_id: None,
            checkpoint_file_count: 0,
            recalled_memories: Vec::new(),
        }
    }

    pub fn reply(id: impl Into<String>, markdown: impl Into<String>) -> Self {
        let markdown = markdown.into();
        let has_text = !markdown.trim().is_empty();
        Self {
            id: id.into(),
            role_kind: TimelineRole::Reply.as_str().to_owned(),
            step_kind: String::new(),
            tone: TimelineTone::Settled.as_str().to_owned(),
            title: String::from("LiliaCode"),
            detail: String::new(),
            markdown,
            expanded: true,
            can_expand: false,
            can_retry: false,
            can_copy: has_text,
            can_branch: false,
            key_node: true,
            user_turn_index: None,
            turn_id: None,
            checkpoint_turn_id: None,
            checkpoint_file_count: 0,
            recalled_memories: Vec::new(),
        }
    }

    pub fn step(
        id: impl Into<String>,
        kind: StepKind,
        tone: TimelineTone,
        title: impl Into<String>,
        detail: impl Into<String>,
        markdown: impl Into<String>,
        expanded: bool,
    ) -> Self {
        let markdown = markdown.into();
        let detail = detail.into();
        let has_body = !markdown.trim().is_empty();
        let can_expand = has_body && kind != StepKind::Error;
        Self {
            id: id.into(),
            role_kind: TimelineRole::Step(kind).as_str().to_owned(),
            step_kind: kind.as_str().to_owned(),
            tone: tone.as_str().to_owned(),
            title: title.into(),
            detail,
            markdown,
            expanded: if can_expand { expanded } else { has_body },
            can_expand,
            can_retry: kind == StepKind::Error,
            can_copy: has_body,
            can_branch: false,
            key_node: false,
            user_turn_index: None,
            turn_id: None,
            checkpoint_turn_id: None,
            checkpoint_file_count: 0,
            recalled_memories: Vec::new(),
        }
    }
}

pub fn timeline_entries_from_projection_events(
    events: &[TimelineProjectionEvent],
    expanded_ids: &HashSet<String>,
) -> Vec<TimelineEntryRow> {
    let mut raw_entries: Vec<TimelineEntryRow> = events
        .iter()
        .map(|event| timeline_entry_from_projection_event(event, expanded_ids))
        .collect();
    // If a user row originated from fallback messages without a turn_id, inherit the turn_id
    // from the first subsequent entry belonging to that turn.
    let len = raw_entries.len();
    for idx in 0..len {
        if raw_entries[idx].role() == TimelineRole::User && raw_entries[idx].turn_id.is_none() {
            for next in &raw_entries[(idx + 1)..len] {
                if next.role() == TimelineRole::User {
                    break;
                }
                if let Some(tid) = next.turn_id.as_ref().filter(|s| !s.is_empty()) {
                    raw_entries[idx].turn_id = Some(tid.clone());
                    break;
                }
            }
        }
    }
    fold_consecutive_steps(raw_entries, expanded_ids)
}

pub fn attach_checkpoints_to_timeline(
    entries: &mut [TimelineEntryRow],
    checkpoints: &[(String, usize)],
) {
    if checkpoints.is_empty() {
        return;
    }
    for entry in entries.iter_mut() {
        if entry.role() != TimelineRole::User {
            continue;
        }
        let Some(turn_id) = entry.turn_id.as_deref().filter(|s| !s.is_empty()) else {
            continue;
        };
        if let Some((_, file_count)) = checkpoints
            .iter()
            .find(|(cp_turn, count)| cp_turn == turn_id && *count > 0)
        {
            entry.checkpoint_turn_id = Some(turn_id.to_owned());
            entry.checkpoint_file_count = *file_count;
        }
    }
}

pub fn timeline_entries_for_task(
    task_id: &TaskId,
    agent_session: &AgentSessionRef,
    messages: &[AgentMessage],
    trajectory: Option<&LiliaTrajectoryView>,
    expanded_ids: &HashSet<String>,
) -> Vec<TimelineEntryRow> {
    let events =
        project_trajectory_to_timeline_events(task_id, agent_session, messages, trajectory);
    timeline_entries_from_projection_events(&events, expanded_ids)
}

pub fn timeline_entries_from_harness(
    messages: &[AgentMessage],
    trajectory: Option<&LiliaTrajectoryView>,
    expanded_ids: &HashSet<String>,
) -> Vec<TimelineEntryRow> {
    let task_id = TaskId::new("timeline-view").expect("static valid task id");
    let session_ref = AgentSessionRef::new("timeline-session").expect("static valid session ref");
    timeline_entries_for_task(&task_id, &session_ref, messages, trajectory, expanded_ids)
}

fn timeline_entry_from_projection_event(
    event: &TimelineProjectionEvent,
    expanded_ids: &HashSet<String>,
) -> TimelineEntryRow {
    let payload = event.payload.as_object();
    let payload_str = |key: &str| {
        payload
            .and_then(|map| map.get(key))
            .and_then(|val| val.as_str())
    };
    let payload_bool = |key: &str| {
        payload
            .and_then(|map| map.get(key))
            .and_then(|val| val.as_bool())
    };
    let id = event.id.as_str().to_owned();
    let role_kind = payload_str("role").unwrap_or(match event.kind.as_str() {
        "user_message" => "user",
        "assistant_message" => "reply",
        _ => "step",
    });
    let step_kind = payload_str("stepKind").unwrap_or("");
    let tone =
        payload_str("tone").unwrap_or_else(|| TimelineTone::from_status(&event.status).as_str());
    let detail = payload_str("detail")
        .map(str::to_owned)
        .unwrap_or_else(|| event.summary.clone().unwrap_or_default());
    let markdown = payload_str("markdown").unwrap_or("").to_owned();
    let has_body = !markdown.trim().is_empty();
    let can_expand = payload_bool("canExpand").unwrap_or(false);
    let expanded = if can_expand {
        expanded_ids.contains(&id)
    } else {
        has_body
    };

    let is_error_step = role_kind == "step" && StepKind::from_key(step_kind) == StepKind::Error;
    let is_user_row = role_kind == "user";

    let recalled_memories: Vec<RecalledMemoryPill> = payload
        .and_then(|map| map.get("recalledMemories"))
        .and_then(|val| val.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let obj = item.as_object()?;
                    let title = obj.get("title")?.as_str()?.trim().to_owned();
                    if title.is_empty() {
                        return None;
                    }
                    let scope = obj
                        .get("scope")
                        .and_then(|s| s.as_str())
                        .unwrap_or("global")
                        .trim()
                        .to_owned();
                    Some(RecalledMemoryPill { scope, title })
                })
                .collect()
        })
        .unwrap_or_default();

    TimelineEntryRow {
        id,
        role_kind: role_kind.to_owned(),
        step_kind: step_kind.to_owned(),
        tone: tone.to_owned(),
        title: event.title.clone(),
        detail,
        markdown,
        expanded,
        can_expand,
        can_retry: (!is_user_row && payload_bool("canRetry").unwrap_or(false)) || is_error_step,
        can_copy: payload_bool("canCopy").unwrap_or(has_body),
        can_branch: payload_bool("canBranch").unwrap_or(false),
        key_node: payload_bool("keyNode").unwrap_or(matches!(role_kind, "user" | "reply")),
        user_turn_index: payload
            .and_then(|map| map.get("userTurnIndex"))
            .and_then(|val| val.as_u64())
            .map(|idx| idx as usize),
        turn_id: event.turn_id.clone(),
        checkpoint_turn_id: None,
        checkpoint_file_count: 0,
        recalled_memories,
    }
}

pub(crate) fn fold_consecutive_steps(
    entries: Vec<TimelineEntryRow>,
    expanded_ids: &HashSet<String>,
) -> Vec<TimelineEntryRow> {
    let mut out = Vec::with_capacity(entries.len());
    let mut pending_steps: Vec<TimelineEntryRow> = Vec::new();

    let flush_pending = |pending: &mut Vec<TimelineEntryRow>, dest: &mut Vec<TimelineEntryRow>| {
        if pending.is_empty() {
            return;
        }
        if pending.len() == 1 {
            dest.push(pending.remove(0));
            return;
        }
        let steps = std::mem::take(pending);
        let group_row = build_group_row(&steps, expanded_ids);
        let is_expanded = group_row.expanded;
        dest.push(group_row);
        if is_expanded {
            dest.extend(steps);
        }
    };

    for entry in entries {
        let foldable = match entry.role() {
            TimelineRole::Step(kind) => {
                kind.is_process()
                    && kind != StepKind::Thinking
                    && entry.tone() != TimelineTone::Failed
            }
            _ => false,
        };
        if foldable {
            pending_steps.push(entry);
        } else {
            flush_pending(&mut pending_steps, &mut out);
            out.push(entry);
        }
    }
    flush_pending(&mut pending_steps, &mut out);
    out
}

fn build_group_row(steps: &[TimelineEntryRow], expanded_ids: &HashSet<String>) -> TimelineEntryRow {
    let first_id = steps.first().map(|s| s.id.as_str()).unwrap_or("start");
    let last_id = steps.last().map(|s| s.id.as_str()).unwrap_or("end");
    let group_id = format!("group:{first_id}..{last_id}");
    let count = steps.len();
    let expanded = expanded_ids.contains(&group_id);

    let tone = if steps.iter().any(|s| s.tone() == TimelineTone::Running) {
        TimelineTone::Running
    } else if steps.iter().any(|s| s.tone() == TimelineTone::Waiting) {
        TimelineTone::Waiting
    } else {
        TimelineTone::Settled
    };

    let detail_parts: Vec<String> = steps
        .iter()
        .take(3)
        .map(|step| {
            if step.detail.trim().is_empty() {
                step.title.clone()
            } else {
                format!("{} {}", step.title, step.detail)
            }
        })
        .collect();
    let mut detail = detail_parts.join(" · ");
    if steps.len() > 3 {
        detail.push_str(&format!(" 等 {} 项", steps.len()));
    }
    let detail = single_line_summary(&detail, 88);

    // When expanded, the individual child step rows are emitted right after this
    // header with their full bodies and inspect actions intact. Keep the combined
    // markdown only while collapsed so copying a collapsed group retains details.
    let markdown = if expanded {
        String::new()
    } else {
        steps
            .iter()
            .map(|step| {
                let header = if step.detail.trim().is_empty() {
                    format!("- **{}**", step.title)
                } else {
                    format!("- **{}** {}", step.title, step.detail)
                };
                if step.markdown.trim().is_empty() {
                    header
                } else {
                    format!("{header}\n\n{}", step.markdown.trim())
                }
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    };

    let title = match tone {
        TimelineTone::Running => format!("正在执行 {count} 个步骤"),
        TimelineTone::Waiting => String::from("等待确认"),
        _ => format!("已完成 {count} 个步骤"),
    };

    TimelineEntryRow {
        id: group_id,
        role_kind: TimelineRole::Group.as_str().to_owned(),
        step_kind: String::new(),
        tone: tone.as_str().to_owned(),
        title,
        detail,
        markdown,
        expanded,
        can_expand: true,
        can_retry: false,
        can_copy: !expanded,
        can_branch: false,
        key_node: false,
        user_turn_index: None,
        turn_id: None,
        checkpoint_turn_id: None,
        checkpoint_file_count: 0,
        recalled_memories: Vec::new(),
    }
}

fn single_line_summary(text: &str, max_chars: usize) -> String {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let normalized: String = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = normalized.chars().count();
    if count <= max_chars {
        normalized
    } else {
        let prefix: String = normalized
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect();
        format!("{prefix}…")
    }
}
