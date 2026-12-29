mod coding;
mod file_dialog;
mod memories;
mod outputs;
mod persistence;
mod plugins;
mod project_commands;
mod project_page;
mod quit;
mod settings;
mod tasks;
mod terminal_browser;
pub mod tray;
pub(crate) mod turn;
pub(crate) mod workbench;
mod workplace;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use lilia_harness::{
    AgentMessage, ConversationId, EditorContext, HarnessError, LiliaHarnessRuntime, LiliaMode,
    LiliaTrajectoryView, RemoteBridgeServer,
};
use lilia_product::{AssetChange, MemoryChange, MilestoneChange, TaskChange};
use lilia_storage::{HomeWriter, LiliaDataPaths, WriterRole};
use nana_ui::core::FrameworkStrings;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui::runtime::{
    ActionRegistry, AppContext, Breadcrumb, Button, CommandPalette, ConfirmDialog, DesktopShell,
    Dialog, DocumentId, Entity, FrameworkError, ImageViewer, Keymap, KeymapState, MountedView,
    StableNodeId, Toast, ToastAction, ToastDismissed, ToastStack, ToastTone,
};
use nana_ui::settings::AppearanceSettings;
use nana_ui::theme::{CompiledTheme, ThemeAppearance, ThemeDefinition, install_theme_definition};
use nana_ui::{
    ApplicationState, ApplicationWindow, InputClaim, InputProbe, RegionId, RoutedInput,
    RuntimeProgramContext, RuntimeProgramUpdate,
};
use nana_ui_platform::host::WindowCommand;
use nana_ui_platform::{
    FileDragKind, InputPayload, KeyState, PointerPhase, QuitReason, QuitReply, SystemAppearance,
    WindowEvent, WindowId,
};
use thiserror::Error;

use self::project_page::Closing;
use crate::actions::{build_action_keymap, build_action_registry};
use crate::messages::{
    AutomationMsg, CodingMsg, DesktopMessage, PendingConfirmAction, ProjectPageMsg, SettingsMsg,
    ShellMsg, TerminalBrowserMsg, WorkplaceMsg, WorktreeEnd,
};
use crate::plugin_results::PluginLayouts;
use crate::store::{
    BrowserStoreStoreFields, ComposerAttachmentRow, ComposerStoreStoreFields,
    ConversationStoreStoreFields, DiagramPart, LiveStreamStoreStoreFields, NEW_MEMORY,
    QueuedPromptItem, ShellStoreStoreFields, SubagentRow, TerminalStoreStoreFields,
    ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
    WorkspaceLayoutPrefs, active_workspace_id, agent_label, current_unix_ms,
    is_dock_pane_open_untracked, this_asset,
};
use crate::view::{mount_workbench_view_with_handles, place_toast_stack, toast_tone_from_str};

#[cfg(test)]
pub(crate) use terminal_browser::{
    PendingBrowserSurfaceInput, browser_texture_slot_for_tab, decode_browser_png_bytes,
    push_coalesced_browser_surface_input,
};
#[cfg(test)]
pub(crate) use turn::build_ask_user_answers;
pub(crate) use turn::interaction_rows_from_requests;
pub(crate) use workplace::{ignored_files_note, unsaved_files_note};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalResolution {
    pub session_id: String,
    pub turn_id: String,
    pub action_id: String,
    pub version: u64,
    pub approved: bool,
    /// What the answer is bound to, for a card that knows; otherwise what the row shows now.
    pub shown: Option<String>,
}

#[derive(Debug, Error)]
pub enum DesktopError {
    #[error(transparent)]
    Framework(#[from] FrameworkError),
    #[error(transparent)]
    Harness(#[from] HarnessError),
    /// Why a terminal did not start, in words for the user.
    #[error("{0}")]
    TerminalStart(String),
}

struct ResolvedSelection {
    project_id: String,
    conversation_id: String,
    messages: Vec<AgentMessage>,
    trajectory_view: Option<LiliaTrajectoryView>,
    last_copied_turn: Option<String>,
    subagents: Vec<SubagentRow>,
}

#[derive(Clone, Debug)]
pub(super) enum PendingProviderInitAction {
    SyncSubmit {
        window_id: WindowId,
    },
    AsyncSubmit {
        window_id: WindowId,
        override_prompt: Option<String>,
        clear_draft: bool,
    },
    Regenerate {
        window_id: WindowId,
        row_id: String,
    },
    Retry {
        window_id: WindowId,
        row_id: String,
    },
}

/// What the open confirmation of a window asks about.
struct PendingConfirm {
    action: PendingConfirmAction,
    git_target: Option<coding::GitTarget>,
    /// The unsaved files named in it that the action takes away.
    unsaved: std::collections::BTreeSet<String>,
}

pub struct WindowSession {
    pub document: DocumentId,
    pub store: Store<WorkbenchStore>,
    pub registry: ActionRegistry,
    pub keymap: Keymap,
    pub keymap_state: KeymapState,
    pub mounted: MountedView,
    pub breadcrumb: Entity<Breadcrumb>,
    pub shell: Entity<DesktopShell>,
    pub toast_stack: Entity<ToastStack>,
    pub active_toasts: Vec<Entity<Toast>>,
    pub toast_viewport_size: (f32, f32),
    pub confirm_dialog: Entity<ConfirmDialog>,
    pending_confirm: Option<PendingConfirm>,
    /// The pages of new conversations of this window. Files still being read for one belong to the
    /// conversation it became.
    new_pages: Vec<NewPage>,
    pub command_palette: Entity<CommandPalette>,
    pub image_viewer: Entity<ImageViewer>,
    pub markdown_image_viewer: Entity<ImageViewer>,
    pub markdown_diagram_dialog: Entity<Dialog>,
    pub checkpoint_restore_dialog: Entity<Dialog>,
    pub subagent_worktree_diff_dialog: Entity<Dialog>,
    pub artifact_preview_dialog: Entity<Dialog>,
    pub workspace_settings_dialog: Entity<Dialog>,
    pub sidebar_context_menu: Entity<nana_ui::runtime::AnchoredActionMenu>,
    pub targets: crate::target_ids::TargetRegistry,
    pub dispatcher: crate::view::DesktopDispatcher,
    pub program_context: Option<RuntimeProgramContext<DesktopMessage>>,
    pub live_terminal_call_id: String,
    pub layout_resize_dirty: bool,
    pub(super) sidebar_search: workbench::SidebarSearch,
    /// What had the focus when Enter or Space last went down.
    pressed_at: Option<StableNodeId>,
    /// When a key other than these last went down.
    typed_at: Option<Instant>,
}

/// The page of a new conversation.
struct NewPage {
    project: String,
    /// What it became. Empty until then.
    conversation: String,
}

impl WindowSession {
    /// The number of the page of a new conversation of `project`.
    fn new_page(&mut self, project: &str) -> usize {
        let is_shown = |page: &NewPage| page.project == project && page.conversation.is_empty();
        self.new_pages.iter().position(is_shown).unwrap_or_else(|| {
            self.new_pages.push(NewPage {
                project: project.to_owned(),
                conversation: String::new(),
            });
            self.new_pages.len() - 1
        })
    }
}

pub const DEFAULT_WINDOW_WIDTH: f32 = 1280.0;
pub const DEFAULT_WINDOW_HEIGHT: f32 = 800.0;
pub(super) const NEW_CONVERSATION_DRAFT_KEY: &str = "__new__";
const MIN_VALID_WINDOW_EXTENT: f32 = 100.0;
/// The second click of a double click comes within this time.
pub(super) const DOUBLE_CLICK: Duration = Duration::from_millis(500);
pub(super) const STREAM_FLUSH_INTERVAL: Duration = Duration::from_millis(33);
const MAX_PROMPT_HISTORY_ITEMS: usize = 100;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemePreference {
    Light,
    #[default]
    Dark,
    System,
}

impl ThemePreference {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("light") {
            Self::Light
        } else if trimmed.eq_ignore_ascii_case("system") {
            Self::System
        } else {
            Self::Dark
        }
    }

    pub fn resolve(self, sys: Option<SystemAppearance>) -> ThemeAppearance {
        match self {
            Self::Light => ThemeAppearance::Light,
            Self::Dark => ThemeAppearance::Dark,
            Self::System => match sys {
                Some(SystemAppearance::Light) => ThemeAppearance::Light,
                Some(SystemAppearance::Dark) | None => ThemeAppearance::Dark,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PendingStreamChunkKind {
    Reasoning,
    Reply,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PendingStreamChunk {
    pub kind: PendingStreamChunkKind,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub(super) struct PendingStreamDelta {
    pub chunks: Vec<PendingStreamChunk>,
}

impl PendingStreamDelta {
    fn push_chunk(&mut self, kind: PendingStreamChunkKind, delta: &str) {
        if delta.is_empty() {
            return;
        }
        if let Some(last) = self.chunks.last_mut()
            && last.kind == kind
        {
            last.text.push_str(delta);
        } else {
            self.chunks.push(PendingStreamChunk {
                kind,
                text: delta.to_owned(),
            });
        }
    }

    pub(super) fn push_reasoning(&mut self, delta: &str) {
        self.push_chunk(PendingStreamChunkKind::Reasoning, delta);
    }

    pub(super) fn push_reply(&mut self, delta: &str) {
        self.push_chunk(PendingStreamChunkKind::Reply, delta);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct PersistedDraftsState {
    #[serde(default)]
    #[serde(rename = "task_drafts")]
    pub conversation_drafts: HashMap<String, (String, Vec<ComposerAttachmentRow>)>,
    #[serde(default)]
    pub queued_prompts: HashMap<String, Vec<QueuedPromptItem>>,
    #[serde(default)]
    pub review_comments: HashMap<String, Vec<crate::store::ReviewComment>>,
}

/// When the workflows have something to do next.
pub(super) fn next_automation_wakeup(harness: &LiliaHarnessRuntime) -> Option<Instant> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let now = now.map_or(0, |since| since.as_millis() as u64);
    let due = harness.automation_service().next_due_at(now).ok()??;
    Some(Instant::now() + Duration::from_millis(due.saturating_sub(now)))
}

pub(in crate::app) enum PendingToastAction {
    UndoArchiveConversations(Vec<crate::messages::ArchivedConversationUndoItem>),
}

impl PendingToastAction {
    fn label(&self) -> &'static str {
        match self {
            Self::UndoArchiveConversations(_) => "撤销",
        }
    }
}

struct PendingToast {
    tone: String,
    message: String,
    action: Option<PendingToastAction>,
}

#[derive(Default)]
pub(in crate::app) struct Quitting {
    /// What the user agreed to for the main window, which closes only after the others.
    pub(super) agreed: Option<String>,
}

pub(in crate::app) struct WindowUiState {
    /// Windows close one after the other until none is left or the user stops it.
    pub(super) quitting: Option<Quitting>,
    /// What the last quit request came from.
    pub(super) quit_reason: QuitReason,
    /// The end of the session still waits for what was typed.
    pub(super) saves_before_quit: bool,
    pub(super) close_to_tray_toast_shown: bool,
    pub(super) content_zoom: f32,
    pub(super) pending_window_commands: Vec<WindowCommand>,
    pub(super) focused_windows: HashSet<WindowId>,
    pub(super) hidden_windows: HashSet<WindowId>,
    pub(super) theme_preference: ThemePreference,
    pub(super) system_appearance: Option<SystemAppearance>,
    pub(super) appearance: ThemeAppearance,
    pub(super) appearance_settings: AppearanceSettings,
    pub(super) viewport_width_px: f32,
    pub(super) window_size: (f32, f32),
    pub(super) window_scale_factor: f64,
    pending_toasts: VecDeque<PendingToast>,
}

pub(in crate::app) struct ComposerRuntimeState {
    pub(super) expanded_timeline_ids: HashSet<String>,
    pub(super) steer_queued_conversation_ids: HashSet<String>,
    /// Windows whose user just allowed the message next to another conversation.
    pub(super) parallel_accepted: BTreeSet<WindowId>,
    /// Conversations whose queue starts once nothing else works in the project directory.
    pub(super) waiting_for_directory: BTreeMap<String, WindowId>,
    pub(super) next_queued_prompt_seq: AtomicU64,
    pub(super) prompt_history: Vec<String>,
    pub(super) prompt_history_cursor: Option<usize>,
    pub(super) prompt_history_stash: String,
    pub(super) pre_edit_drafts: HashMap<String, (String, Vec<ComposerAttachmentRow>)>,
    /// Queued messages on their way to the agent, with their names.
    pub(super) sent_from_queue: BTreeMap<String, (crate::store::QueuedPromptItem, String)>,
    pub(super) submitted_drafts: BTreeMap<String, SubmittedDraft>,
    pub(super) pending_cli_prompts: VecDeque<String>,
    pub(super) file_drag: Option<HeldFiles>,
    pub(super) interrupted_banner_dismissed: bool,
}

/// How long what was dropped on a window may take to tell whether it is a folder.
const DROP_WAIT: Duration = Duration::from_secs(5);

/// The files the user holds over a window.
pub(in crate::app) struct HeldFiles {
    pub(super) window: WindowId,
    pub(super) paths: Vec<PathBuf>,
    /// How many of them are folders, once a look at the disk has told.
    pub(super) folders: Option<usize>,
    pub(super) over_composer: bool,
}

/// What a message was made of, to put it back in the composer when it fails.
pub(in crate::app) struct SubmittedDraft {
    pub(super) prompt: String,
    pub(super) attachments: Vec<ComposerAttachmentRow>,
    pub(super) editor: Option<EditorContext>,
    pub(super) skipped_editor_files: BTreeSet<String>,
    pub(super) edited: Option<EditedMessage>,
    /// Names the message in the conversation.
    pub(super) turn_id: String,
    /// It was tried to leave it in the conversation after it was stopped.
    pub(super) was_to_be_recorded: bool,
}

/// The message that a submitted one replaces.
pub(in crate::app) struct EditedMessage {
    pub(super) user_turn_index: usize,
    pub(super) draft_before: Option<(String, Vec<ComposerAttachmentRow>)>,
}

pub(in crate::app) struct StreamingAndTimersState {
    pub(super) automation_tick_at: Option<Instant>,
    pub(super) automation_tick_in_flight: Arc<AtomicBool>,
    pub(super) timestamp_refresh_at: Option<Instant>,
    pub(super) pending_stream_deltas: HashMap<String, PendingStreamDelta>,
    pub(super) last_stream_flush: Option<Instant>,
    pub(super) stream_flush_at: Option<Instant>,
    pub(super) draft_persist_at: Option<Instant>,
    pub(super) lsp_sync_at: Option<(WindowId, Instant)>,
    pub(super) browser_poll_at: Option<Instant>,
    pub(super) browser_captures: Arc<std::sync::Mutex<HashSet<String>>>,
}

pub(in crate::app) struct MediaAndBrowserRuntimeState {
    pub(super) host_textures: HashMap<WindowId, nana_ui::HostTextureRegistry>,
    pub(super) gpu_context: Option<nana_ui::GpuContext>,
    pub(super) uploaded_image_slots: HashMap<String, (String, u32, u32)>,
    pub(super) pending_image_decodes: HashSet<String>,
    pub(super) browser_texture_cache: Vec<terminal_browser::CachedBrowserTexture>,
    pub(super) browser_pending_decodes: HashSet<(String, String, u64)>,
    pub(super) browser_surface_in_flight: bool,
    pub(super) browser_surface_pending: VecDeque<(
        lilia_harness::BrowserScope,
        terminal_browser::PendingBrowserSurfaceInput,
    )>,
}

pub struct LiliaDesktopApp {
    harness: Arc<RwLock<LiliaHarnessRuntime>>,
    windows: HashMap<WindowId, WindowSession>,
    /// The edited files last told to the agent, by workspace and path.
    unsaved_tabs: std::collections::BTreeSet<(String, String)>,
    next_window_seq: AtomicU64,
    next_browser_tab_seq: AtomicU64,
    next_selection_req_seq: AtomicU64,
    next_markdown_texture_seq: AtomicU64,
    undoing: turn::UndoingConversations,
    pending_window_initial_selection: HashMap<WindowId, (String, String)>,
    dedicated_conversation_windows: HashMap<String, WindowId>,
    remote_bridge: Arc<std::sync::Mutex<Option<RemoteBridgeServer>>>,
    subagent_approvals: Arc<lilia_harness::SubagentApprovalQueue>,
    process_watches: Arc<turn::session_activity::ProcessWatches>,
    tray: Option<tray::SystemTray>,
    keep_awake_guard: Option<lilia_platform::power::KeepAwakeGuard>,
    persistence: persistence::AppPersistence,
    file_dialogs: file_dialog::PendingFileDialogs,
    tasks: tasks::TaskExecutor,
    attachment_cleanup_handle: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    notify_ipc_server: Option<lilia_platform::notification::NotificationFocusIpcServer>,
    pending_provider_init_actions: Vec<PendingProviderInitAction>,
    pub(in crate::app) ui: WindowUiState,
    pub(in crate::app) composer: ComposerRuntimeState,
    project_page: project_page::ProjectPage,
    plugin_layouts: RefCell<PluginLayouts>,
    /// Kept for what it knows of the logs.
    outputs_reader: Option<lilia_harness::TaskOutputsReader>,
    /// Shows a web address to the user.
    pub(crate) open_address: fn(&str) -> lilia_platform::PlatformResult<()>,
    pub(in crate::app) timers: StreamingAndTimersState,
    workspace_trees: HashMap<WindowId, coding::WorkspaceTreeController>,
    pub(in crate::app) media: MediaAndBrowserRuntimeState,
    #[cfg(debug_assertions)]
    debug_listener_started: bool,
    #[cfg(debug_assertions)]
    pending_frame_probes: Vec<crate::agent_debug::PendingFrameProbe>,
    #[cfg(debug_assertions)]
    debug_errors: Vec<String>,
}

/// The writer `main` acquired before creating any window, until [`LiliaDesktopApp::initialize`]
/// takes it. The framework constructs the application itself, so it cannot be passed directly.
static STARTUP_WRITER: std::sync::Mutex<Option<HomeWriter>> = std::sync::Mutex::new(None);

impl LiliaDesktopApp {
    pub fn set_startup_writer(writer: HomeWriter) {
        *STARTUP_WRITER.lock().unwrap_or_else(|e| e.into_inner()) = Some(writer);
    }

    pub fn from_harness(mut harness: LiliaHarnessRuntime) -> Result<Self, DesktopError> {
        // Drafts and attachments of a conversation that cannot be read right now must stay.
        let existing_conversation_ids = harness
            .product_store()
            .conversation_ids()
            .map_err(HarnessError::from)?;
        let valid_conversation_ids: HashSet<String> =
            existing_conversation_ids.iter().cloned().collect();
        let home = harness.paths().home().to_path_buf();
        let theme_preference = read_theme_preference_from_home(&home);
        let appearance = theme_preference.resolve(None);
        let appearance_settings = read_appearance_settings_from_home(&home);
        let layout_prefs = read_workspace_layout_prefs_from_home(&home);
        let mut persisted_drafts = read_drafts_from_home(&home);
        let (drafts_mutated, removed_draft_paths) =
            prune_orphaned_drafts_state(&valid_conversation_ids, &mut persisted_drafts);
        if drafts_mutated {
            let _ = write_drafts_to_home(&home, &persisted_drafts);
        }
        let cleanup_draft_snapshot = persisted_drafts.clone();
        let cleanup_home = home.clone();
        let initial_att_files: HashSet<std::path::PathBuf> = {
            let att_root = crate::composer::attachments_dir(&cleanup_home);
            if att_root.is_dir() {
                std::fs::read_dir(&att_root)
                    .ok()
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.is_file())
                    .collect()
            } else {
                HashSet::new()
            }
        };
        let max_queue_seq = persisted_drafts
            .queued_prompts
            .values()
            .flatten()
            .filter_map(|item| item.id.strip_prefix("queue-")?.parse::<u64>().ok())
            .max()
            .unwrap_or(0);
        if !layout_prefs.active_mode.is_empty() {
            let saved_mode = match layout_prefs.active_mode.as_str() {
                "standard" => Some(LiliaMode::Standard),
                "code" => Some(LiliaMode::Code),
                "minimal" => Some(LiliaMode::Minimal),
                "creator" => Some(LiliaMode::Creator),
                _ => None,
            };
            if let Some(mode) = saved_mode
                && harness.active_mode() != mode
            {
                let _ = harness.switch_mode(mode);
            }
        }
        let automation_tick_at = next_automation_wakeup(&harness);
        let remote_bridge = if harness
            .remote_status()
            .is_ok_and(|status| status.host_enabled)
        {
            harness.start_lan_remote_bridge().ok()
        } else {
            None
        };
        let subagent_approvals = Arc::new(lilia_harness::SubagentApprovalQueue::default());
        harness.set_subagent_approval_broker(Some(subagent_approvals.clone()));
        harness.browser_set_allow_localhost(layout_prefs.browser_allow_localhost);
        let persistence = persistence::AppPersistence::new(home, layout_prefs, persisted_drafts);
        let harness = Arc::new(RwLock::new(harness));
        let cleanup_harness = Arc::clone(&harness);
        let attachment_cleanup_handle = std::thread::Builder::new()
            .name(String::from("lilia-attachment-cleanup"))
            .spawn(move || {
                let mut unused = attachments_not_in_drafts(
                    &cleanup_home,
                    &cleanup_draft_snapshot,
                    &removed_draft_paths,
                    &initial_att_files,
                );
                for id in existing_conversation_ids {
                    if unused.is_empty() {
                        return;
                    }
                    // Not held for longer: changing the mode waits for it.
                    let messages = {
                        let guard = cleanup_harness
                            .read()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        ConversationId::new(id.as_str())
                            .map_err(HarnessError::from)
                            .and_then(|id| guard.stored_conversation_messages(&id))
                    };
                    match messages {
                        Ok(messages) => unused.retain(|path| {
                            let name = path.file_name().and_then(|name| name.to_str());
                            name.is_some_and(|name| {
                                !messages.iter().any(|message| names_file(message, name))
                            })
                        }),
                        Err(err) => {
                            eprintln!(
                                "warning: unused attachments are kept because conversation \
                                 `{id}` cannot be read: {err}"
                            );
                            return;
                        }
                    }
                }
                for path in unused {
                    let _ = std::fs::remove_file(path);
                }
            })
            .ok();
        Ok(Self {
            harness,
            windows: HashMap::new(),
            next_window_seq: AtomicU64::new(1),
            next_browser_tab_seq: AtomicU64::new(1),
            next_selection_req_seq: AtomicU64::new(1),
            next_markdown_texture_seq: AtomicU64::new(1),
            undoing: Default::default(),
            pending_window_initial_selection: HashMap::new(),
            dedicated_conversation_windows: HashMap::new(),
            unsaved_tabs: Default::default(),
            plugin_layouts: RefCell::default(),
            remote_bridge: Arc::new(std::sync::Mutex::new(remote_bridge)),
            subagent_approvals,
            process_watches: Arc::default(),
            tray: None,
            keep_awake_guard: None,
            persistence,
            file_dialogs: file_dialog::PendingFileDialogs::default(),
            tasks: tasks::TaskExecutor::default(),
            attachment_cleanup_handle: std::sync::Mutex::new(attachment_cleanup_handle),
            notify_ipc_server: None,
            pending_provider_init_actions: Vec::new(),
            ui: WindowUiState {
                quitting: None,
                quit_reason: QuitReason::User,
                saves_before_quit: false,
                close_to_tray_toast_shown: false,
                content_zoom: 1.0,
                pending_window_commands: Vec::new(),
                focused_windows: HashSet::from([WindowId::PRIMARY]),
                hidden_windows: HashSet::new(),
                theme_preference,
                system_appearance: None,
                appearance,
                appearance_settings,
                viewport_width_px: DEFAULT_WINDOW_WIDTH,
                window_size: (DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT),
                window_scale_factor: 1.0,
                pending_toasts: VecDeque::new(),
            },
            project_page: project_page::ProjectPage::default(),
            outputs_reader: None,
            open_address: lilia_platform::launcher::open_external,
            composer: ComposerRuntimeState {
                expanded_timeline_ids: HashSet::new(),
                steer_queued_conversation_ids: HashSet::new(),
                parallel_accepted: BTreeSet::new(),
                waiting_for_directory: BTreeMap::new(),
                next_queued_prompt_seq: AtomicU64::new(max_queue_seq + 1),
                prompt_history: Vec::new(),
                prompt_history_cursor: None,
                prompt_history_stash: String::new(),
                pre_edit_drafts: HashMap::new(),
                sent_from_queue: BTreeMap::new(),
                submitted_drafts: BTreeMap::new(),
                pending_cli_prompts: VecDeque::new(),
                file_drag: None,
                interrupted_banner_dismissed: false,
            },
            timers: StreamingAndTimersState {
                automation_tick_at,
                automation_tick_in_flight: Arc::new(AtomicBool::new(false)),
                timestamp_refresh_at: Some(Instant::now() + Duration::from_secs(30)),
                pending_stream_deltas: HashMap::new(),
                last_stream_flush: None,
                stream_flush_at: None,
                draft_persist_at: None,
                lsp_sync_at: None,
                browser_poll_at: None,
                browser_captures: Arc::default(),
            },
            workspace_trees: HashMap::new(),
            media: MediaAndBrowserRuntimeState {
                host_textures: HashMap::new(),
                gpu_context: None,
                uploaded_image_slots: HashMap::new(),
                pending_image_decodes: HashSet::new(),
                browser_texture_cache: Vec::new(),
                browser_pending_decodes: HashSet::new(),
                browser_surface_in_flight: false,
                browser_surface_pending: VecDeque::new(),
            },
            #[cfg(debug_assertions)]
            debug_listener_started: false,
            #[cfg(debug_assertions)]
            pending_frame_probes: Vec::new(),
            #[cfg(debug_assertions)]
            debug_errors: Vec::new(),
        })
    }

    pub fn appearance(&self) -> ThemeAppearance {
        self.ui.appearance
    }

    pub fn appearance_settings(&self) -> AppearanceSettings {
        self.ui.appearance_settings
    }

    pub(crate) fn theme_definition(&self) -> ThemeDefinition {
        crate::theme::build_lilia_theme_definition(self.ui.appearance, self.ui.appearance_settings)
    }

    pub(crate) fn compiled_theme(&self) -> Arc<CompiledTheme> {
        crate::theme::compile_lilia_theme(self.ui.appearance, self.ui.appearance_settings)
    }

    #[cfg(test)]
    pub(crate) fn undoing(&self) -> turn::UndoingConversations {
        self.undoing.clone()
    }

    #[cfg(test)]
    pub(crate) fn subagent_approval_queue(&self) -> Arc<lilia_harness::SubagentApprovalQueue> {
        Arc::clone(&self.subagent_approvals)
    }

    #[cfg(test)]
    pub(crate) fn wait_for_attachment_cleanup(&self) {
        if let Ok(mut guard) = self.attachment_cleanup_handle.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }

    #[cfg(debug_assertions)]
    pub(crate) fn debug_errors(&self) -> &[String] {
        &self.debug_errors
    }

    #[cfg(debug_assertions)]
    pub(crate) fn push_pending_frame_probe(
        &mut self,
        probe: crate::agent_debug::PendingFrameProbe,
    ) {
        self.pending_frame_probes.push(probe);
    }

    #[cfg(debug_assertions)]
    pub fn complete_pending_frame_probes(&mut self, window_id: WindowId) {
        if self.pending_frame_probes.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut remaining = Vec::new();
        for probe in self.pending_frame_probes.drain(..) {
            if probe.window_id == window_id {
                let duration_ms = now.duration_since(probe.started).as_secs_f64() * 1000.0;
                let _ = probe.responder.send(
                    crate::agent_debug::AgentDebugResponse::ok()
                        .with_duration_ms(duration_ms)
                        .with_observation(probe.observation),
                );
            } else {
                remaining.push(probe);
            }
        }
        self.pending_frame_probes = remaining;
    }

    #[cfg(debug_assertions)]
    fn fail_pending_frame_probes_for_window(&mut self, window_id: WindowId) {
        if self.pending_frame_probes.is_empty() {
            return;
        }
        let mut remaining = Vec::new();
        for probe in self.pending_frame_probes.drain(..) {
            if probe.window_id == window_id {
                let _ = probe
                    .responder
                    .send(crate::agent_debug::AgentDebugResponse::err(
                        "window closed before frame presented",
                    ));
            } else {
                remaining.push(probe);
            }
        }
        self.pending_frame_probes = remaining;
    }

    pub fn harness(&self) -> RwLockReadGuard<'_, LiliaHarnessRuntime> {
        self.harness.read().expect("harness lock poisoned")
    }

    pub(crate) fn harness_read(&self) -> RwLockReadGuard<'_, LiliaHarnessRuntime> {
        self.harness.read().expect("harness lock poisoned")
    }

    pub(super) fn harness_write(&self) -> RwLockWriteGuard<'_, LiliaHarnessRuntime> {
        self.harness.write().expect("harness lock poisoned")
    }

    pub(super) fn harness_arc(&self) -> Arc<RwLock<LiliaHarnessRuntime>> {
        Arc::clone(&self.harness)
    }

    pub(super) fn dispatch_context_for(
        &self,
        window_id: WindowId,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Option<RuntimeProgramContext<DesktopMessage>> {
        context.cloned().or_else(|| {
            self.windows
                .get(&window_id)
                .and_then(|s| s.program_context.clone())
        })
    }

    fn kick_initial_background_sync(
        &mut self,
        window_id: WindowId,
        context: &RuntimeProgramContext<DesktopMessage>,
    ) {
        let Some(session) = self.windows.get(&window_id) else {
            return;
        };
        let store = session.store;
        let workspace_id = active_workspace_id(store);
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        let workspace = self.window_workspace(store).ok();
        let _ = self.sync_workspace_tree_for_project(window_id, Some(context), true);
        self.reload_visible_changes(store);
        let dispatch_ctx = context.clone();
        let harness = self.harness_arc();
        std::thread::spawn(move || {
            if !workspace_id.is_empty()
                && let Ok(pid) = lilia_harness::WorkspaceRef::parse(&workspace_id)
            {
                let git = {
                    let guard = harness.read().expect("harness lock poisoned");
                    coding::compute_git_refresh_payload(&guard, &pid, &Default::default())
                        .map(Box::new)
                };
                dispatch_ctx.dispatch(
                    crate::messages::CodingMsg::GitStateRefreshed {
                        project_id: workspace_id,
                        result: git,
                    }
                    .into(),
                );
            }
            let guard = harness.read().expect("harness lock poisoned");
            match settings::collect_providers_sync_payload(&guard) {
                Ok(providers) => {
                    dispatch_ctx.dispatch(
                        crate::messages::SettingsMsg::ProvidersSynced {
                            payload: Box::new(providers),
                            toast: None,
                            reset_form: false,
                            error: None,
                        }
                        .into(),
                    );
                }
                Err(err) => {
                    dispatch_ctx.dispatch(
                        crate::messages::SettingsMsg::ProvidersSynced {
                            payload: Box::new(crate::messages::ProvidersSyncPayload {
                                rows: Vec::new(),
                                env_rows: Vec::new(),
                                provider_ready: false,
                            }),
                            toast: Some(("error", format!("模型服务初始化失败：{err}"))),
                            reset_form: false,
                            error: Some(err),
                        }
                        .into(),
                    );
                }
            }
            let m10 = settings::collect_m10_settings_payload(&guard);
            dispatch_ctx
                .dispatch(crate::messages::SettingsMsg::M10SettingsLoaded(Box::new(m10)).into());
            if let Ok(stats) = guard.global_usage_stats() {
                let overview = crate::store::GlobalUsageOverview::from_harness(&stats);
                dispatch_ctx.dispatch(
                    crate::messages::ConversationMsg::GlobalUsageLoaded(Box::new(overview)).into(),
                );
            }
            drop(guard);
            if let Some(workspace) = workspace {
                workbench::reconcile_servers(&harness, &workspace, &dispatch_ctx);
            }
            let _ = active_conversation;
        });
    }

    pub fn window_session(&self, window_id: WindowId) -> Option<&WindowSession> {
        self.windows.get(&window_id)
    }

    pub(crate) fn live_session(
        &self,
        window_id: WindowId,
        _cx: &AppContext,
    ) -> Option<&WindowSession> {
        self.windows.get(&window_id)
    }

    pub(crate) fn live_store(
        &self,
        window_id: WindowId,
        cx: &AppContext,
    ) -> Option<Store<WorkbenchStore>> {
        self.live_session(window_id, cx)
            .map(|session| session.store)
    }

    pub(super) fn active_draft_key(&self) -> &str {
        let active_conversation = &self.persistence.layout_prefs().active_conversation_id;
        if active_conversation.is_empty() {
            NEW_CONVERSATION_DRAFT_KEY
        } else {
            active_conversation.as_str()
        }
    }

    pub(super) fn is_editing_active_user_turn(&self) -> bool {
        let active_conversation = &self.persistence.layout_prefs().active_conversation_id;
        !active_conversation.is_empty()
            && self
                .composer
                .pre_edit_drafts
                .contains_key(active_conversation)
    }

    /// Forgets the draft of the page of a new conversation, except what another window shows there.
    pub(super) fn remove_new_conversation_draft(&mut self, window_id: WindowId) {
        let left = self.windows.iter().find_map(|(id, session)| {
            let active = session.store.shell().active_conversation_id();
            if *id == window_id || !active.get_untracked().is_empty() {
                return None;
            }
            let composer = session.store.conversation().composer();
            let prompt = composer.draft_prompt().get_untracked();
            let attachments = composer.composer_attachments().get_untracked();
            (!prompt.is_empty() || !attachments.is_empty()).then_some((prompt, attachments))
        });
        if let Some((prompt, attachments)) = left {
            self.persistence.set_conversation_draft(
                NEW_CONVERSATION_DRAFT_KEY,
                prompt,
                attachments,
            );
        } else {
            self.persistence
                .remove_conversation_draft(NEW_CONVERSATION_DRAFT_KEY);
        }
    }

    pub(super) fn set_active_draft_prompt(
        &mut self,
        window_id: WindowId,
        cx: &AppContext,
        prompt: String,
    ) {
        if let Some(store) = self.live_store(window_id, cx)
            && store
                .conversation()
                .composer()
                .draft_prompt()
                .get_untracked()
                != prompt
        {
            store
                .conversation()
                .composer()
                .draft_prompt()
                .set(prompt.clone());
        }
        if !self.is_editing_active_user_turn() {
            let key = self.active_draft_key().to_owned();
            self.persistence.set_conversation_draft_prompt(&key, prompt);
        }
    }

    pub(super) fn set_active_draft_attachments(
        &mut self,
        window_id: WindowId,
        cx: &AppContext,
        attachments: Vec<ComposerAttachmentRow>,
    ) {
        if let Some(store) = self.live_store(window_id, cx)
            && store
                .conversation()
                .composer()
                .composer_attachments()
                .get_untracked()
                != attachments
        {
            store
                .conversation()
                .composer()
                .composer_attachments()
                .set(attachments.clone());
        }
        if !self.is_editing_active_user_turn() {
            let key = self.active_draft_key().to_owned();
            self.persistence
                .set_conversation_draft_attachments(&key, attachments);
        }
    }

    pub(super) fn clear_active_draft(&mut self, window_id: WindowId, cx: &AppContext) {
        if let Some(store) = self.live_store(window_id, cx) {
            if !store
                .conversation()
                .composer()
                .draft_prompt()
                .get_untracked()
                .is_empty()
            {
                store
                    .conversation()
                    .composer()
                    .draft_prompt()
                    .set(String::new());
            }
            if !store
                .conversation()
                .composer()
                .composer_attachments()
                .get_untracked()
                .is_empty()
            {
                store
                    .conversation()
                    .composer()
                    .composer_attachments()
                    .set(Vec::new());
            }
            if !store
                .conversation()
                .composer()
                .composer_attachment_slots()
                .get_untracked()
                .is_empty()
            {
                store
                    .conversation()
                    .composer()
                    .composer_attachment_slots()
                    .set(std::collections::BTreeMap::new());
            }
        }
        if !self.is_editing_active_user_turn() {
            let key = self.active_draft_key().to_owned();
            if key == NEW_CONVERSATION_DRAFT_KEY {
                self.remove_new_conversation_draft(window_id);
            } else {
                self.persistence.remove_conversation_draft(&key);
            }
        }
    }

    pub fn mount_window(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        document: DocumentId,
    ) -> Result<(), DesktopError> {
        self.mount_window_inner(window_id, cx, document, false)
    }

    fn mount_window_inner(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        document: DocumentId,
        defer_heavy_io: bool,
    ) -> Result<(), DesktopError> {
        install_theme_definition(cx, &self.theme_definition())?;
        cx.set_framework_strings(framework_strings())?;
        let explicit_selection = self.pending_window_initial_selection.remove(&window_id);
        let mut initial_state = self.build_initial_store_for_selection(
            window_id,
            defer_heavy_io,
            explicit_selection
                .as_ref()
                .map(|(p, t)| (p.as_str(), t.as_str())),
        )?;
        let browser_allow_localhost = self.harness_read().browser_is_allow_localhost();
        if window_id == WindowId::PRIMARY && explicit_selection.is_none() {
            self.persistence
                .sync_initial_layout_prefs(&initial_state, browser_allow_localhost);
        }
        let initial_toast = initial_state.shell.toast_visible.then(|| {
            (
                initial_state.shell.toast_tone.clone(),
                initial_state.shell.toast_message.clone(),
            )
        });
        initial_state.shell.window = window_id.0;
        let handles = mount_workbench_view_with_handles(cx, document, initial_state)?;
        let registry = build_action_registry();
        let keymap = build_action_keymap();
        let toast_viewport_size = self.ui.window_size;
        cx.update_component(handles.toast_stack, |stack, _| {
            place_toast_stack(stack, toast_viewport_size);
        })?;
        self.windows.insert(
            window_id,
            WindowSession {
                document,
                store: handles.store,
                registry,
                keymap,
                keymap_state: KeymapState::default(),
                mounted: handles.mounted,
                breadcrumb: handles.breadcrumb,
                shell: handles.shell,
                toast_stack: handles.toast_stack,
                active_toasts: Vec::new(),
                toast_viewport_size,
                confirm_dialog: handles.confirm_dialog,
                pending_confirm: None,
                new_pages: Vec::new(),
                command_palette: handles.command_palette,
                image_viewer: handles.image_viewer,
                markdown_image_viewer: handles.markdown_image_viewer,
                markdown_diagram_dialog: handles.markdown_diagram_dialog,
                checkpoint_restore_dialog: handles.checkpoint_restore_dialog,
                subagent_worktree_diff_dialog: handles.subagent_worktree_diff_dialog,
                artifact_preview_dialog: handles.artifact_preview_dialog,
                workspace_settings_dialog: handles.workspace_settings_dialog,
                sidebar_context_menu: handles.sidebar_context_menu,
                targets: handles.targets,
                dispatcher: handles.dispatcher,
                program_context: None,
                live_terminal_call_id: String::new(),
                layout_resize_dirty: false,
                sidebar_search: Default::default(),
                pressed_at: None,
                typed_at: None,
            },
        );
        self.sync_dock_targets(window_id, cx);
        self.refresh_project_commands(handles.store);
        self.refresh_plugin_interfaces(cx)?;
        if window_id == WindowId::PRIMARY {
            self.offer_new_plugins(window_id, false);
        }
        cx.flush_reactive()?;
        if let Some((tone, message)) = initial_toast {
            self.ui.pending_toasts.push_back(PendingToast {
                tone,
                message,
                action: None,
            });
            self.sync_window_toast(window_id, cx)?;
        }
        Ok(())
    }

    fn toast_action_button_id(cx: &AppContext, toast: Entity<Toast>) -> Option<StableNodeId> {
        let close_id = Toast::close_button(cx, toast);
        let node = cx.world().node(toast.stable_id())?;
        node.children.iter().copied().find(|&child| {
            Some(child) != close_id
                && cx
                    .read(Entity::<Button>::from_stable_id(child), |_| ())
                    .is_ok()
        })
    }

    fn unregister_toast_targets(session: &WindowSession, cx: &AppContext, entity: Entity<Toast>) {
        if let Some(close_id) = Toast::close_button(cx, entity) {
            session
                .targets
                .unregister(crate::target_ids::TOAST_DISMISS, close_id);
        }
        if let Some(action_id) = Self::toast_action_button_id(cx, entity) {
            session
                .targets
                .unregister(crate::target_ids::TOAST_ACTION, action_id);
        }
    }

    fn refresh_toast_targets(session: &WindowSession, cx: &AppContext) {
        if let Some(next_close) = session
            .active_toasts
            .last()
            .and_then(|item| Toast::close_button(cx, *item))
        {
            session
                .targets
                .register(crate::target_ids::TOAST_DISMISS, next_close);
        }
        if let Some(next_action) = session
            .active_toasts
            .iter()
            .rev()
            .find(|item| cx.read(**item, |t| t.action.is_some()).unwrap_or(false))
            .and_then(|item| Self::toast_action_button_id(cx, *item))
        {
            session
                .targets
                .register(crate::target_ids::TOAST_ACTION, next_action);
        }
    }

    pub(crate) fn sync_window_toast(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get_mut(&window_id) else {
            return Ok(());
        };
        if session.toast_viewport_size != self.ui.window_size || !self.ui.pending_toasts.is_empty()
        {
            let viewport = self.ui.window_size;
            cx.update_component(session.toast_stack, |stack, _| {
                place_toast_stack(stack, viewport);
            })?;
            session.toast_viewport_size = viewport;
        }
        let mut pushed_any = false;
        while let Some(pending) = self.ui.pending_toasts.pop_front() {
            let tone_val = toast_tone_from_str(&pending.tone);
            let (title, description) = split_toast_copy(tone_val, &pending.message);
            let mut toast = Toast::new(title, tone_val)
                .dismissible(true)
                .close_label("关闭提示");
            if let Some(desc) = description {
                toast = toast.description(desc);
            }
            if let Some(action) = pending.action.as_ref() {
                toast = toast.action(action.label());
            }
            if tone_val != ToastTone::Danger {
                let secs = if pending.action.is_some() { 6 } else { 4 };
                toast = toast.timeout(Duration::from_secs(secs));
            }
            let entity = ToastStack::push(cx, session.toast_stack, toast)?;
            let toast_id = entity.stable_id();
            cx.on(entity, move |_, _: &ToastDismissed, view_cx| {
                view_cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ShellMsg::DismissToastNode(toast_id),
                ));
            })?;
            if let Some(action) = pending.action {
                match action {
                    PendingToastAction::UndoArchiveConversations(items) => {
                        cx.on(entity, move |_, _: &ToastAction, view_cx| {
                            view_cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ShellMsg::UndoArchiveConversations {
                                    toast_id,
                                    items: items.clone(),
                                },
                            ));
                        })?;
                    }
                }
            }
            session.active_toasts.push(entity);
            pushed_any = true;
        }
        if pushed_any {
            Self::refresh_toast_targets(session, cx);
        }
        let has_toasts = !session.active_toasts.is_empty();
        if session.store.shell().toast_visible().get_untracked() != has_toasts {
            session.store.shell().toast_visible().set(has_toasts);
        }
        Ok(())
    }

    pub fn dismiss_toast(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        if let Some(session) = self.windows.get_mut(&window_id) {
            for entity in std::mem::take(&mut session.active_toasts) {
                Self::unregister_toast_targets(session, cx, entity);
            }
            ToastStack::clear(cx, session.toast_stack)?;
            if session.store.shell().toast_visible().get_untracked() {
                session.store.shell().toast_visible().set(false);
            }
        }
        cx.flush_reactive()?;
        Ok(())
    }

    fn dismiss_toast_node(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        toast_id: StableNodeId,
    ) -> Result<(), DesktopError> {
        if let Some(session) = self.windows.get_mut(&window_id) {
            if let Some(pos) = session
                .active_toasts
                .iter()
                .position(|item| item.stable_id() == toast_id)
            {
                let entity = session.active_toasts.remove(pos);
                Self::unregister_toast_targets(session, cx, entity);
                let _ = ToastStack::remove(cx, session.toast_stack, entity)?;
                Self::refresh_toast_targets(session, cx);
            }
            let has_toasts = !session.active_toasts.is_empty();
            if session.store.shell().toast_visible().get_untracked() != has_toasts {
                session.store.shell().toast_visible().set(has_toasts);
            }
        }
        cx.flush_reactive()?;
        Ok(())
    }

    fn show_toast(&mut self, store: Store<WorkbenchStore>, tone: &str, message: impl Into<String>) {
        self.show_toast_with_action(store, tone, message, None);
    }

    pub(in crate::app) fn show_toast_with_action(
        &mut self,
        store: Store<WorkbenchStore>,
        tone: &str,
        message: impl Into<String>,
        action: Option<PendingToastAction>,
    ) {
        let message = message.into();
        let shell = store.shell();
        if shell.toast_message().get_untracked() != message {
            shell.toast_message().set(message.clone());
        }
        if shell.toast_tone().get_untracked() != tone {
            shell.toast_tone().set(tone.to_owned());
        }
        if !shell.toast_visible().get_untracked() {
            shell.toast_visible().set(true);
        }
        self.ui.pending_toasts.push_back(PendingToast {
            tone: tone.to_owned(),
            message,
            action,
        });
    }

    #[cfg(test)]
    pub(crate) fn browser_poll_deadline(&self) -> Option<Instant> {
        self.timers.browser_poll_at
    }

    pub fn automation_tick_deadline(&self) -> Option<Instant> {
        self.timers.automation_tick_at
    }

    pub(crate) fn record_error_status(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        err: &DesktopError,
    ) {
        let message = err.to_string();
        #[cfg(debug_assertions)]
        {
            if self.debug_errors.len() >= 32 {
                self.debug_errors.remove(0);
            }
            self.debug_errors.push(message.clone());
        }
        if let Some(session) = self.windows.get(&window_id) {
            let store = session.store;
            self.show_toast(store, "danger", message);
            let _ = cx.flush_reactive();
            let _ = self.sync_window_toast(window_id, cx);
        }
    }

    pub fn request_confirm(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        action: PendingConfirmAction,
    ) -> Result<(), DesktopError> {
        if let PendingConfirmAction::DeleteConversation(conversation_id) = &action
            && self.worktree_needs_check(conversation_id)
        {
            let _ = self.close_sidebar_context_menu(window_id, cx);
            return self.handle_workplace_message(
                window_id,
                cx,
                None,
                WorkplaceMsg::EndWorktree {
                    conversation_id: conversation_id.clone(),
                    end: WorktreeEnd::Delete,
                },
            );
        }
        let git_target = self.shown_git_target(window_id, &action)?;
        let _ = self.close_sidebar_context_menu(window_id, cx);
        let palette_open = self
            .windows
            .get(&window_id)
            .is_some_and(|session| session.store.shell().command_palette_open().get_untracked());
        if palette_open {
            let _ = self.close_command_palette(window_id, cx);
        }
        let unsaved = self.unsaved_files_lost_by(&action);
        let deletes_undone = match &action {
            PendingConfirmAction::DeleteConversation(id)
            | PendingConfirmAction::EndWorktree {
                conversation_id: id,
                end: WorktreeEnd::Delete,
                ..
            } => {
                ConversationId::new(id).is_ok_and(|id| self.harness_read().has_undone_content(&id))
            }
            _ => false,
        };
        let Some(session) = self.windows.get_mut(&window_id) else {
            return Ok(());
        };
        let shell = session.store.shell();
        let (title, mut message, action_label) = confirm_copy_for_action(session.store, &action);
        if deletes_undone {
            message.push_str("\n还原时移走的内容也会一起删除。");
        }
        if matches!(action, PendingConfirmAction::ConfirmCloseWindow(_)) {
            message = close_message(session.store);
        } else if !unsaved.is_empty() {
            let names = unsaved.iter().map(String::as_str);
            message = with_unsaved_files(&message, names, "这些修改还没有保存，继续后会丢失。");
        }
        let danger = !matches!(
            action,
            PendingConfirmAction::EndWorktree {
                end: WorktreeEnd::Archive,
                ..
            } | PendingConfirmAction::ArchiveTask { .. }
        );
        session.pending_confirm = Some(PendingConfirm {
            action,
            git_target,
            unsaved,
        });
        shell.confirm_title().set(title);
        shell.confirm_message().set(message);
        shell.confirm_action_label().set(action_label);
        shell.confirm_danger().set(danger);
        shell.confirm_open().set(true);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn cancel_pending_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        if let Some(session) = self.windows.get_mut(&window_id) {
            let canceled = session.pending_confirm.take().map(|asked| asked.action);
            if matches!(canceled, Some(PendingConfirmAction::ConfirmCloseWindow(_))) {
                self.ui.quitting = None;
            }
            if session.store.shell().confirm_open().get_untracked() {
                session.store.shell().confirm_open().set(false);
            }
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn confirm_pending_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<Vec<WindowCommand>, DesktopError> {
        let asked = self
            .windows
            .get_mut(&window_id)
            .and_then(|session| session.pending_confirm.take());
        let Some(PendingConfirm {
            action,
            git_target,
            unsaved,
        }) = asked
        else {
            self.cancel_pending_action(window_id, cx)?;
            return Ok(Vec::new());
        };
        if let Some(session) = self.windows.get(&window_id)
            && session.store.shell().confirm_open().get_untracked()
        {
            session.store.shell().confirm_open().set(false);
        }
        // Another window may have edited files that the question did not name.
        if !self.unsaved_files_lost_by(&action).is_subset(&unsaved) {
            cx.flush_reactive()?;
            self.request_confirm(window_id, cx, action)?;
            return Ok(Vec::new());
        }
        match action {
            PendingConfirmAction::DeleteProject(id) => {
                self.delete_project(window_id, cx, &id)?;
            }
            PendingConfirmAction::ArchiveAllProjectConversations(id) => {
                self.archive_all_project_conversations(window_id, cx, &id)?;
            }
            PendingConfirmAction::ArchiveRunningConversation(id) => {
                self.archive_conversation_immediately(window_id, cx, &id)?;
            }
            PendingConfirmAction::DeleteConversation(id) => {
                self.delete_conversation(window_id, cx, &id)?;
            }
            PendingConfirmAction::DeleteTask { task_id, .. } => {
                self.change_task_by_id(window_id, cx, &task_id, TaskChange::Delete)?;
            }
            PendingConfirmAction::DeleteMilestone { seen, .. } => {
                let change = MilestoneChange::Delete;
                self.run_milestone_change(window_id, cx, None, *seen, change, None)?;
            }
            PendingConfirmAction::DeleteAsset { seen, .. } => {
                self.run_asset_change(window_id, cx, None, *seen, AssetChange::Delete)?;
            }
            PendingConfirmAction::DropNewAsset { key, .. } => {
                self.drop_asset_draft(window_id, cx, &key)?;
            }
            PendingConfirmAction::RemoveNode { key, id, .. } => {
                self.remove_diagram_part(window_id, cx, &key, &DiagramPart::Node(id))?;
            }
            PendingConfirmAction::ArchiveTask { task_id, .. } => {
                self.change_task_by_id(window_id, cx, &task_id, TaskChange::SetArchived(true))?;
            }
            PendingConfirmAction::GitDiscardFile(_)
            | PendingConfirmAction::GitRevertHunk { .. }
            | PendingConfirmAction::GitStashPop(_) => {
                if let Some(target) = git_target {
                    self.run_git_target(window_id, cx, target)?;
                }
            }
            PendingConfirmAction::DeleteWorkspaceFile(path) => {
                self.delete_workspace_file(window_id, cx, &path)?;
            }
            PendingConfirmAction::DeleteWorkspaceDir(path) => {
                self.delete_workspace_dir(window_id, cx, &path)?;
            }
            PendingConfirmAction::DeleteProviderProfile(id) => {
                self.delete_provider_profile(window_id, cx, &id)?;
            }
            PendingConfirmAction::DeleteMcpServer { name, scope } => {
                self.delete_mcp_server(window_id, cx, &name, &scope)?;
            }
            PendingConfirmAction::DeleteHookRule { id, scope } => {
                self.delete_hook_rule(window_id, cx, &id, &scope)?;
            }
            PendingConfirmAction::DeleteGlobalSkill(name) => {
                self.delete_global_skill_action(window_id, cx, &name)?;
            }
            PendingConfirmAction::DeleteMemory { seen, .. } => {
                self.run_memory_change(window_id, cx, None, *seen, MemoryChange::Delete)?;
            }
            PendingConfirmAction::DropNewMemory => {
                self.drop_memory_draft(window_id, cx, NEW_MEMORY)?;
            }
            PendingConfirmAction::DeleteAutomation { id, .. } => {
                self.delete_automation(window_id, cx, id)?;
            }
            PendingConfirmAction::EndRun(id) => {
                self.end_run(window_id, cx, None, id)?;
            }
            PendingConfirmAction::DeleteCustomProfile(name) => {
                self.delete_custom_profile_action(window_id, cx, &name)?;
            }
            PendingConfirmAction::DeletePermissionRule(id) => {
                self.remove_permission_rule_action(window_id, cx, &id)?;
            }
            PendingConfirmAction::UninstallPlugin(id) => {
                self.uninstall_plugin(window_id, cx, &id)?;
            }
            PendingConfirmAction::RemoteRevokeDevice(device_id) => {
                self.remote_revoke_device(window_id, cx, &device_id)?;
            }
            PendingConfirmAction::DiscardUnsavedFileAndSelect(path) => {
                self.select_workspace_file_force(window_id, cx, &path)?;
            }
            PendingConfirmAction::ConfirmCloseWindow(target_id) => {
                cx.flush_reactive()?;
                if target_id == WindowId::PRIMARY
                    && let Some(quitting) = &mut self.ui.quitting
                    && let Some(session) = self.windows.get(&target_id)
                {
                    let told = session.store.shell().confirm_message().get_untracked();
                    quitting.agreed = Some(told);
                }
                return Ok(self.close_in_turn(target_id));
            }
            PendingConfirmAction::MergeSubagentWorktree(id) => {
                let ctx = self.dispatch_context_for(window_id, None);
                self.handle_coding_message(
                    window_id,
                    cx,
                    ctx.as_ref(),
                    CodingMsg::MergeSubagentWorktree(id),
                )?;
            }
            PendingConfirmAction::CleanupSubagentWorktree(id) => {
                let ctx = self.dispatch_context_for(window_id, None);
                self.handle_coding_message(
                    window_id,
                    cx,
                    ctx.as_ref(),
                    CodingMsg::CleanupSubagentWorktree(id),
                )?;
            }
            PendingConfirmAction::EndWorktree {
                conversation_id,
                end,
                left,
                shared_with,
            } => {
                let told = unsaved.into_iter().collect();
                let removal = workplace::removal_as_told(left, &shared_with);
                self.end_worktree(window_id, cx, &conversation_id, end, removal, told)?;
            }
            PendingConfirmAction::DeleteUserPlugin(id) => {
                let ctx = self.dispatch_context_for(window_id, None);
                self.handle_settings_message(
                    window_id,
                    cx,
                    ctx.as_ref(),
                    SettingsMsg::DeletePlugin(id),
                )?;
            }
        }
        Ok(Vec::new())
    }

    pub(super) fn window_has_active_work(&self, id: WindowId, cx: Option<&AppContext>) -> bool {
        let Some(cx) = cx else {
            return false;
        };
        // Closing the last window ends the process, and queued writes with it.
        if self.windows.len() == 1 && self.tasks.has_unfinished_writes() {
            return true;
        }
        self.live_store(id, cx).is_some_and(|store| {
            crate::store::has_unsaved_text(store)
                || !store
                    .conversation()
                    .live()
                    .generating_conversation_ids()
                    .get_untracked()
                    .is_empty()
                || !crate::store::unsaved_files(store).is_empty()
        })
    }

    pub(crate) fn handle_close_requested(
        &mut self,
        id: WindowId,
        mut cx: Option<&mut AppContext>,
    ) -> RuntimeProgramUpdate {
        if let Some(cx) = cx.as_deref_mut() {
            self.save_all_typed(id, cx);
        }
        let close_to_tray = self.persistence.layout_prefs().close_to_tray;
        let tray_native = self.is_tray_native_active();
        let has_remote_bridge = self
            .remote_bridge
            .lock()
            .map(|guard| guard.is_some())
            .unwrap_or(false);
        let background_active = has_remote_bridge || self.timers.automation_tick_at.is_some();
        if id == WindowId::PRIMARY && tray_native && (close_to_tray || background_active) {
            self.ui.hidden_windows.insert(id);
            if let Some(session) = self.windows.get(&id)
                && let Some(cx) = cx.as_deref_mut()
            {
                let store = session.store;
                if close_to_tray {
                    if !self.ui.close_to_tray_toast_shown {
                        self.ui.close_to_tray_toast_shown = true;
                        self.show_toast(store, "info", "LiliaCode 已最小化到系统托盘");
                    }
                } else {
                    self.show_toast(store, "info", "后台服务运行中，窗口已最小化至系统托盘");
                }
                let _ = cx.flush_reactive();
                let _ = self.sync_window_toast(id, cx);
            }
            return RuntimeProgramUpdate {
                window_commands: vec![
                    WindowCommand::SetMinimized {
                        id,
                        minimized: true,
                    },
                    WindowCommand::SetSkipTaskbar {
                        id,
                        skip_taskbar: true,
                    },
                ],
                ..RuntimeProgramUpdate::default()
            };
        }
        if self.waits_to_close(id, Closing::Window) {
            if let Some(cx) = cx.as_deref_mut() {
                self.show_saving(id, cx);
            }
            return RuntimeProgramUpdate::redraw(id);
        }
        self.close_or_ask(id, cx)
    }

    fn close_or_ask(&mut self, id: WindowId, cx: Option<&mut AppContext>) -> RuntimeProgramUpdate {
        let has_active_work = self.window_has_active_work(id, cx.as_deref());
        if has_active_work
            && let Some(cx) = cx
            && self
                .request_confirm(id, cx, PendingConfirmAction::ConfirmCloseWindow(id))
                .is_ok()
        {
            return RuntimeProgramUpdate::redraw(id);
        }
        RuntimeProgramUpdate {
            window_commands: self.close_in_turn(id),
            ..RuntimeProgramUpdate::default()
        }
    }

    pub fn set_viewport_size(&mut self, width: f32, height: f32) {
        if !width.is_finite()
            || !height.is_finite()
            || width <= MIN_VALID_WINDOW_EXTENT
            || height <= MIN_VALID_WINDOW_EXTENT
        {
            return;
        }
        self.ui.window_size = (width, height);
        self.ui.viewport_width_px = width;
    }

    pub(super) fn record_prompt_history(&mut self, prompt: &str) {
        let trimmed = prompt.trim();
        if trimmed.is_empty() {
            return;
        }
        if self
            .composer
            .prompt_history
            .last()
            .is_some_and(|p| p == trimmed)
        {
            self.composer.prompt_history_cursor = None;
            self.composer.prompt_history_stash.clear();
            return;
        }
        self.composer.prompt_history.push(trimmed.to_owned());
        if self.composer.prompt_history.len() > MAX_PROMPT_HISTORY_ITEMS {
            let overflow = self.composer.prompt_history.len() - MAX_PROMPT_HISTORY_ITEMS;
            self.composer.prompt_history.drain(..overflow);
        }
        self.composer.prompt_history_cursor = None;
        self.composer.prompt_history_stash.clear();
    }

    pub(crate) fn persist_drafts_sync(&mut self) {
        self.persistence.flush_drafts_sync();
    }

    #[cfg(test)]
    pub(crate) fn has_pending_stream_flush(&self) -> bool {
        self.timers.stream_flush_at.is_some()
    }

    pub(super) fn queue_pending_provider_init_action(&mut self, action: PendingProviderInitAction) {
        self.pending_provider_init_actions.push(action);
    }

    pub(super) fn drain_pending_provider_init_actions(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        provider_ready: bool,
    ) -> Result<(), DesktopError> {
        let queued = std::mem::take(&mut self.pending_provider_init_actions);
        if queued.is_empty() {
            return Ok(());
        }
        if !provider_ready && !self.harness_read().has_registered_provider() {
            if let Some(session) = self.windows.get(&window_id) {
                self.show_toast(
                    session.store,
                    "warning",
                    "模型服务初始化完成但尚未可用，请检查模型配置",
                );
            }
            return Ok(());
        }
        for action in queued {
            match action {
                PendingProviderInitAction::SyncSubmit { window_id: wid } => {
                    self.submit_prompt(wid, cx)?;
                }
                PendingProviderInitAction::AsyncSubmit {
                    window_id: wid,
                    override_prompt,
                    clear_draft,
                } => {
                    if let Some(ctx) = self.dispatch_context_for(wid, context) {
                        self.start_async_submit_prompt(
                            wid,
                            cx,
                            &ctx,
                            override_prompt,
                            clear_draft,
                        )?;
                    } else {
                        self.submit_prompt(wid, cx)?;
                    }
                }
                PendingProviderInitAction::Regenerate {
                    window_id: wid,
                    row_id,
                } => {
                    if let Some(ctx) = self.dispatch_context_for(wid, context) {
                        self.start_async_regenerate(wid, cx, &ctx, &row_id)?;
                    }
                }
                PendingProviderInitAction::Retry {
                    window_id: wid,
                    row_id,
                } => {
                    self.retry_timeline_entry(wid, cx, context, &row_id)?;
                }
            }
        }
        Ok(())
    }

    /// Whether the user has one of the windows before them.
    pub(crate) fn is_in_front(&self) -> bool {
        let hidden = &self.ui.hidden_windows;
        self.ui
            .focused_windows
            .iter()
            .any(|id| !hidden.contains(id))
    }

    /// One window for each browser tab that is on screen.
    fn windows_on_browser_tabs(&self) -> BTreeMap<String, WindowId> {
        let mut shown = BTreeMap::new();
        for (id, session) in &self.windows {
            let tab = session.store.tools().browser().active_browser_tab_key();
            let tab = tab.get_untracked();
            if !tab.is_empty() && self.is_browser_panel_visible(*id) {
                shown.insert(tab, *id);
            }
        }
        shown
    }

    pub(super) fn sync_browser_poll_schedule(&mut self) {
        if self.windows_on_browser_tabs().is_empty() {
            self.timers.browser_poll_at = None;
        } else if self.timers.browser_poll_at.is_none() {
            self.timers.browser_poll_at = Some(Instant::now() + Duration::from_millis(250));
        }
    }

    fn start_notification_focus_ipc(&mut self, context: &RuntimeProgramContext<DesktopMessage>) {
        if self.notify_ipc_server.is_some() {
            return;
        }
        let home = self.harness_read().paths().home().to_path_buf();
        let notify_ctx = context.clone();
        if let Ok(server) = lilia_platform::notification::NotificationFocusIpcServer::start(
            Some(home),
            move |tag| {
                notify_ctx.dispatch(ShellMsg::NotificationActivated { tag }.into());
            },
        ) {
            self.notify_ipc_server = Some(server);
        }
    }
}

pub(crate) fn write_home_file_atomically(
    home: &Path,
    name: &str,
    contents: &str,
) -> std::io::Result<()> {
    std::fs::create_dir_all(home)?;
    let tmp = home.join(format!(".{name}.tmp"));
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, home.join(name))
}

pub(crate) fn read_drafts_from_home(home: &Path) -> PersistedDraftsState {
    let path = home.join("view-state").join("drafts.json");
    let mut state = std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<PersistedDraftsState>(&raw).ok())
        .unwrap_or_default();
    for (_, atts) in state.conversation_drafts.values_mut() {
        atts.retain(|att| !att.stored_path.is_empty() && Path::new(&att.stored_path).is_file());
    }
    state
        .conversation_drafts
        .retain(|_, (prompt, atts)| !prompt.is_empty() || !atts.is_empty());
    for queue in state.queued_prompts.values_mut() {
        for item in queue.iter_mut() {
            item.attachments
                .retain(|att| !att.stored_path.is_empty() && Path::new(&att.stored_path).is_file());
        }
        queue.retain(|item| !item.prompt.trim().is_empty() || !item.attachments.is_empty());
    }
    state.queued_prompts.retain(|_, queue| !queue.is_empty());
    state
}

pub(crate) fn write_drafts_to_home(
    home: &Path,
    state: &PersistedDraftsState,
) -> std::io::Result<()> {
    let view_state_dir = home.join("view-state");
    let json = serde_json::to_string_pretty(state)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    write_home_file_atomically(&view_state_dir, "drafts.json", &json)
}

/// Whether the message has the attachment that is stored as `file_name`, or mentions it.
fn names_file(message: &lilia_harness::AgentMessage, file_name: &str) -> bool {
    use lilia_harness::{AgentContentPart, ResourceAccess};

    let is_named_after = |id: &str| {
        let id = id.trim();
        !id.is_empty()
            && (file_name
                .strip_prefix(id)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
                || file_name == format!("clipboard-{id}.png"))
    };
    message.content.contains(file_name)
        || message.parts.iter().any(|part| match part {
            AgentContentPart::Text { text } => text.contains(file_name),
            AgentContentPart::RemoteUrl { url, .. } => url.contains(file_name),
            AgentContentPart::Image { resource, .. }
            | AgentContentPart::Audio { resource, .. }
            | AgentContentPart::Document { resource, .. } => {
                let is_its_file = matches!(
                    &resource.access,
                    ResourceAccess::MmapFile { path, .. }
                        if Path::new(path.trim()).file_name() == Some(file_name.as_ref())
                );
                let attachment = resource.ref_id.as_str().trim().strip_prefix("attachment:");
                is_its_file
                    || is_named_after(&resource.resource_id.slot_id)
                    || attachment.is_some_and(is_named_after)
            }
        })
}

pub(crate) fn prune_orphaned_drafts_state(
    valid_conversation_ids: &HashSet<String>,
    state: &mut PersistedDraftsState,
) -> (bool, Vec<String>) {
    let mut removed_paths = Vec::new();
    let mut mutated = false;
    state
        .conversation_drafts
        .retain(|conversation_id, (_, atts)| {
            if conversation_id == NEW_CONVERSATION_DRAFT_KEY
                || valid_conversation_ids.contains(conversation_id)
            {
                true
            } else {
                mutated = true;
                for att in atts.iter() {
                    removed_paths.push(att.stored_path.clone());
                }
                false
            }
        });
    state.queued_prompts.retain(|conversation_id, queue| {
        if valid_conversation_ids.contains(conversation_id) {
            true
        } else {
            mutated = true;
            for item in queue.iter() {
                for att in &item.attachments {
                    removed_paths.push(att.stored_path.clone());
                }
            }
            false
        }
    });
    let comments = state.review_comments.len();
    state
        .review_comments
        .retain(|conversation_id, _| valid_conversation_ids.contains(conversation_id));
    mutated |= state.review_comments.len() != comments;
    (mutated, removed_paths)
}

/// The attachments that no draft and no waiting message has: those of `removed_paths`, and those
/// that were there when the program started.
fn attachments_not_in_drafts(
    home: &Path,
    state: &PersistedDraftsState,
    removed_paths: &[String],
    initial_files: &HashSet<std::path::PathBuf>,
) -> HashSet<std::path::PathBuf> {
    let drafts = state.conversation_drafts.values().map(|(_, atts)| atts);
    let queued = state.queued_prompts.values().flatten();
    let kept: HashSet<&std::ffi::OsStr> = drafts
        .chain(queued.map(|item| &item.attachments))
        .flatten()
        .filter_map(|attachment| Path::new(&attachment.stored_path).file_name())
        .collect();
    let root = crate::composer::attachments_dir(home);
    removed_paths
        .iter()
        .map(std::path::PathBuf::from)
        .filter(|path| path.starts_with(&root) && path.is_file())
        .chain(initial_files.iter().cloned())
        .filter(|path| path.file_name().is_some_and(|name| !kept.contains(name)))
        .collect()
}

pub fn enqueue_cli_prompt(home: &Path, prompt: &str) -> std::io::Result<()> {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let run_dir = home.join("run");
    std::fs::create_dir_all(&run_dir)?;
    let path = run_dir.join("pending-prompts.json");
    let mut list: Vec<String> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    list.push(trimmed.to_owned());
    let json = serde_json::to_string(&list)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    write_home_file_atomically(&run_dir, "pending-prompts.json", &json)
}

pub(crate) fn take_cli_prompts(home: &Path) -> Vec<String> {
    let run_dir = home.join("run");
    let path = run_dir.join("pending-prompts.json");
    let list: Vec<String> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    if !list.is_empty() {
        let _ = std::fs::remove_file(&path);
    }
    list
}

pub(crate) fn read_appearance_settings_from_home(home: &Path) -> AppearanceSettings {
    let mut settings = AppearanceSettings::default();
    let path = home.join("appearance-settings.json");
    if let Ok(raw) = std::fs::read_to_string(path) {
        let _ = settings.restore_json(&raw);
    }
    settings
}

pub(crate) fn write_appearance_settings_to_home(
    home: &Path,
    settings: &AppearanceSettings,
) -> std::io::Result<()> {
    let json = settings
        .to_json()
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    write_home_file_atomically(home, "appearance-settings.json", &json)
}

pub(crate) fn read_workspace_layout_prefs_from_home(home: &Path) -> WorkspaceLayoutPrefs {
    let path = home.join("workspace-layout.json");
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<WorkspaceLayoutPrefs>(&raw).ok())
        .unwrap_or_default()
}

pub(crate) fn write_workspace_layout_prefs_to_home(
    home: &Path,
    prefs: &WorkspaceLayoutPrefs,
) -> std::io::Result<()> {
    let json = serde_json::to_string_pretty(prefs)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    write_home_file_atomically(home, "workspace-layout.json", &json)
}

pub(crate) fn appearance_name(appearance: ThemeAppearance) -> &'static str {
    match appearance {
        ThemeAppearance::Light => "light",
        ThemeAppearance::Dark | ThemeAppearance::Custom => "dark",
    }
}

fn framework_strings() -> FrameworkStrings {
    FrameworkStrings {
        settings_defaults_hint: Arc::from("恢复主题、文字大小、材质与圆角默认值"),
        ..FrameworkStrings::default()
    }
}

pub(crate) fn read_theme_preference_from_home(home: &std::path::Path) -> ThemePreference {
    let path = home.join("appearance.theme");
    match std::fs::read_to_string(path) {
        Ok(raw) => ThemePreference::from_str_lossy(&raw),
        Err(_) => ThemePreference::Dark,
    }
}

pub(crate) fn write_theme_preference_to_home(
    home: &std::path::Path,
    pref: ThemePreference,
) -> std::io::Result<()> {
    write_home_file_atomically(home, "appearance.theme", pref.as_str())
}

impl ApplicationState for LiliaDesktopApp {
    type Message = DesktopMessage;
    type Error = DesktopError;

    fn initialize(_: &RuntimeProgramContext<Self::Message>) -> Result<Self, Self::Error> {
        let handed_over = STARTUP_WRITER
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let writer = match handed_over {
            Some(writer) => writer,
            None => HomeWriter::acquire(&LiliaDataPaths::resolve(), WriterRole::Desktop)
                .map_err(HarnessError::from)?,
        };
        let harness = LiliaHarnessRuntime::open(writer, LiliaMode::Standard)?;
        for diagnostic in harness.conversation_recovery_diagnostics() {
            eprintln!("warning: {diagnostic}");
        }
        Self::from_harness(harness)
    }

    fn window_closed(&mut self, id: WindowId) {
        self.windows.remove(&id);
        self.hand_on_plugin_offer();
        self.ui.focused_windows.remove(&id);
        self.ui.hidden_windows.remove(&id);
        self.sync_unsaved_files();
        self.tasks.close_window(id);
        self.harness_read().close_window_workspace(id.0);
        self.tell_other_windows(id, || ShellMsg::RefreshProjectCommands.into());
        self.workspace_trees.remove(&id);
        self.forget_project_page(id);
        self.pending_window_initial_selection.remove(&id);
        self.dedicated_conversation_windows
            .retain(|_, win_id| *win_id != id);
        self.media.host_textures.remove(&id);
        self.forget_browser_texture_window(id);
        #[cfg(debug_assertions)]
        self.fail_pending_frame_probes_for_window(id);
        if self.windows.is_empty() {
            self.keep_unrecorded_messages();
        }
        self.persistence.flush_all_sync();
        self.sync_tray_running_count();
        if self.windows.is_empty() {
            lilia_platform::launcher::set_launch_request_callback(None);
            lilia_platform::register_notification_activation_callback(None);
            if let Some(handle) = self
                .attachment_cleanup_handle
                .lock()
                .ok()
                .and_then(|mut g| g.take())
            {
                let _ = handle.join();
            }
            if let Some(server) = self.notify_ipc_server.take() {
                server.shutdown();
            }
            let terminal_service = self.harness_read().terminal_service();
            terminal_service.set_wakeup_sink(None);
            self.harness_read().run_states().set_listener(None);
            let automations = self.harness_read().automation_service().clone();
            automations.set_reporter(None);
            automations.close();
            terminal_service.close_all();
            self.harness_read().agent_processes().stop_all();
            self.harness_read().shutdown_browser();
            self.harness_read()
                .lsp_manager()
                .set_diagnostics_callback(None);
            self.shutdown_tray_and_keep_awake();
            lilia_platform::cleanup_desktop_notifications();
        }
        if self.ui.quitting.is_some()
            && let Some(next) = self.next_to_quit()
        {
            self.tasks.dispatch(next, ShellMsg::CloseToQuit);
        }
    }

    fn theme(&self) -> Arc<CompiledTheme> {
        self.compiled_theme()
    }

    fn window_material_mode_for(&self, _id: WindowId) -> nana_ui::MaterialEffect {
        nana_ui::settings::window_material_effect(self.ui.appearance_settings.window_material())
    }

    fn appearance_backdrop_opacity_for(&self, _id: WindowId) -> f32 {
        self.ui.appearance_settings.backdrop_opacity()
    }

    fn build(
        &mut self,
        window: &mut ApplicationWindow,
        context: &RuntimeProgramContext<Self::Message>,
    ) -> Result<(), Self::Error> {
        let window_id = context.window_id();
        if window_id == WindowId::PRIMARY {
            let sys = context.system_appearance();
            self.ui.system_appearance = sys;
            self.ui.appearance = self.ui.theme_preference.resolve(sys);
        }
        let (width, height) = context.geometry().logical_size;
        self.set_viewport_size(width, height);
        self.media
            .host_textures
            .insert(window_id, window.textures.clone());
        self.media.gpu_context = Some(context.gpu().clone());
        let textures = window.textures.clone();
        self.upload_cached_browser_textures_to(window_id, &textures);
        let document = window.document.document();
        self.mount_window_inner(window_id, window.document.context_mut(), document, true)?;
        if let Some(session) = self.windows.get_mut(&window_id) {
            session.program_context = Some(context.clone());
            session.dispatcher.set_context(context.clone());
        }
        let task_ctx = context.clone();
        self.tasks
            .attach(window_id, move |message| task_ctx.dispatch(message));
        self.show_waiting_requests(window_id, window.document.context_mut())?;
        if window_id == WindowId::PRIMARY {
            let launch_ctx = context.clone();
            lilia_platform::launcher::set_launch_request_callback(Some(Arc::new(move |req| {
                launch_ctx.dispatch(ShellMsg::ApplyLaunchRequest(req).into());
            })));
            let notify_ctx = context.clone();
            lilia_platform::register_notification_activation_callback(Some(Arc::new(
                move |activation| {
                    notify_ctx.dispatch(
                        ShellMsg::NotificationActivated {
                            tag: activation.tag.clone(),
                        }
                        .into(),
                    );
                },
            )));
            self.start_notification_focus_ipc(context);
            let pty_ctx = context.clone();
            self.harness_read()
                .terminal_service()
                .set_wakeup_sink(Some(Arc::new(move |ev| {
                    pty_ctx.dispatch(TerminalBrowserMsg::PtyWakeup(ev).into());
                })));
            let run_ctx = context.clone();
            self.harness_read()
                .run_states()
                .set_listener(Some(Arc::new(move || {
                    run_ctx.dispatch(ShellMsg::RunStatesChanged.into());
                })));
            let run_ctx = context.clone();
            self.harness_read()
                .automation_service()
                .set_reporter(Some(Arc::new(move |run| {
                    let (runs, error) = (vec![run], None);
                    run_ctx.dispatch(AutomationMsg::TickCompleted { runs, error }.into());
                })));
            self.start_system_tray(window_id, Some(context), cfg!(test));
            self.sync_browser_poll_schedule();
            let lsp_ctx = context.clone();
            self.harness_read()
                .lsp_manager()
                .set_diagnostics_callback(Some(Arc::new(move |file| {
                    lsp_ctx.dispatch(CodingMsg::LspDiagnosticsPublished(file).into());
                })));
            let cli_prompts = take_cli_prompts(self.harness_read().paths().home());
            for prompt in cli_prompts {
                self.composer.pending_cli_prompts.push_back(prompt);
            }
            if let Some(first) = self.composer.pending_cli_prompts.front().cloned() {
                context.dispatch(ShellMsg::ApplyPendingCliPrompt(first).into());
            }
        }
        self.kick_initial_background_sync(window_id, context);
        self.read_web_search(window_id, window.document.context_mut())?;
        if window_id == WindowId::PRIMARY {
            self.follow_tasks();
        } else {
            context.dispatch(ProjectPageMsg::Reload.into());
        }
        #[cfg(debug_assertions)]
        if window_id == WindowId::PRIMARY && !self.debug_listener_started {
            self.debug_listener_started = crate::agent_debug::maybe_start_listener(context);
        }
        Ok(())
    }

    #[cfg(debug_assertions)]
    fn presented(
        &mut self,
        _window: &mut ApplicationWindow,
        context: &RuntimeProgramContext<Self::Message>,
    ) -> RuntimeProgramUpdate {
        self.complete_pending_frame_probes(context.window_id());
        RuntimeProgramUpdate::default()
    }

    fn window_event(
        &mut self,
        event: &WindowEvent,
        context: &RuntimeProgramContext<Self::Message>,
    ) -> RuntimeProgramUpdate {
        self.resolve_file_dialog(event, context);
        if let WindowEvent::FocusChanged { id, focused } = event {
            self.note_window_focus(*id, *focused);
            if *focused {
                self.ui.focused_windows.insert(*id);
                context.dispatch(ProjectPageMsg::WindowFocused.into());
                context.dispatch(ShellMsg::WindowFocusChanged(true).into());
            } else {
                self.ui.focused_windows.remove(id);
                // A key that is down when the window has the focus again was pressed elsewhere.
                if let Some(session) = self.windows.get_mut(id) {
                    session.pressed_at = None;
                }
            }
        }
        if let WindowEvent::VisibilityChanged { id, hidden } = event {
            if *hidden {
                self.ui.hidden_windows.insert(*id);
            } else {
                self.ui.hidden_windows.remove(id);
            }
        }
        if let WindowEvent::AppearanceChanged { appearance, .. } = event {
            context.dispatch(ShellMsg::SystemAppearanceChanged(*appearance).into());
        }
        if let WindowEvent::Ready { geometry, .. } = event {
            let scale = f64::from(geometry.scale_factor);
            if scale.is_finite() {
                self.ui.window_scale_factor = scale.clamp(1.0, 3.0);
            }
        }
        if let WindowEvent::Resized { geometry, .. } = event {
            let scale = f64::from(geometry.scale_factor);
            if scale.is_finite() {
                self.ui.window_scale_factor = scale.clamp(1.0, 3.0);
            }
            let prev = self.ui.window_size;
            self.set_viewport_size(geometry.logical_size.0, geometry.logical_size.1);
            if self.ui.window_size != prev {
                context.dispatch(
                    ShellMsg::ViewportResized {
                        width: self.ui.window_size.0,
                        height: self.ui.window_size.1,
                    }
                    .into(),
                );
            }
        }
        RuntimeProgramUpdate::default()
    }

    fn claim_input(
        &mut self,
        id: WindowId,
        probe: InputProbe<'_>,
        _windows: &mut HashMap<WindowId, ApplicationWindow>,
        _context: &RuntimeProgramContext<Self::Message>,
    ) -> InputClaim {
        let InputPayload::Key(key) = &probe.event.payload else {
            return InputClaim::Pass;
        };
        if key.state != KeyState::Pressed {
            return InputClaim::Pass;
        }
        if !matches!(key.logical.0.as_ref(), "Enter" | " " | "Space") {
            self.note_typing(id);
            return InputClaim::Pass;
        }
        let Some(session) = self.windows.get_mut(&id) else {
            return InputClaim::Pass;
        };
        if !key.repeat {
            session.pressed_at = probe.focused;
            return InputClaim::Pass;
        }
        let is_asked = || {
            crate::store::active_modal_untracked(session.store)
                == Some(crate::store::ModalSurface::ReplaceAnswers)
        };
        let is_on_single_press = || {
            let is_named = crate::target_ids::takes_single_presses;
            let mut focused = probe.focused.into_iter();
            focused.any(|node| session.targets.is_named(node, is_named))
        };
        // What it did at first, such as filling the composer, is not sent before it was read.
        let sends = || {
            let is_line_break = key.modifiers.shift || !matches!(key.logical.0.as_ref(), "Enter");
            let is_named = crate::target_ids::is_composer_input;
            let mut focused = probe.focused.into_iter();
            !is_line_break && focused.any(|node| session.targets.is_named(node, is_named))
        };
        // A key that is still down acts on nothing but what it was pressed on.
        if probe.focused != session.pressed_at || is_asked() || is_on_single_press() || sends() {
            InputClaim::Claim
        } else {
            InputClaim::Pass
        }
    }

    fn input_event(
        &mut self,
        id: WindowId,
        input: RoutedInput<'_>,
        windows: &mut HashMap<WindowId, ApplicationWindow>,
        context: &RuntimeProgramContext<Self::Message>,
    ) -> Result<RuntimeProgramUpdate, FrameworkError> {
        let Some(window) = windows.get_mut(&id) else {
            return Ok(RuntimeProgramUpdate::default());
        };
        let cx = window.document.context_mut();
        match &input.event.payload {
            InputPayload::Key(key) => {
                match self.handle_key_shortcut(
                    id,
                    cx,
                    Some(context),
                    key,
                    input.disposition.prevent_default,
                ) {
                    Ok(true) => {
                        let _ = self.sync_window_toast(id, cx);
                        let mut update = RuntimeProgramUpdate::redraw(id);
                        update
                            .window_commands
                            .append(&mut self.ui.pending_window_commands);
                        return Ok(update);
                    }
                    Ok(false) => {}
                    Err(err) => {
                        self.record_error_status(id, cx, &err);
                        return Ok(RuntimeProgramUpdate::redraw(id));
                    }
                }
            }
            InputPayload::FileDrag(drag) => {
                let Some(session) = self.windows.get(&id) else {
                    return Ok(RuntimeProgramUpdate::default());
                };
                let store = session.store;
                let modal_blocking = crate::store::active_modal_untracked(store).is_some();
                if store.shell().active_tab().get_untracked().is_full_page() || modal_blocking {
                    self.composer.file_drag = None;
                    let hidden = self.show_file_drag(id, cx);
                    return Ok(if hidden {
                        RuntimeProgramUpdate::redraw(id)
                    } else {
                        RuntimeProgramUpdate::default()
                    });
                }
                // The input only says what was hit for the drop targets of NanaUI, which
                // tint all of the conversation.
                let over_chat_drop_zone = drag.position.is_some_and(|(x, y)| {
                    let zone = crate::target_ids::CHAT_DROP_ZONE;
                    session
                        .targets
                        .mounted_node_id(cx.world(), zone)
                        .and_then(|zone| cx.world().node_viewport_bounds(zone))
                        .is_some_and(|zone| {
                            (zone.x..zone.right()).contains(&x)
                                && (zone.y..zone.bottom()).contains(&y)
                        })
                });
                match drag.kind {
                    FileDragKind::Hover => {
                        self.hold_files(id, context, &drag.paths, over_chat_drop_zone);
                        if self.show_file_drag(id, cx) {
                            return Ok(RuntimeProgramUpdate::redraw(id));
                        }
                    }
                    FileDragKind::Cancel => {
                        // By now it may be over another window.
                        let held = self.composer.file_drag.take();
                        self.composer.file_drag = held.filter(|held| held.window != id);
                        if self.show_file_drag(id, cx) {
                            return Ok(RuntimeProgramUpdate::redraw(id));
                        }
                    }
                    FileDragKind::Drop => {
                        self.composer.file_drag = None;
                        self.show_file_drag(id, cx);
                        let composer = if over_chat_drop_zone {
                            self.composer_target(id)
                        } else {
                            Ok(None)
                        };
                        match composer {
                            Ok(composer) => {
                                let (context, paths) = (context.clone(), drag.paths.clone());
                                std::thread::spawn(move || {
                                    let dropped = crate::composer::sort_dropped(
                                        paths,
                                        DROP_WAIT,
                                        Path::is_dir,
                                    );
                                    let dropped = crate::messages::ConversationMsg::FilesDropped {
                                        composer,
                                        dropped,
                                    };
                                    context.dispatch(dropped.into());
                                });
                            }
                            Err(err) => self.record_error_status(id, cx, &err),
                        }
                        return Ok(RuntimeProgramUpdate::redraw(id));
                    }
                }
            }
            InputPayload::Pointer(pointer) => {
                if matches!(pointer.phase, PointerPhase::Move | PointerPhase::Up)
                    && let Some(session) = self.live_session(id, cx)
                {
                    let store = session.store;
                    let shell_entity = session.shell;
                    let sidebar_visible = store.shell().sidebar_visible().get_untracked();
                    let mut sidebar_changed = false;

                    if sidebar_visible
                        && let Ok(extent) = cx.read(shell_entity, |s| {
                            s.model.region_extent(&RegionId::Resources)
                        })
                    {
                        let width = extent
                            .clamp(
                                crate::view::SIDEBAR_MIN_WIDTH_PX,
                                crate::view::SIDEBAR_MAX_WIDTH_PX,
                            )
                            .round() as u32;
                        if width > 0
                            && self.persistence.layout_prefs().sidebar_width_px != Some(width)
                        {
                            self.set_sidebar_width_px(id, cx, width, false);
                            sidebar_changed = true;
                        }
                    }

                    if sidebar_changed && let Some(session) = self.windows.get_mut(&id) {
                        session.layout_resize_dirty = true;
                    }

                    let should_persist = if matches!(pointer.phase, PointerPhase::Up)
                        && let Some(session) = self.windows.get_mut(&id)
                    {
                        std::mem::take(&mut session.layout_resize_dirty)
                    } else {
                        false
                    };

                    if should_persist {
                        self.persist_workspace_layout_prefs(id);
                    }

                    if sidebar_changed {
                        let _ = cx.flush_reactive();
                        return Ok(RuntimeProgramUpdate::redraw(id));
                    }
                }
            }
            InputPayload::Wheel(wheel) => {
                let hit_terminal = self.windows.get(&id).is_some_and(|session| {
                    let shell = session.store.shell();
                    let active_tab = shell.active_tab().get_untracked();
                    let terminal_visible = !active_tab.is_full_page()
                        && is_dock_pane_open_untracked(session.store, WorkbenchTab::Terminal);
                    let modal_blocking =
                        crate::store::active_modal_untracked(session.store).is_some();
                    terminal_visible
                        && !modal_blocking
                        && input.pointer_hit.is_some_and(|hit| {
                            session
                                .targets
                                .mounted_node_id(cx.world(), crate::target_ids::TERMINAL_PTY_VIEW)
                                .is_some_and(|node| {
                                    workbench::is_same_or_descendant(cx.world(), hit, node)
                                })
                        })
                });
                if hit_terminal {
                    let lines = match wheel.unit {
                        nana_ui_platform::WheelUnit::Lines => wheel.delta_y.round() as isize,
                        nana_ui_platform::WheelUnit::Pixels => {
                            let approx = (wheel.delta_y / 18.0).round() as isize;
                            if approx == 0 && wheel.delta_y.abs() > f32::EPSILON {
                                if wheel.delta_y > 0.0 { 1 } else { -1 }
                            } else {
                                approx
                            }
                        }
                    };
                    if lines != 0 {
                        let alt_screen = self.windows.get(&id).and_then(|session| {
                            let screen = session
                                .store
                                .tools()
                                .terminal()
                                .pty_screen()
                                .get_untracked();
                            screen.alternate_screen.then(|| {
                                session
                                    .store
                                    .tools()
                                    .terminal()
                                    .active_pty_id()
                                    .get_untracked()
                            })
                        });
                        if let Some(active_id) = alt_screen.filter(|s| !s.is_empty()) {
                            let seq = if lines > 0 { "\x1b[A" } else { "\x1b[B" };
                            let count = lines.unsigned_abs().clamp(1, 5);
                            let mut payload = String::with_capacity(seq.len() * count);
                            for _ in 0..count {
                                payload.push_str(seq);
                            }
                            let terminal_service = self.harness_read().terminal_service();
                            let _ = terminal_service.write_input(&active_id, payload.as_bytes());
                            return Ok(RuntimeProgramUpdate::redraw(id));
                        }
                        let _ = self.pty_scrollback_step(id, cx, lines);
                        return Ok(RuntimeProgramUpdate::redraw(id));
                    }
                }
            }
            _ => {}
        }
        Ok(RuntimeProgramUpdate::default())
    }

    fn next_wakeup(&self) -> Option<Instant> {
        [
            self.timers.automation_tick_at,
            self.timers.timestamp_refresh_at,
            self.timers.stream_flush_at,
            self.timers.draft_persist_at,
            self.timers.lsp_sync_at.map(|(_, at)| at),
            self.next_sidebar_search(),
            self.undoing.next_settled(),
            self.timers.browser_poll_at,
        ]
        .into_iter()
        .chain(
            self.workspace_trees
                .values()
                .map(coding::WorkspaceTreeController::next_wakeup),
        )
        .flatten()
        .min()
    }

    fn wake(
        &mut self,
        now: Instant,
        windows: &mut HashMap<WindowId, ApplicationWindow>,
        context: &RuntimeProgramContext<Self::Message>,
    ) -> RuntimeProgramUpdate {
        let mut redrawn_windows: HashSet<WindowId> = HashSet::new();
        if self
            .timers
            .stream_flush_at
            .is_some_and(|deadline| now >= deadline)
        {
            self.timers.stream_flush_at = None;
            let win_ids: Vec<WindowId> = windows.keys().copied().collect();
            for win_id in win_ids {
                if let Some(window) = windows.get_mut(&win_id)
                    && self
                        .flush_pending_stream_deltas(win_id, window.document.context_mut())
                        .is_ok()
                {
                    redrawn_windows.insert(win_id);
                }
            }
        }
        if self
            .timers
            .draft_persist_at
            .is_some_and(|deadline| now >= deadline)
        {
            self.timers.draft_persist_at = None;
            self.persist_drafts_sync();
        }
        if let Some((window_id, _)) = self
            .timers
            .lsp_sync_at
            .take_if(|(_, deadline)| now >= *deadline)
        {
            let _ = self.sync_active_buffer_to_lsp(window_id, None);
        }
        for (&id, window) in windows.iter_mut() {
            if self.poll_workspace_tree_timers(now, id, window.document.context_mut()) {
                redrawn_windows.insert(id);
            }
        }
        if self
            .timers
            .automation_tick_at
            .is_some_and(|deadline| now >= deadline)
        {
            self.run_due_automations(context);
        }
        if self
            .timers
            .timestamp_refresh_at
            .is_some_and(|deadline| now >= deadline)
        {
            self.timers.timestamp_refresh_at = Some(now + Duration::from_secs(30));
            let now_ms = current_unix_ms();
            let win_ids: Vec<WindowId> = windows.keys().copied().collect();
            for win_id in win_ids {
                if let Some(window) = windows.get_mut(&win_id) {
                    let cx = window.document.context_mut();
                    if let Some(store) = self.live_store(win_id, cx) {
                        store.shell().now_unix_ms().set(now_ms);
                        let _ = cx.flush_reactive();
                        redrawn_windows.insert(win_id);
                    }
                }
            }
        }
        self.start_due_sidebar_searches(now);
        redrawn_windows.extend(self.settle_undos(now, windows));
        if self
            .timers
            .browser_poll_at
            .is_some_and(|deadline| now >= deadline)
        {
            let shown = self.windows_on_browser_tabs();
            for id in shown.values() {
                self.trigger_browser_dirty_capture(*id);
            }
            let next = now + Duration::from_millis(50);
            self.timers.browser_poll_at = (!shown.is_empty()).then_some(next);
        }
        match redrawn_windows.len() {
            0 => RuntimeProgramUpdate::default(),
            1 => {
                let id = redrawn_windows
                    .into_iter()
                    .next()
                    .expect("single redrawn window");
                RuntimeProgramUpdate::redraw(id)
            }
            _ => RuntimeProgramUpdate::redraw_all(),
        }
    }

    fn close_requested(
        &mut self,
        id: WindowId,
        windows: &mut HashMap<WindowId, ApplicationWindow>,
        _context: &RuntimeProgramContext<Self::Message>,
    ) -> RuntimeProgramUpdate {
        let cx = windows
            .get_mut(&id)
            .map(|window| window.document.context_mut());
        self.handle_close_requested(id, cx)
    }

    fn handles_quit(&self) -> bool {
        true
    }

    fn quit_requested(
        &mut self,
        reason: QuitReason,
        windows: &mut HashMap<WindowId, ApplicationWindow>,
        _context: &RuntimeProgramContext<Self::Message>,
    ) -> RuntimeProgramUpdate {
        self.begin_quit(reason, contexts(windows));
        RuntimeProgramUpdate::redraw_all()
    }

    fn quit_reply(&self) -> QuitReply {
        self.quit_answer()
    }

    fn update(
        &mut self,
        message: Self::Message,
        windows: &mut HashMap<WindowId, ApplicationWindow>,
        context: &RuntimeProgramContext<Self::Message>,
    ) -> RuntimeProgramUpdate {
        let update = self.update_windows(message, windows, context);
        self.save_before_quit(contexts(windows));
        update
    }
}

fn contexts(
    windows: &mut HashMap<WindowId, ApplicationWindow>,
) -> impl Iterator<Item = (WindowId, &mut AppContext)> {
    let windows = windows.iter_mut();
    windows.map(|(id, window)| (*id, window.document.context_mut()))
}

impl LiliaDesktopApp {
    fn update_windows(
        &mut self,
        message: DesktopMessage,
        windows: &mut HashMap<WindowId, ApplicationWindow>,
        context: &RuntimeProgramContext<DesktopMessage>,
    ) -> RuntimeProgramUpdate {
        if let Some(news) = message.for_every_window() {
            let mut ids: Vec<WindowId> = windows.keys().copied().collect();
            ids.sort();
            return ids
                .into_iter()
                .filter_map(|id| Some((id, news.for_every_window()?)))
                .fold(RuntimeProgramUpdate::default(), |update, (id, news)| {
                    update.merge(self.update_window(id, windows, context, news))
                });
        }
        let sender = context.window_id();
        if windows.contains_key(&sender) {
            return self.update_window(sender, windows, context, message);
        }
        windows
            .keys()
            .min()
            .copied()
            .zip(message.after_its_window())
            .map(|(id, message)| self.update_window(id, windows, context, message))
            .unwrap_or_default()
    }

    fn update_window(
        &mut self,
        window_id: WindowId,
        windows: &mut HashMap<WindowId, ApplicationWindow>,
        context: &RuntimeProgramContext<DesktopMessage>,
        message: DesktopMessage,
    ) -> RuntimeProgramUpdate {
        let context = if window_id == context.window_id() {
            Some(context.clone())
        } else {
            self.dispatch_context_for(window_id, None)
        };
        let Some(window) = windows.get_mut(&window_id) else {
            return RuntimeProgramUpdate::default();
        };
        let cx = window.document.context_mut();
        #[cfg(debug_assertions)]
        if let DesktopMessage::AgentDebug(envelope) = message {
            let mut update =
                crate::agent_debug::handle_debug_envelope(self, window_id, cx, envelope);
            update
                .window_commands
                .extend(self.take_file_dialog_commands());
            return update;
        }
        let mut update = RuntimeProgramUpdate::redraw(window_id);
        match self.process_desktop_message(window_id, cx, context.as_ref(), message) {
            Ok(window_commands) => update.window_commands = window_commands,
            Err(err) => self.record_error_status(window_id, cx, &err),
        }
        update
            .window_commands
            .append(&mut self.ui.pending_window_commands);
        update
            .window_commands
            .extend(self.take_file_dialog_commands());
        update
    }

    pub(crate) fn process_desktop_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        message: DesktopMessage,
    ) -> Result<Vec<WindowCommand>, DesktopError> {
        let mut window_commands = Vec::new();
        let may_touch_open_files = matches!(
            message,
            DesktopMessage::Shell(_) | DesktopMessage::Coding(_) | DesktopMessage::Workplace(_)
        );
        match message {
            DesktopMessage::Shell(msg) => {
                window_commands = self.handle_shell_message(window_id, cx, context, msg)?;
            }
            DesktopMessage::Conversation(msg) => {
                self.handle_conversation_message(window_id, cx, context, msg)?;
            }
            DesktopMessage::Coding(msg) => {
                self.handle_coding_message(window_id, cx, context, msg)?;
            }
            DesktopMessage::Workplace(msg) => {
                self.handle_workplace_message(window_id, cx, context, msg)?;
            }
            DesktopMessage::ProjectPage(msg) => {
                self.handle_project_page_message(window_id, cx, context, msg)?;
            }
            DesktopMessage::Memory(msg) => {
                self.handle_memory_message(window_id, cx, context, msg)?;
            }
            DesktopMessage::Outputs(msg) => {
                self.handle_outputs_message(window_id, cx, context, msg)?;
            }
            DesktopMessage::Plugin(msg) => {
                self.handle_plugin_message(window_id, cx, context, msg)?;
            }
            DesktopMessage::TerminalBrowser(msg) => {
                self.handle_terminal_browser_message(window_id, cx, context, msg)?;
            }
            DesktopMessage::Settings(msg) => {
                let synced_ready = match &msg {
                    SettingsMsg::ProvidersSynced { payload, .. } => Some(payload.provider_ready),
                    _ => None,
                };
                if synced_ready.is_some()
                    && let Some(session) = self.windows.get(&window_id)
                    && !session
                        .store
                        .shell()
                        .providers_initialized()
                        .get_untracked()
                {
                    session.store.shell().providers_initialized().set(true);
                }
                self.handle_settings_message(window_id, cx, context, msg)?;
                if let Some(provider_ready) = synced_ready {
                    self.drain_pending_provider_init_actions(
                        window_id,
                        cx,
                        context,
                        provider_ready,
                    )?;
                }
            }
            DesktopMessage::BackgroundTasksFinished => {
                window_commands = self.finish_background_tasks(window_id, cx, context);
                match self.ready_to_close(window_id) {
                    Some(Closing::Window) => {
                        let mut update = self.close_or_ask(window_id, Some(cx));
                        window_commands.append(&mut update.window_commands);
                    }
                    Some(Closing::Quit) => {
                        window_commands.append(&mut self.quit_or_ask(window_id, cx))
                    }
                    None => {}
                }
            }
            #[cfg(debug_assertions)]
            DesktopMessage::AgentDebug(_) => unreachable!(),
        }
        if may_touch_open_files {
            self.sync_unsaved_files();
        }
        self.see_failure_on_screen(window_id, cx, context)?;
        self.see_run_on_screen(window_id, cx, context)?;
        self.sync_browser_poll_schedule();
        self.sync_window_toast(window_id, cx)?;
        self.sync_dock_targets(window_id, cx);
        Ok(window_commands)
    }
}

/// For a worktree that other conversations go on using.
fn keep_worktree_copy(end: WorktreeEnd, shared_with: &[String]) -> (String, String, String) {
    let kept = workplace::kept_worktree_note(shared_with);
    let (title, effect, action) = if end == WorktreeEnd::Delete {
        ("删除会话", "确定删除该会话吗？此操作不可撤销。", "删除会话")
    } else {
        ("不再使用工作树", "会话记录会保留。", "不再使用")
    };
    (
        String::from(title),
        format!("{effect}{kept}。"),
        String::from(action),
    )
}

/// For a worktree that cannot be looked into, so that nothing in it may be deleted.
fn leave_worktree_copy(end: WorktreeEnd, error: &str) -> (String, String, String) {
    let (title, effect, action) = match end {
        WorktreeEnd::Archive => ("归档会话", "归档后工作树会原样保留。", "归档"),
        WorktreeEnd::Delete => (
            "删除会话",
            "会话会被删除，无法恢复；工作树的文件和分支会原样保留。",
            "删除会话",
        ),
        WorktreeEnd::Remove => (
            "不再使用工作树",
            "现有的文件、分支和会话记录会原样保留，继续发送消息时会从原来的分支新建工作树。",
            "不再使用",
        ),
    };
    (
        String::from(title),
        format!("无法检查工作树中的内容：{error}。{effect}"),
        String::from(action),
    )
}

fn end_worktree_copy(
    end: WorktreeEnd,
    unfinished: Option<&lilia_harness::WorktreeUnfinished>,
) -> (String, String, String) {
    let left = unfinished.and_then(workplace::unfinished_summary);
    let (title, mut message, action) = match (end, left) {
        (WorktreeEnd::Archive, left) => (
            "归档会话",
            format!(
                "工作树中的内容还没有全部合入：{}。归档后工作树会保留，取消归档即可继续。",
                left.unwrap_or_default()
            ),
            "归档",
        ),
        (WorktreeEnd::Delete, None) => (
            "删除会话",
            String::from("确定删除该会话和它的工作树吗？此操作不可撤销。"),
            "删除会话",
        ),
        (WorktreeEnd::Delete, Some(left)) => (
            "删除会话并丢弃改动",
            format!("工作树中的内容还没有全部合入：{left}。删除后无法恢复。"),
            "丢弃并删除",
        ),
        (WorktreeEnd::Remove, None) => (
            "删除工作树",
            String::from("提交都已合入。会话记录会保留。"),
            "删除工作树",
        ),
        (WorktreeEnd::Remove, Some(left)) => (
            "删除工作树并丢弃改动",
            format!("工作树中的内容还没有全部合入：{left}。删除后无法恢复。会话记录会保留。"),
            "丢弃并删除",
        ),
    };
    if end != WorktreeEnd::Archive
        && let Some(note) =
            unfinished.and_then(|left| workplace::ignored_files_note(&left.ignored_files))
    {
        message.push_str(&note);
    }
    (String::from(title), message, String::from(action))
}

fn close_message(store: Store<WorkbenchStore>) -> String {
    let reason = "当前有正在进行的生成任务、未完成的 Git 操作，或未保存的文件或任务内容";
    let shell = store.shell();
    let projects = shell.projects().get_untracked();
    let conversations = shell.conversations().get_untracked();
    let files: Vec<String> = crate::store::unsaved_files(store)
        .into_iter()
        .map(|(workspace, path)| {
            let place = match lilia_harness::WorkspaceRef::parse(&workspace) {
                Ok(lilia_harness::WorkspaceRef::Project(id)) => projects
                    .iter()
                    .find(|row| row.id == id.as_str())
                    .map(|row| &row.name),
                Ok(lilia_harness::WorkspaceRef::Conversation(id)) => conversations
                    .iter()
                    .find(|row| row.id == id.as_str())
                    .map(|row| &row.title),
                Err(_) => None,
            };
            match place {
                Some(place) => format!("{path}（{place}）"),
                None => path,
            }
        })
        .collect();
    if files.is_empty() {
        return format!("{reason}，确定要关闭窗口吗？");
    }
    with_unsaved_files(
        &format!("{reason}。"),
        files.iter().map(String::as_str),
        "确定要关闭窗口吗？",
    )
}

fn with_unsaved_files<'a>(
    message: &str,
    files: impl Iterator<Item = &'a str>,
    last: &str,
) -> String {
    let files = files.collect::<Vec<_>>().join("\n");
    format!("{message}\n\n未保存的文件：\n{files}\n\n{last}")
}

fn confirm_copy_for_action(
    store: Store<WorkbenchStore>,
    action: &PendingConfirmAction,
) -> (String, String, String) {
    match action {
        PendingConfirmAction::DeleteProject(_) => (
            String::from("删除工作区"),
            String::from(
                "确定移除该工作区吗？其中的对话将移入默认工作区，本地磁盘文件不会被删除。",
            ),
            String::from("删除工作区"),
        ),
        PendingConfirmAction::ArchiveAllProjectConversations(_) => (
            String::from("归档全部对话"),
            String::from("确定将该工作区下的全部活跃对话移入归档吗？"),
            String::from("归档全部"),
        ),
        PendingConfirmAction::ArchiveRunningConversation(_) => (
            String::from("归档运行中的对话"),
            String::from("该对话正在运行中，确定要将其归档吗？"),
            String::from("仍要归档"),
        ),
        PendingConfirmAction::DeleteConversation(_) => (
            String::from("删除会话"),
            String::from("确定删除该会话吗？此操作不可撤销。"),
            String::from("删除会话"),
        ),
        PendingConfirmAction::DeleteTask { message, .. } => (
            String::from("删除任务"),
            message.clone(),
            String::from("删除任务"),
        ),
        PendingConfirmAction::DeleteMilestone { message, .. } => (
            String::from("删除里程碑"),
            message.clone(),
            String::from("删除里程碑"),
        ),
        PendingConfirmAction::DeleteAsset { seen, message } => (
            format!("删除{}？", this_asset(seen.current.content.kind())),
            message.clone(),
            String::from("删除"),
        ),
        PendingConfirmAction::DropNewAsset { kind, .. } => (
            format!("放弃{}？", this_asset(*kind)),
            String::from("你写的内容还没保存，放弃后不能恢复。"),
            String::from("放弃"),
        ),
        PendingConfirmAction::RemoveNode { name, edges, .. } => (
            format!("删除节点“{name}”？"),
            format!("相关的 {edges} 条连线也会删除。"),
            String::from("删除"),
        ),
        PendingConfirmAction::ArchiveTask { message, .. } => (
            String::from("归档任务"),
            message.clone(),
            String::from("归档"),
        ),
        PendingConfirmAction::EndWorktree {
            end: end @ (WorktreeEnd::Delete | WorktreeEnd::Remove),
            shared_with,
            ..
        } if !shared_with.is_empty() => keep_worktree_copy(*end, shared_with),
        PendingConfirmAction::EndWorktree { end, left, .. } => match left {
            Ok(unfinished) => end_worktree_copy(*end, unfinished.as_deref()),
            Err(error) => leave_worktree_copy(*end, error),
        },
        PendingConfirmAction::GitDiscardFile(path) => (
            String::from("放弃文件更改"),
            format!("确定放弃 `{path}` 的未暂存修改吗？该文件中的未提交改动将永久丢失。"),
            String::from("放弃更改"),
        ),
        PendingConfirmAction::GitRevertHunk { path, hunk_index } => (
            String::from("还原代码块"),
            format!(
                "确定还原 `{path}` 的第 #{} 处变更块吗？此操作不可撤销。",
                hunk_index + 1
            ),
            String::from("还原块"),
        ),
        PendingConfirmAction::DeleteWorkspaceFile(path) => (
            String::from("删除工作区文件"),
            format!("确定从磁盘删除文件 `{path}` 吗？此操作不可撤销。"),
            String::from("删除文件"),
        ),
        PendingConfirmAction::DeleteWorkspaceDir(path) => (
            String::from("删除文件夹"),
            format!("确定从磁盘删除文件夹 `{path}` 及其全部内容吗？此操作不可撤销。"),
            String::from("删除文件夹"),
        ),
        PendingConfirmAction::DeleteProviderProfile(id) => (
            String::from("删除模型服务"),
            format!("确定删除模型服务配置 `{id}` 及其系统钥匙串凭据吗？"),
            String::from("删除配置"),
        ),
        PendingConfirmAction::DeleteMcpServer { name, .. } => (
            String::from("删除 MCP 服务"),
            format!("确定移除 MCP 服务 `{name}` 吗？"),
            String::from("删除服务"),
        ),
        PendingConfirmAction::DeleteHookRule { id, .. } => (
            String::from("删除 Hook 规则"),
            format!("确定删除生命周期 Hook `{id}` 吗？"),
            String::from("删除规则"),
        ),
        PendingConfirmAction::DeleteGlobalSkill(name) => (
            String::from("删除全局技能"),
            format!("确定删除全局技能 `/{name}` 吗？"),
            String::from("删除技能"),
        ),
        PendingConfirmAction::DeleteMemory { message, .. } => (
            String::from("删除这条记忆？"),
            message.clone(),
            String::from("删除"),
        ),
        PendingConfirmAction::DropNewMemory => (
            String::from("放弃这条记忆？"),
            String::from("你写的内容还没保存，放弃后不能恢复。"),
            String::from("放弃"),
        ),
        PendingConfirmAction::DeleteAutomation { is_running, .. } => (
            String::from("删除自动化"),
            String::from(if *is_running {
                "这个自动化正在运行，删除会终止这次运行。运行记录也会删除，会话会保留。此操作不可撤销。"
            } else {
                "确定删除这个自动化和它的运行记录吗？会话会保留。此操作不可撤销。"
            }),
            String::from("删除自动化"),
        ),
        PendingConfirmAction::EndRun(_) => (
            String::from("终止运行"),
            String::from("终止后这次运行不能继续。已经做的改动和会话会保留。"),
            String::from("终止运行"),
        ),
        PendingConfirmAction::DeleteCustomProfile(name) => (
            String::from("删除自定义配置"),
            format!("确定删除自定义配置 `{}` 吗？", agent_label(store, name)),
            String::from("删除配置"),
        ),
        PendingConfirmAction::DeletePermissionRule(id) => (
            String::from("删除权限规则"),
            format!("确定删除权限规则 `{id}` 吗？"),
            String::from("删除规则"),
        ),
        PendingConfirmAction::UninstallPlugin(id) => (
            String::from("卸载扩展插件"),
            format!("确定卸载扩展 `{id}` 吗？"),
            String::from("卸载插件"),
        ),
        PendingConfirmAction::RemoteRevokeDevice(device_id) => (
            String::from("撤销已授权设备"),
            format!("确定撤销设备 `{device_id}` 的远程访问权限吗？"),
            String::from("撤销授权"),
        ),
        PendingConfirmAction::DiscardUnsavedFileAndSelect(path) => (
            String::from("放弃未保存更改"),
            format!("当前文件有未保存修改，确定放弃并切换到 `{path}` 吗？"),
            String::from("放弃并切换"),
        ),
        PendingConfirmAction::ConfirmCloseWindow(_) => (
            String::from("确认关闭窗口"),
            String::new(),
            String::from("仍要关闭"),
        ),
        PendingConfirmAction::GitStashPop(index) => (
            String::from("弹出暂存记录"),
            match index {
                Some(idx) => format!("确定弹出并应用暂存记录 `stash@{{{idx}}}` 吗？"),
                None => String::from("确定弹出并应用最近一条暂存记录吗？"),
            },
            String::from("弹出暂存"),
        ),
        PendingConfirmAction::MergeSubagentWorktree(id) => (
            String::from("合并子代理工作树"),
            format!("确定将子代理 `{id}` 的独立工作树变更合并回当前工作区吗？"),
            String::from("合并工作树"),
        ),
        PendingConfirmAction::CleanupSubagentWorktree(id) => (
            String::from("清理子代理工作树"),
            format!("确定清理子代理 `{id}` 的独立工作树吗？未合并的隔离变更将被丢弃。"),
            String::from("清理工作树"),
        ),
        PendingConfirmAction::DeleteUserPlugin(id) => (
            String::from("删除用户插件"),
            format!("确定卸载并删除用户插件 `{id}` 的磁盘文件吗？此操作不可撤销。"),
            String::from("删除插件"),
        ),
    }
}

pub(crate) fn split_toast_copy(tone: ToastTone, message: &str) -> (String, Option<String>) {
    let trimmed = message.trim();
    if tone == ToastTone::Danger {
        let normalized = trimmed
            .strip_prefix("agent error: ")
            .unwrap_or(trimmed)
            .trim();
        if let Some((raw_code, raw_detail)) = normalized.split_once(':') {
            let code = raw_code.trim();
            let detail = raw_detail.trim();
            let is_dot_code = !code.is_empty()
                && code.contains('.')
                && code
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
            if is_dot_code && !detail.is_empty() {
                let title = crate::store::failure_kind_label(code).unwrap_or("执行失败");
                return (String::from(title), Some(detail.to_owned()));
            }
        }
    }
    if let Some((head, tail)) = trimmed.split_once('\n') {
        let head = head.trim();
        let tail = tail.trim();
        if !head.is_empty() && !tail.is_empty() {
            return (head.to_owned(), Some(tail.to_owned()));
        }
    }
    (trimmed.to_owned(), None)
}
