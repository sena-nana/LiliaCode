use std::collections::{HashMap, HashSet};

use lilia_harness::{AgentMessage, AgentRole, LiliaTrajectoryView};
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
        let step = match kind {
            "reasoning" | "thinking" => Self::Thinking,
            "command" | "terminal" => Self::Run,
            "subagent" => Self::Agent,
            "plan" => Self::Plan,
            "todo_list" | "todo" => Self::Todo,
            "file_change" => Self::FileChange,
            "coding" => tool.map(Self::from_tool).unwrap_or(Self::Edit),
            "workspace" | "context" | "icl" | "memory" | "rules" | "skills" => Self::Context,
            "browser" | "web" => Self::Web,
            "usage" => Self::Usage,
            "turn_state" | "cancelled" | "status" => Self::Status,
            "question" | "ask_user" | "interaction" | "approval" => Self::Ask,
            "tool" | "tool_call" | "tool_result" | "ptc" | "creator" => {
                tool.map(Self::from_tool).unwrap_or(Self::Tool)
            }
            "error" | "failed" => Self::Error,
            _ => Self::Note,
        };
        if TimelineTone::from_status(status) == TimelineTone::Failed && step == Self::Note {
            Self::Error
        } else {
            step
        }
    }

    pub fn from_tool(name: &str) -> Self {
        let lower = name.to_ascii_lowercase();
        let words: Vec<&str> = lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|word| !word.is_empty())
            .collect();
        let has = |needles: &[&str]| {
            words
                .iter()
                .any(|word| needles.iter().any(|needle| word.starts_with(needle)))
        };
        if has(&["delegate", "subagent", "agent"]) {
            Self::Agent
        } else if has(&["todo"]) {
            Self::Todo
        } else if has(&["plan"]) {
            Self::Plan
        } else if has(&["ask", "question", "elicit", "approval", "interaction"]) {
            Self::Ask
        } else if has(&["context", "memory", "skill", "rule"]) {
            Self::Context
        } else if has(&["fetch", "web", "browser", "url", "http"]) {
            Self::Web
        } else if has(&["edit", "write", "patch", "replace", "create", "apply"]) {
            Self::Edit
        } else if has(&["grep", "glob", "search", "find", "list", "ls"]) {
            Self::Search
        } else if has(&["read", "view", "open", "cat"]) {
            Self::Read
        } else if has(&["bash", "shell", "exec", "command", "run", "terminal"]) {
            Self::Run
        } else {
            Self::Tool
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

    pub fn inspect_target_tab(&self) -> Option<crate::store::WorkbenchTab> {
        match self.role() {
            TimelineRole::Step(StepKind::Edit | StepKind::FileChange) => {
                Some(crate::store::WorkbenchTab::Diff)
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

    pub fn has_actions(&self) -> bool {
        self.can_copy
            || self.can_branch
            || (self.can_retry && !self.is_step())
            || self.can_regenerate()
            || self.can_edit()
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
            can_retry: has_text,
            can_copy: has_text,
            can_branch: false,
            key_node: true,
            user_turn_index: None,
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
            can_retry: false,
            can_copy: has_body,
            can_branch: false,
            key_node: false,
            user_turn_index: None,
        }
    }
}

struct TrajItemView<'a> {
    sequence: Option<u64>,
    turn_id: Option<&'a str>,
    summary: &'a str,
    event_id: Option<&'a str>,
    call_id: Option<&'a str>,
    subagent_id: Option<&'a str>,
}

pub fn timeline_entries_from_harness(
    messages: &[AgentMessage],
    trajectory: Option<&LiliaTrajectoryView>,
    expanded_ids: &HashSet<String>,
) -> Vec<TimelineEntryRow> {
    let mut raw_entries = Vec::new();
    let mut covered_user: HashMap<String, usize> = HashMap::new();
    let mut covered_reply: HashMap<String, usize> = HashMap::new();
    let mut has_trajectory_steps = false;

    if let Some(view) = trajectory {
        let pending_action_ids: HashSet<&str> = view
            .pending_approvals
            .iter()
            .map(|req| req.action_id.as_str())
            .collect();

        for (group_idx, group) in view.groups.iter().enumerate() {
            let items: Vec<TrajItemView<'_>> = group
                .items
                .iter()
                .map(|item| TrajItemView {
                    sequence: item.sequence,
                    turn_id: item.turn_id.as_deref(),
                    summary: item.summary.as_str(),
                    event_id: item.event_id.as_deref(),
                    call_id: item.call_id.as_deref(),
                    subagent_id: item.subagent_id.as_deref(),
                })
                .collect();

            match group.source_kind.as_str() {
                "user" => {
                    for (item_idx, item) in items.iter().enumerate() {
                        let trimmed = item.summary.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let id = stable_item_id("user", group_idx, item_idx, item);
                        *covered_user.entry(trimmed.to_owned()).or_default() += 1;
                        raw_entries.push(TimelineEntryRow::user(id, item.summary));
                    }
                }
                "assistant" => {
                    let entries = project_assistant_group(group_idx, &items, &mut covered_reply);
                    raw_entries.extend(entries);
                }
                _ => {
                    let source_id = group.provenance.as_ref().map(|p| p.source_id.as_str());
                    let steps = project_process_group(
                        group_idx,
                        &group.source_kind,
                        source_id,
                        &items,
                        &pending_action_ids,
                        expanded_ids,
                    );
                    if !steps.is_empty() {
                        has_trajectory_steps = true;
                        raw_entries.extend(steps);
                    }
                }
            }
        }
    }

    for (index, message) in messages.iter().enumerate() {
        let content = effective_message_content(message);
        let trimmed = content.trim();
        match message.role {
            AgentRole::User => {
                if !trimmed.is_empty()
                    && let Some(count) = covered_user.get_mut(trimmed)
                    && *count > 0
                {
                    *count -= 1;
                    continue;
                }
                if !trimmed.is_empty() {
                    raw_entries.push(TimelineEntryRow::user(format!("msg-user-{index}"), content));
                }
            }
            AgentRole::Assistant => {
                if !trimmed.is_empty()
                    && let Some(count) = covered_reply.get_mut(trimmed)
                    && *count > 0
                {
                    *count -= 1;
                    continue;
                }
                if !trimmed.is_empty() {
                    raw_entries.push(TimelineEntryRow::reply(
                        format!("msg-reply-{index}"),
                        content,
                    ));
                }
            }
            AgentRole::Tool => {
                if has_trajectory_steps {
                    continue;
                }
                let tool_name = message.name.as_deref().or_else(|| {
                    message
                        .metadata
                        .as_ref()
                        .and_then(|meta| meta.get("tool"))
                        .and_then(|v| v.as_str())
                });
                let kind = StepKind::classify("tool", tool_name, "settled");
                let id = format!("msg-tool-{index}");
                let detail = single_line_summary(tool_name.unwrap_or(trimmed), 72);
                let markdown = if trimmed.is_empty() || trimmed == detail {
                    String::new()
                } else {
                    content
                };
                raw_entries.push(TimelineEntryRow::step(
                    id.clone(),
                    kind,
                    TimelineTone::Settled,
                    kind.label(),
                    detail,
                    markdown,
                    expanded_ids.contains(&id),
                ));
            }
            AgentRole::System => {
                if has_trajectory_steps || trimmed.is_empty() {
                    continue;
                }
                let id = format!("msg-system-{index}");
                let detail = single_line_summary(trimmed, 72);
                let markdown = if trimmed == detail {
                    String::new()
                } else {
                    content
                };
                raw_entries.push(TimelineEntryRow::step(
                    id.clone(),
                    StepKind::Context,
                    TimelineTone::Settled,
                    StepKind::Context.label(),
                    detail,
                    markdown,
                    expanded_ids.contains(&id),
                ));
            }
        }
    }

    let mut folded = fold_consecutive_steps(raw_entries, expanded_ids);
    let mut user_turn = 0usize;
    let mut last_user_turn: Option<usize> = None;
    for entry in &mut folded {
        match entry.role() {
            TimelineRole::User => {
                entry.user_turn_index = Some(user_turn);
                entry.can_branch = true;
                last_user_turn = Some(user_turn);
                user_turn += 1;
            }
            TimelineRole::Reply => {
                entry.user_turn_index = last_user_turn;
                entry.can_branch = last_user_turn.is_some();
            }
            TimelineRole::Step(_) | TimelineRole::Group => {}
        }
    }
    folded
}

fn stable_item_id(
    prefix: &str,
    group_idx: usize,
    item_idx: usize,
    item: &TrajItemView<'_>,
) -> String {
    if let Some(event_id) = item.event_id.filter(|s| !s.is_empty()) {
        format!("{prefix}:{event_id}")
    } else if let Some(seq) = item.sequence {
        format!("{prefix}:seq-{seq}")
    } else {
        format!("{prefix}:g{group_idx}-i{item_idx}")
    }
}

fn project_assistant_group(
    group_idx: usize,
    items: &[TrajItemView<'_>],
    covered_reply: &mut HashMap<String, usize>,
) -> Vec<TimelineEntryRow> {
    let non_empty: Vec<(usize, &TrajItemView<'_>)> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| !item.summary.trim().is_empty())
        .collect();
    if non_empty.is_empty() {
        return Vec::new();
    }

    // If streaming deltas precede a final response whose text matches their concatenation,
    // keep only the final consolidated response so prose is never duplicated.
    if non_empty.len() > 1 {
        let last = non_empty[non_empty.len() - 1];
        let delta_concat: String = non_empty[..non_empty.len() - 1]
            .iter()
            .map(|(_, item)| item.summary)
            .collect();
        if delta_concat.trim() == last.1.summary.trim() {
            let trimmed = last.1.summary.trim().to_owned();
            *covered_reply.entry(trimmed).or_default() += 1;
            let id = stable_item_id("reply", group_idx, last.0, last.1);
            return vec![TimelineEntryRow::reply(id, last.1.summary)];
        }
    }

    non_empty
        .into_iter()
        .map(|(item_idx, item)| {
            let trimmed = item.summary.trim().to_owned();
            *covered_reply.entry(trimmed).or_default() += 1;
            let id = stable_item_id("reply", group_idx, item_idx, item);
            TimelineEntryRow::reply(id, item.summary)
        })
        .collect()
}

fn project_process_group(
    group_idx: usize,
    source_kind: &str,
    source_id: Option<&str>,
    items: &[TrajItemView<'_>],
    pending_action_ids: &HashSet<&str>,
    expanded_ids: &HashSet<String>,
) -> Vec<TimelineEntryRow> {
    // Merge ToolCall + ToolResult/ToolCallCompleted pairs sharing the same `call_id`
    // inside a tool group so each invocation renders as one coherent step.
    let mut merged: Vec<(usize, &TrajItemView<'_>, Option<&TrajItemView<'_>>)> = Vec::new();
    let mut call_index_by_id: HashMap<&str, usize> = HashMap::new();

    for (item_idx, item) in items.iter().enumerate() {
        if let Some(call_id) = item.call_id.filter(|id| !id.is_empty())
            && matches!(source_kind, "tool" | "tool_call" | "tool_result")
        {
            if let Some(&existing_idx) = call_index_by_id.get(call_id) {
                merged[existing_idx].2 = Some(item);
                continue;
            }
            call_index_by_id.insert(call_id, merged.len());
        }
        merged.push((item_idx, item, None));
    }

    let mut out = Vec::with_capacity(merged.len());
    for (item_idx, first, second) in merged {
        let inferred_tool = extract_tool_hint(source_kind, first.summary, first.call_id);
        let status = infer_step_status(source_kind, first, second, pending_action_ids);
        let kind = StepKind::classify(source_kind, inferred_tool.as_deref(), status);
        let tone = TimelineTone::from_status(status);
        let id = stable_item_id("step", group_idx, item_idx, first);

        let (detail, markdown) = build_step_detail_and_markdown(
            kind,
            source_id,
            first,
            second,
            inferred_tool.as_deref(),
        );
        let title = kind.label().to_owned();
        let expanded = expanded_ids.contains(&id);

        out.push(TimelineEntryRow::step(
            id, kind, tone, title, detail, markdown, expanded,
        ));
    }
    out
}

fn extract_tool_hint(source_kind: &str, summary: &str, call_id: Option<&str>) -> Option<String> {
    if !matches!(
        source_kind,
        "tool" | "tool_call" | "tool_result" | "ptc" | "creator" | "coding"
    ) {
        return None;
    }
    let trimmed = summary.trim();
    if trimmed.is_empty() {
        return call_id.map(str::to_owned);
    }
    let head = trimmed
        .split(['(', ' ', '\n', ':'])
        .next()
        .unwrap_or(trimmed)
        .trim();
    if !head.is_empty() {
        Some(head.to_owned())
    } else {
        Some(trimmed.to_owned())
    }
}

fn infer_step_status(
    source_kind: &str,
    first: &TrajItemView<'_>,
    second: Option<&TrajItemView<'_>>,
    pending_action_ids: &HashSet<&str>,
) -> &'static str {
    if matches!(source_kind, "error" | "failed" | "cancelled") {
        return "failed";
    }
    if matches!(source_kind, "approval" | "interaction" | "ask_user")
        && first
            .call_id
            .is_some_and(|id| pending_action_ids.contains(id))
    {
        return "waiting";
    }
    let active_summary = second.map(|s| s.summary).unwrap_or(first.summary);
    let lower = active_summary.to_ascii_lowercase();
    if lower.contains("failed") || lower.starts_with("error:") {
        "failed"
    } else if matches!(source_kind, "tool" | "tool_call")
        && second.is_none()
        && first.call_id.is_some()
        && first
            .summary
            .contains(&format!("({})", first.call_id.unwrap_or_default()))
    {
        // A ToolCall with no completion item yet is still in progress unless completed.
        "running"
    } else {
        "settled"
    }
}

fn build_step_detail_and_markdown(
    kind: StepKind,
    source_id: Option<&str>,
    first: &TrajItemView<'_>,
    second: Option<&TrajItemView<'_>>,
    tool_hint: Option<&str>,
) -> (String, String) {
    let primary = second
        .map(|s| s.summary.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| first.summary.trim());

    let detail_raw =
        if let Some(src) = source_id.filter(|s| !s.is_empty() && kind == StepKind::Context) {
            if primary.is_empty() {
                src.to_owned()
            } else {
                format!("{src} · {primary}")
            }
        } else if primary.is_empty() {
            first.turn_id.unwrap_or_default().to_owned()
        } else {
            primary.to_owned()
        };

    let detail = single_line_summary(&detail_raw, 80);

    let markdown = if kind == StepKind::Error {
        if primary.is_empty() {
            detail.clone()
        } else {
            primary.to_owned()
        }
    } else if let Some(done) = second {
        let call_line = first.summary.trim();
        let done_text = done.summary.trim();
        if done_text.is_empty() {
            call_line.to_owned()
        } else if call_line.is_empty() || call_line == done_text {
            if done_text.contains('\n') || done_text.chars().count() > 80 {
                done_text.to_owned()
            } else {
                String::new()
            }
        } else if let Some(tool) = tool_hint.filter(|t| !t.is_empty()) {
            format!("`{tool}`\n\n{done_text}")
        } else {
            format!("{call_line}\n\n{done_text}")
        }
    } else if primary.contains('\n') || primary.chars().count() > 80 || source_id.is_some() {
        primary.to_owned()
    } else if let Some(sub_id) = first.subagent_id.filter(|s| !s.is_empty()) {
        format!("子代理 `{sub_id}`\n\n{primary}")
    } else {
        String::new()
    };

    (detail, markdown)
}

fn fold_consecutive_steps(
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
        dest.push(build_group_row(steps, expanded_ids));
    };

    for entry in entries {
        let foldable = match entry.role() {
            TimelineRole::Step(kind) => kind.is_process() && entry.tone() != TimelineTone::Failed,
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

fn build_group_row(
    steps: Vec<TimelineEntryRow>,
    expanded_ids: &HashSet<String>,
) -> TimelineEntryRow {
    let first_id = steps.first().map(|s| s.id.as_str()).unwrap_or("start");
    let last_id = steps.last().map(|s| s.id.as_str()).unwrap_or("end");
    let group_id = format!("group:{first_id}..{last_id}");
    let count = steps.len();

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

    let markdown = steps
        .iter()
        .map(|step| {
            if step.detail.trim().is_empty() {
                format!("- **{}**", step.title)
            } else {
                format!("- **{}** {}", step.title, step.detail)
            }
        })
        .collect::<Vec<_>>()
        .join("\n");

    TimelineEntryRow {
        id: group_id.clone(),
        role_kind: TimelineRole::Group.as_str().to_owned(),
        step_kind: String::new(),
        tone: tone.as_str().to_owned(),
        title: format!("已完成 {count} 个步骤"),
        detail,
        markdown,
        expanded: expanded_ids.contains(&group_id),
        can_expand: true,
        can_retry: false,
        can_copy: true,
        can_branch: false,
        key_node: false,
        user_turn_index: None,
    }
}

fn effective_message_content(message: &AgentMessage) -> String {
    if !message.content.trim().is_empty() {
        return message.content.clone();
    }
    if let Some(name) = &message.name {
        return name.clone();
    }
    if !message.parts.is_empty() {
        return format!("{} part(s)", message.parts.len());
    }
    String::new()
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
