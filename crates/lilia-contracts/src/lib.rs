//! Lilia product contracts.
//!
//! This crate owns product-facing IDs, revisioned commands, structured errors, and
//! AgentKit *reference* types (session / profile / artifact ids). It does not own
//! Agent Runtime wire payloads or Host UI types.

mod agent_debug;
mod artifact;
mod asset;
mod assistant;
mod attachment;
mod binding;
mod browser;
mod command;
mod context;
mod conversation;
mod date;
mod entity;
mod error;
mod execution;
mod frontend_contract;
mod handoff;
mod ids;
mod memory;
mod milestone;
mod plugin_ui;
mod project;
mod projection;
mod remote;
mod revision;
mod secret;
mod shown_text;
mod sidebar;
mod subagent;
mod task;
mod terminal;
mod workflow;

pub use agent_debug::{
    AGENT_DEBUG_CONTRACT_JSON, AGENT_DEBUG_PROTOCOL_V2, AgentDebugCaptureResult,
    AgentDebugObservation, AgentDebugRequest, AgentDebugResponse, AgentDebugSnapshotTarget,
    AgentDebugTargetKind, AgentDebugTheme, AgentDebugUiSnapshot,
};
pub use artifact::{ArtifactMaterializationStatus, ArtifactRetention, ProductArtifact};
pub use asset::{
    AssetContent, AssetKind, AssetUsage, AssetVersion, DesignPrinciple, Diagram, DiagramEdge,
    DiagramNode, ProjectAsset,
};
pub use assistant::{
    AutoTurnDecisionTierPolicy, ModelSelectionContextThresholds, auto_context_thresholds_for_scale,
    auto_model_for_provider_family_tier, auto_preset_for_context_scale,
    auto_preset_for_workflow_type, auto_reasoning_effort_for_preset,
    auto_reasoning_effort_for_tier, auto_turn_decision_request_instruction,
    auto_turn_decision_system_instruction, auto_turn_decision_tier_policy, builtin_preset_label,
    harness_compaction_request_instruction, harness_compaction_system_instruction,
    harness_core_prompt, harness_minimal_core_prompt, harness_mode_addendum, harness_model_overlay,
    harness_plan_mode_active_reminder, harness_plan_mode_approved_reminder,
    harness_plan_mode_exited_reminder, harness_subagent_baseline, harness_subagent_continuation,
    harness_subagent_lost_result, harness_subagent_not_run, harness_subagent_role_names,
    harness_subagent_role_prompt, harness_subagent_unknown_result, harness_windows_platform_note,
    plan_mode_preset, prompt_optimize_request_instruction, prompt_optimize_requirements,
    prompt_optimize_system_instruction, prompt_router_request_instruction,
    prompt_router_requirements, prompt_router_scenarios, prompt_router_system_instruction,
    tier_for_preset,
};
pub use attachment::{
    ChatAttachment, ChatAttachmentDirectoryMeta, ChatAttachmentKind, ChatContextSearchMatch,
    ChatContextSearchResult,
};
pub use binding::{AgentSessionBinding, AgentSessionRef};
pub use browser::{
    BROWSER_CONTRACT_JSON, BrowserControl, BrowserOperation, BrowserPage, BrowserRequest,
    BrowserScope, BrowserState, BrowserTarget, is_opaque_browser_resource_ref,
};
pub use browser::{
    BrowserHostDecision, BrowserHostRequest, BrowserHostRequestKind, BrowserTabRestoration,
};
pub use command::{
    Actor, IdempotencyKey, Page, PageRequest, ProductCommandMeta, ProductCommandResult,
    ProductEvent, ProductEventSequence, SortDirection, TaskSignal,
};
pub use context::ChatContextUsage;
pub use conversation::{
    ChatConversationReference, ConversationWorkspace, ConversationWorktree, ProductConversation,
};
pub use date::LocalDate;
pub use entity::{ProductEntity, ProductEntityKind};
pub use error::{ConflictKind, ProductError, ProductResult};
pub use execution::ExecutionPermission;
pub use frontend_contract::{PRODUCT_CORE_FRONTEND_CONTRACT_JSON, product_event_name};
pub use handoff::{
    LILIA_CODE_TASK_HANDOFF_PROTOCOL, LILIA_CODE_TASK_HANDOFF_VERSION, LiliaCodeTaskHandoff,
    LiliaCodeTaskHandoffKind, ProductTaskHandoffImport, ProductTaskHandoffRecord,
    PullRequestHandoffContext, TaskHandoffRepository, TaskHandoffSource, WorkflowHandoffContext,
};
pub use ids::{
    ArtifactId, AssignmentId, BindingId, ConversationId, MemoryId, MilestoneId, ProjectAssetId,
    ProjectId, TaskId, WorkflowId, WorkflowRunId,
};
pub use memory::{
    MemoryAuthor, MemoryContent, MemoryFeedback, MemoryScope, MemoryState, MemoryVersion,
    MergedMemory, ProductMemory,
};
pub use milestone::{MilestoneNote, MilestoneNoteTask, ProductMilestone, ProductMilestoneStatus};
pub use plugin_ui::{
    ComposedPrompt, MAX_UI_BYTES, MAX_UI_RESULT_BYTES, PLUGIN_UI_VERSION, PluginUi, ShownBlock,
    ShownCell, ShownResult, UiCard, UiCommand, UiPanel, UiPart, UiProblem, UiProblemReason,
    UiRefusal, UiTone,
};
pub use project::{
    DEFAULT_WORKSPACE_PROJECT_ID, DEFAULT_WORKSPACE_PROJECT_NAME, GitWorkspaceRef,
    ProductProjectReorderEntry, ProductProjectReorderOutcome, Project, ProjectArchiveState,
    ProjectSettings, default_workspace_project_id, is_default_workspace_project_id,
};
pub use projection::{
    ArtifactProjection, MemoryReason, PRODUCT_TIMELINE_STORE_ID, PendingProjection,
    PendingProjectionStatus, ProductApprovalDecision, ProjectionEventId, ProvidedMemory,
    TIMELINE_CONTRACT_JSON, TIMELINE_UI_CACHE_KIND, TimelineAttachedFile, TimelineContract,
    TimelineDisplayLimits, TimelineDisplayPayload, TimelinePayloadPolicy,
    TimelineProjectionCommand, TimelineProjectionCursor, TimelineProjectionEvent,
    TimelineProjectionPage, TimelineRecalledMemory, TimelineRole, TimelineStepKind, TimelineTone,
    TimelineUsedPrinciple, TodoProjection, is_running_timeline_status, is_terminal_timeline_status,
    is_tool_window_kind, normalize_timeline_status, sanitize_timeline_payload,
    timeline_action_kind_for_event, timeline_contract, truncate_timeline_text,
};
pub use remote::{
    REMOTE_CONTROL_CONTRACT_JSON, REMOTE_DISCOVERY_FINGERPRINT_KEY, REMOTE_DISCOVERY_SERVICE_TYPE,
    REMOTE_PAIRING_FINGERPRINT_PARAM,
};
pub use revision::{ExpectedRevision, ProductRevision};
pub use secret::Secret;
pub use shown_text::{HIDDEN, is_unseen_format, visible, visible_lines};
pub use sidebar::{
    SIDEBAR_NAVIGATION_EXTENSION_ID, SIDEBAR_NAVIGATION_SCHEMA_VERSION,
    SidebarNavigationContribution, SidebarNavigationContributionError,
    SidebarNavigationContributionSet, SidebarNavigationIcon, SidebarNavigationTarget,
};
pub use subagent::{BUILTIN_AGENTS, BuiltinAgent, SubagentContinueRefusal, SubagentEndCause};
pub use task::{CompletionCriterion, ProductTask, ProductTaskPriority, ProductTaskStatus};
pub use terminal::{
    TERMINAL_GRID_CONTRACT_JSON, TerminalCellColor, TerminalCursorShape, TerminalGridCell,
    TerminalGridCursor, TerminalGridDelta, TerminalGridPosition, TerminalGridRowDelta,
    TerminalGridSnapshot,
};
pub use workflow::{
    AgentStep, AssignmentStatus, ConditionOutcome, ConditionStep, ConfirmStep, LiliaAgentWorkflow,
    LiliaReviewTarget, ProductAssignment, ProductRole, ProductWorkflow, ProductWorkflowRun,
    ProductWorkflowRunStatus, ProductWorkflowStatus, StepCondition, StepRetry, StepWait, TaskEvent,
    WaitStep, WorkflowAction, WorkflowDefinition, WorkflowStep, WorkflowStepRun,
};
