pub mod error;
pub mod hooks;
pub mod skills;

pub use error::ExtensionsError;
pub use hooks::{
    DEFAULT_HOOK_TIMEOUT_MS, HOOKS_CONFIG_FILE_NAME, HookCommandDecision, HookConfigStore,
    HookDecisionKind, HookEngine, HookEvent, HookExecutionOutcome, HookMatcherKind, HookPayload,
    HookRule, HookScope, MAX_HOOK_OUTPUT_BYTES, SingleHookResult, glob_matches,
};
pub use skills::{
    DEFAULT_MAX_SKILLS_SUMMARY_BYTES, SKILL_FILE_NAME, SKILLS_CONTEXT_PLUGIN_ID,
    SKILLS_CONTEXT_PROVIDER_ID, SkillDescriptor, SkillRegistry, SkillScope, SkillsContextConfig,
    SkillsContextRunner, SlashSkillInvocation, collect_skill_context_items, create_global_skill,
    delete_global_skill, parse_skill_markdown, skills_context_plugin,
};
