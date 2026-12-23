//! Lilia product contracts.
//!
//! This crate owns product-facing IDs, revisioned commands, structured errors, and
//! AgentKit *reference* types (session / profile / artifact ids). It does not own
//! Agent Runtime wire payloads or Host UI types.

mod agent_debug;
mod artifact;
mod assistant;
mod attachment;
mod automation;
mod binding;
mod browser;
mod command;
mod context;
mod conversation;
mod entity;
mod error;
mod execution;
mod frontend_contract;
mod handoff;
mod ids;
mod memory;
mod milestone;
mod project;
mod projection;
mod remote;
mod revision;
mod secret;
mod sidebar;
mod task;
mod terminal;
mod workflow;

pub use agent_debug::{
    AGENT_DEBUG_CONTRACT_JSON, AGENT_DEBUG_PROTOCOL_V2, AgentDebugCaptureResult,
    AgentDebugObservation, AgentDebugRequest, AgentDebugResponse, AgentDebugSnapshotTarget,
    AgentDebugTargetKind, AgentDebugTheme, AgentDebugUiSnapshot,
};
pub use artifact::{
    ArtifactMaterializationStatus, ArtifactRetention, ProductArtifact, ProjectAsset,
    ProjectAssetKind, ProjectAssetProposalStatus,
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
    harness_plan_mode_exited_reminder, harness_subagent_baseline, harness_subagent_role_names,
    harness_subagent_role_prompt, harness_windows_platform_note, plan_mode_preset,
    prompt_optimize_request_instruction, prompt_optimize_requirements,
    prompt_optimize_system_instruction, prompt_router_request_instruction,
    prompt_router_requirements, prompt_router_scenarios, prompt_router_system_instruction,
    tier_for_preset,
};
pub use attachment::{
    ChatAttachment, ChatAttachmentDirectoryMeta, ChatAttachmentKind, ChatContextSearchMatch,
    ChatContextSearchResult,
};
pub use automation::{
    AutomationBeginRunInput, AutomationOperationRequest, AutomationOperationResult,
    AutomationSignalEnvelope, AutomationSwitchCases,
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
    IdempotencyKey, Page, PageRequest, ProductCommandMeta, ProductCommandResult, ProductEvent,
    ProductEventSequence, SortDirection,
};
pub use context::ChatContextUsage;
pub use conversation::{
    ChatConversationReference, ConversationWorkspace, ConversationWorktree, ProductConversation,
    ProductConversationStatus,
};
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
    ArtifactId, AssignmentId, BindingId, ConversationId, MilestoneId, ProjectAssetId, ProjectId,
    TaskId, WorkflowId, WorkflowRunId,
};
pub use memory::{
    MEMORY_TURN_INJECTION_CONTRACT, MemoryScopeDisplay, MemoryTurnInjection, memory_scope_display,
};
pub use milestone::{ProductMilestone, ProductMilestoneStatus};
pub use project::{
    DEFAULT_WORKSPACE_PROJECT_ID, DEFAULT_WORKSPACE_PROJECT_NAME, GitWorkspaceRef,
    ProductProjectArchiveConversationEntry, ProductProjectArchiveInput,
    ProductProjectArchiveOutcome, ProductProjectArchiveTaskEntry, ProductProjectRemovalOutcome,
    ProductProjectReorderEntry, ProductProjectReorderOutcome, Project, ProjectArchiveState,
    ProjectSettings, default_workspace_project_id, is_default_workspace_project_id,
};
pub use projection::{
    ArtifactProjection, PRODUCT_TIMELINE_STORE_ID, PendingProjection, PendingProjectionStatus,
    ProductApprovalDecision, ProjectionEventId, TIMELINE_CONTRACT_JSON, TIMELINE_UI_CACHE_KIND,
    TimelineContract, TimelineDisplayLimits, TimelineDisplayPayload, TimelinePayloadPolicy,
    TimelineProjectionCommand, TimelineProjectionCursor, TimelineProjectionEvent,
    TimelineProjectionPage, TimelineRecalledMemory, TimelineRole, TimelineStepKind, TimelineTone,
    TodoProjection, is_running_timeline_status, is_terminal_timeline_status, is_tool_window_kind,
    normalize_timeline_status, sanitize_timeline_payload, timeline_action_kind_for_event,
    timeline_contract, truncate_timeline_text,
};
pub use remote::{
    REMOTE_CONTROL_CONTRACT_JSON, REMOTE_DISCOVERY_FINGERPRINT_KEY, REMOTE_DISCOVERY_SERVICE_TYPE,
    REMOTE_PAIRING_FINGERPRINT_PARAM,
};
pub use revision::{ExpectedRevision, ProductRevision};
pub use secret::Secret;
pub use sidebar::{
    SIDEBAR_NAVIGATION_EXTENSION_ID, SIDEBAR_NAVIGATION_SCHEMA_VERSION,
    SidebarNavigationContribution, SidebarNavigationContributionError,
    SidebarNavigationContributionSet, SidebarNavigationIcon, SidebarNavigationTarget,
};
pub use task::{
    AGENT_TODO_PROMOTION_REQUIRED, ProductTask, ProductTaskArchiveConversationEntry,
    ProductTaskArchiveInput, ProductTaskArchiveOutcome, ProductTaskMoveInput,
    ProductTaskMoveOutcome, ProductTaskPriority, ProductTaskReorderEntry,
    ProductTaskReorderOutcome, ProductTaskStatus, TaskDependencyGraph, TaskDependencyRule,
};
pub use terminal::{
    TERMINAL_GRID_CONTRACT_JSON, TerminalCellColor, TerminalCursorShape, TerminalGridCell,
    TerminalGridCursor, TerminalGridDelta, TerminalGridPosition, TerminalGridRowDelta,
    TerminalGridSnapshot,
};
pub use workflow::{
    AssignmentStatus, LiliaAgentWorkflow, LiliaReviewTarget, ProductAssignment, ProductWorkflow,
    ProductWorkflowRun, ProductWorkflowRunStatus, ProductWorkflowStatus,
};
