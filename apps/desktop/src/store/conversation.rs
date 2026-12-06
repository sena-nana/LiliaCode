use std::collections::BTreeMap;

use lilia_contracts::{ChatAttachment, ChatAttachmentKind};
use lilia_harness::{LiliaMode, LiliaTrajectoryView, PermissionRequest, PreparedChatAttachment};
use nana_ui::runtime::view::Store;

use crate::timeline::TimelineEntryRow;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct CustomProfileRow {
    pub name: String,
    pub base_mode: String,
    pub model_id: String,
    pub instruction_preview: String,
    pub is_active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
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

#[derive(Clone, Debug, PartialEq, Eq, Store)]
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
    pub is_generating: bool,
    pub streaming_handing_off: bool,
    pub generating_task_id: String,
    pub streaming_reply_text: String,
    pub streaming_reasoning_text: String,
    pub streaming_status_label: String,
    pub editing_user_turn_index: Option<usize>,
    pub permission_mode: String,
    pub markdown_lightbox_open: bool,
    pub markdown_lightbox_title: String,
    pub markdown_lightbox_slot: String,
    pub markdown_lightbox_size: Option<(u32, u32)>,
    pub markdown_lightbox_mermaid: String,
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
            is_generating: false,
            streaming_handing_off: false,
            generating_task_id: String::new(),
            streaming_reply_text: String::new(),
            streaming_reasoning_text: String::new(),
            streaming_status_label: String::new(),
            editing_user_turn_index: None,
            permission_mode: String::from("ask"),
            markdown_lightbox_open: false,
            markdown_lightbox_title: String::new(),
            markdown_lightbox_slot: String::new(),
            markdown_lightbox_size: None,
            markdown_lightbox_mermaid: String::new(),
        }
    }
}
