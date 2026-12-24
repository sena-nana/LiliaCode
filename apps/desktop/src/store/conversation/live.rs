use std::collections::BTreeMap;

use lilia_harness::TimelineAttachedFile;
use nana_ui::runtime::view::Store;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct LiveToolCallRow {
    pub call_id: String,
    pub tool_name: String,
    pub summary: String,
    pub status: String,
    pub detail: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveStreamSegmentKind {
    User,
    Thinking,
    Tool,
    Reply,
}

impl LiveStreamSegmentKind {
    pub fn is_step(self) -> bool {
        matches!(self, Self::Thinking | Self::Tool)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct LiveStreamSegment {
    pub id: String,
    pub kind: LiveStreamSegmentKind,
    pub text: String,
    pub call_id: String,
    pub settled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct LiveConversationStreamState {
    pub conversation_id: String,
    pub status_label: String,
    pub pending_user_prompt: String,
    pub pending_attached_files: Vec<TimelineAttachedFile>,
    pub reasoning_text: String,
    pub reply_text: String,
    pub handing_off: bool,
    pub live_tools: Vec<LiveToolCallRow>,
    pub segments: Vec<LiveStreamSegment>,
}

impl LiveConversationStreamState {
    pub fn empty(conversation_id: impl Into<String>) -> Self {
        Self {
            conversation_id: conversation_id.into(),
            status_label: String::new(),
            pending_user_prompt: String::new(),
            pending_attached_files: Vec::new(),
            reasoning_text: String::new(),
            reply_text: String::new(),
            handing_off: false,
            live_tools: Vec::new(),
            segments: Vec::new(),
        }
    }

    pub fn set_pending_user_prompt(&mut self, prompt: String) {
        if prompt.trim().is_empty() {
            return;
        }
        self.pending_user_prompt = prompt.clone();
        if let Some(existing) = self
            .segments
            .iter_mut()
            .find(|seg| seg.kind == LiveStreamSegmentKind::User)
        {
            existing.text = prompt;
        } else {
            self.segments.insert(
                0,
                LiveStreamSegment {
                    id: String::from("live-user"),
                    kind: LiveStreamSegmentKind::User,
                    text: prompt,
                    call_id: String::new(),
                    settled: true,
                },
            );
        }
    }

    fn settle_open_thinking(&mut self) {
        for seg in &mut self.segments {
            if seg.kind == LiveStreamSegmentKind::Thinking && !seg.settled {
                seg.settled = true;
            }
        }
    }

    pub fn push_reasoning_delta(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        self.reasoning_text.push_str(delta);
        if let Some(seg) = self.segments.last_mut()
            && seg.kind == LiveStreamSegmentKind::Thinking
            && !seg.settled
        {
            seg.text.push_str(delta);
        } else {
            let idx = self
                .segments
                .iter()
                .filter(|s| s.kind == LiveStreamSegmentKind::Thinking)
                .count();
            self.segments.push(LiveStreamSegment {
                id: format!("live-thinking-{idx}"),
                kind: LiveStreamSegmentKind::Thinking,
                text: delta.to_owned(),
                call_id: String::new(),
                settled: false,
            });
        }
        if self.reply_text.is_empty() && self.status_label.is_empty() {
            self.status_label = String::from("正在思考...");
        }
    }

    pub fn push_tool_started(&mut self, call_id: &str, tool_name: &str, summary: &str) {
        self.settle_open_thinking();
        if let Some(existing) = self
            .live_tools
            .iter_mut()
            .find(|item| item.call_id == call_id)
        {
            existing.tool_name = tool_name.to_owned();
            existing.summary = summary.to_owned();
            existing.status = String::from("running");
        } else {
            self.live_tools.push(LiveToolCallRow {
                call_id: call_id.to_owned(),
                tool_name: tool_name.to_owned(),
                summary: summary.to_owned(),
                status: String::from("running"),
                detail: String::new(),
            });
        }
        if !self
            .segments
            .iter()
            .any(|s| s.kind == LiveStreamSegmentKind::Tool && s.call_id == call_id)
        {
            self.segments.push(LiveStreamSegment {
                id: format!("live-tool-{call_id}"),
                kind: LiveStreamSegmentKind::Tool,
                text: String::new(),
                call_id: call_id.to_owned(),
                settled: false,
            });
        }
    }

    pub fn push_tool_finished(&mut self, call_id: &str, ok: bool, detail: &str) {
        let status = if ok { "done" } else { "failed" };
        if let Some(existing) = self
            .live_tools
            .iter_mut()
            .find(|item| item.call_id == call_id)
        {
            existing.status = String::from(status);
            existing.detail = detail.to_owned();
        }
        if let Some(seg) = self
            .segments
            .iter_mut()
            .find(|s| s.kind == LiveStreamSegmentKind::Tool && s.call_id == call_id)
        {
            seg.settled = true;
        }
    }

    pub fn push_reply_delta(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        self.reply_text.push_str(delta);
        self.settle_open_thinking();
        if let Some(seg) = self.segments.last_mut()
            && seg.kind == LiveStreamSegmentKind::Reply
        {
            seg.text.push_str(delta);
        } else {
            let idx = self
                .segments
                .iter()
                .filter(|s| s.kind == LiveStreamSegmentKind::Reply)
                .count();
            self.segments.push(LiveStreamSegment {
                id: format!("live-reply-{idx}"),
                kind: LiveStreamSegmentKind::Reply,
                text: delta.to_owned(),
                call_id: String::new(),
                settled: false,
            });
        }
    }

    pub fn effective_segments(&self) -> Vec<LiveStreamSegment> {
        if !self.segments.is_empty() {
            return self.segments.clone();
        }
        let mut out = Vec::new();
        if !self.pending_user_prompt.trim().is_empty() {
            out.push(LiveStreamSegment {
                id: String::from("live-user"),
                kind: LiveStreamSegmentKind::User,
                text: self.pending_user_prompt.clone(),
                call_id: String::new(),
                settled: true,
            });
        }
        if !self.reasoning_text.trim().is_empty() {
            out.push(LiveStreamSegment {
                id: String::from("live-thinking-0"),
                kind: LiveStreamSegmentKind::Thinking,
                text: self.reasoning_text.clone(),
                call_id: String::new(),
                settled: !self.live_tools.is_empty() || !self.reply_text.is_empty(),
            });
        }
        for tool in &self.live_tools {
            out.push(LiveStreamSegment {
                id: format!("live-tool-{}", tool.call_id),
                kind: LiveStreamSegmentKind::Tool,
                text: String::new(),
                call_id: tool.call_id.clone(),
                settled: tool.status != "running",
            });
        }
        if !self.reply_text.is_empty() {
            out.push(LiveStreamSegment {
                id: String::from("live-reply-0"),
                kind: LiveStreamSegmentKind::Reply,
                text: self.reply_text.clone(),
                call_id: String::new(),
                settled: false,
            });
        }
        out
    }

    pub fn has_live_content(&self) -> bool {
        !self.segments.is_empty()
            || !self.reply_text.trim().is_empty()
            || !self.reasoning_text.trim().is_empty()
            || !self.live_tools.is_empty()
            || !self.pending_user_prompt.trim().is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct LiveStreamStore {
    pub generating_conversation_ids: Vec<String>,
    pub live_streams: BTreeMap<String, LiveConversationStreamState>,
    pub unread_conversation_ids: Vec<String>,
    pub expanded_live_tool_ids: Vec<String>,
}

impl LiveStreamStore {
    pub fn initial() -> Self {
        Self {
            generating_conversation_ids: Vec::new(),
            live_streams: BTreeMap::new(),
            unread_conversation_ids: Vec::new(),
            expanded_live_tool_ids: Vec::new(),
        }
    }
}
