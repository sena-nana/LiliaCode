use mutsuki_agent_contracts::AgentUsage;
use serde::{Deserialize, Serialize};

pub const DEFAULT_CONTEXT_WINDOW: u64 = 128_000;
pub const DEFAULT_MAX_OUTPUT_TOKENS: u64 = 8_192;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModelLimitSource {
    ModelOverride,
    ProviderOverride,
    BuiltinSpec,
    Fallback,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedModelLimits {
    pub context_window: u64,
    pub max_output_tokens: u64,
    pub context_source: ModelLimitSource,
}

/// Pricing and context window metadata for a known model ID.
///
/// Prices are USD per 1 million tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelPricingSpec {
    pub context_window: u64,
    pub default_max_output_tokens: u64,
    pub input_usd_per_1m: f64,
    pub output_usd_per_1m: f64,
    pub cache_read_usd_per_1m: f64,
    pub cache_write_usd_per_1m: f64,
}

impl ModelPricingSpec {
    pub const fn new(
        context_window: u64,
        input_usd_per_1m: f64,
        output_usd_per_1m: f64,
        cache_read_usd_per_1m: f64,
        cache_write_usd_per_1m: f64,
    ) -> Self {
        Self {
            context_window,
            default_max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            input_usd_per_1m,
            output_usd_per_1m,
            cache_read_usd_per_1m,
            cache_write_usd_per_1m,
        }
    }

    pub const fn with_max_output(mut self, default_max_output_tokens: u64) -> Self {
        self.default_max_output_tokens = default_max_output_tokens;
        self
    }
}

/// Normalizes a model ID by trimming whitespace, lowercasing, and stripping an optional
/// OpenRouter-style `vendor/` prefix (e.g. `anthropic/claude-sonnet-4` -> `claude-sonnet-4`).
fn normalize_model_id(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    lower
        .rsplit_once('/')
        .map_or(lower.as_str(), |(_, model)| model)
        .split(':')
        .next()
        .unwrap_or("")
        .to_owned()
}

/// Whether a model is known to take image input; unknown models are treated as text-only.
pub fn model_accepts_images(model_id: &str) -> bool {
    let model = normalize_model_id(model_id);
    const TEXT_ONLY: [&str; 4] = ["gpt-3.5", "o1-mini", "o3-mini", "claude-2"];
    const PREFIXES: [&str; 12] = [
        "claude", "gpt-4o", "gpt-4.1", "gpt-4-turbo", "gpt-5", "chatgpt-4o", "o1", "o3", "o4",
        "gemini", "gemma-3", "llama-4",
    ];
    const MARKERS: [&str; 5] = ["-vl", "vision", "llava", "pixtral", "-omni"];
    !TEXT_ONLY.iter().any(|prefix| model.starts_with(prefix))
        && (PREFIXES.iter().any(|prefix| model.starts_with(prefix))
            || MARKERS.iter().any(|marker| model.contains(marker)))
}

/// Looks up approximate pricing and context-window capacity for common model families.
pub fn lookup_model_spec(model_id: &str) -> Option<ModelPricingSpec> {
    let normalized = normalize_model_id(model_id);
    if normalized.is_empty() {
        return None;
    }

    // DeepSeek
    if normalized.starts_with("deepseek-v4") {
        return Some(ModelPricingSpec::new(256_000, 0.27, 1.10, 0.07, 0.27).with_max_output(16_384));
    }
    if normalized.starts_with("deepseek-reasoner") || normalized.starts_with("deepseek-r1") {
        return Some(ModelPricingSpec::new(128_000, 0.55, 2.19, 0.14, 0.55).with_max_output(16_384));
    }
    if normalized.starts_with("deepseek-chat") || normalized.starts_with("deepseek-v3") {
        return Some(ModelPricingSpec::new(128_000, 0.27, 1.10, 0.07, 0.27).with_max_output(8_192));
    }
    if normalized.starts_with("deepseek-") {
        return Some(ModelPricingSpec::new(128_000, 0.27, 1.10, 0.07, 0.27).with_max_output(8_192));
    }

    // Anthropic Claude (4.x / 4.5 / 4.6 and 3.x)
    if normalized.starts_with("claude-opus-4-6")
        || normalized.starts_with("claude-opus-4.6")
        || normalized.starts_with("claude-opus-4-5")
        || normalized.starts_with("claude-opus-4.5")
    {
        return Some(ModelPricingSpec::new(200_000, 5.0, 25.0, 0.50, 6.25).with_max_output(32_000));
    }
    if normalized.starts_with("claude-sonnet-4-6")
        || normalized.starts_with("claude-sonnet-4.6")
        || normalized.starts_with("claude-sonnet-4-5")
        || normalized.starts_with("claude-sonnet-4.5")
    {
        return Some(ModelPricingSpec::new(200_000, 3.0, 15.0, 0.30, 3.75).with_max_output(64_000));
    }
    if normalized.starts_with("claude-opus-4") {
        return Some(ModelPricingSpec::new(200_000, 15.0, 75.0, 1.50, 18.75).with_max_output(32_000));
    }
    if normalized.starts_with("claude-sonnet-4")
        || normalized.starts_with("claude-3-7-sonnet")
        || normalized.starts_with("claude-3.7-sonnet")
    {
        return Some(ModelPricingSpec::new(200_000, 3.0, 15.0, 0.30, 3.75).with_max_output(64_000));
    }
    if normalized.starts_with("claude-3-5-sonnet") || normalized.starts_with("claude-3.5-sonnet") {
        return Some(ModelPricingSpec::new(200_000, 3.0, 15.0, 0.30, 3.75).with_max_output(8_192));
    }
    if normalized.starts_with("claude-haiku-4-5")
        || normalized.starts_with("claude-haiku-4.5")
        || normalized.starts_with("claude-4-5-haiku")
        || normalized.starts_with("claude-4.5-haiku")
    {
        return Some(ModelPricingSpec::new(200_000, 1.0, 5.0, 0.10, 1.25).with_max_output(64_000));
    }
    if normalized.starts_with("claude-3-5-haiku") || normalized.starts_with("claude-3.5-haiku") {
        return Some(ModelPricingSpec::new(200_000, 0.80, 4.0, 0.08, 1.0).with_max_output(8_192));
    }
    if normalized.starts_with("claude-3-haiku") {
        return Some(ModelPricingSpec::new(200_000, 0.25, 1.25, 0.03, 0.30).with_max_output(4_096));
    }
    if normalized.starts_with("claude-") {
        return Some(ModelPricingSpec::new(200_000, 3.0, 15.0, 0.30, 3.75).with_max_output(32_000));
    }

    // Google Gemini (2.5 / 3.x / 4.x)
    if (normalized.starts_with("gemini-3") || normalized.starts_with("gemini-4"))
        && normalized.contains("pro")
    {
        return Some(
            ModelPricingSpec::new(1_048_576, 2.0, 12.0, 0.20, 2.0).with_max_output(65_536),
        );
    }
    if (normalized.starts_with("gemini-3") || normalized.starts_with("gemini-4"))
        && normalized.contains("flash-lite")
    {
        return Some(
            ModelPricingSpec::new(1_048_576, 0.25, 1.50, 0.025, 0.25).with_max_output(65_536),
        );
    }
    if (normalized.starts_with("gemini-3") || normalized.starts_with("gemini-4"))
        && normalized.contains("flash")
    {
        return Some(
            ModelPricingSpec::new(1_048_576, 0.50, 3.0, 0.05, 0.50).with_max_output(65_536),
        );
    }
    if normalized.starts_with("gemini-2.5-pro") || normalized.starts_with("gemini-1.5-pro") {
        return Some(
            ModelPricingSpec::new(1_048_576, 1.25, 10.0, 0.3125, 1.25).with_max_output(65_536),
        );
    }
    if normalized.starts_with("gemini-2.5-flash-lite") {
        return Some(
            ModelPricingSpec::new(1_048_576, 0.10, 0.40, 0.025, 0.10).with_max_output(65_536),
        );
    }
    if normalized.starts_with("gemini-2.5-flash") {
        return Some(
            ModelPricingSpec::new(1_048_576, 0.15, 0.60, 0.0375, 0.15).with_max_output(65_536),
        );
    }
    if normalized.starts_with("gemini-2.0-flash") {
        return Some(
            ModelPricingSpec::new(1_048_576, 0.15, 0.60, 0.0375, 0.15).with_max_output(8_192),
        );
    }
    if normalized.starts_with("gemini-") {
        return Some(
            ModelPricingSpec::new(1_048_576, 0.50, 1.50, 0.125, 0.50).with_max_output(65_536),
        );
    }

    // OpenAI (GPT-4o / GPT-4.1 / GPT-5 / o-series / Codex)
    if normalized.starts_with("gpt-4o-mini") {
        return Some(ModelPricingSpec::new(128_000, 0.15, 0.60, 0.075, 0.15).with_max_output(16_384));
    }
    if normalized.starts_with("gpt-4o") {
        return Some(ModelPricingSpec::new(128_000, 2.50, 10.0, 1.25, 2.50).with_max_output(16_384));
    }
    if normalized.starts_with("gpt-4.1-mini") {
        return Some(
            ModelPricingSpec::new(1_047_576, 0.40, 1.60, 0.10, 0.40).with_max_output(32_768),
        );
    }
    if normalized.starts_with("gpt-4.1-nano") {
        return Some(
            ModelPricingSpec::new(1_047_576, 0.10, 0.40, 0.025, 0.10).with_max_output(32_768),
        );
    }
    if normalized.starts_with("gpt-4.1") {
        return Some(
            ModelPricingSpec::new(1_047_576, 2.0, 8.0, 0.50, 2.0).with_max_output(32_768),
        );
    }
    if normalized.starts_with("gpt-5-mini") {
        return Some(
            ModelPricingSpec::new(400_000, 0.25, 2.0, 0.025, 0.25).with_max_output(128_000),
        );
    }
    if normalized.starts_with("gpt-5-nano") {
        return Some(
            ModelPricingSpec::new(400_000, 0.05, 0.40, 0.005, 0.05).with_max_output(128_000),
        );
    }
    if normalized.starts_with("gpt-5.4") {
        return Some(
            ModelPricingSpec::new(1_050_000, 2.50, 15.0, 0.25, 2.50).with_max_output(128_000),
        );
    }
    if normalized.starts_with("gpt-5.3")
        || normalized.starts_with("gpt-5.2")
        || normalized.starts_with("gpt-5.1")
    {
        return Some(
            ModelPricingSpec::new(400_000, 1.75, 14.0, 0.175, 1.75).with_max_output(128_000),
        );
    }
    if normalized.starts_with("gpt-5") {
        return Some(
            ModelPricingSpec::new(400_000, 1.25, 10.0, 0.125, 1.25).with_max_output(128_000),
        );
    }
    if normalized.starts_with("codex-mini") {
        return Some(
            ModelPricingSpec::new(200_000, 1.50, 6.0, 0.375, 1.50).with_max_output(64_000),
        );
    }
    if normalized.starts_with("o3-pro") || normalized.starts_with("o1-pro") {
        return Some(
            ModelPricingSpec::new(200_000, 20.0, 80.0, 5.0, 20.0).with_max_output(100_000),
        );
    }
    if normalized.starts_with("o3-mini") || normalized.starts_with("o4-mini") {
        return Some(
            ModelPricingSpec::new(200_000, 1.10, 4.40, 0.275, 1.10).with_max_output(100_000),
        );
    }
    if normalized.starts_with("o1-mini") {
        return Some(
            ModelPricingSpec::new(128_000, 1.10, 4.40, 0.55, 1.10).with_max_output(65_536),
        );
    }
    if normalized.starts_with("o1") || normalized.starts_with("o3") {
        return Some(
            ModelPricingSpec::new(200_000, 10.0, 40.0, 2.50, 10.0).with_max_output(100_000),
        );
    }

    // Moonshot Kimi
    if normalized.starts_with("kimi-k3")
        || normalized.starts_with("kimi-k2.5")
        || normalized.starts_with("kimi-k2")
    {
        return Some(
            ModelPricingSpec::new(262_144, 0.60, 2.50, 0.15, 0.60).with_max_output(32_768),
        );
    }
    if normalized.starts_with("moonshot-v1-128k") {
        return Some(ModelPricingSpec::new(128_000, 0.0, 0.0, 0.0, 0.0).with_max_output(8_192));
    }
    if normalized.starts_with("moonshot-v1-32k") {
        return Some(ModelPricingSpec::new(32_768, 0.0, 0.0, 0.0, 0.0).with_max_output(8_192));
    }
    if normalized.starts_with("moonshot-v1-8k") {
        return Some(ModelPricingSpec::new(8_192, 0.0, 0.0, 0.0, 0.0).with_max_output(4_096));
    }

    // Zhipu GLM
    if normalized.starts_with("glm-5")
        || normalized.starts_with("glm-4.7")
        || normalized.starts_with("glm-4.6")
        || normalized.starts_with("glm-4.5")
    {
        return Some(ModelPricingSpec::new(200_000, 0.50, 2.0, 0.10, 0.50).with_max_output(32_768));
    }

    // MiniMax
    if normalized.starts_with("minimax-m3")
        || normalized.starts_with("minimax-m2.5")
        || normalized.starts_with("minimax-m2")
    {
        return Some(ModelPricingSpec::new(204_800, 0.30, 1.20, 0.03, 0.30).with_max_output(32_768));
    }
    if normalized.starts_with("minimax-m1") {
        return Some(
            ModelPricingSpec::new(1_000_000, 0.40, 2.20, 0.10, 0.40).with_max_output(32_768),
        );
    }

    // xAI Grok
    if normalized.starts_with("grok-4") {
        return Some(ModelPricingSpec::new(256_000, 3.0, 15.0, 0.75, 3.0).with_max_output(32_768));
    }
    if normalized.starts_with("grok-3") {
        return Some(ModelPricingSpec::new(131_072, 3.0, 15.0, 0.75, 3.0).with_max_output(16_384));
    }

    // Qwen 3.5+ / Coder / Max
    if normalized.starts_with("qwen3.8")
        || normalized.starts_with("qwen3.5")
        || normalized.starts_with("qwen3-coder")
        || normalized.starts_with("qwen3-max")
        || normalized.starts_with("qwen-max")
    {
        return Some(
            ModelPricingSpec::new(262_144, 0.40, 1.60, 0.10, 0.40).with_max_output(32_768),
        );
    }
    if normalized.starts_with("qwq") {
        return Some(ModelPricingSpec::new(131_072, 0.0, 0.0, 0.0, 0.0).with_max_output(16_384));
    }

    // ByteDance Doubao
    if normalized.starts_with("doubao-seed") || normalized.starts_with("doubao-1.6") {
        return Some(ModelPricingSpec::new(256_000, 0.30, 1.20, 0.06, 0.30).with_max_output(32_768));
    }
    if normalized.starts_with("doubao-1.5") {
        return Some(ModelPricingSpec::new(128_000, 0.20, 0.80, 0.04, 0.20).with_max_output(16_384));
    }

    // Mistral / Codestral
    if normalized.starts_with("codestral") {
        return Some(ModelPricingSpec::new(256_000, 0.30, 0.90, 0.0, 0.0).with_max_output(32_768));
    }
    if normalized.starts_with("mistral-large") || normalized.starts_with("devstral") {
        return Some(ModelPricingSpec::new(128_000, 2.0, 6.0, 0.0, 0.0).with_max_output(16_384));
    }

    // Local models (Ollama / llama.cpp / vLLM / LM Studio) — zero API cost
    if normalized.starts_with("qwen3")
        || normalized.starts_with("qwen2.5")
        || normalized.starts_with("qwen-2.5")
        || normalized.starts_with("llama3.1")
        || normalized.starts_with("llama3.2")
        || normalized.starts_with("llama3.3")
        || normalized.starts_with("llama-3.1")
        || normalized.starts_with("llama-3.2")
        || normalized.starts_with("llama-3.3")
        || normalized.starts_with("llama4")
        || normalized.starts_with("llama-4")
        || normalized.starts_with("gemma3")
        || normalized.starts_with("gemma-3")
        || normalized.starts_with("glm-4")
    {
        return Some(ModelPricingSpec::new(128_000, 0.0, 0.0, 0.0, 0.0).with_max_output(8_192));
    }
    if normalized.starts_with("llama3")
        || normalized.starts_with("llama-3")
        || normalized.starts_with("gemma2")
        || normalized.starts_with("gemma-2")
        || normalized.starts_with("mistral")
        || normalized.starts_with("mixtral")
        || normalized.starts_with("codellama")
        || normalized.starts_with("phi-4")
        || normalized.starts_with("phi4")
        || normalized.starts_with("phi-3")
        || normalized.starts_with("phi3")
    {
        return Some(ModelPricingSpec::new(32_768, 0.0, 0.0, 0.0, 0.0).with_max_output(8_192));
    }

    None
}

/// Determines whether `input_tokens` excludes cached tokens from an explicit provider/adapter
/// `protocol_family` or `adapter_id` (e.g. `"anthropic.messages"` -> `Some(true)`,
/// `"openai.chat-completions"` -> `Some(false)`). Returns `None` when the protocol is unknown.
pub fn protocol_excludes_cache(protocol_family: Option<&str>) -> Option<bool> {
    let proto = protocol_family?.trim().to_ascii_lowercase();
    if proto.is_empty() {
        return None;
    }
    if proto.contains("anthropic") {
        return Some(true);
    }
    if proto.contains("openai")
        || proto.contains("deepseek")
        || proto.contains("gemini")
        || proto.contains("google")
        || proto.contains("azure")
        || proto.contains("openrouter")
        || proto.contains("ollama")
    {
        return Some(false);
    }
    None
}

/// Returns `true` when `input_tokens` excludes `cache_read_tokens` and `cache_creation_tokens`
/// (Anthropic Messages semantics), vs `false` when `input_tokens` already includes cached tokens
/// (OpenAI / DeepSeek / Gemini OpenAI-compatible semantics).
///
/// Prefers the explicit `protocol_family` when known; falls back to usage/model-prefix heuristics
/// only when the protocol is unknown.
pub fn input_tokens_exclude_cache_for_protocol(
    protocol_family: Option<&str>,
    model_id: Option<&str>,
    usage: &AgentUsage,
) -> bool {
    if let Some(excludes) = protocol_excludes_cache(protocol_family) {
        return excludes;
    }
    if usage.cache_creation_tokens > 0 {
        return true;
    }
    model_id
        .map(normalize_model_id)
        .is_some_and(|m| m.starts_with("claude-"))
}

/// Returns `true` when `input_tokens` excludes `cache_read_tokens` and `cache_creation_tokens`
/// (Anthropic Messages semantics), vs `false` when `input_tokens` already includes cached tokens
/// (OpenAI / DeepSeek / Gemini OpenAI-compatible semantics).
pub fn input_tokens_exclude_cache(model_id: Option<&str>, usage: &AgentUsage) -> bool {
    input_tokens_exclude_cache_for_protocol(None, model_id, usage)
}

/// Resolves the effective context window and max output tokens for `model_id`, honoring
/// per-model overrides, legacy provider overrides, and the built-in model catalog.
pub fn resolve_model_limits(
    model_id: Option<&str>,
    model_context_override: Option<u64>,
    provider_context_override: Option<u64>,
    model_max_output_override: Option<u64>,
) -> ResolvedModelLimits {
    let spec = model_id.and_then(lookup_model_spec);
    let (context_window, context_source) = if let Some(ov) = model_context_override.filter(|&w| w > 0)
    {
        (ov, ModelLimitSource::ModelOverride)
    } else if let Some(ov) = provider_context_override.filter(|&w| w > 0) {
        (ov, ModelLimitSource::ProviderOverride)
    } else if let Some(spec) = spec {
        (spec.context_window, ModelLimitSource::BuiltinSpec)
    } else {
        (DEFAULT_CONTEXT_WINDOW, ModelLimitSource::Fallback)
    };
    let max_output_tokens = model_max_output_override
        .filter(|&w| w > 0)
        .or_else(|| spec.map(|s| s.default_max_output_tokens))
        .unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS);
    ResolvedModelLimits {
        context_window,
        max_output_tokens,
        context_source,
    }
}

/// Resolves the effective context window (in tokens) for `model_id`, honoring `override_window`
/// when explicitly configured and falling back to [`DEFAULT_CONTEXT_WINDOW`] (128,000).
pub fn effective_context_window(model_id: Option<&str>, override_window: Option<u64>) -> u64 {
    resolve_model_limits(model_id, override_window, None, None).context_window
}

/// Estimates USD cost from `usage`, an optional `model_id`, and an optional `protocol_family`.
///
/// Returns `0.0` when `model_id` is unknown or usage is zero.
pub fn estimate_usage_cost_usd_for_protocol(
    protocol_family: Option<&str>,
    model_id: Option<&str>,
    usage: &AgentUsage,
) -> f64 {
    let Some(spec) = model_id.and_then(lookup_model_spec) else {
        return 0.0;
    };
    let uncached_input =
        if input_tokens_exclude_cache_for_protocol(protocol_family, model_id, usage) {
            usage.input_tokens
        } else {
            usage
                .input_tokens
                .saturating_sub(usage.cache_read_tokens)
                .saturating_sub(usage.cache_creation_tokens)
        };
    let cost = (uncached_input as f64 * spec.input_usd_per_1m
        + usage.output_tokens as f64 * spec.output_usd_per_1m
        + usage.cache_read_tokens as f64 * spec.cache_read_usd_per_1m
        + usage.cache_creation_tokens as f64 * spec.cache_write_usd_per_1m)
        / 1_000_000.0;
    if cost.is_finite() && cost >= 0.0 {
        cost
    } else {
        0.0
    }
}

/// Estimates USD cost from `usage` and an optional `model_id`.
///
/// Returns `0.0` when `model_id` is unknown or usage is zero.
pub fn estimate_usage_cost_usd(model_id: Option<&str>, usage: &AgentUsage) -> f64 {
    estimate_usage_cost_usd_for_protocol(None, model_id, usage)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pricing_lookup_handles_direct_and_openrouter_prefixed_models() {
        let ds = lookup_model_spec("deepseek-chat").expect("deepseek-chat");
        assert_eq!(ds.context_window, 128_000);

        let claude =
            lookup_model_spec("anthropic/claude-sonnet-4-20250514").expect("openrouter claude");
        assert_eq!(claude.context_window, 200_000);

        let opus_46 = lookup_model_spec("claude-opus-4-6").expect("claude opus 4.6");
        assert_eq!(opus_46.input_usd_per_1m, 5.0);

        let gemini = lookup_model_spec("google/gemini-2.5-flash").expect("gemini");
        assert_eq!(gemini.context_window, 1_048_576);

        let gemini_3 = lookup_model_spec("gemini-3-pro").expect("gemini 3 pro");
        assert_eq!(gemini_3.context_window, 1_048_576);

        let local = lookup_model_spec("ollama/qwen2.5-coder:7b").expect("local qwen");
        assert_eq!(local.input_usd_per_1m, 0.0);

        assert_eq!(
            effective_context_window(Some("deepseek-chat"), Some(64_000)),
            64_000
        );
        assert_eq!(
            effective_context_window(Some("unknown-model"), None),
            128_000
        );

        // Anthropic: input_tokens excludes cache_read_tokens and cache_creation_tokens.
        let anthropic_usage = AgentUsage::with_cache(1_000_000, 500_000, 500_000, 100_000);
        let anthropic_cost =
            estimate_usage_cost_usd(Some("claude-sonnet-4-20250514"), &anthropic_usage);
        // 1M uncached input ($3.00) + 500k cache read ($0.15) + 100k cache write ($0.375) + 500k output ($7.50) = $11.025
        assert!(
            (anthropic_cost - 11.025).abs() < 1e-6,
            "unexpected anthropic cost: {anthropic_cost}"
        );

        // OpenAI / DeepSeek: input_tokens includes cached tokens.
        let openai_usage = AgentUsage::with_cache(1_000_000, 500_000, 500_000, 0);
        let openai_cost = estimate_usage_cost_usd(Some("gpt-4o"), &openai_usage);
        // 500k uncached ($1.25) + 500k cached ($0.625) + 500k output ($5.00) = $6.875
        assert!(
            (openai_cost - 6.875).abs() < 1e-6,
            "unexpected openai cost: {openai_cost}"
        );
    }

    #[test]
    fn protocol_overrides_model_prefix_for_cache_token_exclusion() {
        let usage = AgentUsage::with_cache(1_000_000, 500_000, 500_000, 0);
        // Claude model on OpenAI/compatible protocol (`openai_responses`): input_tokens includes cache_read!
        let cost_as_openai = estimate_usage_cost_usd_for_protocol(
            Some("openai_responses"),
            Some("claude-sonnet-4-20250514"),
            &usage,
        );
        // 500k uncached ($1.50) + 500k cache read ($0.15) + 500k output ($7.50) = $9.15
        assert!(
            (cost_as_openai - 9.15).abs() < 1e-6,
            "expected OpenAI-inclusive cost on openai_responses protocol, got {cost_as_openai}"
        );

        // Non-claude model on Anthropic Messages protocol: input_tokens excludes cache_read!
        let cost_as_anthropic = estimate_usage_cost_usd_for_protocol(
            Some("anthropic_messages"),
            Some("gpt-4o"),
            &usage,
        );
        // 1M uncached ($2.50) + 500k cache read ($0.625) + 500k output ($5.00) = $8.125
        assert!(
            (cost_as_anthropic - 8.125).abs() < 1e-6,
            "expected Anthropic-exclusive cost on anthropic_messages protocol, got {cost_as_anthropic}"
        );
    }

    #[test]
    fn resolve_model_limits_honors_priority_and_modern_models() {
        // Built-in modern presets no longer fall back to 128k.
        let kimi = resolve_model_limits(Some("kimi-k3"), None, None, None);
        assert_eq!(kimi.context_window, 262_144);
        assert_eq!(kimi.max_output_tokens, 32_768);
        assert_eq!(kimi.context_source, ModelLimitSource::BuiltinSpec);

        let glm5 = resolve_model_limits(Some("glm-5.3"), None, None, None);
        assert_eq!(glm5.context_window, 200_000);
        assert_eq!(glm5.context_source, ModelLimitSource::BuiltinSpec);

        let minimax = resolve_model_limits(Some("minimax-m3"), None, None, None);
        assert_eq!(minimax.context_window, 204_800);
        assert_eq!(minimax.context_source, ModelLimitSource::BuiltinSpec);

        let qwen_coder = resolve_model_limits(Some("qwen3-coder"), None, None, None);
        assert_eq!(qwen_coder.context_window, 262_144);
        assert_eq!(qwen_coder.context_source, ModelLimitSource::BuiltinSpec);

        let gpt54 = resolve_model_limits(Some("gpt-5.4"), None, None, None);
        assert_eq!(gpt54.context_window, 1_050_000);
        assert_eq!(gpt54.max_output_tokens, 128_000);

        // Priority: model_override > provider_override > builtin > fallback
        let model_override =
            resolve_model_limits(Some("claude-sonnet-4-6"), Some(500_000), Some(300_000), Some(16_384));
        assert_eq!(model_override.context_window, 500_000);
        assert_eq!(model_override.max_output_tokens, 16_384);
        assert_eq!(model_override.context_source, ModelLimitSource::ModelOverride);

        let provider_override =
            resolve_model_limits(Some("claude-sonnet-4-6"), None, Some(300_000), None);
        assert_eq!(provider_override.context_window, 300_000);
        assert_eq!(provider_override.max_output_tokens, 64_000);
        assert_eq!(
            provider_override.context_source,
            ModelLimitSource::ProviderOverride
        );

        let unknown = resolve_model_limits(Some("custom-unknown-v1"), None, None, None);
        assert_eq!(unknown.context_window, DEFAULT_CONTEXT_WINDOW);
        assert_eq!(unknown.max_output_tokens, DEFAULT_MAX_OUTPUT_TOKENS);
        assert_eq!(unknown.context_source, ModelLimitSource::Fallback);
    }
}
