pub mod error;
mod hook_remote;
pub mod hooks;
pub mod skills;

pub use error::ExtensionsError;
pub use hook_remote::{
    DEFAULT_PROMPT_HOOK_TIMEOUT_MS, HOOK_PROMPT_SYSTEM_PROMPT, HookHandler, HookPromptEvaluator,
    HookPromptRequest, HookPromptVerdict,
};
pub use hooks::{
    HookObserver,
    DEFAULT_HOOK_TIMEOUT_MS, HOOKS_CONFIG_FILE_NAME, HookCommandDecision, HookConfigStore,
    HookDecisionKind, HookDryRunResult, HookEngine, HookEvent, HookExecutionOutcome,
    HookMatcherKind, HookPayload, HookRule, HookRunOutcome, HookScope, MAX_HOOK_OUTPUT_BYTES,
    ScopedHookMessageBuffer, SingleHookResult, glob_matches, import_claude_settings_hooks,
    test_hook_dry_run, test_hook_dry_run_with_evaluator,
};
pub use skills::{
    ActiveSkillToolPolicy, ActiveSkillsResolver, DEFAULT_MAX_SKILLS_SUMMARY_BYTES, SKILL_FILE_NAME,
    SKILL_LOAD_TOOL_NAME, SKILLS_ACTIVE_CONTEXT_PLUGIN_ID, SKILLS_ACTIVE_CONTEXT_PROVIDER_ID,
    SKILLS_CONFIG_FILE_NAME, SKILLS_CONTEXT_PLUGIN_ID, SKILLS_CONTEXT_PROVIDER_ID,
    SKILLS_PLUGIN_ID, SKILLS_TOOL_PROTOCOL, SKILLS_TOOLS_RUNNER_ID, SkillDescriptor,
    SkillDirectoryWatcher, SkillDiscoveryReport, SkillLoadedCallback, SkillParseWarning,
    SkillRegistry, SkillRoots, SkillScope, SkillsActiveContextRunner, SkillsConfig,
    SkillsContextConfig, SkillsContextRunner, SkillsToolProtocol, SkillsToolRunner, SlashSkillInvocation,
    collect_active_skills_items, collect_skill_context_items, collect_skills_catalog_item,
    create_global_skill, delete_global_skill, delete_skill, is_skill_enabled,
    load_skills_config, parse_skill_markdown, save_skill, save_skills_config, set_skill_enabled,
    skill_tool_descriptors, skills_active_context_plugin, skills_config_path,
    skills_context_plugin, skills_tools_plugin,
};
