pub mod error;
pub mod hooks;
pub mod skills;

pub use error::ExtensionsError;
pub use hooks::{
    DEFAULT_HOOK_TIMEOUT_MS, HOOKS_CONFIG_FILE_NAME, HookCommandDecision, HookConfigStore,
    HookDecisionKind, HookDryRunResult, HookEngine, HookEvent, HookExecutionOutcome,
    HookMatcherKind, HookPayload, HookRule, HookRunOutcome, HookScope, MAX_HOOK_OUTPUT_BYTES,
    ScopedHookMessageBuffer, SingleHookResult, glob_matches, import_claude_settings_hooks,
    test_hook_dry_run,
};
pub use skills::{
    ActiveSkillToolPolicy, DEFAULT_MAX_SKILLS_SUMMARY_BYTES, SKILL_FILE_NAME,
    SKILL_LOAD_TOOL_NAME, SKILLS_CONFIG_FILE_NAME, SKILLS_CONTEXT_PLUGIN_ID,
    SKILLS_CONTEXT_PROVIDER_ID, SKILLS_PLUGIN_ID, SKILLS_TOOL_PROTOCOL, SKILLS_TOOLS_RUNNER_ID,
    SkillDescriptor, SkillDirectoryWatcher, SkillDiscoveryReport, SkillLoadedCallback,
    SkillParseWarning, SkillRegistry, SkillScope, SkillsConfig, SkillsContextConfig,
    SkillsContextRunner, SkillsToolProtocol, SkillsToolRunner, SlashSkillInvocation,
    collect_skill_context_items, create_global_skill, delete_global_skill, delete_skill,
    is_skill_enabled, load_skills_config, parse_skill_markdown, save_skill, save_skills_config,
    set_skill_enabled, skill_tool_descriptors, skills_config_path, skills_context_plugin,
    skills_tools_plugin,
};
