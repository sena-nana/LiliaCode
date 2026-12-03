use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use lilia_harness::{BrowserScope, ProviderConnectionTestResult};
use nana_ui::runtime::view::{Store, StorePath, entity_ref, store, widget, with_refs};
use nana_ui::runtime::{
    ActionId, Activate, AppContext, Breadcrumb, BreadcrumbItem, BreadcrumbTone, ControlSize,
    DesktopShell, DocumentId, Entity, FrameworkError, IconButton, LengthSpec, MountedView,
    NodeStyle, PositionSpec, Stack, WorkspaceModel, WorkspaceMutation,
};
use nana_ui::theme::{ThemeAppearance, space};
use nana_ui::{ButtonKind, Icon, RegionId};

use crate::panels::{
    build_center_stage, build_command_palette_overlay, build_left_rail, build_toast_overlay,
};
use crate::store::{
    SettingsSection, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
    effective_open_right_cards,
};

const TITLE_BREADCRUMB_WIDTH: f32 = 440.0;
const SIDEBAR_WIDTH_PX: f32 = 240.0;
pub(crate) const INSPECTOR_MIN_WIDTH_PX: f32 = 280.0;
pub(crate) const INSPECTOR_MAX_WIDTH_PX: f32 = 760.0;
pub(crate) const INSPECTOR_OVERVIEW_WIDTH_PX: u32 = 320;

pub(crate) fn default_detail_width_for_viewport(viewport_width_px: f32) -> u32 {
    (viewport_width_px * 0.44).clamp(380.0, 640.0).round() as u32
}

#[derive(Debug)]
pub enum DesktopMessage {
    DispatchAction(ActionId),
    SelectTab(WorkbenchTab),
    OpenActivityDetail {
        tab: WorkbenchTab,
        focus_id: Option<String>,
    },
    BackToActivityOverview,
    ToggleRightCard(WorkbenchTab),
    CloseRightCard(WorkbenchTab),
    ToggleOverviewSection(&'static str),
    SelectProject(String),
    SelectTask(String),
    PickProjectFolder,
    OpenProjectFolder(String),
    NewTaskInProject(String),
    ToggleProjectCollapse(String),
    SelectSettingsSection(SettingsSection),
    ApplyProviderPreset(&'static str),
    SelectWorkspaceFile(String),
    RefreshWorkspaceFiles,
    ToggleDiffLayout,
    DismissToast,
    ToggleCommandPalette,
    CloseCommandPalette,
    NavigateCommandPalette(i32),
    ConfirmCommandPalette,
    ExecuteCommandPaletteAction(ActionId),
    PickComposerAttachments,
    AttachComposerFiles(Vec<PathBuf>),
    PasteClipboardAttachments,
    RemoveComposerAttachment(String),
    SelectMentionFile(String),
    ExecuteSlashCommand(String),
    SetTheme(ThemeAppearance),
    ToggleSidebar,
    ToggleInspector,
    ResizeInspector(f32),
    RefreshDiff,
    RefreshRuntime,
    ScaffoldPlugin,
    ValidatePlugin(String),
    ReloadPlugin(String),
    SaveProviderProfile,
    EditProviderProfile(String),
    DeleteProviderProfile(String),
    SetDefaultProvider(String),
    TestProviderConnection(Option<String>),
    ProviderConnectionTested {
        label: String,
        result: ProviderConnectionTestResult,
    },
    ImportEnvProvider(String),
    ResetProviderForm,
    SubmitPrompt,
    StreamReasoningDelta {
        task_id: String,
        delta: String,
    },
    StreamTextDelta {
        task_id: String,
        delta: String,
    },
    StreamStatusNote {
        task_id: String,
        note: String,
    },
    TurnFinished {
        task_id: String,
        status_note: Option<String>,
        error: Option<String>,
        cancelled: bool,
    },
    StopGeneration,
    TogglePlanMode,
    CompactActiveSession,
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
    ApplyLaunchRequest(lilia_platform::launcher::LaunchRequest),
    StartRenameProject(String),
    StartRenameTask(String),
    CommitRename,
    CancelRename,
    DeleteProject(String),
    DeleteTask(String),
    ResolveApproval {
        session_id: String,
        turn_id: String,
        action_id: String,
        version: u64,
        approved: bool,
    },
    BrowserTakeOver(BrowserScope),
    BrowserResumeAgent(BrowserScope),
    BrowserCloseTab(BrowserScope),
    BrowserRejectHostRequest(u64),
    RemoteToggleHost,
    RemoteStartPairing,
    RemoteCancelPairing,
    RemoteRevokeDevice(String),
    SetDraftMcpTransport(&'static str),
    SaveMcpServer,
    EditMcpServer(String),
    ToggleMcpServer {
        name: String,
        scope: String,
        enabled: bool,
    },
    DeleteMcpServer {
        name: String,
        scope: String,
    },
    SetDraftHookEvent(&'static str),
    SaveHookRule,
    ToggleHookRule {
        id: String,
        scope: String,
        enabled: bool,
    },
    DeleteHookRule {
        id: String,
        scope: String,
    },
    CreateGlobalSkill,
    DeleteGlobalSkill(String),
    UseSkillInComposer(String),
    SelectWebSearchProvider(&'static str),
    SaveWebSearchConfig,
    // M9 Files editor
    MarkWorkspaceFileDirty,
    SaveWorkspaceFile,
    ToggleNewFileForm,
    CreateWorkspaceFile,
    DeleteWorkspaceFile(String),
    // M9 Diff review & commit
    SetDiffViewStaged(bool),
    GitStageFile(String),
    GitUnstageFile(String),
    GitDiscardFile(String),
    GitStageHunk {
        path: String,
        hunk_index: usize,
    },
    GitUnstageHunk {
        path: String,
        hunk_index: usize,
    },
    GitRevertHunk {
        path: String,
        hunk_index: usize,
    },
    GitCommitChanges,
    // M9 Dual-Track Terminal
    SetTerminalSubtab(&'static str),
    PtySpawnTab,
    PtySelectTab(String),
    PtyCloseTab(String),
    PtySendInput {
        session_id: String,
        bytes: Vec<u8>,
    },
    PtySendCommandLine,
    PtySendInterrupt,
    PtyResize {
        session_id: String,
        cols: u16,
        rows: u16,
    },
    PtyOutputUpdated(String),
    LiveTerminalChunkReceived {
        call_id: String,
        is_stderr: bool,
        text: String,
        elapsed_ms: u64,
    },
    CancelActiveAgentTerminal,
    // M9 Browser controls & HostRequest approve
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
    // M10 Subagent abort, Trajectory, LSP Diagnostics, Memories, Automations, Legacy Import, System Tray
    SetSubagentsSubtab(&'static str),
    ExportTrajectoryJsonl,
    LspDiagnosticsUpdated {
        project_id: String,
        diagnostics: Vec<crate::store::LspDiagnosticRow>,
    },
    AbortSubagent(String),
    ToggleSubagentTranscript(String),
    SetDraftPluginKind(&'static str),
    SetDraftMemoryScope(&'static str),
    SaveMemory,
    EditMemory(String),
    CancelEditMemory,
    DeleteMemory(String),
    SaveAutomation,
    EditAutomation(String),
    CancelEditAutomation,
    ToggleAutomation {
        id: String,
        enabled: bool,
    },
    RunAutomationNow(String),
    DeleteAutomation(String),
    AutomationTickCompleted {
        runs: Vec<lilia_harness::AutomationRunRecord>,
        error: Option<String>,
    },
    SetDraftProfileBaseMode(&'static str),
    SaveCustomProfile,
    EditCustomProfile(String),
    ActivateCustomProfile(String),
    DeleteCustomProfile(String),
    PickLegacyDbFile,
    LegacyDbPicked(String),
    PreviewLegacyImport,
    ExecuteLegacyImport,
    TrayEventReceived(lilia_platform::tray::TrayEvent),
    #[cfg(debug_assertions)]
    AgentDebug(crate::agent_debug::DebugRequestEnvelope),
}

pub fn workspace_model_state(
    sidebar_visible: bool,
    inspector_visible: bool,
    inspector_width_px: f32,
) -> WorkspaceModel {
    let mut model = WorkspaceModel::new();
    model.update(
        WorkspaceMutation::SetRegionSize(RegionId::Resources, SIDEBAR_WIDTH_PX),
        Duration::ZERO,
    );
    model.update(
        WorkspaceMutation::SetRegionVisible(RegionId::Resources, sidebar_visible),
        Duration::ZERO,
    );
    model.update(
        WorkspaceMutation::SetRegionSize(
            RegionId::Inspector,
            inspector_width_px.clamp(INSPECTOR_MIN_WIDTH_PX, INSPECTOR_MAX_WIDTH_PX),
        ),
        Duration::ZERO,
    );
    model.update(
        WorkspaceMutation::SetRegionVisible(RegionId::Inspector, inspector_visible),
        Duration::ZERO,
    );
    model
}

pub fn compute_breadcrumb_items(store: Store<WorkbenchStore>) -> Vec<BreadcrumbItem> {
    let active_tab = store.active_tab().get_untracked();
    if active_tab == WorkbenchTab::Settings {
        let section = store.active_settings_section().get_untracked();
        return vec![
            BreadcrumbItem::new("LiliaCode").tone(BreadcrumbTone::Parent),
            BreadcrumbItem::new("设置").tone(BreadcrumbTone::Parent),
            BreadcrumbItem::new(section.label_zh()).tone(BreadcrumbTone::Current),
        ];
    }
    if active_tab == WorkbenchTab::Plugins {
        return vec![
            BreadcrumbItem::new("LiliaCode").tone(BreadcrumbTone::Parent),
            BreadcrumbItem::new("插件与扩展").tone(BreadcrumbTone::Current),
        ];
    }

    let project_id = store.active_project_id().get_untracked();
    let task_id = store.active_task_id().get_untracked();
    let project_name = store
        .projects()
        .get_untracked()
        .into_iter()
        .find(|row| row.id == project_id)
        .map(|row| row.name);
    let task_title = store
        .tasks()
        .get_untracked()
        .into_iter()
        .find(|row| row.id == task_id)
        .map(|row| row.title);

    match (project_name, task_title) {
        (Some(project), Some(task)) => vec![
            BreadcrumbItem::new("LiliaCode").tone(BreadcrumbTone::Parent),
            BreadcrumbItem::new(project).tone(BreadcrumbTone::Parent),
            BreadcrumbItem::new(task).tone(BreadcrumbTone::Current),
        ],
        (Some(project), None) => vec![
            BreadcrumbItem::new("LiliaCode").tone(BreadcrumbTone::Parent),
            BreadcrumbItem::new(project).tone(BreadcrumbTone::Current),
        ],
        (None, Some(task)) => vec![
            BreadcrumbItem::new("LiliaCode").tone(BreadcrumbTone::Parent),
            BreadcrumbItem::new(task).tone(BreadcrumbTone::Current),
        ],
        (None, None) => vec![
            BreadcrumbItem::new("LiliaCode").tone(BreadcrumbTone::Parent),
            BreadcrumbItem::new("新对话").tone(BreadcrumbTone::Current),
        ],
    }
}

pub fn mount_workbench_view(
    cx: &mut AppContext,
    document: DocumentId,
    initial_state: WorkbenchStore,
) -> Result<(MountedView, Store<WorkbenchStore>), FrameworkError> {
    let (mounted, store, _breadcrumb) =
        mount_workbench_view_with_handles(cx, document, initial_state)?;
    Ok((mounted, store))
}

pub fn mount_workbench_view_with_handles(
    cx: &mut AppContext,
    document: DocumentId,
    initial_state: WorkbenchStore,
) -> Result<(MountedView, Store<WorkbenchStore>, Entity<Breadcrumb>), FrameworkError> {
    let store_slot = std::cell::Cell::new(None);
    let initial_model = workspace_model_state(
        initial_state.sidebar_visible,
        false,
        initial_state.inspector_width_px as f32,
    );

    let (mounted, breadcrumb) = cx.mount_view_root(document, || {
        let store = store(initial_state);
        store_slot.set(Some(store));

        let breadcrumb_ref = entity_ref::<Breadcrumb>();

        let sidebar_toggle = widget(
            IconButton::new(Icon::Sidebar, "")
                .kind(ButtonKind::Text)
                .size(ControlSize::Small),
        )
        .label(move || {
            if store.sidebar_visible().get() {
                Arc::<str>::from("隐藏会话栏")
            } else {
                Arc::<str>::from("显示会话栏")
            }
        })
        .tooltip(move || {
            if store.sidebar_visible().get() {
                Some(Arc::<str>::from("隐藏会话栏"))
            } else {
                Some(Arc::<str>::from("显示会话栏"))
            }
        })
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::ToggleSidebar);
        });

        let title_leading = widget(Stack::row(space::XS)).children(sidebar_toggle);
        let title_center = widget(Breadcrumb::new()).entity_ref(breadcrumb_ref);

        let card_toggles = {
            const CARD_TABS: [(WorkbenchTab, Icon, &str); 6] = [
                (
                    WorkbenchTab::Conversation,
                    nana_ui::icons_tabler::ACTIVITY,
                    "活动概览",
                ),
                (
                    WorkbenchTab::Diff,
                    nana_ui::icons_tabler::FILE_DIFF,
                    "代码变更",
                ),
                (
                    WorkbenchTab::Files,
                    nana_ui::icons_tabler::FILES,
                    "工作区文件",
                ),
                (
                    WorkbenchTab::Terminal,
                    nana_ui::icons_tabler::TERMINAL_2,
                    "终端记录",
                ),
                (
                    WorkbenchTab::Subagents,
                    nana_ui::icons_tabler::CPU,
                    "子代理",
                ),
                (
                    WorkbenchTab::Browser,
                    nana_ui::icons_tabler::WORLD,
                    "浏览器",
                ),
            ];

            widget(Stack::row(2.0).align(nana_ui::runtime::AlignSpec::Center))
                .visible(move || !store.active_tab().get().is_full_page())
                .with(|row| {
                    for (card_tab, icon, label) in CARD_TABS {
                        row.add(
                            widget(
                                IconButton::new(icon, label)
                                    .kind(ButtonKind::Text)
                                    .size(ControlSize::Small)
                                    .with_tooltip(label),
                            )
                            .bind(move |button| {
                                button.kind =
                                    if effective_open_right_cards(store).contains(&card_tab) {
                                        ButtonKind::Selected
                                    } else {
                                        ButtonKind::Text
                                    };
                            })
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::ToggleRightCard(card_tab));
                            }),
                        );
                    }
                })
        };

        let theme_toggle = widget(
            IconButton::new(nana_ui::icons_tabler::SUN, "")
                .kind(ButtonKind::Text)
                .size(ControlSize::Small),
        )
        .label(move || {
            if store.theme_name().get() == "dark" {
                Arc::<str>::from("切换浅色外观")
            } else {
                Arc::<str>::from("切换深色外观")
            }
        })
        .icon(move || {
            if store.theme_name().get() == "dark" {
                nana_ui::icons_tabler::SUN
            } else {
                nana_ui::icons_tabler::MOON
            }
        })
        .tooltip(move || {
            if store.theme_name().get() == "dark" {
                Some(Arc::<str>::from("切换浅色外观"))
            } else {
                Some(Arc::<str>::from("切换深色外观"))
            }
        })
        .on_cx(move |_, _: &Activate, cx| {
            let next = if store.theme_name().get_untracked() == "dark" {
                ThemeAppearance::Light
            } else {
                ThemeAppearance::Dark
            };
            cx.dispatch_program_all(DesktopMessage::SetTheme(next));
        });

        let palette_toggle = widget(
            IconButton::new(nana_ui::icons_tabler::SEARCH, "命令面板")
                .kind(ButtonKind::Text)
                .size(ControlSize::Small)
                .with_tooltip("命令面板 (Ctrl+K)"),
        )
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::ToggleCommandPalette);
        });

        let title_trailing = widget(
            Stack::row(space::SM).align(nana_ui::runtime::AlignSpec::Center),
        )
        .children((palette_toggle, card_toggles, theme_toggle));

        let left_rail = build_left_rail(store);
        let center_stage = build_center_stage(store);
        let toast_overlay = build_toast_overlay(store);
        let command_palette_overlay = build_command_palette_overlay(store);

        let mut shell_style = NodeStyle::default();
        {
            let layout = Arc::make_mut(&mut shell_style.layout);
            layout.flex_grow = Some(1.0);
            layout.flex_shrink = Some(1.0);
            layout.min_height = Some(LengthSpec::Px(0.0));
            layout.min_width = Some(LengthSpec::Px(0.0));
        }

        let shell = widget(
            DesktopShell::from_model(initial_model)
                .title("LiliaCode")
                .title_center_width(TITLE_BREADCRUMB_WIDTH)
                .title_window_controls(false)
                .workspace_corners(true)
                .style(shell_style),
        )
        .bind(move |shell| {
            let sidebar_visible = store.sidebar_visible().get();
            let inspector_width = store.inspector_width_px().get() as f32;
            shell.model = workspace_model_state(sidebar_visible, false, inspector_width);
        })
        .title_leading(title_leading)
        .title_center(title_center)
        .title_trailing(title_trailing)
        .navigation(left_rail)
        .primary(center_stage);

        let root = widget(
            Stack::fill_column(0.0)
                .min_width(LengthSpec::Px(0.0))
                .min_height(LengthSpec::Px(0.0))
                .with_layout(|layout| {
                    layout.position = PositionSpec::Relative;
                }),
        )
        .children((shell, command_palette_overlay, toast_overlay));

        with_refs(root, breadcrumb_ref)
    })?;

    let store = store_slot.get().expect("workbench store initialized");
    cx.set_breadcrumb_items(breadcrumb, compute_breadcrumb_items(store))?;

    Ok((mounted, store, breadcrumb))
}
