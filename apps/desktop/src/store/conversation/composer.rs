use std::collections::{BTreeMap, BTreeSet};

use lilia_contracts::{ChatAttachment, ChatAttachmentKind};
use lilia_harness::{
    EditorContext, LiliaMode, LiliaPermissionMode, PreparedChatAttachment, ReasoningEffort,
};
use nana_ui::runtime::view::Store;
use serde::{Deserialize, Serialize};

use crate::pictures::Picture;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct CustomProfileRow {
    pub name: String,
    /// What the user sees instead of the name. No two rows have the same.
    pub label: String,
    pub base_mode: String,
    pub model_id: String,
    /// The most it may do by itself in a step of a workflow that has no permission of its own.
    pub permission_mode: Option<LiliaPermissionMode>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor: Option<EditorContext>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ComposerSkillRow {
    pub name: String,
    pub description: String,
    pub source: String,
    pub path: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileDrag {
    /// Not known to every platform before the release.
    pub files: Option<usize>,
    pub folders: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefusedFile {
    pub name: String,
    pub reason: String,
}

/// How a conversation works.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConversationModes {
    pub permission: LiliaPermissionMode,
    pub reasoning_effort: ReasoningEffort,
    pub plan: bool,
}

/// What was set for a new conversation, by the user on its page or in the settings of the project.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NewConversationChoice {
    pub permission: Option<LiliaPermissionMode>,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub plan: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ComposerStore {
    pub active_mode: String,
    pub active_profile_name: String,
    pub custom_profiles: Vec<CustomProfileRow>,
    pub draft_prompt: String,
    pub composer_attachments: Vec<ComposerAttachmentRow>,
    /// By the path of the attachment. Empty while it is read.
    pub composer_attachment_thumbnails: BTreeMap<String, Option<Picture>>,
    pub queued_prompts: Vec<QueuedPromptItem>,
    /// Files of the editor the user took off the next message, by conversation.
    pub skipped_editor_files: BTreeMap<String, BTreeSet<String>>,
    /// What would be taken of the files the user holds over the window.
    pub file_drag: Option<FileDrag>,
    /// The files the composer did not take, by conversation, until the user puts the note away.
    pub refused_files: BTreeMap<String, Vec<RefusedFile>>,
    pub discovered_skills: Vec<ComposerSkillRow>,
    pub plan_mode_enabled: bool,
    pub editing_user_turn_index: Option<usize>,
    pub permission_mode: String,
    pub new_conversation_choice: NewConversationChoice,
    pub conversation_provider_override: Option<String>,
    pub conversation_model_override: Option<String>,
    pub conversation_reasoning_effort: String,
    pub conversation_temperature_override: Option<String>,
    pub conversation_max_output_tokens_override: Option<u32>,
    pub conversation_thinking_budget_override: Option<u64>,
    pub provider_models: BTreeMap<String, Vec<String>>,
}

impl ComposerStore {
    pub fn initial(mode: LiliaMode) -> Self {
        Self {
            active_mode: mode.as_str().to_owned(),
            active_profile_name: String::new(),
            custom_profiles: Vec::new(),
            draft_prompt: String::new(),
            composer_attachments: Vec::new(),
            composer_attachment_thumbnails: BTreeMap::new(),
            queued_prompts: Vec::new(),
            skipped_editor_files: BTreeMap::new(),
            file_drag: None,
            refused_files: BTreeMap::new(),
            discovered_skills: Vec::new(),
            plan_mode_enabled: false,
            editing_user_turn_index: None,
            permission_mode: String::from("ask"),
            new_conversation_choice: NewConversationChoice::default(),
            conversation_provider_override: None,
            conversation_model_override: None,
            conversation_reasoning_effort: String::from("auto"),
            conversation_temperature_override: None,
            conversation_max_output_tokens_override: None,
            conversation_thinking_budget_override: None,
            provider_models: BTreeMap::new(),
        }
    }
}
