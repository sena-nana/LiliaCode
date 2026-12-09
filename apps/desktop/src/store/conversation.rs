use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use lilia_contracts::{ChatAttachment, ChatAttachmentKind};
use lilia_harness::{
    DEFAULT_USAGE_HEATMAP_WEEKS, GlobalUsageStats, LiliaMode, LiliaTrajectoryView,
    ModelUsageStats, PermissionRequest, PreparedChatAttachment, UsageHeatmapDay, UsageRangeStats,
    usage_stats::compute_global_usage_stats,
};
use nana_ui::runtime::view::Store;
use serde::{Deserialize, Serialize};

use crate::timeline::TimelineEntryRow;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct UsageHeatmapDayRow {
    pub date_label: String,
    pub month: u32,
    pub day: u32,
    pub weekday: u8,
    pub tokens: u64,
    pub sessions: u32,
    pub level: u8,
    pub is_future: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ModelUsageRow {
    pub model_id: String,
    pub total_tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub sessions: u32,
    pub share_percent: u8,
    pub estimated_cost_label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Store)]
pub struct UsageRangeOverview {
    pub total_tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_hit_label: String,
    pub estimated_cost_label: String,
    pub total_sessions: u32,
    pub total_messages: u64,
    pub active_days: u32,
    pub current_streak_days: u32,
    pub peak_hour_label: String,
    pub favorite_model: String,
    pub models: Vec<ModelUsageRow>,
    pub heatmap_days: Vec<UsageHeatmapDayRow>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Store)]
pub struct GlobalUsageOverview {
    pub heatmap_weeks: usize,
    pub all: UsageRangeOverview,
    pub days_30: UsageRangeOverview,
    pub days_7: UsageRangeOverview,
}

fn format_cost_label(has_cost: bool, cost_usd: f64) -> String {
    if has_cost && cost_usd.is_finite() {
        if cost_usd > 0.0 && cost_usd < 0.01 {
            format!("${cost_usd:.4}")
        } else {
            format!("${cost_usd:.2}")
        }
    } else {
        String::from("--")
    }
}

fn map_heatmap_days(days: &[UsageHeatmapDay]) -> Vec<UsageHeatmapDayRow> {
    days.iter()
        .map(|d| UsageHeatmapDayRow {
            date_label: d.date_label.clone(),
            month: d.month,
            day: d.day,
            weekday: d.weekday,
            tokens: d.tokens,
            sessions: d.sessions,
            level: d.level,
            is_future: d.is_future,
        })
        .collect()
}

fn map_model_rows(models: &[ModelUsageStats], total_tokens: u64) -> Vec<ModelUsageRow> {
    models
        .iter()
        .map(|m| {
            let share_percent = if total_tokens > 0 {
                ((m.total_tokens as f64 / total_tokens as f64) * 100.0)
                    .round()
                    .clamp(0.0, 100.0) as u8
            } else {
                0
            };
            ModelUsageRow {
                model_id: m.model_id.clone(),
                total_tokens: m.total_tokens,
                input_tokens: m.input_tokens,
                output_tokens: m.output_tokens,
                cache_read_tokens: m.cache_read_tokens,
                sessions: m.sessions,
                share_percent,
                estimated_cost_label: format_cost_label(m.has_cost_estimate, m.estimated_cost_usd),
            }
        })
        .collect()
}

impl UsageRangeOverview {
    pub fn from_harness(stats: &UsageRangeStats) -> Self {
        Self {
            total_tokens: stats.total_tokens,
            input_tokens: stats.input_tokens,
            output_tokens: stats.output_tokens,
            cache_read_tokens: stats.cache_read_tokens,
            cache_hit_label: super::settings::format_cache_hit_ratio(
                stats.cache_hit_ratio,
                stats.total_tokens,
            ),
            estimated_cost_label: format_cost_label(
                stats.has_cost_estimate,
                stats.estimated_cost_usd,
            ),
            total_sessions: stats.total_sessions,
            total_messages: stats.total_messages,
            active_days: stats.active_days,
            current_streak_days: stats.current_streak_days,
            peak_hour_label: stats
                .peak_hour
                .map(|h| format!("{h:02}:00"))
                .unwrap_or_else(|| String::from("--")),
            favorite_model: stats.favorite_model.clone().unwrap_or_default(),
            models: map_model_rows(&stats.models, stats.total_tokens),
            heatmap_days: map_heatmap_days(&stats.heatmap_days),
        }
    }
}

impl GlobalUsageOverview {
    pub fn from_harness(stats: &GlobalUsageStats) -> Self {
        let all = UsageRangeOverview {
            total_tokens: stats.total_tokens,
            input_tokens: stats.input_tokens,
            output_tokens: stats.output_tokens,
            cache_read_tokens: stats.cache_read_tokens,
            cache_hit_label: super::settings::format_cache_hit_ratio(
                stats.cache_hit_ratio,
                stats.total_tokens,
            ),
            estimated_cost_label: format_cost_label(
                stats.has_cost_estimate,
                stats.estimated_cost_usd,
            ),
            total_sessions: stats.total_sessions,
            total_messages: stats.total_messages,
            active_days: stats.active_days,
            current_streak_days: stats.current_streak_days,
            peak_hour_label: stats
                .peak_hour
                .map(|h| format!("{h:02}:00"))
                .unwrap_or_else(|| String::from("--")),
            favorite_model: stats.favorite_model.clone().unwrap_or_default(),
            models: map_model_rows(&stats.models, stats.total_tokens),
            heatmap_days: map_heatmap_days(&stats.heatmap_days),
        };
        Self {
            heatmap_weeks: stats.heatmap_weeks.max(1),
            all,
            days_30: UsageRangeOverview::from_harness(&stats.range_30d),
            days_7: UsageRangeOverview::from_harness(&stats.range_7d),
        }
    }

    pub fn for_range(&self, range_days: u32) -> &UsageRangeOverview {
        match range_days {
            30 => &self.days_30,
            7 => &self.days_7,
            _ => &self.all,
        }
    }

    /// Empty 26-week calendar grid for immediate initial mount before async DB hydration completes.
    pub fn empty_grid_now() -> Self {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_millis()).unwrap_or(0))
            .unwrap_or(0);
        let empty = compute_global_usage_stats(&[], now_ms, 0, DEFAULT_USAGE_HEATMAP_WEEKS);
        Self::from_harness(&empty)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct CustomProfileRow {
    pub name: String,
    pub base_mode: String,
    pub model_id: String,
    pub instruction_preview: String,
    pub is_active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Store)]
pub struct ComposerAttachmentRow {
    pub id: String,
    pub filename: String,
    pub mime_type: String,
    pub stored_path: String,
    pub size_bytes: u64,
    pub is_image: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

impl ComposerAttachmentRow {
    pub fn from_prepared(prepared: &PreparedChatAttachment) -> Self {
        let att = &prepared.attachment;
        Self {
            id: att.id.clone(),
            filename: att.name.clone(),
            mime_type: prepared.mime_type().to_owned(),
            stored_path: att.path.clone(),
            size_bytes: prepared.size_bytes(),
            is_image: prepared.is_image(),
            width: prepared.width,
            height: prepared.height,
        }
    }

    pub fn to_chat_attachment(&self) -> ChatAttachment {
        ChatAttachment {
            id: self.id.clone(),
            name: self.filename.clone(),
            path: self.stored_path.clone(),
            kind: ChatAttachmentKind::File,
            size: Some(self.size_bytes),
            exists: true,
            mime: Some(self.mime_type.clone()),
            directory: None,
        }
    }

    pub fn to_prepared(&self) -> PreparedChatAttachment {
        PreparedChatAttachment {
            attachment: self.to_chat_attachment(),
            width: self.width,
            height: self.height,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Store)]
pub struct QueuedPromptItem {
    pub id: String,
    pub prompt: String,
    pub attachments: Vec<ComposerAttachmentRow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ComposerSkillRow {
    pub name: String,
    pub description: String,
    pub source: String,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct AskUserOptionRow {
    pub label: String,
    pub description: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct AskUserQuestionRow {
    pub id: String,
    pub question: String,
    pub options: Vec<AskUserOptionRow>,
    pub multi_select: bool,
    pub allow_free_text: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct AskUserCardRow {
    pub session_id: String,
    pub turn_id: String,
    pub version: u64,
    pub interaction_id: String,
    pub prompt: String,
    pub questions: Vec<AskUserQuestionRow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct PlanStepRow {
    pub title: String,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct PlanReviewCardRow {
    pub session_id: String,
    pub turn_id: String,
    pub version: u64,
    pub interaction_id: String,
    pub title: String,
    pub summary: String,
    pub plan_markdown: String,
    pub steps: Vec<PlanStepRow>,
    pub risks: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ApprovalRow {
    pub session_id: String,
    pub turn_id: String,
    pub action_id: String,
    pub tool: String,
    pub summary: String,
    pub version: u64,
}

impl ApprovalRow {
    pub fn from_request(request: &PermissionRequest) -> Self {
        Self {
            session_id: request.session_id.clone(),
            turn_id: request.turn_id.clone(),
            action_id: request.action_id.clone(),
            tool: request.tool.clone(),
            summary: request.summary.clone(),
            version: request.version,
        }
    }
}

pub fn approval_rows_from_view(view: &LiliaTrajectoryView) -> Vec<ApprovalRow> {
    view.pending_approvals
        .iter()
        .map(ApprovalRow::from_request)
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct LiveToolCallRow {
    pub call_id: String,
    pub tool_name: String,
    pub summary: String,
    pub status: String,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct LiveTaskStreamState {
    pub task_id: String,
    pub status_label: String,
    pub reasoning_text: String,
    pub reply_text: String,
    pub handing_off: bool,
    pub live_tools: Vec<LiveToolCallRow>,
}

impl LiveTaskStreamState {
    pub fn empty(task_id: impl Into<String>) -> Self {
        Self {
            task_id: task_id.into(),
            status_label: String::new(),
            reasoning_text: String::new(),
            reply_text: String::new(),
            handing_off: false,
            live_tools: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ConversationStore {
    pub active_mode: String,
    pub active_profile_name: String,
    pub custom_profiles: Vec<CustomProfileRow>,
    pub draft_prompt: String,
    pub composer_attachments: Vec<ComposerAttachmentRow>,
    pub queued_prompts: Vec<QueuedPromptItem>,
    pub file_drag_hovering: bool,
    pub discovered_skills: Vec<ComposerSkillRow>,
    pub plan_mode_enabled: bool,
    pub pending_ask_users: Vec<AskUserCardRow>,
    pub ask_user_selected: Vec<String>,
    pub ask_user_free_texts: BTreeMap<String, String>,
    pub pending_plan_reviews: Vec<PlanReviewCardRow>,
    pub plan_revision_feedbacks: BTreeMap<String, String>,
    pub timeline_entries: Vec<TimelineEntryRow>,
    pub timeline_event_count: usize,
    pub approvals: Vec<ApprovalRow>,
    pub pending_approval_count: usize,
    pub generating_task_ids: Vec<String>,
    pub live_streams: BTreeMap<String, LiveTaskStreamState>,
    pub unread_task_ids: Vec<String>,
    pub editing_user_turn_index: Option<usize>,
    pub permission_mode: String,
    pub task_provider_override: Option<String>,
    pub task_model_override: Option<String>,
    pub task_reasoning_effort: String,
    pub task_temperature_override: Option<String>,
    pub task_max_output_tokens_override: Option<u32>,
    pub task_thinking_budget_override: Option<u64>,
    pub provider_models: BTreeMap<String, Vec<String>>,
    pub search_open: bool,
    pub search_query: String,
    pub search_match_ids: Vec<String>,
    pub search_active_index: usize,
    pub checkpoint_restore_open: bool,
    pub checkpoint_restore_turn_id: String,
    pub checkpoint_restore_reverted_turns: Vec<String>,
    pub checkpoint_restore_files: Vec<String>,
    pub checkpoint_restore_diff_summary: String,
    pub checkpoint_restore_error: String,
    pub checkpoint_restore_loading: bool,
    pub checkpoint_restore_rewind_conversation: bool,
    pub composer_attachment_slots: BTreeMap<String, (String, u32, u32)>,
    pub inline_markdown_images: BTreeMap<String, (String, u32, u32)>,
    pub telemetry_context_used_tokens: u64,
    pub telemetry_context_window: u64,
    pub telemetry_context_percent: Option<u16>,
    pub telemetry_cost_label: String,
    pub markdown_lightbox_open: bool,
    pub markdown_lightbox_title: String,
    pub markdown_lightbox_slot: String,
    pub markdown_lightbox_size: Option<(u32, u32)>,
    pub markdown_lightbox_mermaid: String,
    // --- desktop-chat Wave 2 ConversationStore additions ---
    pub approval_rejection_reasons: BTreeMap<String, String>,
    pub expanded_live_tool_ids: Vec<String>,
    pub artifact_preview_open: bool,
    pub artifact_preview_title: String,
    pub artifact_preview_kind: String,
    pub artifact_preview_source: String,
    pub global_usage: GlobalUsageOverview,
}

impl ConversationStore {
    pub fn initial(mode: LiliaMode) -> Self {
        Self {
            active_mode: mode.as_str().to_owned(),
            active_profile_name: String::new(),
            custom_profiles: Vec::new(),
            draft_prompt: String::new(),
            composer_attachments: Vec::new(),
            queued_prompts: Vec::new(),
            file_drag_hovering: false,
            discovered_skills: Vec::new(),
            plan_mode_enabled: false,
            pending_ask_users: Vec::new(),
            ask_user_selected: Vec::new(),
            ask_user_free_texts: BTreeMap::new(),
            pending_plan_reviews: Vec::new(),
            plan_revision_feedbacks: BTreeMap::new(),
            timeline_entries: Vec::new(),
            timeline_event_count: 0,
            approvals: Vec::new(),
            pending_approval_count: 0,
            generating_task_ids: Vec::new(),
            live_streams: BTreeMap::new(),
            unread_task_ids: Vec::new(),
            editing_user_turn_index: None,
            permission_mode: String::from("ask"),
            task_provider_override: None,
            task_model_override: None,
            task_reasoning_effort: String::from("auto"),
            task_temperature_override: None,
            task_max_output_tokens_override: None,
            task_thinking_budget_override: None,
            provider_models: BTreeMap::new(),
            search_open: false,
            search_query: String::new(),
            search_match_ids: Vec::new(),
            search_active_index: 0,
            checkpoint_restore_open: false,
            checkpoint_restore_turn_id: String::new(),
            checkpoint_restore_reverted_turns: Vec::new(),
            checkpoint_restore_files: Vec::new(),
            checkpoint_restore_diff_summary: String::new(),
            checkpoint_restore_error: String::new(),
            checkpoint_restore_loading: false,
            checkpoint_restore_rewind_conversation: false,
            composer_attachment_slots: BTreeMap::new(),
            inline_markdown_images: BTreeMap::new(),
            telemetry_context_used_tokens: 0,
            telemetry_context_window: 0,
            telemetry_context_percent: None,
            telemetry_cost_label: String::from("$0.00"),
            markdown_lightbox_open: false,
            markdown_lightbox_title: String::new(),
            markdown_lightbox_slot: String::new(),
            markdown_lightbox_size: None,
            markdown_lightbox_mermaid: String::new(),
            approval_rejection_reasons: BTreeMap::new(),
            expanded_live_tool_ids: Vec::new(),
            artifact_preview_open: false,
            artifact_preview_title: String::new(),
            artifact_preview_kind: String::new(),
            artifact_preview_source: String::new(),
            global_usage: GlobalUsageOverview::empty_grid_now(),
        }
    }
}
