mod agent_catalog;
mod answered_by;
pub mod ask_user;
pub mod attachments;
mod automation_agent;
pub mod automation_service;
mod change_recorder;
pub mod checkpoint;
mod command_isolation;
mod command_line;
pub mod compact;
pub mod context_cache;
pub mod conversation_bridge;
mod conversation_changes;
mod conversation_stops;
mod conversation_tools;
mod conversation_turns;
mod conversation_workspace;
mod directory_settings;
pub mod domain_views;
mod dropped_answers;
mod editor_context;
pub mod engine;
pub mod eval;
mod extension_sources;
mod flow_settings;
mod fork_source;
mod gemini;
mod home_editor;
mod home_reader;
mod mcp_directories;
pub mod memory_service;
mod message_search;
pub mod mode;
mod model_middleware;
pub mod permission_mode;
pub mod plan_mode;
pub mod pricing;
pub mod profile_store;
mod project_commands;
mod project_overview;
pub mod prompt_engine;
mod provided_memories;
pub mod provider_config;
pub mod proxy_bridge;
pub mod remote_bridge;
mod remote_interaction;
mod run_state;
pub mod runtime;
mod saved_file;
mod sent_message;
mod session_digest;
mod session_recovery;
pub mod session_store;
pub mod subagent;
mod subagent_approval;
mod subagent_run;
mod taken_answers;
mod task_outputs;
pub mod terminal;
pub mod timeline_projection;
pub mod todo;
pub mod trajectory;
mod turn_summary;
mod undos;
mod unsaved_files;
pub mod usage_stats;
mod waiting_approval;
mod workflow_runs;

pub use agent_catalog::{AgentCatalog, AgentListing, AgentOrigin, AgentTools};
pub use ask_user::{
    ASK_USER_TOOL_NAME, AskUserAnswer, AskUserForm, AskUserOption, AskUserQuestion,
    AskUserResponsePayload, ask_user_tool_descriptor, build_ask_user_resolution,
    cancel_interaction_resolution, parse_ask_user_form, pending_interactions_from_events,
};
pub use attachments::{
    ATTACHMENT_HEADER_SNIFF_BYTES, MAX_ATTACHMENT_BYTES, MAX_INLINE_TEXT_ATTACHMENT_BYTES,
    PreparedChatAttachment, attachments_dir, attachments_to_content_parts,
    detect_image_dimensions_from_header, detect_mime_type_from_header, format_attachment_size,
    format_prompt_with_attachments, prepare_clipboard_image_attachment, prepare_file_attachment,
    read_header_magic_bytes,
};
pub use automation_agent::AgentProblem;
pub use automation_service::{
    AutomationRunRecord, AutomationRunStatus, AutomationService, AutomationSpec, CronSchedule,
    SaveAutomationInput, StepAgent, StepWork, next_cron_run_after_ms, validate_cron_expr,
};
pub use checkpoint::{
    CHECKPOINTS_DIR_NAME, CallOwner, CheckpointFileAction, CheckpointFilePreview,
    CheckpointRestorePreview, CheckpointRestoreResult, KeptPath, KeptReason, PreTurnFileState,
    RestoreAnyway, RestoreChange, RestoreChangeKind, RestoreChoice, StoredUndo,
    WorkspaceCheckpointStore, WorkspaceCheckpointSummary, reason_in_words,
};
pub use command_isolation::CommandIsolationPrefs;
pub use command_line::command_words;
pub use compact::{
    COMPACTION_MESSAGE_NAME, COMPACTION_PROVIDER_ID, ContextBudgetPlan, ContextCompactionOptions,
    ContextCompactionReport, DEFAULT_MODEL_COMPACTION_INPUT_CHARS, MicroCompactionOutcome,
    build_deterministic_summary, build_model_compaction_prompt,
    build_model_compaction_prompt_bounded, estimate_messages_tokens,
    estimate_prompt_overhead_tokens, estimate_text_tokens, micro_compact_request_messages,
};
pub use context_cache::{ContextSegment, ContextSegmentTier, LiliaContextPrefixOrder};
pub use conversation_bridge::{
    ConversationAccessState, ConversationReadOnlyReason, DEFAULT_CONVERSATION_TITLE,
    LiliaConversationBridge, PreparedConversationTurn, is_default_conversation_title, new_turn_id,
};
pub use conversation_changes::{
    ChangeKind, ChangeScope, ConversationChange, ConversationChanges, LineAnchor,
};
pub use conversation_workspace::{
    ConversationWorkspaces, MergeFile, MergeOverview, PreparedWorkspace, WorkspaceRef,
    WorktreeRemoval, directory_size,
};
pub use directory_settings::{DirectorySettings, changed_hook};
pub use domain_views::{DomainItemSummary, DomainSummary, read_domain_summary};
pub use dropped_answers::{DroppedAnswers, DroppedFilesRestore};
pub use editor_context::{EditorContext, EditorFile, EditorSelection, is_private_file};
pub use engine::{
    ConversationDurableStream, ConversationLiveStream, ConversationModelOverridesState,
    ConversationModelSettingsRegistry, ConversationSessionTracker, ConversationStreamHandle,
    DEFAULT_MAX_WORKSPACE_READ_BYTES, DEFAULT_TURN_TIMEOUT_SECS, LiliaAgentEngine,
    LiliaAgentEngineConfig, LiliaProviderConfig, LiveTerminalChunk, ReasoningEffort,
    SessionStreamHandle, StepContextAnchor, TerminalStreamSubscription,
};
pub use home_editor::LiliaHomeEditor;
pub use home_reader::{LiliaHomeReader, LiliaHomeStatus, ReportedConversation};
pub use lilia_contracts::{
    BrowserControl, BrowserHostDecision, BrowserHostRequest, BrowserHostRequestKind,
    BrowserOperation, BrowserPage, BrowserRequest, BrowserScope, BrowserState,
    BrowserTabRestoration, BrowserTarget, ConversationId, DEFAULT_WORKSPACE_PROJECT_ID,
    DEFAULT_WORKSPACE_PROJECT_NAME, ProductConversation, ProductWorkflowRunStatus, Project,
    ProjectId, default_workspace_project_id, is_default_workspace_project_id,
    is_opaque_browser_resource_ref,
};
pub use lilia_plugin_browser::{
    BrowserArtifactStore, BrowserBackend, BrowserBackendOutcome, BrowserConsoleLogEntry,
    BrowserError, BrowserHostDecisionReceipt, BrowserMouseButton, BrowserNetworkLogEntry,
    BrowserPointerEventKind, BrowserScreencastFrame, BrowserSessionManager,
    BrowserSurfaceCompositionInput, BrowserSurfaceKeyInput, BrowserSurfacePointerInput,
    BrowserSurfaceWheelInput, CdpBrowserBackend, CdpBrowserConfig, UnavailableBrowserBackend,
    discover_chromium_executable, map_surface_uv_to_viewport, redact_url,
};
pub use lilia_plugin_coding::{
    CodingError, DiffFile, DiffHunk, DiffLine, GitBranchDetail, GitBranchInfo, GitCommitResult,
    GitConflictSide, GitDetailedStatusSnapshot, GitDiffResult, GitLogEntry, GitRemoteBranchInfo,
    GitStashEntry, GitStatusEntry, GitStatusSnapshot, GitTransferResult, GitWorktreeCreated,
    LspCompletionItem, LspDiagnostic, LspFileDiagnostics, LspHoverResult, LspLocation, LspManager,
    LspPosition, LspRange, LspServerConfig, MergePreflight, PullRequest, PullRequestOutcome,
    PullRequestSupport, ShownHunk, SymbolEntry, SymbolKind, WorktreeInfo, WorktreeUnfinished,
    extract_file_outline, file_uri_to_path, git_head_commit, git_moved_on_since, git_show_commit,
    parse_unified_diff,
};
pub use lilia_plugin_creator::{
    ActiveInterface, CreatorPluginRuntime, LoadedPluginSnapshot, PluginContents,
    PluginDeleteReceipt, PluginReloadReceipt, PluginTool, PluginUnloadReceipt,
    PluginValidationReport, ProcessConformanceReport, ProcessHandshakeResult, ReloadOptions,
    RuntimeIntrospection, RuntimeScopeSummary, ScaffoldPluginRequest, ScaffoldPluginResult,
    UserPluginEntrypoint, UserPluginKind, UserPluginManifest, UserPluginSummary,
    UserPluginToolSpec, ValidationOptions,
};
pub use lilia_plugin_extensions::{
    DEFAULT_HOOK_TIMEOUT_MS, ExtensionsError, HookCommandDecision, HookConfigStore,
    HookDecisionKind, HookDryRunResult, HookEngine, HookEvent, HookExecutionOutcome, HookHandler,
    HookMatcherKind, HookPayload, HookRule, HookScope, SKILLS_ACTIVE_CONTEXT_PROVIDER_ID,
    SKILLS_CONTEXT_PROVIDER_ID, SkillDescriptor, SkillDiscoveryReport, SkillParseWarning,
    SkillRegistry, SkillScope, SkillsConfig, SlashSkillInvocation, create_global_skill,
    delete_global_skill,
};
pub use lilia_plugin_mcp::{
    ClaudeImportOptions, ClaudeImportReport, InMemoryCredentialResolver, KeyringCredentialResolver,
    McpConfigScope, McpConfigStore, McpCredentialResolver, McpElicitationRequest, McpError,
    McpManager, McpOAuthConfig, McpOAuthDiscovery, McpOAuthTokenSet, McpPromptDefinition,
    McpResourceDefinition, McpServerConfig, McpServerStatus, McpTransportConfig, TOOL_GET_PROMPT,
    TOOL_LIST_PROMPTS, TOOL_LIST_RESOURCES, TOOL_READ_RESOURCE, check_server_address,
    delete_oauth_tokens, delete_server_auth_token, discover_oauth_metadata, persist_oauth_tokens,
    read_oauth_tokens, read_server_auth_token, run_oauth_pkce_login, scoped_oauth_credential_key,
    sends_sign_in_unencrypted, sign_in, store_oauth_tokens, store_server_auth_token,
};
pub use lilia_plugin_project::{ApprovalChange, ApprovalDescription, Outdated};
pub use lilia_plugin_ptc::{
    PtcCallSpec, PtcExecutionInput, PtcExecutionResult, PtcHookDecision, PtcProgram,
    PtcScriptProgram, PtcStep, PtcToolHook,
};
pub use lilia_plugin_remote::{
    ActivePairingView, AndroidEndpoint, BridgePublicStatus, PROTOCOL_VERSION, PairDeviceInput,
    PairedDeviceRecord, PairedDeviceSummary, PairingTicket, RemoteBridgeHandle, RemoteCapabilities,
    RemoteCommandHandler, RemoteControlManager, RemoteControlStatus, RemoteDispatchEnvelope,
    RemoteError, RemoteErrorEnvelope,
};
pub use lilia_plugin_terminal::{
    AgentProcessManager, IsolationSupport, IsolationUnavailableReason, ProcessInfo,
    isolation_support,
};
pub use lilia_plugin_terminal::{
    DEFAULT_PTY_SCROLLBACK_BYTES, PtyEvent, PtyOutputChunk, PtyOutputSubscription, PtySessionInfo,
    PtySessionManager, ShellPreset, TerminalCancelToken, TerminalError, TerminalExecOutput,
    TerminalExecutionTracker, TerminalStreamChunk, TerminalStreamKind, TerminalStreamListener,
    list_available_shells,
};
pub use lilia_plugin_web::{
    WEB_FETCH_TOOL_NAME, WEB_SEARCH_TOOL_NAME, WebError, WebPluginConfig, WebSearchConfig,
    WebSearchHit, WebSearchProviderKind, delete_search_api_key, load_web_search_config,
    read_search_api_key, save_web_search_config, store_search_api_key,
};
pub use lilia_plugin_workspace::{
    WorkspaceSandbox, WorkspaceSearchContextLine, WorkspaceSearchMatch, WorkspaceSearchOptions,
    WorkspaceSearchResult, WorkspaceSkippedFile, WorkspaceTreeEntry,
};
pub use lilia_product::show_hidden_characters;
pub use lilia_storage::{
    InterfaceChoice, PluginConsent, PluginStart, ProjectCommand, ProjectCommandDetail,
    ProjectCommandForm, ProjectCommandKind, visible,
};
pub use lilia_storage::{
    LegacyImportCounts, LegacyImportPreview, LegacyImportReport, MigrationRunRecord,
};
pub use mcp_directories::WindowWorkspace;
pub use memory_service::{
    ExtractedMemoryCandidate, MEMORY_CONTEXT_PROVIDER_ID, MEMORY_SAVE_TOOL_NAME,
    MEMORY_SEARCH_TOOL_NAME, MEMORY_TOOLS_PLUGIN_ID, MemoryService, extract_memories_from_turn,
    memory_tool_descriptors, memory_tools_plugin,
};
pub use message_search::{Excerpt, FoundMessage, FoundMessages, MessageSearch, TextQuery};
pub use mode::{
    CURRENT_PROFILE_SCHEMA_VERSION, LiliaMode, LiliaModeCapabilities, LiliaProfileSpec,
    dedup_context_providers, migrate_context_providers,
};
pub use mutsuki_agent_bundle::{
    LiveModelStreamEvent, ModelStreamSubscription, SessionEventSubscription,
};
pub use mutsuki_agent_contracts::{
    AgentContentPart, AgentEvent, AgentEventEnvelope, AgentMessage, AgentPermissionMode, AgentRole,
    AgentRunResult, AgentRunStatus, AgentSession, ApprovalDenialPolicy, ContextInjectionPlacement,
    DelegationBudget, DelegationScope, InteractionKind, InteractionRequest, InteractionResolution,
    ModelStreamEvent, PermissionDecision, PermissionDecisionKind, PermissionRequest, ResourceRef,
    SubAgentRunStatus, TrajectoryMetrics,
};
pub use mutsuki_runtime_contracts::{
    ResourceAccess, ResourceId, ResourceLifetime, ResourceSealState, ResourceSemantic,
};
pub use permission_mode::{
    LiliaPermissionMode, PermissionModeRegistry, PermissionRule, PermissionRuleAction,
    approval_can_become_rule, extract_command_and_paths_from_args, grant_can_last,
};
pub use plan_mode::{
    PLAN_PROFILE_SUFFIX, PlanModeRegistry, PlanSubmission, PlanSubmissionStep,
    SUBMIT_PLAN_TOOL_NAME, approve_plan_resolution, base_profile_id_for,
    is_mutating_tool_blocked_in_plan_mode, parse_plan_submission, plan_mode_active_reminder,
    plan_mode_approved_reminder, plan_mode_exited_reminder, reject_plan_with_feedback_resolution,
    resolution_approves_plan, submit_plan_tool_descriptor,
};
pub use pricing::{
    ModelLimitSource, ModelPricingSpec, ResolvedModelLimits, effective_context_window,
    estimate_usage_cost_usd, lookup_model_spec, resolve_model_limits,
};
pub use profile_store::{
    DEFAULT_AGENT_LABEL, MAX_DISPLAY_NAME_LEN, NamedCustomProfile, agent_labels,
    custom_profile_path, delete_custom_profile, list_custom_profiles, load_all_profile_specs,
    load_custom_profile, load_profile_spec, profile_override_path, profiles_dir,
    save_custom_profile, save_profile_spec, validate_custom_profile_name,
};
pub use project_commands::ProjectCommandRequest;
pub use project_overview::{
    ConversationUsage, ProjectUsage, ProjectUsageReader, UsageRange, attention_line,
};
pub use prompt_engine::{
    ModelPromptFamily, PromptAssemblyInspection, PromptLayerPreview, ResolvedPromptTarget,
    assemble_static_system_segments, compute_prefix_hash, filter_user_custom_instructions,
    is_legacy_default_system_instruction,
};
pub use provider_config::{
    CREDENTIAL_SERVICE, DetectedEnvProvider, DiscoveredProviderModel, KeychainCredentialBroker,
    LiliaModelLimits, LiliaProviderPreset, LiliaProviderProfile, PROVIDERS_FILE_NAME,
    ProviderConnectionTestResult, builtin_provider_presets, default_credential_key_for_provider,
    delete_provider_profile, delete_provider_secret, detect_env_providers, env_provider_config,
    has_provider_credential, is_local_keyless_endpoint, list_provider_models,
    list_provider_models_with_metadata, load_provider_profiles,
    parse_discovered_models_response_json, parse_models_response_json, profile_to_provider_config,
    providers_file_path, rename_provider_profile, resolve_provider_credential,
    save_provider_profile, set_default_provider_profile, store_provider_secret,
    store_provider_secret_with_rotation, test_provider_connection,
};
pub use remote_bridge::{HarnessRemoteCommandHandler, RemoteBridgeServer};
pub use run_state::{ConversationRunState, ConversationRunStates};
pub use runtime::{
    ConversationRecoveryDiagnostic, HarnessError, LiliaHarnessOptions, LiliaHarnessRuntime,
    LiliaHarnessStatus, LiliaTurnExecutor, UserPluginLoadDiagnostic, ensure_home_schema_supported,
    upgrade_home,
};
pub use session_store::SqliteSessionPersistence;
pub use subagent::{
    CustomAgentDefinition, SUBAGENT_CANCEL_TOOL_NAME, SUBAGENT_LIST_TOOL_NAME, SUBAGENT_PLUGIN_ID,
    SUBAGENT_SPAWN_TOOL_NAME, SUBAGENT_TOOL_PROTOCOL, SessionWorkspaceOverrides,
    SubagentApprovalBroker, SubagentExecutionMode, SubagentExecutionResult,
    SubagentLiveSubscription, SubagentLiveUpdate, SubagentManager, SubagentNode, SubagentRecord,
    SubagentRunOutcome, SubagentSpawnRequest, SubagentTaskSpec, SubagentWorktreeDiff,
    SubagentWorktreeMergeResult, discover_custom_agents, intersect_delegation_policy,
    project_subagent_tree,
};
pub use subagent_approval::{PendingSubagentApproval, SubagentApprovalQueue};
pub use subagent_run::{
    SubagentOverview, SubagentProgress, SubagentStepState, SubagentTranscriptEntry,
};
pub use task_outputs::{
    OutputFile, OutputOrigin, OutputScreenshot, OutputTest, OutputsOf, TaskOutputs,
    TaskOutputsReader,
};
pub use terminal::{
    DEFAULT_TERMINAL_SCROLLBACK_ROWS, LiliaPtyTerminalService, TerminalEmulator,
    TerminalWakeupEvent, TerminalWakeupSink, TerminalWakeupSubscription, clamp_terminal_dimensions,
    parse_ansi_to_grid_snapshot,
};
pub use timeline_projection::{
    TimelineAttachedFile, TimelineDisplayPayload, TimelineRecalledMemory, TimelineRole,
    TimelineStepKind, TimelineTone, project_trajectory_to_timeline_events,
};
pub use todo::{TODO_WRITE_TOOL_NAME, TodoItem, TodoStatus};
pub use trajectory::{LiliaTrajectoryView, pending_approvals_from_events};
pub use turn_summary::{CheckKind, CheckOutcome, TestCount, TurnCheck, TurnSummary};
pub use usage_stats::{
    DEFAULT_USAGE_HEATMAP_WEEKS, GlobalUsageStats, ModelUsageStats, UsageHeatmapDay,
    UsageRangeStats,
};
pub use waiting_approval::{
    ApprovalAnswer, CriteriaOnly, PendingApproval, TaskApproval, describe_tool_input, shown_digest,
};
pub use workflow_runs::{
    AttemptView, AutomationView, PlannedRetry, ProjectAutomations, RunView, StepKind, StepView,
};

#[cfg(test)]
mod tests {
    use mutsuki_agent_contracts::{
        AgentEvent, AgentEventEnvelope, AgentEventMeta, AgentMessage, AgentUsage,
        ContextInjectionPlacement, ContextProvenance,
    };

    use super::*;

    #[test]
    fn modes_compile_valid_mutsuki_profiles_with_distinct_capabilities() {
        for mode in LiliaMode::ALL {
            let spec = LiliaProfileSpec::default_for_mode(mode);
            let profile = spec
                .compile_agent_profile()
                .expect("mode profile compiles cleanly");
            assert_eq!(
                profile.profile_id,
                format!("lilia.profile.{}", mode.as_str())
            );
            assert!(profile.context.cache_policy.enabled);
            assert!(profile.context.cache_policy.deterministic_tool_order);
            assert!(profile.context.cache_policy.anthropic_ephemeral_breakpoints);
            assert_eq!(
                profile.context.cache_policy.cache_key_prefix.as_deref(),
                Some(format!("lilia:{}", mode.as_str()).as_str())
            );
        }

        let minimal = LiliaMode::Minimal.capabilities();
        assert!(!minimal.enable_ptc);
        assert!(!minimal.enable_creator);
        assert!(!minimal.enable_browser);
        assert!(!minimal.enable_mcp);

        let standard = LiliaMode::Standard.capabilities();
        assert!(standard.enable_browser);

        let code = LiliaMode::Code.capabilities();
        assert!(code.enable_coding);
        assert!(code.enable_ptc);
        assert!(code.enable_browser);
        assert!(!code.enable_creator);

        let creator = LiliaMode::Creator.capabilities();
        assert!(creator.enable_ptc);
        assert!(creator.enable_creator);
        assert!(creator.enable_browser);
    }

    #[test]
    fn context_prefix_order_is_monotonic_and_stable_for_caching() {
        let mut order = LiliaContextPrefixOrder::new();
        order.push_segment(ContextSegment::new(
            "turn.cursor",
            ContextSegmentTier::DynamicTurnContext,
            "cursor at line 42",
        ));
        order.push_segment(ContextSegment::new(
            "persona.main",
            ContextSegmentTier::SystemPersona,
            "You are LiliaCode.",
        ));
        order.push_segment(ContextSegment::new(
            "rules.agents",
            ContextSegmentTier::StaticWorkspaceRules,
            "Cargo-first workspace.",
        ));
        order.push_segment(ContextSegment::new(
            "msg.1",
            ContextSegmentTier::SessionTranscript,
            "First message",
        ));
        order.push_segment(ContextSegment::new(
            "msg.2",
            ContextSegmentTier::SessionTranscript,
            "Second message",
        ));
        order.register_tool_id("z_tool");
        order.register_tool_id("a_tool");
        order.register_tool_id("z_tool");

        let ordered = order.ordered_segments();
        let tiers: Vec<ContextSegmentTier> = ordered.iter().map(|s| s.tier).collect();
        assert_eq!(
            tiers,
            vec![
                ContextSegmentTier::SystemPersona,
                ContextSegmentTier::StaticWorkspaceRules,
                ContextSegmentTier::SessionTranscript,
                ContextSegmentTier::SessionTranscript,
                ContextSegmentTier::DynamicTurnContext,
            ]
        );
        assert_eq!(ordered[2].content, "First message");
        assert_eq!(ordered[3].content, "Second message");
        assert_eq!(order.stable_tool_ids(), vec!["a_tool", "z_tool"]);
    }

    #[test]
    fn session_events_reconstruct_model_messages_and_project_trajectory() {
        let mut e1_meta = AgentEventMeta::new("e1", "test");
        e1_meta.timestamp_unix_ms = 1_000;
        let mut e2_meta = AgentEventMeta::new("e2", "test");
        e2_meta.timestamp_unix_ms = 1_100;
        let mut e3_meta = AgentEventMeta::new("e3", "test");
        e3_meta.timestamp_unix_ms = 1_650;

        let events = vec![
            AgentEventEnvelope {
                session_id: "sess-1".into(),
                sequence: 1,
                meta: e1_meta,
                event: AgentEvent::ContextInjected {
                    turn_id: "turn-1".into(),
                    text: "Workspace rule".into(),
                    provenance: ContextProvenance::new(
                        "lilia.context.workspace",
                        "workspace",
                        "AGENTS.md",
                        "1",
                    ),
                    placement: ContextInjectionPlacement::Prefix,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-1".into(),
                sequence: 2,
                meta: e2_meta,
                event: AgentEvent::UserMessage {
                    turn_id: "turn-1".into(),
                    content: "Refactor harness".into(),
                    metadata: None,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-1".into(),
                sequence: 3,
                meta: e3_meta,
                event: AgentEvent::FinalResponse {
                    turn_id: "turn-1".into(),
                    summary: "Plan ready".into(),
                    result: None,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-1".into(),
                sequence: 4,
                meta: AgentEventMeta::new("e4", "test"),
                event: AgentEvent::Usage {
                    turn_id: "turn-1".into(),
                    usage: AgentUsage::with_cache(100, 40, 75, 25),
                },
            },
        ];

        let transcript = vec![AgentMessage::user("Refactor harness")];
        let reconstructed =
            LiliaTrajectoryView::reconstruct_model_messages(&events, "turn-1", &transcript);
        assert_eq!(reconstructed[0].content, "Workspace rule");
        assert_eq!(reconstructed[1].content, "Refactor harness");

        let view = LiliaTrajectoryView::from_events("sess-1", &events);
        assert_eq!(view.total_events, 4);
        assert_eq!(view.last_sequence, Some(4));
        assert_eq!(view.groups.len(), 3);
        assert_eq!(view.groups[0].source_kind, "workspace");
        assert_eq!(view.groups[1].source_kind, "user");
        assert_eq!(view.groups[2].source_kind, "assistant");
        assert_eq!(view.total_tokens(), 140);
        assert_eq!(view.cache_read_tokens(), 75);
        assert_eq!(view.cache_creation_tokens(), 25);
        assert_eq!(view.cache_hit_ratio(), Some(0.75));
        assert_eq!(view.total_duration_ms(), Some(650));

        let empty = LiliaTrajectoryView::empty("sess-empty");
        assert_eq!(empty.total_tokens(), 0);
        assert_eq!(empty.cache_read_tokens(), 0);
        assert_eq!(empty.cache_creation_tokens(), 0);
        assert_eq!(empty.cache_hit_ratio(), None);
        assert_eq!(empty.total_duration_ms(), None);
    }

    #[test]
    fn harness_runtime_opens_isolated_home_and_switches_modes() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut runtime =
            LiliaHarnessRuntime::open_in_dir(temp.path(), LiliaMode::Standard).expect("open");
        let status = runtime.status().expect("status");
        assert_eq!(status.active_mode, LiliaMode::Standard);
        assert_eq!(status.active_scope_count, 1);

        runtime.switch_mode(LiliaMode::Creator).expect("switch");
        let updated = runtime.status().expect("status");
        assert_eq!(updated.active_mode, LiliaMode::Creator);
        assert_eq!(updated.profile_id, "lilia.profile.creator");
    }
}
