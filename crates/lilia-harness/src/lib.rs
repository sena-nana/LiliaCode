pub mod context_cache;
pub mod domain_views;
pub mod engine;
pub mod mode;
pub mod profile_store;
pub mod provider_config;
pub mod remote_bridge;
pub mod runtime;
pub mod session_store;
pub mod subagent;
pub mod task_bridge;
pub mod trajectory;

pub use context_cache::{ContextSegment, ContextSegmentTier, LiliaContextPrefixOrder};
pub use domain_views::{DomainItemSummary, DomainSummary, read_domain_summary};
pub use engine::{
    DEFAULT_MAX_WORKSPACE_READ_BYTES, LiliaAgentEngine, LiliaAgentEngineConfig,
    LiliaProviderConfig, SessionStreamHandle,
};
pub use lilia_contracts::{
    BrowserControl, BrowserHostDecision, BrowserHostRequest, BrowserHostRequestKind,
    BrowserOperation, BrowserPage, BrowserRequest, BrowserScope, BrowserState,
    BrowserTabRestoration, BrowserTarget, ProductTask, ProductTaskStatus, Project, ProjectId,
    TaskId, is_opaque_browser_resource_ref,
};
pub use lilia_plugin_browser::{
    BrowserArtifactStore, BrowserBackend, BrowserBackendOutcome, BrowserError,
    BrowserHostDecisionReceipt, BrowserSessionManager, UnavailableBrowserBackend, redact_url,
};
pub use lilia_plugin_coding::{
    DiffFile, DiffHunk, DiffLine, GitDiffResult, GitStatusSnapshot, WorktreeInfo,
};
pub use lilia_plugin_creator::{
    PluginReloadReceipt, PluginValidationReport, RuntimeIntrospection, RuntimeScopeSummary,
    ScaffoldPluginRequest, ScaffoldPluginResult, UserPluginManifest, UserPluginSummary,
};
pub use lilia_plugin_ptc::{PtcCallSpec, PtcExecutionResult, PtcProgram, PtcStep};
pub use lilia_plugin_remote::{
    ActivePairingView, AndroidEndpoint, BridgePublicStatus, PROTOCOL_VERSION, PairDeviceInput,
    PairedDeviceRecord, PairedDeviceSummary, PairingTicket, RemoteBridgeHandle, RemoteCapabilities,
    RemoteCommandHandler, RemoteControlManager, RemoteControlStatus, RemoteDispatchEnvelope,
    RemoteError, RemoteErrorEnvelope,
};
pub use mode::{LiliaMode, LiliaModeCapabilities, LiliaProfileSpec};
pub use mutsuki_agent_bundle::{
    LiveModelStreamEvent, ModelStreamSubscription, SessionEventSubscription,
};
pub use mutsuki_agent_contracts::{
    AgentEvent, AgentEventEnvelope, AgentMessage, AgentRole, AgentRunResult, AgentRunStatus,
    AgentSession, DelegationBudget, DelegationScope, ModelStreamEvent, PermissionDecision,
    PermissionDecisionKind, PermissionRequest, SubAgentRunStatus, TrajectoryMetrics,
};
pub use profile_store::{
    load_all_profile_specs, load_profile_spec, profile_override_path, profiles_dir,
    save_profile_spec,
};
pub use provider_config::{
    CREDENTIAL_SERVICE, DetectedEnvProvider, KeychainCredentialBroker, LiliaProviderProfile,
    PROVIDERS_FILE_NAME, ProviderConnectionTestResult, default_credential_key_for_provider,
    delete_provider_profile, delete_provider_secret, detect_env_providers, has_provider_credential,
    is_local_keyless_endpoint, load_provider_profiles, profile_to_provider_config,
    providers_file_path, resolve_provider_credential, save_provider_profile,
    set_default_provider_profile, store_provider_secret, test_provider_connection,
};
pub use remote_bridge::{HarnessRemoteCommandHandler, RemoteBridgeServer};
pub use runtime::{
    HarnessError, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaHarnessStatus, LiliaTurnExecutor,
};
pub use session_store::SqliteSessionPersistence;
pub use subagent::{SubagentNode, intersect_delegation_policy, project_subagent_tree};
pub use task_bridge::LiliaTaskBridge;
pub use trajectory::{LiliaTrajectoryView, pending_approvals_from_events};

#[cfg(test)]
mod tests {
    use mutsuki_agent_contracts::{
        AgentEvent, AgentEventEnvelope, AgentEventMeta, AgentMessage, AgentUsage, ContextProvenance,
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
