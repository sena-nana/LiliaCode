use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use lilia_contracts::{
    AssetKind, MemoryState, MilestoneId, MilestoneNote, ProductMemory, ProductMilestone,
    ProductRevision, ProductTask, ProductTaskStatus, ProjectAsset, ProjectAssetId, TaskId,
};
use lilia_harness::{
    BrowserScope, CheckpointRestoreResult, ConversationChanges, DiscoveredProviderModel,
    ProviderConnectionTestResult, UsageRange,
};
use lilia_product::{
    AssetChange, AssetVersions, MemoryChange, MemoryPairs, MemoryVersions, MilestoneChange,
    TaskChange,
};
use nana_ui::runtime::{ActionId, StableNodeId};
use nana_ui::settings::AppearanceEvent;
use nana_ui::theme::ThemeAppearance;
use nana_ui_platform::WindowId;

use crate::plugin_results::PanelKey;
use crate::store::{
    AwaitedMessage, ChangeView, ConversationRow, DiagramPart, MemoryOrigin, MemoryUse, MessageHits,
    MilestoneField, OutputAct, OutputGroup, OutputsAnswer, OverviewAnswer, ReviewComment,
    SettingsSection, TaskAgents, TaskField, UsageAnswer, WorkbenchTab,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingConfirmAction {
    DeleteProject(String),
    ArchiveAllProjectConversations(String),
    ArchiveRunningConversation(String),
    DeleteConversation(String),
    DeleteTask {
        task_id: String,
        message: String,
    },
    DeleteMilestone {
        /// As the user saw it when asked.
        seen: Box<ProductMilestone>,
        message: String,
    },
    DeleteAsset {
        /// As the user saw it when asked.
        seen: Box<ProjectAsset>,
        message: String,
    },
    /// The key of one that is being written.
    DropNewAsset {
        kind: AssetKind,
        key: String,
    },
    /// A node of a diagram the user edits, with its edges.
    RemoveNode {
        key: String,
        id: String,
        name: String,
        edges: usize,
    },
    ArchiveTask {
        task_id: String,
        message: String,
    },
    GitDiscardFile(String),
    GitRevertHunk {
        path: String,
        hunk_index: usize,
    },
    DeleteWorkspaceFile(String),
    DeleteWorkspaceDir(String),
    DeleteProviderProfile(String),
    DeleteMcpServer {
        name: String,
        scope: String,
    },
    DeleteHookRule {
        id: String,
        scope: String,
    },
    DeleteGlobalSkill(String),
    DeleteMemory {
        /// As the user saw it when asked.
        seen: Box<ProductMemory>,
        message: String,
    },
    /// What the user wrote for a new one is lost.
    DropNewMemory,
    DeleteAutomation {
        id: String,
        is_running: bool,
    },
    EndRun(String),
    DeleteCustomProfile(String),
    DeletePermissionRule(String),
    UninstallPlugin(String),
    RemoteRevokeDevice(String),
    DiscardUnsavedFileAndSelect(String),
    ConfirmCloseWindow(WindowId),
    GitStashPop(Option<usize>),
    MergeSubagentWorktree(String),
    CleanupSubagentWorktree(String),
    DeleteUserPlugin(String),
    EndWorktree {
        conversation_id: String,
        end: WorktreeEnd,
        left: WorktreeLeft,
        /// The other conversations that keep the worktree in use, by title.
        shared_with: Vec<String>,
    },
}

/// What would be left behind or lost with a worktree, or why that cannot be told.
pub type WorktreeLeft = Result<Option<Box<lilia_harness::WorktreeUnfinished>>, String>;

/// Why a worktree is looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorktreeEnd {
    /// The conversation is put away; its worktree stays.
    Archive,
    /// The conversation is deleted together with its worktree.
    Delete,
    /// Only the worktree goes.
    Remove,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParallelChoice {
    Worktree,
    ProjectDirectory,
    Wait,
}

#[derive(Debug)]
pub struct RemovedWorktree {
    /// Every project and conversation that worked in it, by workspace key.
    pub workspaces: Vec<String>,
    /// The unsaved files the user was told about.
    pub told_unsaved: Vec<String>,
    /// The other conversations it was kept for in the end, by title.
    pub kept_for: Vec<String>,
}

#[derive(Debug)]
pub struct MergeDone {
    pub message: String,
    pub pull_request: Option<String>,
    /// How removing the worktree went, if that was asked for.
    pub removal: Option<Result<RemovedWorktree, String>>,
}

#[derive(Debug)]
pub enum PluginMsg {
    /// Runs the ticked ones of the plugins that were found, or none.
    AnswerOffer {
        allowed: bool,
    },
    ShowInterface {
        plugin_id: String,
        shown: bool,
    },
    /// The choice was recorded, or could not be.
    InterfaceChosen(String),
    /// Puts the text of a command into the composer.
    RunCommand {
        plugin_id: String,
        command: String,
    },
    OpenPanel(PanelKey),
    /// The user looked for new plugins.
    Refreshed,
    /// Goes to the step that the result in the panel is from.
    ShowPanelStep,
}

#[derive(Debug)]
pub enum WorkplaceMsg {
    Choose {
        worktree: bool,
    },
    /// The project cannot have worktrees, so the choice is taken back.
    WorktreeUnavailable(String),
    /// Another window changed where this conversation works or what it remembers.
    PlaceChanged(String),
    SetBranch(String),
    PlaceSettled(String),
    Parallel(ParallelChoice),
    ParallelReady(String),
    OpenMerge,
    CloseMerge,
    MergeLoaded {
        conversation_id: String,
        result: Result<Box<lilia_harness::MergeOverview>, String>,
    },
    SetMergeTarget(crate::store::MergeTarget),
    SetMergeRemovesWorktree(bool),
    SetPullRequestTitle(String),
    ConfirmMerge,
    MergeDone {
        conversation_id: String,
        result: Result<MergeDone, String>,
    },
    CommitBeforeMerge,
    DraftConflictPrompt,
    EndWorktree {
        conversation_id: String,
        end: WorktreeEnd,
    },
    WorktreeChecked {
        conversation_id: String,
        end: WorktreeEnd,
        left: WorktreeLeft,
        shared_with: Vec<String>,
    },
    WorktreeRemoved {
        conversation_id: String,
        end: WorktreeEnd,
        /// The files and the branch were kept.
        left_behind: bool,
        removed: RemovedWorktree,
    },
    /// A conversation with a worktree was forked, which leaves out what is not committed.
    Forked {
        title: String,
        uncommitted_files: Vec<String>,
    },
    LoadWorktrees,
    WorktreesLoaded(Vec<crate::store::WorktreeRow>),
}

#[derive(Debug)]
pub struct GitRefreshPayload {
    pub is_repo: bool,
    pub has_commits: bool,
    pub branch: String,
    pub branches: Vec<String>,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    pub conflicts: Vec<crate::store::GitConflictEntryRow>,
    pub branch_details: Vec<crate::store::GitBranchDetailRow>,
    pub remote_branches: Vec<crate::store::GitRemoteBranchRow>,
    pub summary: String,
    pub truncated: bool,
    pub entries: Vec<crate::store::GitStatusEntryRow>,
    pub files: Vec<crate::store::DiffFileRow>,
    pub staged_truncated: bool,
    pub staged_files: Vec<crate::store::DiffFileRow>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationCheckpointInfo {
    pub turn_id: String,
    pub files: Vec<String>,
}

#[derive(Debug)]
pub struct ConversationSelectionPayload {
    pub request_seq: u64,
    pub projects: Vec<lilia_harness::Project>,
    pub conversations: Vec<lilia_harness::ProductConversation>,
    pub project_id: String,
    pub conversation_id: String,
    pub conversation_provider_override: Option<String>,
    pub conversation_model_override: Option<String>,
    pub messages: Vec<lilia_harness::AgentMessage>,
    pub trajectory: Option<lilia_harness::LiliaTrajectoryView>,
    pub last_copied_turn: Option<String>,
    pub subagents: Vec<crate::store::SubagentRow>,
    pub interactions: Vec<lilia_harness::InteractionRequest>,
    pub checkpoints: Vec<ConversationCheckpointInfo>,
}

#[derive(Debug)]
pub struct M10SettingsPayload {
    pub migration_runs: Vec<crate::store::MigrationRunRow>,
    pub custom_profiles: Vec<crate::store::CustomProfileRow>,
}

#[derive(Debug)]
pub struct ProvidersSyncPayload {
    pub rows: Vec<crate::store::ProviderProfileRow>,
    pub env_rows: Vec<crate::store::DetectedEnvProviderRow>,
    pub provider_ready: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchivedConversationUndoItem {
    pub conversation_id: String,
    pub was_pinned: bool,
}

#[derive(Debug)]
pub enum ShellMsg {
    RequestConfirm(PendingConfirmAction),
    ConfirmPendingAction,
    CancelPendingAction,
    ToggleCommandPalette,
    CloseCommandPalette,
    MarkCommandPaletteClosed,
    CommandPaletteSearch(String),
    CommandPaletteSelect(ActionId),
    DispatchAction(ActionId),
    SelectTab(WorkbenchTab),
    OpenActivityDetail {
        tab: WorkbenchTab,
        focus_id: Option<String>,
    },
    ToggleRightPanel(WorkbenchTab),
    CloseRightPanel,
    DockHidden(String),
    DockActivated(String),
    DockLayoutChanged,
    ResetDockLayout,
    ToggleSidebarSearch,
    SelectProject(String),
    SelectConversation(String),
    PickProjectFolder,
    OpenProjectFolder(String),
    FileDialogFailed,
    NewConversationInProject(String),
    TogglePinConversation(String),
    ToggleArchiveConversation(String),
    UndoArchiveConversations {
        toast_id: StableNodeId,
        items: Vec<ArchivedConversationUndoItem>,
    },
    ToggleConversationSortMode,
    SetCloseToTray(bool),
    ToggleCloseToTray,
    /// The user typed in the search field, which has set the text already.
    SidebarSearchTyped,
    ToggleDiffLayout,
    DismissToast,
    DismissToastNode(StableNodeId),
    SetTheme(ThemeAppearance),
    ApplyAppearanceEvent(AppearanceEvent),
    SetMessageTextSize(crate::store::MessageTextSize),
    ToggleSidebar,
    ToggleInspector,
    SetInspectorWidth(u32),
    ApplyLaunchRequest(lilia_platform::launcher::LaunchRequest),
    StartRenameProject(String),
    StartRenameConversation(String),
    CommitRename,
    CommitRenameWithDraft(String),
    CancelRename,
    RemoteToggleHost,
    RemoteToggleKeepAwake,
    RemoteStartPairing,
    RemoteCancelPairing,
    TrayActivated,
    /// This window's turn to close, as part of quitting.
    CloseToQuit,
    ProjectFolderOpened {
        result: Result<String, String>,
        pending_new_conversation_title: Option<String>,
        pending_prompt: Option<String>,
    },
    ConversationSelectionLoaded(Box<ConversationSelectionPayload>),
    ConversationSelectionFailed {
        request_seq: u64,
        message: String,
    },
    ViewportResized {
        width: f32,
        height: f32,
    },
    WindowFocusChanged(bool),
    // --- desktop-chat Wave 2 ShellMsg additions ---
    SetThemePreference(String),
    SystemAppearanceChanged(nana_ui_platform::SystemAppearance),
    TogglePinProject(String),
    ToggleArchiveProject(String),
    MoveConversationToProject {
        conversation_id: String,
        project_id: String,
    },
    ToggleSidebarTag(String),
    ToggleConversationLabel {
        conversation_id: String,
        label: String,
    },
    AddConversationLabel {
        conversation_id: String,
        label: String,
    },
    OpenMessage(AwaitedMessage),
    SidebarMessageSearchCompleted {
        seq: u64,
        hits: MessageHits,
    },
    NotificationActivated {
        tag: Option<String>,
    },
    ApplyPendingCliPrompt(String),
    DismissInterruptedConversationsBanner,
    ResumeInterruptedConversation(String),
    /// Commands of the project may have been added, changed or answered for.
    RefreshProjectCommands,
    AnswerProjectCommands(bool),
    /// A conversation started or stopped working, possibly from the phone or an automation.
    RunStatesChanged,
    /// The light or dark, the text size or the appearance settings of the app were chosen in one of
    /// its windows.
    AppearanceChosen,
    GlobalPendingRefreshed(Vec<crate::store::GlobalPendingInteractionRow>),
    OpenSidebarContextMenu {
        kind: crate::store::SidebarMenuKind,
        target_id: String,
        anchor: Option<(f32, f32)>,
    },
    SetSidebarContextMenuSubview(String),
    CloseSidebarContextMenu,
    MarkSidebarContextMenuClosed,
    OpenWorkspaceSettings(String),
    CloseWorkspaceSettings,
    SetWorkspaceSettingsName(String),
    SetWorkspaceSettingsPermissionMode(String),
    SetWorkspaceSettingsReasoningEffort(String),
    SetWorkspaceSettingsPlanMode(bool),
    SaveWorkspaceSettings,
    OpenProjectDirectory(String),
    CopyProjectPath(String),
    ForkConversation(String),
    CopyConversationId(String),
    ContinueConversationInProject {
        conversation_id: String,
        project_id: String,
    },
    OpenConversationInNewWindow(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubagentApprovalChoice {
    Deny,
    AllowOnce,
    AllowForSession,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestoreFailure {
    /// A file that was to be restored anyway has changed since the preview.
    Outdated,
    Other(String),
}

#[derive(Debug)]
pub struct TurnError {
    pub text: String,
    /// The next answers do not know the message although it is in the conversation.
    pub is_message_refused: bool,
}

impl From<&lilia_harness::HarnessError> for TurnError {
    fn from(error: &lilia_harness::HarnessError) -> Self {
        Self {
            text: error.to_string(),
            is_message_refused: matches!(error, lilia_harness::HarnessError::MessageRefused(_)),
        }
    }
}

/// The composer that files are meant for, whatever is open by the time they were read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerTarget {
    /// Empty for a conversation that does not exist yet.
    pub conversation: String,
    /// Which page of a new conversation of the window, if it is one.
    pub page: usize,
    pub workspace: Option<PathBuf>,
}

#[derive(Debug)]
pub enum ConversationMsg {
    PickComposerAttachments,
    AttachComposerFiles(Vec<PathBuf>),
    PasteClipboardAttachments,
    RemoveComposerAttachment(String),
    /// The user turned to the composer.
    ComposerFocused,
    SkipEditorFile(String),
    SelectMentionFile(String),
    ExecuteSlashCommand(String),
    SubmitPrompt,
    EditQueuedPrompt(String),
    CancelQueuedPrompt(String),
    SteerQueuedPrompt(String),
    StreamReasoningDelta {
        conversation_id: String,
        delta: String,
    },
    StreamTextDelta {
        conversation_id: String,
        delta: String,
    },
    StreamStatusNote {
        conversation_id: String,
        note: String,
    },
    StreamToolCallStarted {
        conversation_id: String,
        call_id: String,
        tool_name: String,
        summary: String,
    },
    StreamToolCallFinished {
        conversation_id: String,
        call_id: String,
        ok: bool,
        detail: String,
    },
    TurnFinished {
        conversation_id: String,
        status_note: Option<String>,
        error: Option<TurnError>,
        cancelled: bool,
        completed_cleanly: bool,
    },
    StopGeneration,
    StopConversationGeneration(String),
    TogglePlanMode,
    CompactActiveSession,
    CompactSessionCompleted {
        conversation_id: String,
        /// `None` if it was stopped.
        result: Result<Option<lilia_harness::ContextCompactionReport>, String>,
    },
    ForkActiveSession,
    TimelineToggleExpand(String),
    TimelineInspect(String),
    TimelineQuote(String),
    TimelineCopy(String),
    TimelineRetry(String),
    TimelineRegenerate(String),
    TimelineFork(String),
    TimelineStartEdit(String),
    CancelEditUserMessage,
    RequestRestoreCodeCheckpoint(String),
    SetCheckpointRewindConversation(bool),
    SetRestoreAnyway {
        path: String,
        anyway: bool,
    },
    ConfirmRestoreCodeCheckpoint {
        turn_id: String,
        rewind_conversation: bool,
    },
    /// What the answers did that are to be replaced.
    DroppedAnswersRead {
        replacement: crate::store::AnswerReplacement,
        /// `None` when the conversation changed.
        dropped: Option<std::sync::Arc<lilia_harness::DroppedAnswers>>,
    },
    ReplaceAnswers {
        restore_files: bool,
    },
    CancelReplaceAnswers,
    DroppedFilesRestored {
        replacement: crate::store::AnswerReplacement,
        /// `None` when the conversation changed.
        restored: Option<lilia_harness::DroppedFilesRestore>,
    },
    CloseCheckpointRestoreDialog,
    MarkCheckpointRestoreDialogClosed,
    CodeCheckpointPreviewLoaded {
        conversation_id: String,
        turn_id: String,
        result: Result<crate::store::CheckpointPreview, String>,
    },
    CodeCheckpointRestored {
        conversation_id: String,
        turn_id: String,
        rewind_conversation: bool,
        result: Result<CheckpointRestoreResult, RestoreFailure>,
    },
    TakeBackUndo {
        undo_id: String,
    },
    UndoTakenBack {
        result: Result<CheckpointRestoreResult, Option<String>>,
    },
    /// In this conversation something was undone or taken back, or that is going on.
    UndosChanged(String),
    ToggleAskUserOption {
        interaction_id: String,
        question_id: String,
        value: String,
        multi_select: bool,
    },
    SetAskUserFreeText {
        key: String,
        value: String,
    },
    SetPlanRevisionFeedback {
        interaction_id: String,
        value: String,
    },
    SubmitAskUser {
        interaction_id: String,
    },
    ApprovePlan {
        interaction_id: String,
    },
    RevisePlan {
        interaction_id: String,
    },
    CancelInteraction {
        interaction_id: String,
    },
    ResolveApproval {
        session_id: String,
        turn_id: String,
        action_id: String,
        version: u64,
        approved: bool,
    },
    /// The answer to a card about a change of a task, bound to what that card showed.
    AnswerTaskApproval {
        session_id: String,
        turn_id: String,
        action_id: String,
        version: u64,
        approved: bool,
        shown: String,
    },
    AllowToolForSession {
        session_id: String,
        turn_id: String,
        action_id: String,
        version: u64,
        tool: String,
    },
    AllowToolDurablyAndApprove {
        session_id: String,
        turn_id: String,
        action_id: String,
        version: u64,
        tool: String,
        pattern: Option<String>,
    },
    AddDurablePermissionRule {
        tool: String,
        pattern: Option<String>,
    },
    RemoveDurablePermissionRule(String),
    ApproveAllPending,
    SessionActivitySynced(Box<crate::store::SessionActivity>),
    SubagentApprovalsSynced(Vec<crate::store::SubagentApprovalRow>),
    DecideSubagentApproval {
        id: u64,
        choice: SubagentApprovalChoice,
    },
    StopAgentProcess(String),
    SetSessionCostLimit(Option<u64>),
    SetConversationPermissionMode(String),
    SetConversationModelOverride {
        provider_id: Option<String>,
        model: Option<String>,
    },
    SetConversationReasoningEffort(String),
    CopyMarkdownCode(String),
    OpenConversationSearch,
    CloseConversationSearch,
    SetConversationSearchQuery(String),
    NextConversationSearchMatch,
    PrevConversationSearchMatch,
    OpenAttachmentPreview {
        path: String,
        title: String,
    },
    InlineImagesDecoded(Vec<(String, u32, u32, Vec<u8>)>),
    AttachmentThumbnailsDecoded(Vec<(String, u32, u32, Vec<u8>)>),
    ActivateMarkdownLink(String),
    OpenMarkdownImage {
        source: String,
        alt: String,
    },
    OpenMarkdownDiagram {
        source: String,
    },
    MarkdownImageLightboxReady {
        title: String,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    CloseMarkdownLightbox,
    MarkMarkdownLightboxClosed,
    UseSkillInComposer(String),
    SkillPromptLoaded {
        skill_name: String,
        prompt: String,
    },
    /// Files and folders the user let go over a window; without a composer if not over that.
    FilesDropped {
        composer: Option<ComposerTarget>,
        dropped: crate::composer::Dropped,
    },
    /// How many of the files held over a window are folders.
    DraggedFoldersCounted {
        paths: Vec<PathBuf>,
        folders: usize,
    },
    FilesAdded {
        conversation: String,
        page: usize,
        added: Box<crate::composer::AddedFiles>,
    },
    CloseRefusedFiles,
    // --- desktop-chat Wave 2 ConversationMsg additions ---
    SetApprovalRejectionReason {
        action_id: String,
        reason: String,
    },
    ResolveApprovalWithReason {
        session_id: String,
        turn_id: String,
        action_id: String,
        version: u64,
        approved: bool,
        reason: Option<String>,
    },
    ToggleLiveToolExpand(String),
    InspectLiveTool {
        tool_name: String,
        summary: String,
        detail: String,
    },
    ExportConversationMarkdown,
    MarkdownExportPrepared {
        markdown: String,
        file_name: String,
    },
    MarkdownExportCompleted {
        result: Result<Option<String>, String>,
    },
    OpenArtifactPreview {
        title: String,
        kind: String,
        source: String,
    },
    OpenArtifactInBrowser {
        kind: String,
        source: String,
    },
    CloseArtifactPreview,
    MarkArtifactPreviewClosed,
    DraftPromptChanged(String),
    GlobalUsageLoaded(Box<crate::store::GlobalUsageOverview>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConversationMutationPolicy {
    ReadOnly,
    RequiresWritableActiveConversation,
    SlashCommand,
}

impl ConversationMsg {
    pub const fn mutation_policy(&self) -> ConversationMutationPolicy {
        match self {
            Self::PickComposerAttachments
            | Self::AttachComposerFiles(_)
            | Self::PasteClipboardAttachments
            | Self::RemoveComposerAttachment(_)
            | Self::SkipEditorFile(_)
            | Self::SelectMentionFile(_)
            | Self::DraftPromptChanged(_)
            | Self::SubmitPrompt
            | Self::EditQueuedPrompt(_)
            | Self::CancelQueuedPrompt(_)
            | Self::SteerQueuedPrompt(_)
            | Self::TogglePlanMode
            | Self::CompactActiveSession
            | Self::TimelineQuote(_)
            | Self::TimelineRetry(_)
            | Self::TimelineRegenerate(_)
            | Self::TimelineStartEdit(_)
            | Self::RequestRestoreCodeCheckpoint(_)
            | Self::TakeBackUndo { .. }
            | Self::SetCheckpointRewindConversation(_)
            | Self::SetRestoreAnyway { .. }
            | Self::ConfirmRestoreCodeCheckpoint { .. }
            | Self::ReplaceAnswers { .. }
            | Self::ToggleAskUserOption { .. }
            | Self::SetAskUserFreeText { .. }
            | Self::SetPlanRevisionFeedback { .. }
            | Self::SubmitAskUser { .. }
            | Self::ApprovePlan { .. }
            | Self::RevisePlan { .. }
            | Self::CancelInteraction { .. }
            | Self::ResolveApproval { .. }
            | Self::ResolveApprovalWithReason { .. }
            | Self::AnswerTaskApproval { .. }
            | Self::AllowToolForSession { .. }
            | Self::AllowToolDurablyAndApprove { .. }
            | Self::ApproveAllPending
            | Self::SetApprovalRejectionReason { .. }
            | Self::UseSkillInComposer(_)
            | Self::SkillPromptLoaded { .. } => {
                ConversationMutationPolicy::RequiresWritableActiveConversation
            }
            Self::ExecuteSlashCommand(_) => ConversationMutationPolicy::SlashCommand,
            Self::StreamReasoningDelta { .. }
            | Self::StreamTextDelta { .. }
            | Self::StreamStatusNote { .. }
            | Self::StreamToolCallStarted { .. }
            | Self::StreamToolCallFinished { .. }
            | Self::TurnFinished { .. }
            | Self::FilesDropped { .. }
            | Self::DraggedFoldersCounted { .. }
            | Self::FilesAdded { .. }
            | Self::CloseRefusedFiles
            | Self::ComposerFocused
            | Self::StopGeneration
            | Self::StopConversationGeneration(_)
            | Self::CompactSessionCompleted { .. }
            | Self::ForkActiveSession
            | Self::TimelineToggleExpand(_)
            | Self::TimelineInspect(_)
            | Self::TimelineCopy(_)
            | Self::TimelineFork(_)
            | Self::CancelEditUserMessage
            | Self::CloseCheckpointRestoreDialog
            | Self::MarkCheckpointRestoreDialogClosed
            | Self::CodeCheckpointPreviewLoaded { .. }
            | Self::CodeCheckpointRestored { .. }
            | Self::UndoTakenBack { .. }
            | Self::UndosChanged(_)
            | Self::DroppedAnswersRead { .. }
            | Self::CancelReplaceAnswers
            | Self::DroppedFilesRestored { .. }
            | Self::AddDurablePermissionRule { .. }
            | Self::RemoveDurablePermissionRule(_)
            | Self::SetConversationPermissionMode(_)
            | Self::SetConversationModelOverride { .. }
            | Self::SetConversationReasoningEffort(_)
            | Self::SessionActivitySynced(_)
            | Self::SubagentApprovalsSynced(_)
            | Self::DecideSubagentApproval { .. }
            | Self::StopAgentProcess(_)
            | Self::SetSessionCostLimit(_)
            | Self::CopyMarkdownCode(_)
            | Self::OpenConversationSearch
            | Self::CloseConversationSearch
            | Self::SetConversationSearchQuery(_)
            | Self::NextConversationSearchMatch
            | Self::PrevConversationSearchMatch
            | Self::OpenAttachmentPreview { .. }
            | Self::InlineImagesDecoded(_)
            | Self::AttachmentThumbnailsDecoded(_)
            | Self::ActivateMarkdownLink(_)
            | Self::OpenMarkdownImage { .. }
            | Self::OpenMarkdownDiagram { .. }
            | Self::MarkdownImageLightboxReady { .. }
            | Self::CloseMarkdownLightbox
            | Self::MarkMarkdownLightboxClosed
            | Self::ToggleLiveToolExpand(_)
            | Self::InspectLiveTool { .. }
            | Self::ExportConversationMarkdown
            | Self::MarkdownExportPrepared { .. }
            | Self::MarkdownExportCompleted { .. }
            | Self::OpenArtifactPreview { .. }
            | Self::OpenArtifactInBrowser { .. }
            | Self::CloseArtifactPreview
            | Self::MarkArtifactPreviewClosed
            | Self::GlobalUsageLoaded(_) => ConversationMutationPolicy::ReadOnly,
        }
    }
}

#[derive(Debug)]
pub enum CodingMsg {
    SelectWorkspaceFile(String),
    RefreshWorkspaceFiles,
    RefreshDiff,
    MarkWorkspaceFileDirty,
    /// One step for the undo of the editor. The selection stays unless `selected` names one.
    EditSelectedFile {
        content: String,
        selected: Option<std::ops::Range<usize>>,
    },
    SaveWorkspaceFile,
    ToggleNewFileForm,
    CreateWorkspaceFile,
    SetDiffViewStaged(bool),
    GitStageFile(String),
    GitUnstageFile(String),
    GitStageHunk {
        path: String,
        hunk_index: usize,
    },
    GitUnstageHunk {
        path: String,
        hunk_index: usize,
    },
    GitCommitChanges,
    SetChangeView(ChangeView),
    OpenTurnChanges {
        turn_id: String,
    },
    RefreshConversationChanges,
    ConversationChangesLoaded {
        conversation_id: String,
        view: ChangeView,
        result: Result<ConversationChanges, String>,
        /// Current line of each comment by id; `None` when the line is gone.
        located: Vec<(String, Option<u32>)>,
    },
    ShowFullChange(String),
    /// Opens the editor for a new comment or a saved one.
    EditReviewComment(ReviewComment),
    CancelReviewComment,
    SaveReviewComment,
    DeleteReviewComment(String),
    SendReviewComments,
    ToggleConversationCommit,
    ToggleCommitFile(String),
    CommitConversationFiles,
    GitStageAll,
    GitUnstageAll,
    GitCheckoutBranch(String),
    ToggleNewBranchForm,
    GitCreateBranch,
    SelectWorkspaceDir(String),
    ToggleNewDirForm,
    CreateWorkspaceDir,
    WorkspaceDirCreated {
        project_id: String,
        rel_path: String,
        result: Result<(), String>,
    },
    StartRenameWorkspacePath(String),
    CancelRenameWorkspacePath,
    CommitRenameWorkspacePath,
    WorkspacePathRenamed {
        project_id: String,
        from_rel: String,
        to_rel: String,
        is_dir: bool,
        result: Result<(), String>,
    },
    WorkspaceDirDeleted {
        project_id: String,
        rel_path: String,
        result: Result<(), String>,
    },
    LoadUntrackedDiffPreview(String),
    UntrackedDiffPreviewLoaded {
        project_id: String,
        rel_path: String,
        lines: Vec<String>,
        is_binary: bool,
        truncated: bool,
    },
    GitCommitCompleted {
        project_id: String,
        message: String,
        toast_tone: &'static str,
        toast_msg: String,
        git: Result<Box<GitRefreshPayload>, String>,
    },
    WorkspaceFileAutoReloaded {
        project_id: String,
        rel_path: String,
        content: String,
        truncated: bool,
        readonly: bool,
        language: String,
        diagnostics: Option<Vec<crate::store::LspDiagnosticRow>>,
    },
    LspDiagnosticsUpdated {
        project_id: String,
        diagnostics: Vec<crate::store::LspDiagnosticRow>,
    },
    SetSubagentsSubtab(&'static str),
    ExportTrajectoryJsonl,
    TrajectoryExportPrepared {
        jsonl: String,
        file_name: String,
    },
    TrajectoryExportCompleted {
        result: Result<Option<String>, String>,
    },
    AbortSubagent(String),
    ToggleSubagentTranscript(String),
    ReloadSubagentTranscript,
    /// Empty if the user would rather leave it.
    AskToContinueSubagent(String),
    ContinueSubagent(String),
    /// It works again, or why it does not.
    SubagentContinued {
        conversation_id: String,
        subagent_id: String,
        result: Result<(), String>,
    },
    SubagentsSynced {
        conversation_id: String,
        rows: Vec<crate::store::SubagentRow>,
    },
    WorkspaceFilesLoaded {
        generation: u64,
        project_id: String,
        files: Vec<crate::store::WorkspaceFileEntryRow>,
    },
    WorkspaceTreeDirsLoaded {
        generation: u64,
        project_id: String,
        dirs: Vec<(String, Vec<crate::store::WorkspaceFileEntryRow>)>,
    },
    WorkspaceTreeFilterLoaded {
        generation: u64,
        project_id: String,
        query: String,
        entries: Vec<crate::store::WorkspaceFileEntryRow>,
        truncated: bool,
    },
    WorkspaceFileLoaded {
        project_id: String,
        rel_path: String,
        content: String,
        truncated: bool,
        readonly: bool,
        language: String,
        diagnostics: Option<Vec<crate::store::LspDiagnosticRow>>,
    },
    WorkspaceFileLoadFailed {
        error: String,
    },
    WorkspaceFileSaved {
        project_id: String,
        rel_path: String,
        /// The text now on disk.
        result: Result<String, String>,
    },
    WorkspaceFileCreated {
        project_id: String,
        rel_path: String,
        result: Result<(), String>,
    },
    WorkspaceFileDeleted {
        project_id: String,
        rel_path: String,
        result: Result<(), String>,
    },
    GitStateRefreshed {
        project_id: String,
        result: Result<Box<GitRefreshPayload>, String>,
    },
    GitActionCompleted {
        project_id: String,
        toast_tone: &'static str,
        toast_msg: String,
        git: Result<Box<GitRefreshPayload>, String>,
    },
    SetFilesSidebarMode(&'static str),
    SearchWorkspaceContent {
        query: String,
        offset: usize,
    },
    SearchWorkspaceContentPage(usize),
    WorkspaceContentSearchLoaded {
        query: String,
        offset: usize,
        hits: Vec<crate::store::WorkspaceSearchHitRow>,
        has_more: bool,
        skipped_files: usize,
        error: Option<String>,
    },
    OpenWorkspaceSearchHit {
        path: String,
        line: u32,
    },
    SetDiffSubtab(&'static str),
    GitFetch,
    GitPull,
    GitPush,
    GitStashPush(Option<String>),
    GitStashPop(Option<usize>),
    GitRefreshStashes,
    GitRefreshLog,
    GitRefreshWorktrees,
    GitWorktreeAdd {
        path: String,
        branch: Option<String>,
    },
    GitStashesLoaded {
        project_id: String,
        result: Result<Vec<crate::store::GitStashEntryRow>, String>,
    },
    GitLogLoaded {
        project_id: String,
        result: Result<Vec<crate::store::GitLogEntryRow>, String>,
    },
    GitWorktreesLoaded {
        project_id: String,
        result: Result<Vec<crate::store::GitWorktreeRow>, String>,
    },
    InspectSubagentWorktreeDiff(String),
    SubagentWorktreeDiffLoaded {
        subagent_id: String,
        result: Result<lilia_harness::SubagentWorktreeDiff, String>,
    },
    CloseSubagentWorktreeDiff,
    MergeSubagentWorktree(String),
    CleanupSubagentWorktree(String),
    SubagentWorktreeActionCompleted {
        subagent_id: String,
        action: &'static str,
        result: Result<String, String>,
    },
    // === Wave 2 desktop-workbench CodingMsg ===
    ActivateWorkspaceTab(String),
    CloseWorkspaceTab(String),
    ConfirmCloseDirtyTab {
        path: String,
        save: bool,
    },
    CancelCloseDirtyTab,
    SaveAllDirtyWorkspaceFiles {
        close_panel_after: bool,
    },
    CancelClosePanelConfirm,
    ConfirmClosePanelDiscard,
    ResolveWorkspaceFileConflict {
        path: String,
        overwrite: bool,
    },
    RevealInFileManager(String),
    ToggleWorkspaceSearchCaseSensitive,
    ToggleWorkspaceSearchUseRegex,
    SetWorkspaceSearchFileGlob(String),
    /// Turns code hints of the shown project on or off.
    SetCodeHints(bool),
    LspGotoDefinition {
        path: String,
        cursor: Option<(u32, u32)>,
    },
    LspHover {
        path: String,
        cursor: Option<(u32, u32)>,
    },
    LspFindReferences {
        path: String,
        cursor: Option<(u32, u32)>,
    },
    LspRefreshDiagnostics(String),
    LspSyncUnsavedBuffer,
    LspRequestCompletion {
        path: String,
        cursor: Option<(u32, u32)>,
    },
    LspCompletionsLoaded {
        project_id: String,
        path: String,
        items: Vec<crate::store::LspCompletionOptionRow>,
    },
    LspDiagnosticsPushed {
        path: String,
        diagnostics: Vec<crate::store::LspDiagnosticRow>,
    },
    /// From a language server. The path of the file is not relative to the project of a window.
    LspDiagnosticsPublished(lilia_harness::LspFileDiagnostics),
    WorkspaceFilesWatchTriggered,
    ExpandFullDiff,
    FullDiffLoaded {
        project_id: String,
        files: Vec<crate::store::DiffFileRow>,
        truncated: bool,
        staged_files: Vec<crate::store::DiffFileRow>,
        staged_truncated: bool,
    },
    InspectGitCommit(String),
    GitCommitInspected {
        project_id: String,
        hash: String,
        content: String,
        truncated: bool,
        error: Option<String>,
    },
    ClearGitCommitPreview,
    LspDefinitionLoaded {
        project_id: String,
        locations: Vec<crate::store::LspLocationRow>,
        error: Option<String>,
    },
    LspHoverLoaded {
        project_id: String,
        location_label: String,
        contents: String,
        error: Option<String>,
    },
    LspReferencesLoaded {
        project_id: String,
        query_label: String,
        locations: Vec<crate::store::LspLocationRow>,
        error: Option<String>,
    },
    ClearLspHover,
    ToggleGitCommitAmend,
    GitGenerateCommitMessage,
    GitCommitMessageGenerated {
        project_id: String,
        result: Result<String, String>,
    },
    GitPushWithUpstream,
    GitResolveConflict {
        path: String,
        ours: bool,
    },
    GitMergeAbort,
    GitRebaseContinue,
    GitDeleteBranch {
        branch: String,
        force: bool,
    },
    GitCheckoutRemoteBranch(String),
    GitStashApply(Option<usize>),
    GitStashDrop(Option<usize>),
    GitStashShow(Option<usize>),
    GitStashPreviewLoaded {
        project_id: String,
        stash_ref: String,
        files: Vec<crate::store::DiffFileRow>,
        truncated: bool,
        error: Option<String>,
    },
    GitStashActionCompleted {
        project_id: String,
        toast_tone: &'static str,
        toast_msg: String,
        git: Result<Box<GitRefreshPayload>, String>,
        stashes: Result<Vec<crate::store::GitStashEntryRow>, String>,
    },
    GitWorktreeActionCompleted {
        project_id: String,
        toast_tone: &'static str,
        toast_msg: String,
        git: Result<Box<GitRefreshPayload>, String>,
        worktrees: Result<Vec<crate::store::GitWorktreeRow>, String>,
        removed: Option<RemovedWorktree>,
    },
    ToggleGitWorktreeForceRemove,
    RequestGitInlineConfirm {
        kind: String,
        target: String,
    },
    CancelGitInlineConfirm,
    ConfirmGitInlineAction,
    RefreshSubagents,
    RequestCloseFilesPanel,
    WorkspaceFileDiskMetaUpdated {
        private: bool,
        project_id: String,
        rel_path: String,
        mtime_nanos: u128,
        content_hash: u64,
        is_image: bool,
        image_width: u32,
        image_height: u32,
        image_rgba: Vec<u8>,
    },
    WorkspaceFileDiskConflictDetected {
        project_id: String,
        rel_path: String,
        disk_content: String,
        disk_mtime_nanos: u128,
        disk_hash: u64,
        from_save: bool,
    },
    OpenWorkspaceFileAt {
        path: String,
        line: u32,
        character: u32,
    },
    ClearLspReferences,
    ToggleDiffCommitExpanded,
    SetFilesTreeFilter(String),
    ToggleFilesExpandedDir(String),
    SetFilesShowAllDiagnostics(bool),
}

/// Where the picture of a browser tab lies in the textures of every window.
#[derive(Clone, Debug)]
pub struct BrowserPicture {
    pub tab_key: String,
    pub slot: String,
    pub size: [u32; 2],
}

#[derive(Debug)]
pub enum TerminalBrowserMsg {
    SetTerminalSubtab(&'static str),
    PtySpawnTab,
    PtySpawnTabWithShell(Option<String>),
    PtyAvailableShellsLoaded(Vec<(String, String)>),
    PtyAutoSpawnIfNeeded,
    PtyPasteClipboard,
    PtyCopySelection(String),
    PtySelectTab(String),
    PtyCloseTab(String),
    PtySendInput {
        session_id: String,
        bytes: Vec<u8>,
    },
    PtySendInterrupt,
    PtyResize {
        session_id: String,
        cols: u16,
        rows: u16,
    },
    PtyWakeup(lilia_harness::TerminalWakeupEvent),
    LiveTerminalChunkReceived {
        call_id: String,
        is_stderr: bool,
        text: String,
        elapsed_ms: u64,
    },
    CancelActiveAgentTerminal,
    BrowserTakeOver(BrowserScope),
    BrowserResumeAgent(BrowserScope),
    BrowserCloseTab(BrowserScope),
    BrowserRejectHostRequest(u64),
    BrowserNewTab,
    BrowserSelectTab(String),
    BrowserHostNavigate,
    BrowserHostBack(BrowserScope),
    BrowserHostForward(BrowserScope),
    BrowserHostReload(BrowserScope),
    BrowserHostScreenshot(BrowserScope),
    BrowserHostClick,
    BrowserHostType,
    BrowserHostScroll(i32, i32),
    BrowserSurfacePointer {
        u: f32,
        v: f32,
        button: lilia_harness::BrowserMouseButton,
        kind: lilia_harness::BrowserPointerEventKind,
        click_count: u8,
    },
    BrowserSurfaceWheel {
        u: f32,
        v: f32,
        delta_x: f32,
        delta_y: f32,
    },
    BrowserSurfaceKey {
        key: String,
        shift: bool,
        ctrl: bool,
        alt: bool,
        meta: bool,
    },
    BrowserSurfaceText(String),
    BrowserSurfaceComposition {
        preedit: String,
        is_end: bool,
    },
    BrowserSurfaceInputFinished {
        scope: BrowserScope,
        result: Result<lilia_harness::BrowserState, String>,
    },
    SetBrowserClickTarget(String),
    SetBrowserTypeTarget(String),
    BrowserHostResult {
        scope: BrowserScope,
        result: Result<lilia_harness::BrowserState, String>,
        toast_on_success: Option<String>,
    },
    BrowserApproveHostRequest(u64),
    BrowserUploadFilesPicked {
        request_id: u64,
        paths: Vec<String>,
    },
    BrowserHostDecisionApplied {
        request_id: u64,
        result: Result<(), String>,
    },
    BrowserSnapshotDecoded {
        tab_key: String,
        artifact_path: String,
        page_version: u64,
        modified_nanos: u128,
        len: u64,
        slot: String,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    /// What a tab shows now, for the other windows that show the tab.
    BrowserPictureChanged(BrowserPicture),
    BrowserSnapshotDecodeFailed {
        tab_key: String,
        artifact_path: String,
        page_version: u64,
    },
    BrowserScreencastFrameDecoded {
        tab_key: String,
        seq: u64,
        slot: String,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    BrowserEvaluateConsole(String),
    BrowserConsoleEvaluated {
        scope: BrowserScope,
        entry: Result<lilia_harness::BrowserConsoleLogEntry, String>,
    },
    OpenBrowserImagePreview,
    CloseBrowserImagePreview,
    MarkBrowserImagePreviewClosed,
    BrowserSetVisibleWindow(bool),
    BrowserVisibleWindowChanged {
        result: Result<bool, String>,
    },
    // === Wave 2 desktop-workbench TerminalBrowserMsg ===
    ToggleRightTerminalDock,
    PtyScrollbackStep(isize),
    PtyScrollbackBottom,
    PtyClearScreen,
    PtyToggleSearch,
    PtySearchQueryChanged(String),
    PtySearchStep(isize),
    PtyOpenDetectedLink(String),
    BrowserToggleAllowLocalhost,
    BrowserSyncViewportSize {
        width: u32,
        height: u32,
    },
    BrowserViewportSynced {
        width: u32,
        height: u32,
        state: Option<lilia_harness::BrowserState>,
    },
    BrowserSetInspectorSubtab(&'static str),
    BrowserClearLogs(BrowserScope),
}

#[derive(Debug)]
pub enum SettingsMsg {
    SelectSettingsSection(SettingsSection),
    OpenEditor(crate::store::SettingsEditor),
    CloseEditor,
    SetCapabilitiesSubtab(&'static str),
    /// By its key.
    ToggleAgent(String),
    ShowAllAgentTools,
    OpenAgentFile(std::path::PathBuf),
    SetAdvancedSubtab(&'static str),
    ToggleProviderAdvanced,
    ApplyProviderPreset(String),
    SetDraftProtocolFamily(String),
    RefreshRuntime,
    ScaffoldPlugin,
    ValidatePlugin(String),
    ReloadPlugin(String),
    AllowPlugin(lilia_harness::PluginStart),
    SaveProviderProfile,
    EditProviderProfile(String),
    TestProviderConnection(Option<String>),
    ProviderConnectionTested {
        label: String,
        result: ProviderConnectionTestResult,
    },
    ImportEnvProvider(String),
    ResetProviderForm,
    FetchProviderModels,
    ProviderModelsLoaded {
        result: Result<Vec<DiscoveredProviderModel>, String>,
    },
    SetDraftMcpTransport(&'static str),
    SaveMcpServer,
    EditMcpServer {
        name: String,
        scope: String,
    },
    CancelEditMcpServer,
    ToggleMcpServer {
        name: String,
        scope: String,
        enabled: bool,
    },
    ReconnectMcpServer {
        name: String,
        scope: String,
    },
    OAuthLoginMcpServer {
        name: String,
        scope: String,
    },
    PreviewSkill {
        name: String,
        source: String,
    },
    CloseSkillPreview,
    CopyRemotePairingUri,
    SetDraftHookEvent(&'static str),
    SaveHookRule,
    EditHookRule {
        id: String,
        scope: String,
    },
    CancelEditHookRule,
    ToggleHookRule {
        id: String,
        scope: String,
        enabled: bool,
    },
    CreateGlobalSkill,
    EditGlobalSkill(String),
    CancelEditGlobalSkill,
    SelectWebSearchProvider(String),
    SetWebSearchMaxResults(String),
    SaveWebSearchConfig,
    ClearWebSearchApiKey,
    WebSearchRead(crate::store::WebSearchSettingsState),
    WebSearchKeyRead {
        provider: String,
        has_key: bool,
    },
    /// Tells what was sent, because the user may go on typing meanwhile.
    WebSearchSaved {
        window: WindowId,
        sent: crate::store::WebSearchForm,
        result: Result<crate::store::WebSearchSettingsState, String>,
    },
    WebSearchKeyCleared {
        provider: String,
        result: Result<crate::store::WebSearchSettingsState, String>,
    },
    SetDraftPluginKind(&'static str),
    SetDraftProfileBaseMode(&'static str),
    SaveCustomProfile,
    EditCustomProfile(String),
    CancelEditCustomProfile,
    ActivateCustomProfile(String),
    DeactivateCustomProfile,
    SetDraftLegacyDbPath(String),
    PickLegacyDbFile,
    LegacyDbPicked(String),
    PreviewLegacyImport,
    ExecuteLegacyImport,
    PluginOperationCompleted {
        toast_tone: &'static str,
        toast_msg: String,
        introspection: Option<lilia_harness::RuntimeIntrospection>,
        error: Option<String>,
    },
    McpRowsLoaded {
        rows: Vec<crate::store::McpServerRow>,
        toast: Option<(&'static str, String)>,
        clear_draft: bool,
    },
    ProvidersSynced {
        payload: Box<ProvidersSyncPayload>,
        toast: Option<(&'static str, String)>,
        reset_form: bool,
        error: Option<String>,
    },
    LegacyImportPreviewReady {
        result: Result<(String, String), String>,
    },
    LegacyImportCompleted {
        result: Result<(String, Box<M10SettingsPayload>), String>,
    },
    M10SettingsLoaded(Box<M10SettingsPayload>),
    PluginScaffoldCompleted {
        toast_msg: String,
        introspection: Option<lilia_harness::RuntimeIntrospection>,
        error: Option<String>,
    },
    /// The remote control was changed. The windows read it themselves, because the answers of two
    /// changes may come in any order.
    RemoteSynced {
        toast: Option<(&'static str, String)>,
        error: Option<String>,
    },
    RemoteToggleRequireHmac,
    OpenLiliaHomeDir,
    AddDraftProviderModel(String),
    ToggleDraftProviderModel(String),
    SetDraftDefaultModel(String),
    OpenProviderCatalog(bool),
    AddPermissionRule,
    RemovePermissionRule(String),
    SetDraftMcpScope(&'static str),
    SetDraftHookScope(&'static str),
    SetDraftSkillScope(&'static str),
    EditSkill {
        name: String,
        source: String,
    },
    UnloadPlugin(String),
    DeletePlugin(String),
    // Wave 2 desktop-settings additions
    EditPermissionRule(String),
    CancelEditPermissionRule,
    TogglePermissionRule {
        id: String,
        enabled: bool,
    },
    SetDraftProfileDefaultPermissionMode(String),
    ToggleDraftProfileContextProvider(String),
    ToggleMcpStderr(String),
    ToggleMcpCatalog(String),
    ImportClaudeDesktopMcp,
    SetMcpElicitationInput {
        key: String,
        value: String,
    },
    SetMcpElicitationField {
        key: String,
        field: String,
        value: String,
    },
    RespondMcpElicitation {
        key: String,
        server_name: String,
        request_id_json: String,
        action: String,
    },
    McpExtrasSynced {
        extras: std::collections::BTreeMap<String, crate::store::McpServerExtra>,
        elicitations: Vec<crate::store::McpElicitationRow>,
    },
    McpElicitationsSynced(Vec<crate::store::McpElicitationRow>),
    McpElicitationResponded {
        key: String,
        server_name: String,
        action: String,
        extras: std::collections::BTreeMap<String, crate::store::McpServerExtra>,
        elicitations: Vec<crate::store::McpElicitationRow>,
        error: Option<String>,
    },
    ClaudeDesktopMcpImported {
        rows: Vec<crate::store::McpServerRow>,
        extras: std::collections::BTreeMap<String, crate::store::McpServerExtra>,
        elicitations: Vec<crate::store::McpElicitationRow>,
        introspection: Option<lilia_harness::RuntimeIntrospection>,
        count: usize,
        diagnostics: Option<String>,
        error: Option<String>,
    },
    ToggleSkillEnabled {
        name: String,
        enabled: bool,
    },
    DeleteSkillInScope {
        name: String,
        source: String,
    },
    SetDraftHookMatcherKind(&'static str),
    TestHookDryRun,
    HookDryRunCompleted {
        ok: bool,
        matched: bool,
        summary: String,
        error: Option<String>,
    },
    ToggleDraftHookTestExecute(bool),
    SetDraftHookKind(&'static str),
    ToggleCommandIsolation(bool),
    ToggleCommandIsolationNetwork(bool),
    SaveCommandIsolationPaths,
    SaveFlowCostLimit,
    ImportClaudeSettingsHooks,
    SaveRemotePcName,
    SaveRemotePort,
    ToggleAutostart(bool),
    CheckForUpdates,
    UpdateCheckCompleted(lilia_platform::UpdateCheckOutcome),
    OpenUpdateReleaseUrl(String),
    RefreshKeyringStatus,
    TogglePromptPreview,
    SystemDiagnosticsSynced {
        autostart_enabled: bool,
        autostart_error: Option<String>,
        keyring_status: lilia_platform::KeyringStatus,
    },
}

#[derive(Debug)]
pub enum OutputsMsg {
    /// Beside the conversation that is shown.
    Open,
    /// In place of the detail of the task.
    OpenInTask(String),
    /// The detail of the task is not shown any more.
    LeftTask(String),
    Refresh,
    Read(Box<OutputsAnswer>),
    ShowWhole(OutputGroup),
    OpenScreenshot {
        location: PathBuf,
        title: String,
    },
    ScreenshotUnreadable,
    Act {
        /// Where the output comes from.
        conversation_id: String,
        act: OutputAct,
    },
    /// The conversation that the user was sent to is shown now.
    Arrived,
}

#[derive(Debug)]
pub enum ProjectPageMsg {
    Open(String),
    Reload,
    Loaded(Box<TasksLoaded>),
    LoadFailed,
    /// Tasks, milestones and principles changed anywhere, each with whether an agent did it.
    Changed(Vec<(String, bool)>),
    Select(String),
    Change {
        task_id: String,
        change: TaskChange,
    },
    RemoveTag {
        task_id: String,
        tag: String,
    },
    AddDependency {
        task_id: String,
        dependency: TaskId,
    },
    RemoveDependency {
        task_id: String,
        dependency: TaskId,
    },
    JoinMilestone {
        task_id: String,
        milestone: MilestoneId,
    },
    LeaveMilestone {
        task_id: String,
        milestone: MilestoneId,
    },
    /// Chooses a design principle for the task or takes it away.
    ChoosePrinciple {
        task_id: String,
        principle: ProjectAssetId,
        chosen: bool,
    },
    Milestone(MilestoneMsg),
    Automation(AutomationMsg),
    Asset(AssetMsg),
    /// The detail of the task came into view.
    Opened(String),
    /// Shows the task in its project.
    OpenTask(String),
    /// Shows the tasks of the project from this status on.
    OpenStatus(ProductTaskStatus),
    RefreshOverview,
    /// Runs of workflows went on, or what starts them was changed.
    RunsChanged,
    OpenRun(String),
    OverviewRead(Box<OverviewAnswer>),
    SetUsageRange(UsageRange),
    UsageRead(Box<UsageAnswer>),
    /// The user turned to the window.
    WindowFocused,
    FailureSeen,
    /// The user left the field or pressed Enter in it.
    Save {
        task_id: String,
        field: TaskField,
    },
    ChangeDone(Box<TaskChangeDone>),
    /// The detail of the task went away, with whatever was typed in it.
    LeaveTask(String),
    /// Tries again what could not be saved.
    SaveEdits(String),
    KeepEdits(String),
    DropEdits(String),
    Archive(String),
    Delete(String),
    OpenNewTask,
    /// Keeps what was typed for the next time.
    HideNewTask,
    CancelNewTask,
    CreateTask {
        start_conversation: bool,
    },
    /// `None` if the creation failed, which was already said.
    TaskCreated {
        task: Option<Box<ProductTask>>,
        from: NewTaskFrom,
    },
    /// Asks first while the task waits for others.
    StartConversation(String),
    /// Starts 实现、审查、测试 for a task.
    StartFlow(String),
    /// Starts what the user wanted although the task waits for others.
    StartAnyway(String),
    FlowStarted {
        task_id: String,
        /// `None` if it was not started, which was already said.
        run_id: Option<String>,
    },
    AgentsRead(Box<TaskAgents>),
    ConversationStarted {
        project_id: String,
        conversation_id: String,
        /// What the task says about the work, to go on from.
        prompt: String,
    },
    TaskFromConversation(String),
    LinkConversation {
        conversation_id: String,
        task_id: String,
    },
    Refused(String),
}

#[derive(Debug)]
pub enum AutomationMsg {
    Reload,
    /// `None` if they could not be read.
    Loaded(Option<AutomationsLoaded>),
    /// Shows the automations, with this one open.
    Select(String),
    OpenNew,
    Edit(String),
    /// Keeps what was typed for the next time.
    HideEditor,
    /// The user changed what the automation in the editor does, or for which project.
    StepsChanged,
    CancelEditor,
    Save,
    /// `saved` is `None` if saving failed, which was already said.
    Saved {
        /// That of the draft that was sent.
        number: u64,
        saved: Option<Box<lilia_harness::AutomationSpec>>,
    },
    SetEnabled {
        id: String,
        enabled: bool,
    },
    Delete(String),
    /// Automations were changed, by whichever window.
    Changed,
    Run(String),
    RunFinished {
        id: String,
        name: String,
        /// `None` if the user deleted the automation meanwhile.
        result: Result<Option<Box<lilia_harness::AutomationRunRecord>>, String>,
    },
    /// Shows a run in the tab.
    ShowRun(String),
    /// Ends a run. Asks first if it has more steps to do.
    Stop(String),
    /// What the user decided about the attempt they saw.
    Decide {
        run: String,
        step: String,
        attempt: u32,
        decision: lilia_product::workflow::RunDecision,
    },
    /// Stores the limit the user entered. `resume` is the attempt that waits because of it.
    SetLimit {
        run: String,
        resume: Option<(String, u32)>,
    },
    RunChanged {
        run: String,
        change: RunChange,
    },
    /// A run ended or waits.
    RunPaused(String),
    /// Says how runs ended, or that they wait.
    Tell(RunNotice),
    /// The user knows how a run ended.
    RunSeen,
    OpenConversation(String),
    TickCompleted {
        runs: Vec<lilia_harness::AutomationRunRecord>,
        error: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub struct RunNotice {
    pub title: &'static str,
    pub body: String,
    pub needs_user: bool,
}

/// What became of something the user decided about a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunChange {
    /// That was already said.
    Refused,
    /// The run may cost something else. Nothing was decided about its step.
    LimitSet,
    /// The run is over.
    Ended,
    /// Somebody has to do the work of the run now.
    GoesOn,
}

#[derive(Debug, Default)]
pub struct AutomationsLoaded {
    pub automations: Vec<lilia_harness::AutomationSpec>,
    pub default_permission: lilia_harness::LiliaPermissionMode,
    /// The agents that cannot work, by name.
    pub agent_problems: std::collections::BTreeMap<String, lilia_harness::AgentProblem>,
    /// The most recent first.
    pub runs: Vec<lilia_harness::RunView>,
    /// The project whose open runs these are.
    pub project: String,
    pub active: Vec<String>,
    /// The conversations of the runs. Those of new runs are not in the sidebar yet.
    pub conversations: Vec<ConversationRow>,
}

#[derive(Debug)]
pub enum MilestoneMsg {
    /// Shows the milestones, with this one open.
    Select(String),
    Change {
        id: String,
        change: MilestoneChange,
    },
    /// Asks first while tasks are unfinished.
    Complete(String),
    CompleteAnyway(String),
    /// Puts the milestone before another of its status or, without one, behind them all.
    Move {
        id: String,
        before: Option<String>,
    },
    /// The user left the field or pressed Enter in it.
    Save {
        id: String,
        field: MilestoneField,
    },
    /// The detail of the milestone went away, with whatever was typed in it.
    Leave(String),
    /// Tries again what could not be saved.
    SaveEdits(String),
    KeepEdits(String),
    DropEdits(String),
    ChangeDone(Box<MilestoneChangeDone>),
    Delete(String),
    OpenNew,
    /// Keeps what was typed for the next time.
    HideNew,
    CancelNew,
    Create,
    /// `None` if the creation failed, which was already said.
    Created(Option<Box<ProductMilestone>>),
    /// Opens a conversation about splitting the milestone into tasks.
    SplitIntoTasks(String),
    /// Opens a conversation about how the milestone is going.
    ExplainProgress(String),
}

#[derive(Debug)]
pub struct MilestoneChangeDone {
    pub id: String,
    pub change: MilestoneChange,
    /// The text of the draft the change was made from.
    pub typed: Option<(MilestoneField, String)>,
    /// The milestone the change was made to.
    pub before: Box<ProductMilestone>,
    pub result: MilestoneChangeResult,
    pub own: OwnChanges,
}

#[derive(Debug)]
pub enum MilestoneChangeResult {
    Saved(Box<ProductMilestone>),
    Deleted,
    /// Somebody else changed the milestone first. This is how it is now.
    Late(Box<ProductMilestone>),
    /// Tasks are unfinished and the user was not asked about them yet.
    Unfinished,
    Refused(String),
}

/// `String`s without a name are the keys of [`crate::store::AssetsStore`].
#[derive(Debug)]
pub enum AssetMsg {
    Open(String),
    /// Goes on with the asset that is being written for the project, or begins one.
    OpenNew(AssetKind),
    /// Asks first if there is something to lose.
    CancelNew(String),
    Close,
    /// Saves what the user sees, as a new version if the text changed.
    Save(String),
    Created {
        key: String,
        /// Or why it was not created.
        result: Result<Box<ProjectAsset>, String>,
    },
    KeepEdits(String),
    /// The user knows what of others their draft leaves out.
    LostSeen(String),
    DropEdits(String),
    /// Asks first.
    Delete(String),
    ChangeDone(Box<AssetChangeDone>),
    OpenHistory(String),
    CloseHistory,
    /// Reads the versions below those that are shown, or again what could not be read.
    ReadVersions,
    VersionsRead {
        id: String,
        /// The version below which was read. `None` if from the newest one on.
        before: Option<u32>,
        read: Option<AssetVersions>,
    },
    /// Writes the content of the chosen version as a new one.
    Restore(String),
    /// Takes a part out of what the user edits. Asks first if edges go with it.
    RemovePart {
        key: String,
        part: DiagramPart,
    },
    /// Whether the code of the project has commits after this one.
    CodeLookedAt {
        commit: String,
        has_newer: bool,
    },
    /// Opens a conversation with the request in the composer, for a new diagram or for this one.
    LetAgentDraw(Option<String>),
}

#[derive(Debug)]
pub struct AssetChangeDone {
    pub id: String,
    pub kind: AssetKind,
    pub change: AssetChange,
    pub result: ChangeResult<ProjectAsset>,
}

#[derive(Clone, Debug)]
pub enum ChangeResult<T> {
    Saved(Box<T>),
    /// By this change or before it.
    Deleted,
    /// Somebody else changed it first. This is how it is now.
    Late(Box<T>),
    Refused(String),
}

#[derive(Debug)]
pub enum MemoryMsg {
    /// Memories changed, wherever that was.
    Changed,
    /// Reads them anew.
    Load,
    /// Those of every state, or `None` if they could not be read.
    Loaded(Option<Vec<ProductMemory>>),
    Open(String),
    /// Goes on with the memory that is being written, or begins one.
    OpenNew,
    /// Asks first if there is something to lose.
    CancelNew,
    Close,
    Save(String),
    /// Or why it was not created.
    Created(Result<Box<ProductMemory>, String>),
    KeepEdits(String),
    DropEdits(String),
    SetState {
        id: String,
        state: MemoryState,
    },
    /// Asks first.
    Delete(String),
    ChangeDone(Box<MemoryChangeDone>),
    OriginRead(Box<MemoryOrigin>),
    OpenHistory(String),
    CloseHistory,
    /// Reads the versions below those that are shown, or again what could not be read.
    ReadVersions,
    VersionsRead {
        id: String,
        /// The version below which was read. `None` if from the newest one on.
        before: Option<u32>,
        read: Option<MemoryVersions>,
    },
    /// Writes the content of the chosen version as a new one.
    Restore(String),
    /// `None` if the comparison was given up.
    PairsFound(Option<MemoryPairs>),
    /// Decides on what may need tidying and has this key.
    Tidy {
        key: String,
        id: String,
        change: MemoryChange,
    },
    OpenMerge([String; 2]),
    /// Which of the two stays.
    KeepOfMerge(usize),
    /// Keeps what the user wrote.
    HideMerge,
    CancelMerge,
    Merge,
    Merged {
        ids: [String; 2],
        /// The one that stays, or why they were not merged.
        result: Result<Box<ProductMemory>, String>,
    },
    UndoMerge,
    MergeUndone(MemoryMergeUndone),
    /// Lists the memories below the answer of this turn, or no longer.
    ToggleUses(String),
    /// Shows what the memory said at that time, or no longer.
    ToggleUsedText(MemoryUse),
    /// Shows it in the settings, or all of them.
    ViewUsed(Option<String>),
    ChangeUsed(MemoryUse, MemoryChange),
    ChangeUsedAgain(MemoryUse),
    UsedChanged {
        place: MemoryUse,
        change: MemoryChange,
        result: ChangeResult<ProductMemory>,
    },
}

#[derive(Debug)]
pub enum MemoryMergeUndone {
    /// `false` if what stays was changed since and still says so.
    Done {
        content_restored: bool,
    },
    /// There is nothing left to undo.
    TooLate,
    Failed,
}

#[derive(Debug)]
pub struct MemoryChangeDone {
    pub id: String,
    pub change: MemoryChange,
    pub result: ChangeResult<ProductMemory>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewTaskFrom {
    Dialog { start_conversation: bool },
    Conversation,
}

/// What of a window changed a task, milestone or principle, as the first and the last revision with nobody else between.
pub type OwnChanges = BTreeMap<String, (ProductRevision, ProductRevision)>;

#[derive(Debug, Default)]
pub struct TasksLoaded {
    pub projects: BTreeSet<String>,
    pub tasks: Vec<ProductTask>,
    pub milestones: Vec<ProductMilestone>,
    pub milestone_notes: Vec<MilestoneNote>,
    pub assets: Vec<ProjectAsset>,
    pub failed_projects: BTreeSet<String>,
    /// Projects whose assets could not be read.
    pub failed_assets: BTreeSet<String>,
    pub unreadable: BTreeMap<String, usize>,
    pub conversation_tasks: BTreeMap<String, String>,
    pub own: OwnChanges,
}

#[derive(Debug)]
pub struct TaskChangeDone {
    pub task_id: String,
    /// `None` if the task already said so.
    pub change: Option<TaskChange>,
    /// The text of the draft the change was made from.
    pub typed: Option<(TaskField, String)>,
    /// The task the change was made to.
    pub before: Box<ProductTask>,
    pub result: TaskChangeResult,
    pub own: OwnChanges,
}

#[derive(Debug)]
pub enum TaskChangeResult {
    Saved(Box<ProductTask>),
    Deleted,
    /// Somebody else changed the task first. This is how it is now.
    Late(Box<ProductTask>),
    Refused(String),
}

#[derive(Debug)]
pub enum DesktopMessage {
    Shell(ShellMsg),
    Conversation(ConversationMsg),
    Coding(CodingMsg),
    Workplace(WorkplaceMsg),
    ProjectPage(ProjectPageMsg),
    Outputs(OutputsMsg),
    Memory(MemoryMsg),
    Plugin(PluginMsg),
    TerminalBrowser(TerminalBrowserMsg),
    Settings(SettingsMsg),
    BackgroundTasksFinished,
    #[cfg(debug_assertions)]
    AgentDebug(crate::agent_debug::DebugRequestEnvelope),
}

impl DesktopMessage {
    /// A copy, if this is news of a service that all windows share. Every window takes it in,
    /// whichever one it was sent from.
    pub(crate) fn for_every_window(&self) -> Option<Self> {
        match self {
            Self::Shell(ShellMsg::RunStatesChanged) => Some(ShellMsg::RunStatesChanged.into()),
            Self::Shell(ShellMsg::AppearanceChosen) => Some(ShellMsg::AppearanceChosen.into()),
            Self::TerminalBrowser(TerminalBrowserMsg::PtyWakeup(event)) => {
                Some(TerminalBrowserMsg::PtyWakeup(event.clone()).into())
            }
            Self::Coding(CodingMsg::LspDiagnosticsPublished(file)) => {
                Some(CodingMsg::LspDiagnosticsPublished(file.clone()).into())
            }
            Self::Coding(CodingMsg::SubagentsSynced {
                conversation_id,
                rows,
            }) => Some(
                CodingMsg::SubagentsSynced {
                    conversation_id: conversation_id.clone(),
                    rows: rows.clone(),
                }
                .into(),
            ),
            Self::Conversation(ConversationMsg::SubagentApprovalsSynced(rows)) => {
                Some(ConversationMsg::SubagentApprovalsSynced(rows.clone()).into())
            }
            Self::Conversation(ConversationMsg::UndosChanged(id)) => {
                Some(ConversationMsg::UndosChanged(id.clone()).into())
            }
            Self::Conversation(ConversationMsg::SessionActivitySynced(activity)) => {
                Some(ConversationMsg::SessionActivitySynced(activity.clone()).into())
            }
            Self::Settings(SettingsMsg::McpElicitationsSynced(rows)) => {
                Some(SettingsMsg::McpElicitationsSynced(rows.clone()).into())
            }
            _ => None,
        }
    }

    /// What another window has to take in once the window it was sent from has closed, because it
    /// changes more than that window.
    pub(crate) fn after_its_window(self) -> Option<Self> {
        matches!(
            self,
            Self::Conversation(
                ConversationMsg::TurnFinished { .. }
                    | ConversationMsg::CompactSessionCompleted { .. }
                    | ConversationMsg::InlineImagesDecoded(_)
                    | ConversationMsg::AttachmentThumbnailsDecoded(_)
            ) | Self::Shell(
                ShellMsg::ApplyPendingCliPrompt(_)
                    | ShellMsg::ApplyLaunchRequest(_)
                    | ShellMsg::NotificationActivated { .. }
                    | ShellMsg::TrayActivated
                    | ShellMsg::ProjectFolderOpened {
                        pending_prompt: Some(_),
                        ..
                    }
            ) | Self::Workplace(WorkplaceMsg::PlaceSettled(_))
                | Self::Settings(
                    SettingsMsg::RemoteSynced { .. }
                        | SettingsMsg::WebSearchSaved { .. }
                        | SettingsMsg::WebSearchKeyCleared { .. }
                )
                | Self::ProjectPage(ProjectPageMsg::Automation(
                    AutomationMsg::Changed
                        | AutomationMsg::Tell(_)
                        | AutomationMsg::TickCompleted { .. }
                ))
                | Self::TerminalBrowser(
                    TerminalBrowserMsg::BrowserScreencastFrameDecoded { .. }
                        | TerminalBrowserMsg::BrowserSnapshotDecoded { .. }
                        | TerminalBrowserMsg::BrowserSnapshotDecodeFailed { .. }
                        | TerminalBrowserMsg::BrowserSurfaceInputFinished { .. }
                )
        )
        .then_some(self)
    }
}

impl From<ShellMsg> for DesktopMessage {
    fn from(msg: ShellMsg) -> Self {
        Self::Shell(msg)
    }
}

impl From<ConversationMsg> for DesktopMessage {
    fn from(msg: ConversationMsg) -> Self {
        Self::Conversation(msg)
    }
}

impl From<WorkplaceMsg> for DesktopMessage {
    fn from(msg: WorkplaceMsg) -> Self {
        Self::Workplace(msg)
    }
}

impl From<PluginMsg> for DesktopMessage {
    fn from(msg: PluginMsg) -> Self {
        Self::Plugin(msg)
    }
}

impl From<ProjectPageMsg> for DesktopMessage {
    fn from(msg: ProjectPageMsg) -> Self {
        Self::ProjectPage(msg)
    }
}

impl From<OutputsMsg> for DesktopMessage {
    fn from(msg: OutputsMsg) -> Self {
        Self::Outputs(msg)
    }
}

impl From<MemoryMsg> for DesktopMessage {
    fn from(msg: MemoryMsg) -> Self {
        Self::Memory(msg)
    }
}

impl From<AutomationMsg> for DesktopMessage {
    fn from(msg: AutomationMsg) -> Self {
        ProjectPageMsg::Automation(msg).into()
    }
}

impl From<AssetMsg> for DesktopMessage {
    fn from(msg: AssetMsg) -> Self {
        ProjectPageMsg::Asset(msg).into()
    }
}

impl From<MilestoneMsg> for DesktopMessage {
    fn from(msg: MilestoneMsg) -> Self {
        ProjectPageMsg::Milestone(msg).into()
    }
}

impl From<CodingMsg> for DesktopMessage {
    fn from(msg: CodingMsg) -> Self {
        Self::Coding(msg)
    }
}

impl From<TerminalBrowserMsg> for DesktopMessage {
    fn from(msg: TerminalBrowserMsg) -> Self {
        Self::TerminalBrowser(msg)
    }
}

impl From<SettingsMsg> for DesktopMessage {
    fn from(msg: SettingsMsg) -> Self {
        Self::Settings(msg)
    }
}
