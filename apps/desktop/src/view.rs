use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use lilia_harness::{BrowserScope, ProviderConnectionTestResult};
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    Store, StorePath, button, entity_ref, provide, store, widget, with_refs,
};
use nana_ui::runtime::{
    ActionId, ActionMenu, ActionMenuItem, Activate, AppContext, Breadcrumb, BreadcrumbItem,
    BreadcrumbTone, CommandPalette, CommandPaletteEvent, CommandPaletteItem, ConfirmDialog,
    ConfirmIntent, ControlSize, DesktopShell, DialogToggled, DocumentId, Entity, FrameworkError,
    Icon, IconButton, LanguageTag, LayoutBox, LengthSpec, MenuItemMark, MountedView, NodeStyle,
    OverlayChanged, OverlayClosing, OverlayHost, PanelInsets, PopoverAlignment, PopoverPlacement,
    Stack, TITLE_BAR_HEIGHT, Toast, ToastDismissed, ToastTone, WorkspaceModel, WorkspaceMutation,
};
use nana_ui::theme::{ThemeAppearance, space};
use nana_ui::{
    ButtonKind, Icon as BuiltinIcon, RegionId, RegionRole, RegionState, WorkspaceLayout,
};

use crate::panels::{build_center_stage, build_left_rail};
use crate::store::{
    SettingsSection, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab, effective_right_panel,
};

const TITLE_BREADCRUMB_WIDTH: f32 = 420.0;
const TOAST_MAX_WIDTH: f32 = 420.0;
const DEFAULT_TOAST_VIEWPORT: (f32, f32) = (1280.0, 800.0);
const SIDEBAR_WIDTH_PX: f32 = 240.0;
pub(crate) const INSPECTOR_MIN_WIDTH_PX: f32 = 300.0;
pub(crate) const INSPECTOR_MAX_WIDTH_PX: f32 = 820.0;

pub(crate) fn default_detail_width_for_viewport(viewport_width_px: f32) -> u32 {
    (viewport_width_px * 0.44).clamp(400.0, 660.0).round() as u32
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingConfirmAction {
    DeleteProject(String),
    DeleteTask(String),
    GitDiscardFile(String),
    GitRevertHunk { path: String, hunk_index: usize },
    DeleteWorkspaceFile(String),
    DeleteProviderProfile(String),
    DeleteMcpServer { name: String, scope: String },
    DeleteHookRule { id: String, scope: String },
    DeleteGlobalSkill(String),
    DeleteMemory(String),
    DeleteAutomation(String),
    DeleteCustomProfile(String),
    RemoteRevokeDevice(String),
}

#[derive(Debug)]
pub enum DesktopMessage {
    RequestConfirm(PendingConfirmAction),
    ConfirmPendingAction,
    CancelPendingAction,
    OpenCommandPalette,
    CloseCommandPalette,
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

pub struct MountedWorkbenchHandles {
    pub mounted: MountedView,
    pub store: Store<WorkbenchStore>,
    pub breadcrumb: Entity<Breadcrumb>,
    pub shell: Entity<DesktopShell>,
    pub toast: Entity<Toast>,
    pub confirm_dialog: Entity<ConfirmDialog>,
    pub command_palette: Entity<CommandPalette>,
    pub targets: crate::target_ids::TargetRegistry,
}

pub fn toast_tone_from_str(tone: &str) -> ToastTone {
    match tone {
        "success" => ToastTone::Success,
        "warning" => ToastTone::Warning,
        "danger" | "error" => ToastTone::Danger,
        _ => ToastTone::Info,
    }
}

pub fn sync_toast_overlay(
    cx: &mut AppContext,
    shell: Entity<DesktopShell>,
    toast: Entity<Toast>,
    store: Store<WorkbenchStore>,
    retrigger: bool,
    viewport_size: (f32, f32),
) -> Result<(), FrameworkError> {
    let Some(status_id) = cx.read(shell, |s| s.status)? else {
        return Ok(());
    };
    let status_host = Entity::<OverlayHost>::from_stable_id(status_id);
    let visible = store.toast_visible().get_untracked();
    if visible {
        let message = store.toast_message().get_untracked();
        let tone = toast_tone_from_str(&store.toast_tone().get_untracked());
        let timeout = if tone == ToastTone::Danger {
            None
        } else {
            Some(Duration::from_secs(4))
        };
        let status_box = cx
            .world()
            .layout_box(status_id)
            .filter(|box_rect| box_rect.width > 0.0 && box_rect.height > 0.0)
            .unwrap_or(LayoutBox {
                x: 0.0,
                y: 0.0,
                width: viewport_size.0,
                height: viewport_size.1,
            });
        let primary_box = cx
            .read(shell, |s| s.primary)?
            .and_then(|id| cx.world().layout_box(id))
            .filter(|box_rect| box_rect.width > 0.0 && box_rect.height > 0.0);
        let toast_viewport = match primary_box {
            Some(primary) => LayoutBox {
                x: primary.x,
                y: status_box.y,
                width: primary.width,
                height: status_box.height,
            },
            None => status_box,
        };
        let active = cx
            .world()
            .overlay_host(status_host.stable_id())
            .and_then(|state| state.active);
        if active == Some(toast.stable_id()) && retrigger {
            cx.update_component(toast, |t, _| {
                t.timeout = None;
            })?;
            let _ = cx.dismiss_overlay(status_host);
        } else if active.is_none() {
            cx.update_component(toast, |t, _| {
                t.timeout = None;
            })?;
        }
        cx.update_component(toast, |t, _| {
            t.title = Arc::from(message);
            t.tone = tone;
            t.dismissible = true;
            t.timeout = timeout;
            t.place_in(
                toast_viewport,
                PopoverAlignment::Center,
                TOAST_MAX_WIDTH,
                PanelInsets {
                    top: TITLE_BAR_HEIGHT + space::MD,
                    right: space::LG,
                    bottom: space::PAGE,
                    left: space::LG,
                },
            );
        })?;
        let active = cx
            .world()
            .overlay_host(status_host.stable_id())
            .and_then(|state| state.active);
        if active != Some(toast.stable_id()) || retrigger {
            cx.activate_overlay(status_host, toast)?;
        }
    } else {
        cx.update_component(toast, |t, _| {
            t.timeout = None;
        })?;
        let active = cx
            .world()
            .overlay_host(status_host.stable_id())
            .and_then(|state| state.active);
        if active.is_some() {
            cx.dismiss_overlay(status_host)?;
        }
    }
    Ok(())
}

pub fn workspace_model_state(
    sidebar_visible: bool,
    inspector_visible: bool,
    inspector_width_px: f32,
) -> WorkspaceModel {
    let layout = WorkspaceLayout::new([
        RegionState::new(RegionId::Resources, RegionRole::Resources)
            .size(SIDEBAR_WIDTH_PX)
            .min_size(180.0)
            .max_size(360.0)
            .collapsible(true)
            .resizable(true),
        RegionState::new(RegionId::Primary, RegionRole::Primary),
        RegionState::new(RegionId::Inspector, RegionRole::Inspector)
            .size(inspector_width_px.clamp(INSPECTOR_MIN_WIDTH_PX, INSPECTOR_MAX_WIDTH_PX))
            .min_size(INSPECTOR_MIN_WIDTH_PX)
            .max_size(INSPECTOR_MAX_WIDTH_PX)
            .collapsible(true)
            .resizable(true),
    ])
    .expect("valid desktop workspace layout");
    let mut model = WorkspaceModel::with_layout(layout);
    model.update(
        WorkspaceMutation::SetRegionVisible(RegionId::Resources, sidebar_visible),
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
            BreadcrumbItem::new("设置").tone(BreadcrumbTone::Parent),
            BreadcrumbItem::new(section.label_zh()).tone(BreadcrumbTone::Current),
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
            BreadcrumbItem::new(project).tone(BreadcrumbTone::Parent),
            BreadcrumbItem::new(task).tone(BreadcrumbTone::Current),
        ],
        (Some(project), None) => vec![BreadcrumbItem::new(project).tone(BreadcrumbTone::Current)],
        (None, Some(task)) => vec![BreadcrumbItem::new(task).tone(BreadcrumbTone::Current)],
        (None, None) => vec![BreadcrumbItem::new("新对话").tone(BreadcrumbTone::Current)],
    }
}

pub fn mount_workbench_view(
    cx: &mut AppContext,
    document: DocumentId,
    initial_state: WorkbenchStore,
) -> Result<(MountedView, Store<WorkbenchStore>), FrameworkError> {
    let handles = mount_workbench_view_with_handles(cx, document, initial_state)?;
    Ok((handles.mounted, handles.store))
}

pub fn mount_workbench_view_with_handles(
    cx: &mut AppContext,
    document: DocumentId,
    initial_state: WorkbenchStore,
) -> Result<MountedWorkbenchHandles, FrameworkError> {
    cx.set_default_language(LanguageTag::new("zh-CN"));
    let store_slot = std::cell::Cell::new(None);
    let initial_inspector_visible =
        initial_state.inspector_visible && !initial_state.active_tab.is_full_page();
    let initial_toast_visible = initial_state.toast_visible;
    let initial_model = workspace_model_state(
        initial_state.sidebar_visible,
        initial_inspector_visible,
        initial_state.inspector_width_px as f32,
    );
    let targets = crate::target_ids::TargetRegistry::new();
    let provide_targets = targets.clone();

    let (mounted, (breadcrumb, shell, toast, confirm_dialog, command_palette)) =
        cx.mount_view_root(document, || {
            provide(provide_targets);
            let store = store(initial_state);
            store_slot.set(Some(store));

            let breadcrumb_ref = entity_ref::<Breadcrumb>();
            let shell_ref = entity_ref::<DesktopShell>();
            let toast_ref = entity_ref::<Toast>();
            let confirm_ref = entity_ref::<ConfirmDialog>();
            let palette_ref = entity_ref::<CommandPalette>();

        let sidebar_toggle = widget(
            IconButton::new(BuiltinIcon::Sidebar, "")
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

        let is_panel_open = move |panel: WorkbenchTab| {
            store.inspector_visible().get()
                && !store.active_tab().get().is_full_page()
                && effective_right_panel(store) == panel
        };

        let diff_toggle = crate::target_ids::bind_target(
            widget(
                IconButton::new(tabler::FILE_DIFF, "代码变更")
                    .kind(ButtonKind::Text)
                    .size(ControlSize::Small)
                    .with_tooltip("代码变更"),
            )
            .bind(move |button| {
                button.kind = if is_panel_open(WorkbenchTab::Diff) {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Text
                };
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::ToggleRightPanel(WorkbenchTab::Diff));
            }),
            crate::target_ids::TAB_DIFF,
        );

        let terminal_toggle = crate::target_ids::bind_target(
            widget(
                IconButton::new(tabler::TERMINAL_2, "终端")
                    .kind(ButtonKind::Text)
                    .size(ControlSize::Small)
                    .with_tooltip("终端"),
            )
            .bind(move |button| {
                button.kind = if is_panel_open(WorkbenchTab::Terminal) {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Text
                };
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::ToggleRightPanel(WorkbenchTab::Terminal));
            }),
            crate::target_ids::TAB_TERMINAL,
        );

        let more_menu = {
            const MORE_PANELS: [(WorkbenchTab, Icon, &str); 3] = [
                (WorkbenchTab::Files, tabler::FILES, "工作区文件"),
                (WorkbenchTab::Subagents, tabler::CPU, "子代理与轨迹"),
                (WorkbenchTab::Browser, tabler::WORLD, "浏览器"),
            ];
            widget(
                ActionMenu::new()
                    .trigger_icon(tabler::DOTS, "更多工具")
                    .bare_trigger(true)
                    .compact_trigger(true)
                    .placement(PopoverPlacement::Bottom),
            )
            .with(|menu| {
                for (panel, icon, label) in MORE_PANELS {
                    menu.add(
                        widget(ActionMenuItem::new(label).leading(icon))
                            .bind(move |item| {
                                item.mark = MenuItemMark::Check(is_panel_open(panel));
                            })
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::ToggleRightPanel(panel));
                            }),
                    );
                }
                menu.add(
                    widget(ActionMenuItem::new("切换外观").leading(tabler::SUN))
                        .bind(move |item| {
                            let is_dark = store.theme_name().get() == "dark";
                            item.label = Arc::from(if is_dark {
                                "切换浅色外观"
                            } else {
                                "切换深色外观"
                            });
                            item.leading = Some(if is_dark { tabler::SUN } else { tabler::MOON });
                        })
                        .on_cx(move |_, _: &Activate, cx| {
                            let next = if store.theme_name().get_untracked() == "dark" {
                                ThemeAppearance::Light
                            } else {
                                ThemeAppearance::Dark
                            };
                            cx.dispatch_program_all(DesktopMessage::SetTheme(next));
                        }),
                );
            })
        };

        let title_trailing =
            widget(Stack::row(space::XS).align(nana_ui::runtime::AlignSpec::Center))
                .visible(move || !store.active_tab().get().is_full_page())
                .children((diff_toggle, terminal_toggle, more_menu));

        let left_rail = build_left_rail(store);
        let center_stage = build_center_stage(store);
        let right_rail = crate::panels::build_right_rail(store);

        let status_toast = widget(
            Toast::new("", ToastTone::Info)
                .dismissible(true)
                .close_label("关闭提示"),
        )
        .entity_ref(toast_ref)
        .on_cx(|_, _: &ToastDismissed, cx| {
            cx.dispatch_program_all(DesktopMessage::DismissToast);
        });

        let confirm_dialog = widget(
            ConfirmDialog::new("", "")
                .danger(true)
                .cancel_label("取消"),
        )
        .entity_ref(confirm_ref)
        .open(move || store.confirm_open().get())
        .bind(move |dialog| {
            dialog.title = Arc::from(store.confirm_title().get());
            dialog.message = Arc::from(store.confirm_message().get());
            dialog.confirm_label = Some(Arc::from(store.confirm_action_label().get()));
            dialog.danger = store.confirm_danger().get();
        })
        .cancel(crate::target_ids::bind_target(
            button("取消").kind(ButtonKind::Ghost),
            crate::target_ids::CONFIRM_DIALOG_CANCEL,
        ))
        .confirm(crate::target_ids::bind_target(
            button(move || store.confirm_action_label().get()).kind(move || {
                if store.confirm_danger().get() {
                    ButtonKind::Danger
                } else {
                    ButtonKind::Primary
                }
            }),
            crate::target_ids::CONFIRM_DIALOG_CONFIRM,
        ))
        .on_cx(|_, intent: &ConfirmIntent, cx| match intent {
            ConfirmIntent::Confirm { .. } => {
                cx.dispatch_program_all(DesktopMessage::ConfirmPendingAction);
            }
            ConfirmIntent::Cancel | ConfirmIntent::Secondary => {
                cx.dispatch_program_all(DesktopMessage::CancelPendingAction);
            }
        })
        .on_cx(move |_, toggled: &DialogToggled, cx| {
            if !toggled.open && store.confirm_open().get_untracked() {
                cx.dispatch_program_all(DesktopMessage::CancelPendingAction);
            }
        });

        let command_palette = crate::target_ids::bind_target(
            widget(
                CommandPalette::new("命令面板", Vec::<CommandPaletteItem>::new())
                    .placeholder("搜索命令、视图或操作")
                    .empty_label("没有匹配的命令")
                    .filtered_items(true),
            )
            .entity_ref(palette_ref)
            .on_cx(|_, ev: &CommandPaletteEvent, cx| match ev {
                CommandPaletteEvent::Search(query) => {
                    cx.dispatch_program_all(DesktopMessage::CommandPaletteSearch(query.clone()));
                }
                CommandPaletteEvent::Select(action) => {
                    cx.dispatch_program_all(DesktopMessage::CommandPaletteSelect(action.clone()));
                }
                CommandPaletteEvent::Dismiss => {
                    cx.dispatch_program_all(DesktopMessage::CloseCommandPalette);
                }
                CommandPaletteEvent::Navigate(_) => {}
            }),
            crate::target_ids::COMMAND_PALETTE,
        );

        let mut shell_style = NodeStyle::default();
        {
            let layout = shell_style.layout_mut();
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
        .entity_ref(shell_ref)
        .bind(move |shell| {
            let sidebar_visible = store.sidebar_visible().get();
            let inspector_visible =
                store.inspector_visible().get() && !store.active_tab().get().is_full_page();
            let inspector_width = (store.inspector_width_px().get() as f32)
                .clamp(INSPECTOR_MIN_WIDTH_PX, INSPECTOR_MAX_WIDTH_PX);

            let current_sidebar_visible = shell
                .model
                .layout()
                .region(&RegionId::Resources)
                .is_some_and(|r| !r.hidden_value());
            if current_sidebar_visible != sidebar_visible {
                shell.model.update(
                    WorkspaceMutation::SetRegionVisible(RegionId::Resources, sidebar_visible),
                    Duration::ZERO,
                );
            }

            let current_inspector_visible = shell
                .model
                .layout()
                .region(&RegionId::Inspector)
                .is_some_and(|r| !r.hidden_value());
            if current_inspector_visible != inspector_visible {
                shell.model.update(
                    WorkspaceMutation::SetRegionVisible(RegionId::Inspector, inspector_visible),
                    Duration::ZERO,
                );
            }

            let current_inspector_width = shell
                .model
                .layout()
                .region(&RegionId::Inspector)
                .and_then(|r| r.size_value())
                .unwrap_or(inspector_width);
            if (current_inspector_width - inspector_width).abs() > 0.5 {
                shell.model.update(
                    WorkspaceMutation::SetRegionSize(RegionId::Inspector, inspector_width),
                    Duration::ZERO,
                );
            }
        })
        .title_leading(title_leading)
        .title_center(title_center)
        .title_trailing(title_trailing)
        .navigation(left_rail)
        .primary(center_stage)
        .inspector(right_rail)
        .overlay(confirm_dialog)
        .overlay(command_palette)
        .status(status_toast);

        with_refs(
            shell,
            (
                breadcrumb_ref,
                shell_ref,
                toast_ref,
                confirm_ref,
                palette_ref,
            ),
        )
    })?;

    let store = store_slot.get().expect("workbench store initialized");
    cx.flush_reactive()?;
    if let Some(overlay_id) = cx.read(shell, |s| s.overlay)? {
        let overlay_host = Entity::<OverlayHost>::from_stable_id(overlay_id);
        let palette_id = command_palette.stable_id();
        cx.on(overlay_host, move |_, closing: &OverlayClosing, _| {
            if closing.root == palette_id && store.command_palette_open().get_untracked() {
                store.command_palette_open().set(false);
            }
        })?;
        cx.on(overlay_host, move |_, changed: &OverlayChanged, _| {
            if changed.active != Some(palette_id) && store.command_palette_open().get_untracked() {
                store.command_palette_open().set(false);
            }
        })?;
    }
    cx.assemble_toast(toast)?;
    cx.set_breadcrumb_items(breadcrumb, compute_breadcrumb_items(store))?;
    if initial_toast_visible {
        sync_toast_overlay(cx, shell, toast, store, false, DEFAULT_TOAST_VIEWPORT)?;
    }

    Ok(MountedWorkbenchHandles {
        mounted,
        store,
        breadcrumb,
        shell,
        toast,
        confirm_dialog,
        command_palette,
        targets,
    })
}
