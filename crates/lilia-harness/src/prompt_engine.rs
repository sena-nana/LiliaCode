use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::compact::estimate_text_tokens;
use crate::context_cache::{ContextSegment, ContextSegmentTier};
use crate::mode::LiliaMode;

/// Normalized model family used to select a lightweight behavioral overlay on top of
/// the shared cache-stable core system prompt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelPromptFamily {
    Claude,
    OpenAiGpt,
    OpenAiReasoning,
    Gemini,
    DeepSeek,
    OpenWeight,
    #[default]
    Universal,
}

impl ModelPromptFamily {
    pub const ALL: [Self; 7] = [
        Self::Claude,
        Self::OpenAiGpt,
        Self::OpenAiReasoning,
        Self::Gemini,
        Self::DeepSeek,
        Self::OpenWeight,
        Self::Universal,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::OpenAiGpt => "openai_gpt",
            Self::OpenAiReasoning => "openai_reasoning",
            Self::Gemini => "gemini",
            Self::DeepSeek => "deepseek",
            Self::OpenWeight => "open_weight",
            Self::Universal => "universal",
        }
    }

    pub const fn contract_key(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::OpenAiGpt => "openaiGpt",
            Self::OpenAiReasoning => "openaiReasoning",
            Self::Gemini => "gemini",
            Self::DeepSeek => "deepseek",
            Self::OpenWeight => "openWeight",
            Self::Universal => "universal",
        }
    }

    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::OpenAiGpt => "OpenAI GPT",
            Self::OpenAiReasoning => "OpenAI Reasoning",
            Self::Gemini => "Gemini",
            Self::DeepSeek => "DeepSeek",
            Self::OpenWeight => "Open-Weight",
            Self::Universal => "Universal",
        }
    }

    pub fn overlay_text(self) -> &'static str {
        lilia_contracts::harness_model_overlay(self.contract_key())
            .or_else(|| lilia_contracts::harness_model_overlay("universal"))
            .unwrap_or("")
    }

    /// Detects the prompt family from a model identifier (stripping provider prefixes such as
    /// `anthropic/` or `openrouter/`) and protocol family hint.
    pub fn detect(model_id: &str, protocol_family: &str) -> Self {
        let normalized_model = model_id
            .trim()
            .rsplit('/')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let normalized_proto = protocol_family.trim().to_ascii_lowercase();

        if normalized_model.contains("claude") {
            return Self::Claude;
        }
        if is_openai_reasoning_model(&normalized_model) {
            return Self::OpenAiReasoning;
        }
        if normalized_model.starts_with("gpt-")
            || normalized_model.starts_with("chatgpt-")
            || normalized_model == "gpt4"
            || normalized_model == "gpt5"
        {
            return Self::OpenAiGpt;
        }
        if normalized_model.contains("gemini") {
            return Self::Gemini;
        }
        if normalized_model.contains("deepseek") {
            return Self::DeepSeek;
        }
        if is_open_weight_model(&normalized_model) {
            return Self::OpenWeight;
        }
        if normalized_model.ends_with("-thinking") {
            return Self::OpenAiReasoning;
        }
        if normalized_proto.contains("anthropic") {
            return Self::Claude;
        }
        Self::Universal
    }
}

fn is_openai_reasoning_model(model: &str) -> bool {
    matches!(model, "o1" | "o3" | "o4")
        || model.starts_with("o1-")
        || model.starts_with("o3-")
        || model.starts_with("o4-")
        || model.starts_with("codex-")
        || model.contains("-codex")
}

fn is_open_weight_model(model: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "qwen",
        "qwq",
        "kimi",
        "moonshot",
        "glm",
        "chatglm",
        "minimax",
        "llama",
        "mistral",
        "codestral",
        "mixtral",
        "yi-",
        "step-",
        "baichuan",
        "internlm",
    ];
    PREFIXES
        .iter()
        .any(|prefix| model.starts_with(prefix) || model.contains(prefix))
}

/// Returns `true` when `line` is the legacy 1-line placeholder emitted by v1
/// `LiliaProfileSpec::default_for_mode` (`"You are LiliaCode running in ... mode."`).
pub fn is_legacy_default_system_instruction(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with("You are LiliaCode running in ") && trimmed.ends_with(" mode.")
}

/// Filters user-supplied custom instructions, dropping empty entries and legacy v1
/// single-line default placeholders so persisted profiles automatically inherit v2 built-in prompts.
pub fn filter_user_custom_instructions(raw: &[String]) -> Vec<String> {
    raw.iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && !is_legacy_default_system_instruction(s))
        .map(ToOwned::to_owned)
        .collect()
}

/// Resolved execution prompt coordinates shared by turn execution, subagent spawning,
/// session migration/forking, and desktop prompt inspection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedPromptTarget {
    pub mode: LiliaMode,
    pub profile_id: String,
    pub provider_id: Option<String>,
    pub model_id: String,
    pub protocol_family: String,
    pub user_custom_instructions: Vec<String>,
    pub plan_mode: bool,
}

/// Assembles deterministic, cache-prefix-ordered system segments for `(mode, model_id, protocol_family)`.
pub fn assemble_static_system_segments(
    mode: LiliaMode,
    model_id: &str,
    protocol_family: &str,
    user_custom_instructions: &[String],
    include_windows_note: bool,
) -> Vec<ContextSegment> {
    let mut segments = Vec::new();

    let core = if mode == LiliaMode::Minimal {
        lilia_contracts::harness_minimal_core_prompt()
    } else {
        lilia_contracts::harness_core_prompt()
    };
    if !core.trim().is_empty() {
        segments.push(ContextSegment::new(
            "builtin.000.core",
            ContextSegmentTier::SystemPersona,
            core.trim(),
        ));
    }

    if let Some(addendum) = lilia_contracts::harness_mode_addendum(mode.as_str())
        && !addendum.trim().is_empty()
    {
        segments.push(ContextSegment::new(
            "builtin.010.mode",
            ContextSegmentTier::SystemPersona,
            addendum.trim(),
        ));
    }

    if mode != LiliaMode::Minimal {
        let family = ModelPromptFamily::detect(model_id, protocol_family);
        let overlay = family.overlay_text();
        if !overlay.trim().is_empty() {
            segments.push(ContextSegment::new(
                "builtin.020.model_overlay",
                ContextSegmentTier::SystemPersona,
                overlay.trim(),
            ));
        }

        if include_windows_note {
            let win_note = lilia_contracts::harness_windows_platform_note();
            if !win_note.trim().is_empty() {
                segments.push(ContextSegment::new(
                    "builtin.030.platform",
                    ContextSegmentTier::SystemPersona,
                    win_note.trim(),
                ));
            }
        }
    }

    for (idx, custom) in filter_user_custom_instructions(user_custom_instructions)
        .into_iter()
        .enumerate()
    {
        segments.push(ContextSegment::new(
            format!("user.custom.{idx:03}"),
            ContextSegmentTier::StaticWorkspaceRules,
            custom,
        ));
    }

    segments
}

/// Computes a deterministic 12-hex-char fingerprint of static prompt segments and sorted tool IDs.
pub fn compute_prefix_hash(segments: &[ContextSegment], sorted_tool_ids: &[String]) -> String {
    let mut hasher = Sha256::new();
    for seg in segments {
        hasher.update(seg.segment_id.as_bytes());
        hasher.update(b"\x00");
        hasher.update(seg.content.as_bytes());
        hasher.update(b"\x01");
    }
    hasher.update(b"\x02");
    for tool_id in sorted_tool_ids {
        hasher.update(tool_id.as_bytes());
        hasher.update(b"\x00");
    }
    let digest = hasher.finalize();
    digest[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// One layer in the assembled prompt stack exposed for runtime/UI observability.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptLayerPreview {
    pub segment_id: String,
    pub label: String,
    pub placement: String,
    pub estimated_tokens: u64,
    pub content: String,
}

/// Observable summary of the active prompt assembly, model-family overlay, and static prefix hash.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptAssemblyInspection {
    pub active_mode: String,
    pub profile_id: String,
    pub model_id: String,
    pub protocol_family: String,
    pub model_family_id: String,
    pub model_family_label: String,
    pub prefix_hash: String,
    pub estimated_prefix_tokens: u64,
    pub estimated_tool_tokens: u64,
    pub plan_mode_active: bool,
    pub layers: Vec<PromptLayerPreview>,
}

pub(crate) fn layer_label_for_segment(segment_id: &str) -> String {
    match segment_id {
        "builtin.000.core" => "核心工程准则 (Core)".to_owned(),
        "builtin.010.mode" => "工作模式增量 (Mode)".to_owned(),
        "builtin.020.model_overlay" => "模型家族微调 (Overlay)".to_owned(),
        "builtin.030.platform" => "运行平台说明 (Platform)".to_owned(),
        id if id.starts_with("user.custom.") => "用户自定义指令 (Custom)".to_owned(),
        "trailing.plan_mode" => "Plan Mode 状态提醒 (Trailing)".to_owned(),
        other => other.to_owned(),
    }
}

pub(crate) struct PromptAssemblyInspectionInput<'a> {
    pub(crate) mode: LiliaMode,
    pub(crate) profile_id: &'a str,
    pub(crate) model_id: &'a str,
    pub(crate) protocol_family: &'a str,
    pub(crate) user_custom_instructions: &'a [String],
    pub(crate) include_windows_note: bool,
    pub(crate) sorted_tool_ids: &'a [String],
    pub(crate) estimated_tool_tokens: u64,
    pub(crate) plan_mode_active: bool,
}

pub(crate) fn build_prompt_assembly_inspection(
    input: PromptAssemblyInspectionInput<'_>,
) -> PromptAssemblyInspection {
    let PromptAssemblyInspectionInput {
        mode,
        profile_id,
        model_id,
        protocol_family,
        user_custom_instructions,
        include_windows_note,
        sorted_tool_ids,
        estimated_tool_tokens,
        plan_mode_active,
    } = input;
    let family = ModelPromptFamily::detect(model_id, protocol_family);
    let segments = assemble_static_system_segments(
        mode,
        model_id,
        protocol_family,
        user_custom_instructions,
        include_windows_note,
    );
    let prefix_hash = compute_prefix_hash(&segments, sorted_tool_ids);
    let mut estimated_prefix_tokens = 0u64;
    let mut layers: Vec<PromptLayerPreview> = segments
        .into_iter()
        .map(|seg| {
            let tokens = estimate_text_tokens(&seg.content);
            estimated_prefix_tokens = estimated_prefix_tokens.saturating_add(tokens);
            let label = layer_label_for_segment(&seg.segment_id);
            PromptLayerPreview {
                segment_id: seg.segment_id,
                label,
                placement: "Prefix".to_owned(),
                estimated_tokens: tokens,
                content: seg.content,
            }
        })
        .collect();

    if plan_mode_active {
        let reminder = lilia_contracts::harness_plan_mode_active_reminder().trim();
        layers.push(PromptLayerPreview {
            segment_id: "trailing.plan_mode".to_owned(),
            label: layer_label_for_segment("trailing.plan_mode"),
            placement: "Trailing".to_owned(),
            estimated_tokens: estimate_text_tokens(reminder),
            content: reminder.to_owned(),
        });
    }

    PromptAssemblyInspection {
        active_mode: mode.as_str().to_owned(),
        profile_id: profile_id.to_owned(),
        model_id: model_id.to_owned(),
        protocol_family: protocol_family.to_owned(),
        model_family_id: family.as_str().to_owned(),
        model_family_label: family.display_label().to_owned(),
        prefix_hash,
        estimated_prefix_tokens,
        estimated_tool_tokens,
        plan_mode_active,
        layers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_model_prompt_families_across_providers_and_prefixes() {
        assert_eq!(
            ModelPromptFamily::detect("claude-sonnet-4-6", "openai.chat-completions"),
            ModelPromptFamily::Claude
        );
        assert_eq!(
            ModelPromptFamily::detect("anthropic/claude-opus-4-7", "openai.chat-completions"),
            ModelPromptFamily::Claude
        );
        assert_eq!(
            ModelPromptFamily::detect("any-custom-name", "anthropic.messages"),
            ModelPromptFamily::Claude
        );
        assert_eq!(
            ModelPromptFamily::detect("gpt-5.4", "openai.chat-completions"),
            ModelPromptFamily::OpenAiGpt
        );
        assert_eq!(
            ModelPromptFamily::detect("openai/gpt-4o", "openai.chat-completions"),
            ModelPromptFamily::OpenAiGpt
        );
        assert_eq!(
            ModelPromptFamily::detect("o3", "openai.chat-completions"),
            ModelPromptFamily::OpenAiReasoning
        );
        assert_eq!(
            ModelPromptFamily::detect("o4-mini", "openai.chat-completions"),
            ModelPromptFamily::OpenAiReasoning
        );
        assert_eq!(
            ModelPromptFamily::detect("codex-mini-latest", "openai.chat-completions"),
            ModelPromptFamily::OpenAiReasoning
        );
        assert_eq!(
            ModelPromptFamily::detect("google/gemini-2.5-pro", "openai.chat-completions"),
            ModelPromptFamily::Gemini
        );
        assert_eq!(
            ModelPromptFamily::detect("deepseek-chat", "openai.chat-completions"),
            ModelPromptFamily::DeepSeek
        );
        assert_eq!(
            ModelPromptFamily::detect("deepseek-v4-pro", "openai.chat-completions"),
            ModelPromptFamily::DeepSeek
        );
        assert_eq!(
            ModelPromptFamily::detect("qwen3.8-max", "openai.chat-completions"),
            ModelPromptFamily::OpenWeight
        );
        assert_eq!(
            ModelPromptFamily::detect("kimi-k3", "openai.chat-completions"),
            ModelPromptFamily::OpenWeight
        );
        assert_eq!(
            ModelPromptFamily::detect("glm-5.3", "openai.chat-completions"),
            ModelPromptFamily::OpenWeight
        );
        assert_eq!(
            ModelPromptFamily::detect("minimax-m3", "openai.chat-completions"),
            ModelPromptFamily::OpenWeight
        );
        assert_eq!(
            ModelPromptFamily::detect("my-custom-endpoint-model", "openai.chat-completions"),
            ModelPromptFamily::Universal
        );
        // Non-Claude models served over Anthropic-compatible endpoints must follow model_id first.
        assert_eq!(
            ModelPromptFamily::detect("deepseek-chat", "anthropic.messages"),
            ModelPromptFamily::DeepSeek
        );
        assert_eq!(
            ModelPromptFamily::detect("glm-4.7", "anthropic.messages"),
            ModelPromptFamily::OpenWeight
        );
        assert_eq!(
            ModelPromptFamily::detect("kimi-k2.5", "anthropic.messages"),
            ModelPromptFamily::OpenWeight
        );
        assert_eq!(
            ModelPromptFamily::detect("qwen3-coder", "anthropic.messages"),
            ModelPromptFamily::OpenWeight
        );
        // Word-boundary check ensures arbitrary `o100` does not misfire as OpenAI reasoning.
        assert_eq!(
            ModelPromptFamily::detect("o100-preview", "openai.chat-completions"),
            ModelPromptFamily::Universal
        );
        // Non-OpenAI `-thinking` and `qwq` models must retain their true vendor families.
        assert_eq!(
            ModelPromptFamily::detect("gemini-2.0-flash-thinking", "openai.chat-completions"),
            ModelPromptFamily::Gemini
        );
        assert_eq!(
            ModelPromptFamily::detect("gemini-2.5-pro-thinking", "openai.chat-completions"),
            ModelPromptFamily::Gemini
        );
        assert_eq!(
            ModelPromptFamily::detect("deepseek-r1-thinking", "openai.chat-completions"),
            ModelPromptFamily::DeepSeek
        );
        assert_eq!(
            ModelPromptFamily::detect("qwen3-235b-a22b-thinking", "openai.chat-completions"),
            ModelPromptFamily::OpenWeight
        );
        assert_eq!(
            ModelPromptFamily::detect("kimi-k2-thinking", "openai.chat-completions"),
            ModelPromptFamily::OpenWeight
        );
        assert_eq!(
            ModelPromptFamily::detect("qwq-32b", "openai.chat-completions"),
            ModelPromptFamily::OpenWeight
        );
        assert_eq!(
            ModelPromptFamily::detect("gpt-5.3-codex", "openai.responses"),
            ModelPromptFamily::OpenAiReasoning
        );
        assert_eq!(
            ModelPromptFamily::detect("o3-mini", "openai.responses"),
            ModelPromptFamily::OpenAiReasoning
        );
        assert_eq!(
            ModelPromptFamily::detect("custom-reasoning-thinking", "openai.chat-completions"),
            ModelPromptFamily::OpenAiReasoning
        );
    }

    #[test]
    fn filters_legacy_placeholder_and_preserves_custom_instructions() {
        let raw = vec![
            "You are LiliaCode running in Standard mode.".to_owned(),
            "   ".to_owned(),
            "Always run clippy before commit.".to_owned(),
        ];
        assert_eq!(
            filter_user_custom_instructions(&raw),
            vec!["Always run clippy before commit."]
        );
    }

    #[test]
    fn prefix_hash_remains_invariant_between_plan_and_execution() {
        let tools = vec![
            "coding.apply_patch".to_owned(),
            "workspace.read_file".to_owned(),
        ];
        let plan_view = build_prompt_assembly_inspection(PromptAssemblyInspectionInput {
            mode: LiliaMode::Code,
            profile_id: "lilia.profile.code",
            model_id: "claude-sonnet-4-6",
            protocol_family: "anthropic.messages",
            user_custom_instructions: &[],
            include_windows_note: true,
            sorted_tool_ids: &tools,
            estimated_tool_tokens: 120,
            plan_mode_active: true,
        });
        let exec_view = build_prompt_assembly_inspection(PromptAssemblyInspectionInput {
            mode: LiliaMode::Code,
            profile_id: "lilia.profile.code",
            model_id: "claude-sonnet-4-6",
            protocol_family: "anthropic.messages",
            user_custom_instructions: &[],
            include_windows_note: true,
            sorted_tool_ids: &tools,
            estimated_tool_tokens: 120,
            plan_mode_active: false,
        });
        assert_eq!(plan_view.prefix_hash, exec_view.prefix_hash);
        assert_eq!(
            plan_view.estimated_prefix_tokens,
            exec_view.estimated_prefix_tokens
        );
        assert!(
            plan_view
                .layers
                .iter()
                .any(|l| l.placement == "Trailing" && l.segment_id == "trailing.plan_mode")
        );
        assert!(exec_view.layers.iter().all(|l| l.placement == "Prefix"));
    }
}
