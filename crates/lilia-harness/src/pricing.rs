use mutsuki_agent_contracts::AgentUsage;

const DEFAULT_CONTEXT_WINDOW: u64 = 128_000;

/// Pricing and context window metadata for a known model ID.
///
/// Prices are USD per 1 million tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelPricingSpec {
    pub context_window: u64,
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
            input_usd_per_1m,
            output_usd_per_1m,
            cache_read_usd_per_1m,
            cache_write_usd_per_1m,
        }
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

/// Looks up approximate pricing and context-window capacity for common model families.
pub fn lookup_model_spec(model_id: &str) -> Option<ModelPricingSpec> {
    let normalized = normalize_model_id(model_id);
    if normalized.is_empty() {
        return None;
    }

    // DeepSeek
    if normalized.starts_with("deepseek-reasoner") || normalized.starts_with("deepseek-r1") {
        return Some(ModelPricingSpec::new(128_000, 0.55, 2.19, 0.14, 0.55));
    }
    if normalized.starts_with("deepseek-chat") || normalized.starts_with("deepseek-v3") {
        return Some(ModelPricingSpec::new(128_000, 0.27, 1.10, 0.07, 0.27));
    }
    if normalized.starts_with("deepseek-") {
        return Some(ModelPricingSpec::new(128_000, 0.27, 1.10, 0.07, 0.27));
    }

    // Anthropic Claude
    if normalized.starts_with("claude-opus-4") {
        return Some(ModelPricingSpec::new(200_000, 15.0, 75.0, 1.50, 18.75));
    }
    if normalized.starts_with("claude-sonnet-4")
        || normalized.starts_with("claude-3-7-sonnet")
        || normalized.starts_with("claude-3.7-sonnet")
        || normalized.starts_with("claude-3-5-sonnet")
        || normalized.starts_with("claude-3.5-sonnet")
    {
        return Some(ModelPricingSpec::new(200_000, 3.0, 15.0, 0.30, 3.75));
    }
    if normalized.starts_with("claude-3-5-haiku") || normalized.starts_with("claude-3.5-haiku") {
        return Some(ModelPricingSpec::new(200_000, 0.80, 4.0, 0.08, 1.0));
    }
    if normalized.starts_with("claude-3-haiku") {
        return Some(ModelPricingSpec::new(200_000, 0.25, 1.25, 0.03, 0.30));
    }
    if normalized.starts_with("claude-") {
        return Some(ModelPricingSpec::new(200_000, 3.0, 15.0, 0.30, 3.75));
    }

    // Google Gemini
    if normalized.starts_with("gemini-2.5-pro") || normalized.starts_with("gemini-1.5-pro") {
        return Some(ModelPricingSpec::new(1_048_576, 1.25, 10.0, 0.3125, 1.25));
    }
    if normalized.starts_with("gemini-2.5-flash-lite") {
        return Some(ModelPricingSpec::new(1_048_576, 0.10, 0.40, 0.025, 0.10));
    }
    if normalized.starts_with("gemini-2.5-flash") || normalized.starts_with("gemini-2.0-flash") {
        return Some(ModelPricingSpec::new(1_048_576, 0.15, 0.60, 0.0375, 0.15));
    }
    if normalized.starts_with("gemini-") {
        return Some(ModelPricingSpec::new(1_048_576, 0.50, 1.50, 0.125, 0.50));
    }

    // OpenAI
    if normalized.starts_with("gpt-4o-mini") {
        return Some(ModelPricingSpec::new(128_000, 0.15, 0.60, 0.075, 0.15));
    }
    if normalized.starts_with("gpt-4o") {
        return Some(ModelPricingSpec::new(128_000, 2.50, 10.0, 1.25, 2.50));
    }
    if normalized.starts_with("gpt-4.1-mini") {
        return Some(ModelPricingSpec::new(1_047_576, 0.40, 1.60, 0.10, 0.40));
    }
    if normalized.starts_with("gpt-4.1-nano") {
        return Some(ModelPricingSpec::new(1_047_576, 0.10, 0.40, 0.025, 0.10));
    }
    if normalized.starts_with("gpt-4.1") {
        return Some(ModelPricingSpec::new(1_047_576, 2.0, 8.0, 0.50, 2.0));
    }
    if normalized.starts_with("gpt-5") {
        return Some(ModelPricingSpec::new(400_000, 1.25, 10.0, 0.125, 1.25));
    }
    if normalized.starts_with("o3-mini") || normalized.starts_with("o4-mini") {
        return Some(ModelPricingSpec::new(200_000, 1.10, 4.40, 0.275, 1.10));
    }
    if normalized.starts_with("o1") || normalized.starts_with("o3") {
        return Some(ModelPricingSpec::new(200_000, 10.0, 40.0, 2.50, 10.0));
    }

    None
}

/// Resolves the effective context window (in tokens) for `model_id`, honoring `override_window`
/// when explicitly configured and falling back to [`DEFAULT_CONTEXT_WINDOW`] (128,000).
pub fn effective_context_window(model_id: Option<&str>, override_window: Option<u64>) -> u64 {
    if let Some(ov) = override_window.filter(|&w| w > 0) {
        return ov;
    }
    model_id
        .and_then(lookup_model_spec)
        .map_or(DEFAULT_CONTEXT_WINDOW, |spec| spec.context_window)
}

/// Estimates USD cost from `usage` and an optional `model_id`.
///
/// Returns `0.0` when `model_id` is unknown or usage is zero.
pub fn estimate_usage_cost_usd(model_id: Option<&str>, usage: &AgentUsage) -> f64 {
    let Some(spec) = model_id.and_then(lookup_model_spec) else {
        return 0.0;
    };
    let uncached_input = usage
        .input_tokens
        .saturating_sub(usage.cache_read_tokens)
        .saturating_sub(usage.cache_creation_tokens);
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

        let gemini = lookup_model_spec("google/gemini-2.5-flash").expect("gemini");
        assert_eq!(gemini.context_window, 1_048_576);

        assert_eq!(
            effective_context_window(Some("deepseek-chat"), Some(64_000)),
            64_000
        );
        assert_eq!(
            effective_context_window(Some("unknown-model"), None),
            128_000
        );

        let usage = AgentUsage::with_cache(1_000_000, 500_000, 500_000, 0);
        let cost = estimate_usage_cost_usd(Some("claude-sonnet-4-20250514"), &usage);
        // 500k uncached input ($1.50) + 500k cache read ($0.15) + 500k output ($7.50) = $9.15
        assert!((cost - 9.15).abs() < 1e-6, "unexpected cost: {cost}");
    }
}
