use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::Deserialize;

const PROMPT_TEXT_JSON: &str = include_str!("../contracts/prompt-text.json");
const MODEL_SELECTION_DEFAULTS_JSON: &str =
    include_str!("../contracts/model-selection-defaults.json");

static PROMPTS: OnceLock<PromptContract> = OnceLock::new();
static MODEL_SELECTION: OnceLock<ModelSelectionContract> = OnceLock::new();

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PromptContract {
    harness: HarnessPrompts,
    assistant: AssistantPrompts,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HarnessPrompts {
    core: String,
    minimal_core: String,
    mode_addenda: BTreeMap<String, String>,
    model_overlays: BTreeMap<String, String>,
    platform: HarnessPlatformPrompts,
    plan_mode: HarnessPlanModePrompts,
    subagents: HarnessSubagentPrompts,
    compaction: HarnessCompactionPrompts,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HarnessPlatformPrompts {
    windows_shell_note: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HarnessPlanModePrompts {
    active_reminder: String,
    approved_reminder: String,
    exited_reminder: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HarnessSubagentPrompts {
    baseline: String,
    continuation: String,
    unknown_result: String,
    not_run: String,
    lost_result: String,
    roles: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HarnessCompactionPrompts {
    system_instruction: String,
    request_instruction: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AssistantPrompts {
    prompt_router: PromptRouterPrompts,
    prompt_optimize: PromptOptimizePrompts,
    auto_turn_decision: AutoTurnDecisionPrompts,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PromptRouterPrompts {
    system_instruction: String,
    request_instruction: String,
    requirements: Vec<String>,
    scenarios: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PromptOptimizePrompts {
    system_instruction: String,
    request_instruction: String,
    requirements: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AutoTurnDecisionPrompts {
    system_instruction: String,
    request_instruction: String,
    tier_policy: AutoTurnDecisionTierPolicy,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoTurnDecisionTierPolicy {
    pub light: String,
    pub normal: String,
    pub deep: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelSelectionContract {
    auto_model_families: BTreeMap<String, BTreeMap<String, String>>,
    auto_reasoning_efforts: BTreeMap<String, String>,
    auto_preset_reasoning_efforts: BTreeMap<String, String>,
    preset_tier_map: BTreeMap<String, String>,
    builtin_preset_labels: BTreeMap<String, String>,
    auto_preset_rules: AutoPresetRules,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AutoPresetRules {
    plan_mode_preset: String,
    workflow_presets: BTreeMap<String, Vec<String>>,
    context_scale_presets: BTreeMap<String, String>,
    context_thresholds: BTreeMap<String, ModelSelectionContextThresholds>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSelectionContextThresholds {
    pub context_usage_percent: f64,
    pub prompt_length: usize,
    pub attachment_count: usize,
    pub conversation_reference_count: usize,
    #[serde(default)]
    pub directory_file_count: Option<u64>,
    #[serde(default)]
    pub directory_total_size: Option<u64>,
}

pub fn auto_turn_decision_system_instruction() -> &'static str {
    &prompt_contract()
        .assistant
        .auto_turn_decision
        .system_instruction
}

pub fn prompt_router_system_instruction() -> &'static str {
    &prompt_contract().assistant.prompt_router.system_instruction
}

pub fn prompt_router_request_instruction() -> &'static str {
    &prompt_contract()
        .assistant
        .prompt_router
        .request_instruction
}

pub fn prompt_router_requirements() -> &'static [String] {
    &prompt_contract().assistant.prompt_router.requirements
}

pub fn prompt_router_scenarios() -> &'static [String] {
    &prompt_contract().assistant.prompt_router.scenarios
}

pub fn prompt_optimize_system_instruction() -> &'static str {
    &prompt_contract()
        .assistant
        .prompt_optimize
        .system_instruction
}

pub fn prompt_optimize_request_instruction() -> &'static str {
    &prompt_contract()
        .assistant
        .prompt_optimize
        .request_instruction
}

pub fn prompt_optimize_requirements() -> &'static [String] {
    &prompt_contract().assistant.prompt_optimize.requirements
}

pub fn auto_turn_decision_request_instruction() -> &'static str {
    &prompt_contract()
        .assistant
        .auto_turn_decision
        .request_instruction
}

pub fn auto_turn_decision_tier_policy() -> &'static AutoTurnDecisionTierPolicy {
    &prompt_contract().assistant.auto_turn_decision.tier_policy
}

pub fn harness_core_prompt() -> &'static str {
    &prompt_contract().harness.core
}

pub fn harness_minimal_core_prompt() -> &'static str {
    &prompt_contract().harness.minimal_core
}

pub fn harness_mode_addendum(mode: &str) -> Option<&'static str> {
    prompt_contract()
        .harness
        .mode_addenda
        .get(mode)
        .map(String::as_str)
}

pub fn harness_model_overlay(family: &str) -> Option<&'static str> {
    prompt_contract()
        .harness
        .model_overlays
        .get(family)
        .map(String::as_str)
}

pub fn harness_windows_platform_note() -> &'static str {
    &prompt_contract().harness.platform.windows_shell_note
}

pub fn harness_plan_mode_active_reminder() -> &'static str {
    &prompt_contract().harness.plan_mode.active_reminder
}

pub fn harness_plan_mode_approved_reminder() -> &'static str {
    &prompt_contract().harness.plan_mode.approved_reminder
}

pub fn harness_plan_mode_exited_reminder() -> &'static str {
    &prompt_contract().harness.plan_mode.exited_reminder
}

pub fn harness_subagent_baseline() -> &'static str {
    &prompt_contract().harness.subagents.baseline
}

/// What a subagent that did not finish is told when the user continues it.
pub fn harness_subagent_continuation() -> &'static str {
    &prompt_contract().harness.subagents.continuation
}

/// Stands for the result of a tool call that never returned.
pub fn harness_subagent_unknown_result() -> &'static str {
    &prompt_contract().harness.subagents.unknown_result
}

/// Stands for the result of a tool call that was never begun.
pub fn harness_subagent_not_run() -> &'static str {
    &prompt_contract().harness.subagents.not_run
}

/// Stands for the result of a subagent whose log is damaged.
pub fn harness_subagent_lost_result() -> &'static str {
    &prompt_contract().harness.subagents.lost_result
}

pub fn harness_subagent_role_prompt(role: &str) -> Option<&'static str> {
    let normalized = role.trim().to_ascii_lowercase();
    prompt_contract()
        .harness
        .subagents
        .roles
        .get(&normalized)
        .map(String::as_str)
}

pub fn harness_subagent_role_names() -> Vec<&'static str> {
    prompt_contract()
        .harness
        .subagents
        .roles
        .keys()
        .map(String::as_str)
        .collect()
}

pub fn harness_compaction_system_instruction() -> &'static str {
    &prompt_contract().harness.compaction.system_instruction
}

pub fn harness_compaction_request_instruction() -> &'static str {
    &prompt_contract().harness.compaction.request_instruction
}

pub fn auto_model_for_provider_family_tier(family: &str, tier: &str) -> Option<&'static str> {
    model_selection_contract()
        .auto_model_families
        .get(family)
        .and_then(|models| models.get(tier))
        .map(String::as_str)
}

pub fn auto_reasoning_effort_for_tier(tier: &str) -> Option<&'static str> {
    model_selection_contract()
        .auto_reasoning_efforts
        .get(tier)
        .map(String::as_str)
}

pub fn auto_reasoning_effort_for_preset(preset: &str) -> Option<&'static str> {
    model_selection_contract()
        .auto_preset_reasoning_efforts
        .get(preset)
        .map(String::as_str)
}

pub fn tier_for_preset(preset: &str) -> Option<&'static str> {
    model_selection_contract()
        .preset_tier_map
        .get(preset)
        .map(String::as_str)
}

pub fn builtin_preset_label(preset: &str) -> Option<&'static str> {
    model_selection_contract()
        .builtin_preset_labels
        .get(preset)
        .map(String::as_str)
}

pub fn plan_mode_preset() -> &'static str {
    &model_selection_contract()
        .auto_preset_rules
        .plan_mode_preset
}

pub fn auto_preset_for_workflow_type(workflow: &str) -> Option<&'static str> {
    model_selection_contract()
        .auto_preset_rules
        .workflow_presets
        .iter()
        .find_map(|(preset, workflows)| {
            workflows
                .iter()
                .any(|candidate| candidate == workflow)
                .then_some(preset.as_str())
        })
}

pub fn auto_preset_for_context_scale(scale: &str) -> Option<&'static str> {
    model_selection_contract()
        .auto_preset_rules
        .context_scale_presets
        .get(scale)
        .map(String::as_str)
}

pub fn auto_context_thresholds_for_scale(
    scale: &str,
) -> Option<&'static ModelSelectionContextThresholds> {
    model_selection_contract()
        .auto_preset_rules
        .context_thresholds
        .get(scale)
}

fn prompt_contract() -> &'static PromptContract {
    PROMPTS.get_or_init(|| {
        serde_json::from_str(PROMPT_TEXT_JSON)
            .expect("lilia-contracts prompt-text.json must match the Rust contract")
    })
}

fn model_selection_contract() -> &'static ModelSelectionContract {
    MODEL_SELECTION.get_or_init(|| {
        serde_json::from_str(MODEL_SELECTION_DEFAULTS_JSON)
            .expect("lilia-contracts model-selection-defaults.json must match the Rust contract")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_auto_turn_contract_exposes_prompts_and_provider_family_models() {
        assert!(!auto_turn_decision_system_instruction().trim().is_empty());
        assert!(!auto_turn_decision_request_instruction().trim().is_empty());
        assert_eq!(
            auto_model_for_provider_family_tier("openai", "deep"),
            Some("gpt-5.5")
        );
        assert_eq!(
            auto_model_for_provider_family_tier("anthropic", "light"),
            Some("claude-haiku-4-5")
        );
        assert_eq!(auto_reasoning_effort_for_tier("normal"), Some("medium"));
        assert_eq!(auto_reasoning_effort_for_preset("review"), Some("high"));
        assert_eq!(tier_for_preset("plan"), Some("deep"));
        assert_eq!(builtin_preset_label("fast"), Some("Fast"));
        assert_eq!(plan_mode_preset(), "plan");
        assert_eq!(
            auto_preset_for_workflow_type("lilia_review"),
            Some("review")
        );
        assert_eq!(auto_preset_for_context_scale("medium"), Some("default"));
        let large = auto_context_thresholds_for_scale("large").unwrap();
        assert_eq!(large.prompt_length, 8_000);
        assert_eq!(large.directory_file_count, Some(200));
        assert!(!prompt_router_system_instruction().trim().is_empty());
        assert!(!prompt_router_request_instruction().trim().is_empty());
        assert!(!prompt_router_requirements().is_empty());
        assert!(!prompt_router_scenarios().is_empty());
        assert!(!prompt_optimize_system_instruction().trim().is_empty());
        assert!(!prompt_optimize_request_instruction().trim().is_empty());
        assert!(!prompt_optimize_requirements().is_empty());
    }

    #[test]
    fn shared_harness_prompt_contract_exposes_all_layers_overlays_and_roles() {
        assert!(harness_core_prompt().contains("<engineering_ethos>"));
        assert!(harness_core_prompt().contains("user's language"));
        assert!(!harness_minimal_core_prompt().trim().is_empty());
        for mode in ["minimal", "standard", "code", "creator"] {
            assert!(
                harness_mode_addendum(mode).is_some_and(|text| !text.trim().is_empty()),
                "missing mode addendum for {mode}"
            );
        }
        for family in [
            "claude",
            "openaiGpt",
            "openaiReasoning",
            "gemini",
            "deepseek",
            "openWeight",
            "universal",
        ] {
            assert!(
                harness_model_overlay(family).is_some_and(|text| !text.trim().is_empty()),
                "missing model overlay for {family}"
            );
        }
        assert!(!harness_windows_platform_note().trim().is_empty());
        assert!(harness_plan_mode_active_reminder().contains("<system-reminder>"));
        assert!(harness_plan_mode_approved_reminder().contains("<system-reminder>"));
        assert!(harness_plan_mode_exited_reminder().contains("<system-reminder>"));
        assert!(!harness_subagent_baseline().trim().is_empty());
        assert!(!harness_subagent_continuation().trim().is_empty());
        assert!(!harness_subagent_unknown_result().trim().is_empty());
        assert!(!harness_subagent_not_run().trim().is_empty());
        assert!(!harness_subagent_lost_result().trim().is_empty());
        for role in [
            "explorer",
            "researcher",
            "reviewer",
            "verifier",
            "architect",
            "implementer",
        ] {
            assert!(
                harness_subagent_role_prompt(role).is_some_and(|text| !text.trim().is_empty()),
                "missing subagent role prompt for {role}"
            );
        }
        assert_eq!(harness_subagent_role_names().len(), 6);
        assert!(!harness_compaction_system_instruction().trim().is_empty());
        assert!(harness_compaction_request_instruction().contains("Root Causes"));
    }
}
