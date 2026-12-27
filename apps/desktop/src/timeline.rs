use std::collections::HashSet;
use std::sync::Arc;

use lilia_contracts::{
    AgentSessionRef, ConversationId, TimelineDisplayPayload, TimelineProjectionEvent,
};
pub use lilia_contracts::{
    TimelineRecalledMemory as RecalledMemoryPill, TimelineRole, TimelineStepKind as StepKind,
    TimelineTone, TimelineUsedPrinciple,
};
pub use lilia_harness::TimelineAttachedFile;
use lilia_harness::{AgentMessage, LiliaTrajectoryView, project_trajectory_to_timeline_events};
use nana_ui::Icon;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::SemanticColorRole;
use nana_ui::runtime::view::Store;

use crate::plugin_results::{PluginCard, PluginCards};

pub fn timeline_step_icon(kind: StepKind) -> Icon {
    match kind {
        StepKind::Thinking => tabler::BULB,
        StepKind::Run => tabler::TERMINAL_2,
        StepKind::Read => tabler::BOOK,
        StepKind::Edit => tabler::FILE_PENCIL,
        StepKind::Search => tabler::SEARCH,
        StepKind::Web => tabler::WORLD,
        StepKind::Agent => tabler::ROBOT,
        StepKind::Plan => tabler::LIST_NUMBERS,
        StepKind::Todo => tabler::LIST_CHECK,
        StepKind::Ask => tabler::HELP_CIRCLE,
        StepKind::Tool => tabler::TOOL,
        StepKind::FileChange => tabler::FILE_DIFF,
        StepKind::Context => tabler::DATABASE,
        StepKind::Principles => tabler::NOTES,
        StepKind::Usage => tabler::GAUGE,
        StepKind::Status => tabler::CIRCLE_DOT,
        StepKind::Error => tabler::ALERT_TRIANGLE,
        StepKind::Note => tabler::POINT,
    }
}

pub fn timeline_role_icon(role: TimelineRole) -> Icon {
    match role {
        TimelineRole::User => tabler::MESSAGE,
        TimelineRole::Reply => tabler::SPARKLES,
        TimelineRole::Step(kind) => timeline_step_icon(kind),
        TimelineRole::Group => tabler::LIST_DETAILS,
    }
}

pub fn timeline_tone_icon_role(tone: TimelineTone) -> SemanticColorRole {
    match tone {
        TimelineTone::Settled => SemanticColorRole::Faint,
        TimelineTone::Running => SemanticColorRole::Accent,
        TimelineTone::Waiting => SemanticColorRole::Warning,
        TimelineTone::Failed => SemanticColorRole::Danger,
    }
}

pub fn timeline_tone_title_role(tone: TimelineTone) -> SemanticColorRole {
    match tone {
        TimelineTone::Settled => SemanticColorRole::Muted,
        TimelineTone::Running => SemanticColorRole::Text,
        TimelineTone::Waiting => SemanticColorRole::Warning,
        TimelineTone::Failed => SemanticColorRole::Danger,
    }
}

pub fn timeline_inspect_target_tab(role: TimelineRole) -> Option<crate::store::WorkbenchTab> {
    match role {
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

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct TimelineEntryRow {
    pub id: String,
    pub role: TimelineRole,
    pub tone: TimelineTone,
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
    pub used_principles: Vec<TimelineUsedPrinciple>,
    pub attached_files: Vec<TimelineAttachedFile>,
    /// How a plugin shows the result of this step.
    pub plugin_card: Option<Arc<PluginCard>>,
}

impl TimelineEntryRow {
    pub fn role(&self) -> TimelineRole {
        self.role
    }

    pub fn tone(&self) -> TimelineTone {
        self.tone
    }

    pub fn is_step(&self) -> bool {
        self.role.is_step()
    }

    /// Whether the line that connects steps leads through this row.
    pub fn is_on_rail(&self) -> bool {
        self.is_step() && self.plugin_card.is_none()
    }

    pub fn can_regenerate(&self) -> bool {
        self.role == TimelineRole::Reply
            && !self.markdown.trim().is_empty()
            && self.user_turn_index.is_some()
    }

    pub fn can_edit(&self) -> bool {
        self.role == TimelineRole::User && self.user_turn_index.is_some()
    }

    pub fn can_restore_checkpoint(&self) -> bool {
        self.checkpoint_turn_id
            .as_deref()
            .is_some_and(|id| !id.is_empty())
            && self.checkpoint_file_count > 0
    }

    pub fn inspect_target_tab(&self) -> Option<crate::store::WorkbenchTab> {
        timeline_inspect_target_tab(self.role)
    }

    pub fn body_visible(&self) -> bool {
        let has_body = !self.markdown.trim().is_empty() || !self.used_principles.is_empty();
        has_body && (self.expanded || !self.can_expand)
    }

    pub fn can_retry_error(&self) -> bool {
        self.can_retry && self.role == TimelineRole::Step(StepKind::Error)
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
            role: TimelineRole::User,
            tone: TimelineTone::Settled,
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
            used_principles: Vec::new(),
            attached_files: Vec::new(),
            plugin_card: None,
        }
    }

    pub fn reply(id: impl Into<String>, markdown: impl Into<String>) -> Self {
        let markdown = markdown.into();
        let has_text = !markdown.trim().is_empty();
        Self {
            id: id.into(),
            role: TimelineRole::Reply,
            tone: TimelineTone::Settled,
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
            used_principles: Vec::new(),
            attached_files: Vec::new(),
            plugin_card: None,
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
            role: TimelineRole::Step(kind),
            tone,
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
            used_principles: Vec::new(),
            attached_files: Vec::new(),
            plugin_card: None,
        }
    }
}

pub fn timeline_entries_from_projection_events(
    events: &[TimelineProjectionEvent],
    expanded_ids: &HashSet<String>,
) -> Vec<TimelineEntryRow> {
    timeline_entries_with_cards(events, expanded_ids, &PluginCards::new())
}

pub fn timeline_entries_with_cards(
    events: &[TimelineProjectionEvent],
    expanded_ids: &HashSet<String>,
    cards: &PluginCards,
) -> Vec<TimelineEntryRow> {
    let mut raw_entries: Vec<TimelineEntryRow> = events
        .iter()
        .map(|event| {
            let mut row = timeline_entry_from_projection_event(event, expanded_ids);
            if let Some(card) = cards.get(&row.id) {
                row.plugin_card = Some(card.clone());
                row.can_expand = true;
                row.expanded = expanded_ids.contains(&row.id);
            }
            row
        })
        .collect();
    // If a user row originated from fallback messages without a turn_id, inherit the turn_id
    // from the first subsequent entry belonging to that turn.
    let len = raw_entries.len();
    for idx in 0..len {
        if raw_entries[idx].role == TimelineRole::User && raw_entries[idx].turn_id.is_none() {
            for next in &raw_entries[(idx + 1)..len] {
                if next.role == TimelineRole::User {
                    break;
                }
                if let Some(tid) = next.turn_id.as_ref().filter(|s| !s.is_empty()) {
                    raw_entries[idx].turn_id = Some(tid.clone());
                    break;
                }
            }
        }
    }
    keep_memories_at_the_end(&mut raw_entries);
    fold_consecutive_steps(raw_entries, expanded_ids)
}

/// Every reply of a turn names the memories that the turn was given. Only the last one shows them.
fn keep_memories_at_the_end(entries: &mut [TimelineEntryRow]) {
    let mut shown = HashSet::new();
    for entry in entries.iter_mut().rev() {
        let is_last = entry.role == TimelineRole::Reply
            && entry
                .turn_id
                .as_ref()
                .is_some_and(|turn| shown.insert(turn.clone()));
        if !is_last {
            entry.recalled_memories.clear();
        }
    }
}

/// The last row before the user's next message. Rows of steps do not all name their turn.
pub fn end_of_turn<'a>(
    entries: &'a [TimelineEntryRow],
    turn_id: &str,
) -> Option<&'a TimelineEntryRow> {
    let last = entries
        .iter()
        .rposition(|entry| entry.turn_id.as_deref() == Some(turn_id))?;
    let mut rest = entries[last + 1..].iter();
    let next = rest.position(|entry| entry.role == TimelineRole::User);
    entries.get(next.map_or(entries.len(), |next| last + 1 + next) - 1)
}

pub fn attach_checkpoints_to_timeline(
    entries: &mut [TimelineEntryRow],
    checkpoints: &[(String, usize)],
) {
    if checkpoints.is_empty() {
        return;
    }
    for entry in entries.iter_mut() {
        if entry.role != TimelineRole::User {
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

pub fn timeline_events(
    messages: &[AgentMessage],
    trajectory: Option<&LiliaTrajectoryView>,
) -> Vec<TimelineProjectionEvent> {
    let conversation_id = ConversationId::new("timeline-view").expect("static valid task id");
    let session_ref = AgentSessionRef::new("timeline-session").expect("static valid session ref");
    project_trajectory_to_timeline_events(&conversation_id, &session_ref, messages, trajectory)
}

pub fn timeline_entries_from_harness(
    messages: &[AgentMessage],
    trajectory: Option<&LiliaTrajectoryView>,
    expanded_ids: &HashSet<String>,
) -> Vec<TimelineEntryRow> {
    timeline_entries_from_projection_events(&timeline_events(messages, trajectory), expanded_ids)
}

/// The rows that have to be expanded to see what the row `id` holds, itself included. `None` if the
/// conversation has no such row. `rows_with` has the rows of the conversation with some expanded.
pub fn rows_leading_to(
    rows_with: impl Fn(&HashSet<String>) -> Vec<TimelineEntryRow>,
    id: &str,
) -> Option<Vec<String>> {
    let is_group = |row: &&TimelineEntryRow| row.role == TimelineRole::Group;
    let folded = rows_with(&HashSet::new());
    let groups: HashSet<String> = folded
        .iter()
        .filter(is_group)
        .map(|row| row.id.clone())
        .collect();
    let rows = rows_with(&groups);
    let at = rows.iter().position(|row| row.id == id)?;
    let group = rows[..at].iter().rfind(is_group).filter(|group| {
        rows[at..]
            .iter()
            .any(|row| group.id.ends_with(&format!("..{}", row.id)))
    });
    let mut leading = vec![id.to_owned()];
    leading.extend(group.map(|group| group.id.clone()));
    Some(leading)
}

fn timeline_entry_from_projection_event(
    event: &TimelineProjectionEvent,
    expanded_ids: &HashSet<String>,
) -> TimelineEntryRow {
    let id = event.id.as_str().to_owned();
    let display = TimelineDisplayPayload::from_projection_event(event);
    let has_body = !display.markdown.trim().is_empty();
    let expanded = if display.can_expand {
        expanded_ids.contains(&id)
    } else {
        has_body
    };

    TimelineEntryRow {
        id,
        role: display.role,
        tone: display.tone,
        title: event.title.clone(),
        detail: display.detail,
        markdown: display.markdown,
        expanded,
        can_expand: display.can_expand,
        can_retry: display.can_retry,
        can_copy: display.can_copy,
        can_branch: display.can_branch,
        key_node: display.key_node,
        user_turn_index: display.user_turn_index,
        turn_id: event.turn_id.clone(),
        checkpoint_turn_id: None,
        checkpoint_file_count: 0,
        recalled_memories: display.recalled_memories,
        used_principles: display.used_principles,
        attached_files: display.attached_files,
        plugin_card: None,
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
        let foldable = match entry.role {
            TimelineRole::Step(kind) => {
                entry.plugin_card.is_none()
                    && kind.is_process()
                    && kind != StepKind::Thinking
                    && entry.tone != TimelineTone::Failed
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

    let tone = if steps.iter().any(|s| s.tone == TimelineTone::Running) {
        TimelineTone::Running
    } else if steps.iter().any(|s| s.tone == TimelineTone::Waiting) {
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
        role: TimelineRole::Group,
        tone,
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
        used_principles: Vec::new(),
        attached_files: Vec::new(),
        plugin_card: None,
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

/// Says which files of the editor went along with a message.
pub fn attached_files_text(files: &[TimelineAttachedFile]) -> String {
    let name = |file: &TimelineAttachedFile| {
        let name = file.path.rsplit('/').next().unwrap_or(&file.path);
        match file.lines {
            Some((first, last)) => format!("{name} {}", line_range_label(first, last)),
            None => name.to_owned(),
        }
    };
    let names: Vec<String> = files.iter().take(2).map(name).collect();
    let mut text = format!("附带了 {}", names.join("、"));
    if files.len() > names.len() {
        text.push_str(&format!(" 等 {} 个文件", files.len()));
    }
    if files.iter().any(|file| file.unsaved) {
        text.push_str("，含未保存的修改");
    }
    if files.iter().any(|file| file.omitted) {
        text.push_str("，过长的内容没有附带");
    }
    if files.iter().any(|file| file.unreadable) {
        text.push_str("，无法读取的内容没有附带");
    }
    text
}

pub fn line_range_label(first: u32, last: u32) -> String {
    if first == last {
        format!("{first} 行")
    } else {
        format!("{first}–{last} 行")
    }
}
