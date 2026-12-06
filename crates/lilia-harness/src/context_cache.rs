use std::collections::BTreeMap;

use mutsuki_agent_contracts::{
    AgentMessage, AgentMessageContextInjection, AgentPromptFragment, AgentRole,
    AgentToolDescriptor, CONTEXT_SOURCE_PERSONA, CONTEXT_SOURCE_PROMPT, ContextInjectionPlacement,
};
use serde::{Deserialize, Serialize};

/// Monotonic cache stability tiers: static prefixes precede dynamic suffixes
/// so LLM prompt-prefix caching achieves maximal hit rates across turns.
///
/// Upstream Mutsuki `ContextBuilder` / `AgentContext::model_messages()` respects
/// [`ContextInjectionPlacement`]: static `Prefix` providers (`workspace`, `skills`, `plugins`)
/// and `SystemPersona` / `StaticWorkspaceRules` injections are prepended ahead of the
/// `SessionTranscript`, while volatile per-turn `DynamicTurnContext` providers (`memory`,
/// `coding`, `browser`) emit [`ContextInjectionPlacement::Trailing`] and are placed after prior
/// transcript history so the static prompt prefix remains byte-identical across turns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextSegmentTier {
    SystemPersona = 0,
    ToolSchemas = 1,
    StaticWorkspaceRules = 2,
    SessionTranscript = 3,
    DynamicTurnContext = 4,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextSegment {
    pub segment_id: String,
    pub tier: ContextSegmentTier,
    pub content: String,
}

impl ContextSegment {
    pub fn new(
        segment_id: impl Into<String>,
        tier: ContextSegmentTier,
        content: impl Into<String>,
    ) -> Self {
        Self {
            segment_id: segment_id.into(),
            tier,
            content: content.into(),
        }
    }
}

/// Deterministic prefix organizer for Context-Caching-friendly prompt construction.
#[derive(Clone, Debug, Default)]
pub struct LiliaContextPrefixOrder {
    segments: Vec<ContextSegment>,
    tool_ids: Vec<String>,
}

impl LiliaContextPrefixOrder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_segment(&mut self, segment: ContextSegment) {
        if !segment.content.trim().is_empty() {
            self.segments.push(segment);
        }
    }

    pub fn register_tool_id(&mut self, tool_id: impl Into<String>) {
        self.tool_ids.push(tool_id.into());
    }

    /// Returns tool IDs in stable lexicographical order so tool schemas never invalidate prefix caches.
    pub fn stable_tool_ids(&self) -> Vec<String> {
        let mut sorted = self.tool_ids.clone();
        sorted.sort();
        sorted.dedup();
        sorted
    }

    /// Orders segments monotonically by [`ContextSegmentTier`], preserving insertion order within
    /// `SessionTranscript` while sorting static metadata segments deterministically by ID.
    pub fn ordered_segments(&self) -> Vec<ContextSegment> {
        let mut indexed = self
            .segments
            .iter()
            .cloned()
            .enumerate()
            .collect::<Vec<_>>();
        indexed.sort_by(|(idx_a, seg_a), (idx_b, seg_b)| {
            seg_a.tier.cmp(&seg_b.tier).then_with(|| match seg_a.tier {
                ContextSegmentTier::SessionTranscript | ContextSegmentTier::DynamicTurnContext => {
                    idx_a.cmp(idx_b)
                }
                _ => seg_a.segment_id.cmp(&seg_b.segment_id),
            })
        });
        indexed.into_iter().map(|(_, seg)| seg).collect()
    }

    /// Orders tool descriptors deterministically by tool name so prompt prefix caches
    /// never invalidate due to tool schema permutation.
    pub fn order_tool_descriptors(tools: &[AgentToolDescriptor]) -> Vec<AgentToolDescriptor> {
        let mut order = Self::new();
        let mut by_name: BTreeMap<String, AgentToolDescriptor> = BTreeMap::new();
        for tool in tools {
            order.register_tool_id(&tool.name);
            by_name.insert(tool.name.clone(), tool.clone());
        }
        order
            .stable_tool_ids()
            .into_iter()
            .filter_map(|id| by_name.remove(&id))
            .collect()
    }

    /// Returns static system-tier instruction strings (`SystemPersona` then `StaticWorkspaceRules`)
    /// in monotonic cache-friendly order.
    pub fn ordered_system_instructions(&self) -> Vec<String> {
        self.ordered_segments()
            .into_iter()
            .filter(|seg| {
                matches!(
                    seg.tier,
                    ContextSegmentTier::SystemPersona | ContextSegmentTier::StaticWorkspaceRules
                )
            })
            .map(|seg| seg.content)
            .collect()
    }

    /// Compiles static segments into [`AgentPromptFragment`] entries with tier-monotonic priorities.
    pub fn ordered_prompt_fragments(&self) -> Vec<AgentPromptFragment> {
        self.ordered_segments()
            .into_iter()
            .enumerate()
            .filter(|(_, seg)| {
                matches!(
                    seg.tier,
                    ContextSegmentTier::SystemPersona
                        | ContextSegmentTier::ToolSchemas
                        | ContextSegmentTier::StaticWorkspaceRules
                )
            })
            .map(|(idx, seg)| {
                let tier_base = match seg.tier {
                    ContextSegmentTier::SystemPersona => 100,
                    ContextSegmentTier::ToolSchemas => 200,
                    ContextSegmentTier::StaticWorkspaceRules => 300,
                    ContextSegmentTier::SessionTranscript => 400,
                    ContextSegmentTier::DynamicTurnContext => 500,
                };
                AgentPromptFragment {
                    fragment_id: seg.segment_id,
                    content: seg.content,
                    priority: tier_base + i32::try_from(idx).unwrap_or(0),
                }
            })
            .collect()
    }

    /// Compiles static segments into [`AgentMessageContextInjection`] entries so Mutsuki's
    /// `ContextBuilder` prepends them as `role: system` prefix messages in monotonic cache order
    /// and records them as `AgentEvent::ContextInjected` in the append-only session log.
    pub fn to_message_context_injections(&self) -> Vec<AgentMessageContextInjection> {
        self.ordered_segments()
            .into_iter()
            .filter(|seg| {
                matches!(
                    seg.tier,
                    ContextSegmentTier::SystemPersona | ContextSegmentTier::StaticWorkspaceRules
                )
            })
            .map(|seg| AgentMessageContextInjection {
                source_kind: match seg.tier {
                    ContextSegmentTier::SystemPersona => CONTEXT_SOURCE_PERSONA.to_owned(),
                    _ => CONTEXT_SOURCE_PROMPT.to_owned(),
                },
                text: seg.content,
                source_id: seg.segment_id,
                placement: ContextInjectionPlacement::Prefix,
            })
            .collect()
    }

    /// Compiles ordered segments into Mutsuki [`AgentMessage`] prefix entries.
    pub fn to_agent_messages(&self) -> Vec<AgentMessage> {
        self.ordered_segments()
            .into_iter()
            .map(|seg| match seg.tier {
                ContextSegmentTier::SystemPersona
                | ContextSegmentTier::ToolSchemas
                | ContextSegmentTier::StaticWorkspaceRules => AgentMessage::system(seg.content),
                ContextSegmentTier::SessionTranscript | ContextSegmentTier::DynamicTurnContext => {
                    AgentMessage {
                        role: AgentRole::User,
                        content: seg.content,
                        name: Some(seg.segment_id),
                        metadata: None,
                        parts: Vec::new(),
                    }
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use mutsuki_agent_contracts::{
        AgentContext, ContextInjection, ContextProvenance, is_trailing_context_message,
    };

    use super::*;

    #[test]
    fn prefix_and_trailing_context_injections_preserve_prefix_cache_order() {
        let mut order = LiliaContextPrefixOrder::new();
        order.push_segment(ContextSegment::new(
            "persona.000",
            ContextSegmentTier::SystemPersona,
            "You are LiliaCode.",
        ));
        order.push_segment(ContextSegment::new(
            "rules.workspace",
            ContextSegmentTier::StaticWorkspaceRules,
            "Cargo-first workspace.",
        ));
        let static_injections = order.to_message_context_injections();
        assert_eq!(static_injections.len(), 2);
        assert!(
            static_injections
                .iter()
                .all(|inj| inj.placement == ContextInjectionPlacement::Prefix)
        );

        let context = AgentContext {
            profile_id: "lilia.profile.code".into(),
            messages: vec![
                AgentMessage::user("Turn 1 question"),
                AgentMessage::assistant("Turn 1 answer"),
                AgentMessage::user("Turn 2 question"),
            ],
            tools: Vec::new(),
            memories: Vec::new(),
            rendered_prompt: None,
            injections: vec![
                ContextInjection::new(
                    "Workspace rules",
                    ContextProvenance::new(
                        "lilia.context.workspace",
                        "provider",
                        "workspace:agents_md",
                        "1",
                    ),
                ),
                ContextInjection::trailing(
                    "Git status: 2 modified",
                    ContextProvenance::new(
                        "lilia.context.coding",
                        "provider",
                        "coding:git_status",
                        "1",
                    ),
                ),
                ContextInjection::trailing(
                    "Relevant saved memories: use NanaUI",
                    ContextProvenance::new("lilia.context.memory", "memory", "mem-1", "1"),
                ),
            ],
            context_plan: None,
            preparation_usage: Default::default(),
            preparation_cost_microunits: 0,
        };

        let model_messages = context.model_messages();
        let contents: Vec<&str> = model_messages.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(
            contents,
            vec![
                "Workspace rules",
                "Turn 1 question",
                "Turn 1 answer",
                "Git status: 2 modified",
                "Relevant saved memories: use NanaUI",
                "Turn 2 question",
            ]
        );
        assert!(!is_trailing_context_message(&model_messages[0]));
        assert!(is_trailing_context_message(&model_messages[3]));
        assert!(is_trailing_context_message(&model_messages[4]));
    }
}
