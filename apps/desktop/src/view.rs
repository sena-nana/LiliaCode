use std::sync::Arc;
use std::time::Duration;

use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, button, dynamic, entity_ref, provide, store, when,
    widget, with_refs,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, AppContext, Breadcrumb, BreadcrumbItem,
    BreadcrumbTone, Checkbox, CommandPalette, CommandPaletteEvent, CommandPaletteItem,
    ConfirmDialog, ConfirmIntent, ControlSize, DesktopShell, Dialog, DialogToggled, DiffHunk,
    DiffLayout, DiffReviewActions, DiffView, DocumentId, Drawer, DrawerSide, Entity,
    FrameworkError, IconButton, IconGlyph, ImageViewer, ImageViewerContent, ImageViewerEvent,
    JustifySpec, LanguageTag, LayoutBox, LengthSpec, ListItem, ListItemRole, MarkdownBlock,
    MenuItemMark, MountedView, NativeMarkdown, NodeStyle, OverlayChanged, OverlayClosing,
    OverlayHost, PanelInsets, PointerEventsSpec, PopoverAlignment, PopoverPlacement, PositionSpec,
    ScrollAxes, ScrollView, SemanticColorRole, Spinner, Stack, StatusTone, TITLE_BAR_HEIGHT, Text,
    ToastStack, ToastTone, ToggleChanged, WhiteSpaceSpec, WorkspaceModel, WorkspaceMutation,
};
use nana_ui::theme::{
    ControlHeight, HAIRLINE, RadiusTier, ShapeRole, SpacingRole, SpacingStep, TextWeight, TypeRole,
    space, type_scale,
};
use nana_ui::{
    ButtonKind, DialogSize, Icon as BuiltinIcon, RegionId, RegionRole, RegionState, WorkspaceLayout,
};

pub use crate::messages::{
    CodingMsg, ConversationMsg, DesktopMessage, PendingConfirmAction, SettingsMsg, ShellMsg,
    TerminalBrowserMsg,
};
use crate::panels::{build_center_stage, build_left_rail};
use crate::store::{
    ConversationStoreStoreFields, SettingsEditor, SettingsStoreStoreFields, ShellStoreStoreFields,
    ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
    activate_dock_tab, dock_id_for_tab, is_dock_pane_open, normalize_right_panel,
};

const TITLE_BREADCRUMB_WIDTH: f32 = 420.0;
const TOAST_MAX_WIDTH: f32 = 380.0;
const TOAST_MAX_HEIGHT: f32 = 360.0;
const TOAST_STACK_Z_INDEX: i32 = 1_100;
const TOAST_BOTTOM_CLEARANCE_PX: f32 = 124.0;
const CHECKPOINT_SUMMARY_MIN_HEIGHT_PX: f32 = 120.0;
const CHECKPOINT_SUMMARY_MAX_HEIGHT_PX: f32 = 360.0;
const DEFAULT_TOAST_VIEWPORT: (f32, f32) = (1280.0, 800.0);
pub(crate) const SIDEBAR_MIN_WIDTH_PX: f32 = 180.0;
pub(crate) const SIDEBAR_MAX_WIDTH_PX: f32 = 360.0;
const SIDEBAR_WIDTH_PX: f32 = 240.0;
const DIAGRAM_DIALOG_MAX_HEIGHT_PX: f32 = 560.0;
const DIAGRAM_DIALOG_MIN_HEIGHT_PX: f32 = 160.0;
pub(crate) const INSPECTOR_MIN_WIDTH_PX: f32 = 300.0;
pub(crate) const INSPECTOR_MAX_WIDTH_PX: f32 = 820.0;

#[cfg(test)]
pub(crate) fn default_detail_width_for_viewport(viewport_width_px: f32) -> u32 {
    (viewport_width_px * 0.44).clamp(400.0, 660.0).round() as u32
}

#[derive(Clone, Default)]
pub struct DesktopDispatcher {
    context:
        std::sync::Arc<std::sync::Mutex<Option<nana_ui::RuntimeProgramContext<DesktopMessage>>>>,
    pending: std::sync::Arc<std::sync::Mutex<Vec<DesktopMessage>>>,
}

impl DesktopDispatcher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_context(&self, context: nana_ui::RuntimeProgramContext<DesktopMessage>) {
        if let Ok(mut guard) = self.context.lock() {
            *guard = Some(context.clone());
        }
        let queued: Vec<DesktopMessage> = if let Ok(mut pending) = self.pending.lock() {
            std::mem::take(&mut *pending)
        } else {
            Vec::new()
        };
        for message in queued {
            context.dispatch(message);
        }
    }

    pub fn dispatch(&self, message: DesktopMessage) {
        if let Ok(guard) = self.context.lock()
            && let Some(context) = guard.as_ref()
        {
            context.dispatch(message);
            return;
        }
        if let Ok(mut pending) = self.pending.lock() {
            pending.push(message);
        }
    }

    pub fn take_pending(&self) -> Vec<DesktopMessage> {
        self.pending
            .lock()
            .map(|mut pending| std::mem::take(&mut *pending))
            .unwrap_or_default()
    }
}

pub struct MountedWorkbenchHandles {
    pub mounted: MountedView,
    pub store: Store<WorkbenchStore>,
    pub breadcrumb: Entity<Breadcrumb>,
    pub shell: Entity<DesktopShell>,
    pub toast_stack: Entity<ToastStack>,
    pub confirm_dialog: Entity<ConfirmDialog>,
    pub command_palette: Entity<CommandPalette>,
    pub image_viewer: Entity<ImageViewer>,
    pub markdown_image_viewer: Entity<ImageViewer>,
    pub markdown_diagram_dialog: Entity<Dialog>,
    pub checkpoint_restore_dialog: Entity<Dialog>,
    pub subagent_worktree_diff_dialog: Entity<Dialog>,
    pub artifact_preview_dialog: Entity<Dialog>,
    pub targets: crate::target_ids::TargetRegistry,
    pub dispatcher: DesktopDispatcher,
}

pub fn toast_tone_from_str(tone: &str) -> ToastTone {
    match tone {
        "success" => ToastTone::Success,
        "warning" => ToastTone::Warning,
        "danger" | "error" => ToastTone::Danger,
        _ => ToastTone::Info,
    }
}

pub fn place_toast_stack(stack: &mut ToastStack, viewport: (f32, f32)) {
    stack.place_in(
        LayoutBox {
            x: 0.0,
            y: 0.0,
            width: viewport.0,
            height: viewport.1,
        },
        PopoverAlignment::End,
        TOAST_MAX_WIDTH,
        PanelInsets {
            top: TITLE_BAR_HEIGHT + space::SM,
            right: space::MD,
            bottom: TOAST_BOTTOM_CLEARANCE_PX,
            left: space::MD,
        },
        TOAST_MAX_HEIGHT,
    );
}

pub fn workspace_model_state(sidebar_visible: bool) -> WorkspaceModel {
    workspace_model_state_with_sidebar(sidebar_visible, SIDEBAR_WIDTH_PX)
}

pub fn workspace_model_state_with_sidebar(
    sidebar_visible: bool,
    sidebar_width_px: f32,
) -> WorkspaceModel {
    let layout = WorkspaceLayout::new([
        RegionState::new(RegionId::Resources, RegionRole::Resources)
            .size(sidebar_width_px.clamp(SIDEBAR_MIN_WIDTH_PX, SIDEBAR_MAX_WIDTH_PX))
            .min_size(SIDEBAR_MIN_WIDTH_PX)
            .max_size(SIDEBAR_MAX_WIDTH_PX)
            .collapsible(true)
            .resizable(true),
        RegionState::new(RegionId::Primary, RegionRole::Primary),
    ])
    .expect("valid desktop workspace layout");
    let mut model = WorkspaceModel::with_layout(layout);
    model.update(
        WorkspaceMutation::SetRegionVisible(RegionId::Resources, sidebar_visible),
        Duration::ZERO,
    );
    model
}

pub fn compute_breadcrumb_items(store: Store<WorkbenchStore>) -> Vec<BreadcrumbItem> {
    let shell = store.shell();
    let active_tab = shell.active_tab().get_untracked();
    if active_tab == WorkbenchTab::Settings {
        let section = store.settings().active_settings_section().get_untracked();
        return vec![
            BreadcrumbItem::new("设置").tone(BreadcrumbTone::Parent),
            BreadcrumbItem::new(section.label_zh()).tone(BreadcrumbTone::Current),
        ];
    }

    let project_id = shell.active_project_id().get_untracked();
    let task_id = shell.active_task_id().get_untracked();
    let project_name = shell
        .projects()
        .get_untracked()
        .into_iter()
        .find(|row| row.id == project_id)
        .map(|row| row.name);
    let task_title = shell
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
    mut initial_state: WorkbenchStore,
) -> Result<MountedWorkbenchHandles, FrameworkError> {
    if initial_state.shell.inspector_visible {
        let all_hidden = initial_state
            .shell
            .dock_root
            .flatten()
            .into_iter()
            .filter(|id| id.as_ref() != "conversation")
            .all(|id| {
                initial_state
                    .shell
                    .dock_hidden
                    .iter()
                    .any(|hidden| hidden == id.as_ref())
            });
        if all_hidden {
            let panel = normalize_right_panel(initial_state.shell.active_right_panel);
            if let Some(dock_id) = dock_id_for_tab(panel) {
                initial_state.shell.dock_hidden.retain(|id| id != dock_id);
                activate_dock_tab(&mut initial_state.shell.dock_root, dock_id);
            }
        }
    }
    if initial_state.tools.right_terminal_dock_open {
        initial_state
            .shell
            .dock_hidden
            .retain(|id| id != "terminal");
    }
    cx.set_default_language(LanguageTag::new("zh-CN"));
    let store_slot = std::cell::Cell::new(None);
    let initial_workspace_corners = initial_state
        .shell
        .appearance_settings
        .workspace_corners_enabled();
    let initial_model = workspace_model_state_with_sidebar(
        initial_state.shell.sidebar_visible,
        initial_state.shell.sidebar_width_px as f32,
    );
    let targets = crate::target_ids::TargetRegistry::new();
    let provide_targets = targets.clone();
    let dispatcher = DesktopDispatcher::new();
    let provide_dispatcher = dispatcher.clone();

    let (
        mounted,
        (
            breadcrumb,
            shell,
            toast_stack,
            confirm_dialog,
            (
                (
                    palette,
                    image_viewer,
                    markdown_image_viewer,
                    markdown_diagram_dialog,
                ),
                (
                    checkpoint_restore_dialog,
                    subagent_worktree_diff_dialog,
                    artifact_preview_dialog,
                    settings_editor_drawer,
                ),
            ),
        ),
    ) = cx.mount_view_root(document, || {
        provide(provide_targets);
        provide(provide_dispatcher);
        let store = store(initial_state);
        provide(store);
        store_slot.set(Some(store));
        let shell_store = store.shell();
        let conv_store = store.conversation();
        let tools_store = store.tools();

        let breadcrumb_ref = entity_ref::<Breadcrumb>();
        let shell_ref = entity_ref::<DesktopShell>();
        let toast_stack_ref = entity_ref::<ToastStack>();
        let confirm_ref = entity_ref::<ConfirmDialog>();
        let palette_ref = entity_ref::<CommandPalette>();
        let image_viewer_ref = entity_ref::<ImageViewer>();
        let markdown_image_viewer_ref = entity_ref::<ImageViewer>();
        let markdown_diagram_dialog_ref = entity_ref::<Dialog>();
        let checkpoint_restore_dialog_ref = entity_ref::<Dialog>();
        let subagent_worktree_diff_dialog_ref = entity_ref::<Dialog>();
        let artifact_preview_dialog_ref = entity_ref::<Dialog>();
        let settings_editor_drawer_ref = entity_ref::<Drawer>();

        let sidebar_toggle = widget(
            IconButton::new(BuiltinIcon::Sidebar, "")
                .kind(ButtonKind::Ghost)
                .size(ControlSize::Small),
        )
        .label(move || {
            if shell_store.sidebar_visible().get() {
                Arc::<str>::from("隐藏会话栏")
            } else {
                Arc::<str>::from("显示会话栏")
            }
        })
        .tooltip(move || {
            if shell_store.sidebar_visible().get() {
                Some(Arc::<str>::from("隐藏会话栏"))
            } else {
                Some(Arc::<str>::from("显示会话栏"))
            }
        })
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                ShellMsg::ToggleSidebar,
            ));
        });

        let titlebar_settings = crate::target_ids::bind_target(
            widget(
                IconButton::new(tabler::SETTINGS, "设置")
                    .kind(ButtonKind::Ghost)
                    .size(ControlSize::Small)
                    .with_tooltip("设置 (Ctrl+,)"),
            )
            .visible(move || {
                !shell_store.sidebar_visible().get()
                    && shell_store.active_tab().get() != WorkbenchTab::Settings
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ShellMsg::SelectTab(WorkbenchTab::Settings),
                ));
            }),
            crate::target_ids::TITLEBAR_SETTINGS,
        );

        let title_leading = widget(
            Stack::row(0.0)
                .gap_step(SpacingRole::IconTools)
                .align(nana_ui::runtime::AlignSpec::Center),
        )
        .children((sidebar_toggle, titlebar_settings));
        let title_center = widget(Breadcrumb::new()).entity_ref(breadcrumb_ref);

        let global_pending_badge = when(
            move || !shell_store.global_pending_interactions().is_empty(),
            move || {
                dynamic(
                    move || shell_store.global_pending_interactions().get(),
                    move |items| {
                        let total: usize = items.iter().map(|row| row.count.max(1)).sum();
                        let rows = items.clone();
                        crate::target_ids::bind_target(
                            widget(
                                ActionMenu::new()
                                    .trigger_tool(
                                        tabler::BELL,
                                        format!("待处理 ({total})"),
                                        ButtonKind::Subtle,
                                    )
                                    .compact_trigger(true)
                                    .placement(PopoverPlacement::Bottom)
                                    .alignment(PopoverAlignment::End),
                            )
                            .with(move |menu| {
                                for row in rows {
                                    let tid = row.task_id.clone();
                                    let label = if row.count > 1 {
                                        format!(
                                            "{} · {} ({})",
                                            row.task_title, row.kind_label, row.count
                                        )
                                    } else {
                                        format!("{} · {}", row.task_title, row.kind_label)
                                    };
                                    menu.add(
                                        widget(
                                            ActionMenuItem::new(label)
                                                .leading(tabler::ALERT_CIRCLE),
                                        )
                                        .on_cx(move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    ShellMsg::SelectTask(tid.clone()),
                                                ),
                                            );
                                        }),
                                    );
                                }
                            }),
                            crate::target_ids::GLOBAL_PENDING_BADGE,
                        )
                    },
                )
            },
        );

        let tool_triggers = when(
            move || shell_store.active_tab().get() != WorkbenchTab::Settings,
            move || {
                let diff_toggle = dynamic(
                    move || {
                        let open = is_dock_pane_open(store, WorkbenchTab::Diff);
                        let files = tools_store.diff_files().get();
                        let entries = tools_store.git_entries().get();
                        let mut add = 0usize;
                        let mut del = 0usize;
                        for file in &files {
                            for hunk in &file.hunks {
                                for line in &hunk.lines {
                                    match line.prefix.as_str() {
                                        "+" => add += 1,
                                        "-" => del += 1,
                                        _ => {}
                                    }
                                }
                            }
                        }
                        (open, add, del, entries.len())
                    },
                    move |(open, add, del, entry_count)| {
                        let open = *open;
                        let add = *add;
                        let del = *del;
                        let entry_count = *entry_count;
                        if add == 0 && del == 0 && entry_count == 0 {
                            crate::target_ids::bind_target(
                                widget(
                                    IconButton::tool(tabler::FILE_DIFF, "代码变更").kind(
                                        if open {
                                            ButtonKind::Selected
                                        } else {
                                            ButtonKind::Ghost
                                        },
                                    ),
                                )
                                .bind(move |btn| {
                                    let open = is_dock_pane_open(store, WorkbenchTab::Diff);
                                    btn.selected = open;
                                    btn.kind = if open {
                                        ButtonKind::Selected
                                    } else {
                                        ButtonKind::Ghost
                                    };
                                })
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        ShellMsg::ToggleRightPanel(WorkbenchTab::Diff),
                                    ));
                                }),
                                crate::target_ids::TAB_DIFF,
                            )
                            .into_any()
                        } else {
                            let mut pill = ListItem::new("代码变更")
                                .role(ListItemRole::Button)
                                .size(ControlSize::Small);
                            pill.selected = open;
                            pill.style.control_height =
                                Some(ControlHeight::Exact(ControlSize::Small));
                            pill.style.shape = Some(ShapeRole::Button);
                            pill.style.interaction.selected.background =
                                Some(SemanticColorRole::AccentSoft);
                            pill.style.interaction.selected_hovered.background =
                                Some(SemanticColorRole::AccentSoftHover);
                            pill.style.interaction.selected_pressed.background =
                                Some(SemanticColorRole::AccentSoftPressed);
                            {
                                let layout = pill.style.layout_mut();
                                layout.width = Some(LengthSpec::Shrink);
                                layout.flex_shrink = Some(0.0);
                            }

                            let row = Stack::row(0.0)
                                .gap_step(SpacingStep::Xs)
                                .align(AlignSpec::Center)
                                .with_layout(|layout| {
                                    layout.pointer_events = Some(PointerEventsSpec::None);
                                });

                            let mut icon = IconGlyph::new(tabler::FILE_DIFF)
                                .size(ControlSize::Small.icon_size())
                                .role(if open {
                                    SemanticColorRole::AccentOnSoft
                                } else {
                                    SemanticColorRole::Muted
                                })
                                .decorative();
                            icon.style.layout_mut().pointer_events = Some(PointerEventsSpec::None);

                            let content_view = if add > 0 || del > 0 {
                                let mut add_text = Text::new(format!("+{add}"))
                                    .role(TypeRole::Meta)
                                    .weight(TextWeight::Medium)
                                    .color(SemanticColorRole::Success);
                                add_text.style.layout_mut().pointer_events =
                                    Some(PointerEventsSpec::None);
                                let mut del_text = Text::new(format!("-{del}"))
                                    .role(TypeRole::Meta)
                                    .weight(TextWeight::Medium)
                                    .color(SemanticColorRole::Danger);
                                del_text.style.layout_mut().pointer_events =
                                    Some(PointerEventsSpec::None);
                                widget(row)
                                    .children((
                                        widget(icon),
                                        (add > 0).then(|| widget(add_text)),
                                        (del > 0).then(|| widget(del_text)),
                                    ))
                                    .into_any()
                            } else {
                                let mut count_text = Text::new(format!("{entry_count} 变更"))
                                    .role(TypeRole::Meta)
                                    .weight(TextWeight::Medium)
                                    .color(if open {
                                        SemanticColorRole::AccentOnSoft
                                    } else {
                                        SemanticColorRole::Muted
                                    });
                                count_text.style.layout_mut().pointer_events =
                                    Some(PointerEventsSpec::None);
                                widget(row).children((widget(icon), widget(count_text))).into_any()
                            };

                            crate::target_ids::bind_target(
                                widget(pill)
                                    .content(content_view)
                                    .bind(move |item| {
                                        let open = is_dock_pane_open(store, WorkbenchTab::Diff);
                                        item.selected = open;
                                    })
                                    .on_cx(|_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                ShellMsg::ToggleRightPanel(WorkbenchTab::Diff),
                                            ),
                                        );
                                    }),
                                crate::target_ids::TAB_DIFF,
                            )
                            .into_any()
                        }
                    },
                );

                let files_toggle = crate::target_ids::bind_target(
                    widget(IconButton::tool(tabler::FILES, "工作区文件").kind(ButtonKind::Ghost))
                        .bind(move |btn| {
                            let open = is_dock_pane_open(store, WorkbenchTab::Files);
                            btn.selected = open;
                            btn.kind = if open {
                                ButtonKind::Selected
                            } else {
                                ButtonKind::Ghost
                            };
                        })
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ShellMsg::ToggleRightPanel(WorkbenchTab::Files),
                            ));
                        }),
                    crate::target_ids::TAB_FILES,
                );

                let terminal_toggle = crate::target_ids::bind_target(
                    widget(IconButton::tool(tabler::TERMINAL_2, "终端").kind(ButtonKind::Ghost))
                        .bind(move |btn| {
                            let open = is_dock_pane_open(store, WorkbenchTab::Terminal);
                            btn.selected = open;
                            btn.kind = if open {
                                ButtonKind::Selected
                            } else {
                                ButtonKind::Ghost
                            };
                        })
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ShellMsg::ToggleRightPanel(WorkbenchTab::Terminal),
                            ));
                        }),
                    crate::target_ids::TAB_TERMINAL,
                );

                let subagents_pill = when(
                    move || {
                        is_dock_pane_open(store, WorkbenchTab::Subagents)
                            || tools_store
                                .subagents()
                                .get()
                                .iter()
                                .any(|row| matches!(row.status.as_str(), "running" | "queued"))
                    },
                    move || {
                        crate::target_ids::bind_target(
                            widget(
                                nana_ui::runtime::Button::new("子代理")
                                    .icon(tabler::CPU)
                                    .size(ControlSize::Small),
                            )
                            .bind(move |btn| {
                                btn.kind = if is_dock_pane_open(store, WorkbenchTab::Subagents) {
                                    ButtonKind::Selected
                                } else {
                                    ButtonKind::Ghost
                                };
                            })
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ShellMsg::ToggleRightPanel(WorkbenchTab::Subagents),
                                ));
                            }),
                            crate::target_ids::TITLEBAR_SUBAGENTS_PILL,
                        )
                    },
                );

                let browser_pill = when(
                    move || {
                        is_dock_pane_open(store, WorkbenchTab::Browser)
                            || !tools_store.browser_tabs().is_empty()
                    },
                    move || {
                        crate::target_ids::bind_target(
                            widget(
                                nana_ui::runtime::Button::new("浏览器")
                                    .icon(tabler::WORLD)
                                    .size(ControlSize::Small),
                            )
                            .bind(move |btn| {
                                btn.kind = if is_dock_pane_open(store, WorkbenchTab::Browser) {
                                    ButtonKind::Selected
                                } else {
                                    ButtonKind::Ghost
                                };
                            })
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ShellMsg::ToggleRightPanel(WorkbenchTab::Browser),
                                ));
                            }),
                            crate::target_ids::TITLEBAR_BROWSER_PILL,
                        )
                    },
                );

                let more_panels_menu = crate::target_ids::bind_target(
                    widget(
                        ActionMenu::new()
                            .trigger_icon(tabler::PLUS, "更多面板")
                            .trigger_kind(ButtonKind::Ghost)
                            .compact_trigger(true)
                            .placement(PopoverPlacement::Bottom)
                            .alignment(PopoverAlignment::End),
                    )
                    .children((
                        crate::target_ids::bind_target(
                            widget(ActionMenuItem::new("浏览器").leading(tabler::WORLD))
                                .bind(move |item| {
                                    item.mark = MenuItemMark::Check(is_dock_pane_open(
                                        store,
                                        WorkbenchTab::Browser,
                                    ));
                                })
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        ShellMsg::ToggleRightPanel(WorkbenchTab::Browser),
                                    ));
                                }),
                            crate::target_ids::TAB_BROWSER,
                        ),
                        crate::target_ids::bind_target(
                            widget(ActionMenuItem::new("子代理与轨迹").leading(tabler::CPU))
                                .bind(move |item| {
                                    item.mark = MenuItemMark::Check(is_dock_pane_open(
                                        store,
                                        WorkbenchTab::Subagents,
                                    ));
                                })
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        ShellMsg::ToggleRightPanel(WorkbenchTab::Subagents),
                                    ));
                                }),
                            crate::target_ids::TAB_SUBAGENTS,
                        ),
                        crate::target_ids::bind_target(
                            widget(ActionMenuItem::new("重置面板布局").leading(tabler::LAYOUT))
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        ShellMsg::ResetDockLayout,
                                    ));
                                }),
                            crate::target_ids::DOCK_RESET_LAYOUT,
                        ),
                    )),
                    crate::target_ids::TITLEBAR_MORE_PANELS,
                );

                widget(
                    Stack::row(0.0)
                        .gap_step(SpacingRole::IconTools)
                        .align(nana_ui::runtime::AlignSpec::Center),
                )
                .children((
                    subagents_pill,
                    browser_pill,
                    diff_toggle,
                    files_toggle,
                    terminal_toggle,
                    more_panels_menu,
                ))
            },
        );

        let title_trailing = widget(
            Stack::row(space::XS)
                .align(nana_ui::runtime::AlignSpec::Center)
                .with_layout(|layout| {
                    layout.padding_right = Some(LengthSpec::Px(space::XS));
                }),
        )
        .children((global_pending_badge, tool_triggers));

        let left_rail = build_left_rail(store);
        let center_stage = build_center_stage(store);

        let mut initial_toast_stack = ToastStack::new().max_visible(3).label("通知");
        initial_toast_stack.style.layout_mut().z_index = Some(TOAST_STACK_Z_INDEX);
        place_toast_stack(&mut initial_toast_stack, DEFAULT_TOAST_VIEWPORT);
        let toast_stack = widget(initial_toast_stack).entity_ref(toast_stack_ref);

        let confirm_dialog = widget(ConfirmDialog::new("", "").danger(true).cancel_label("取消"))
            .entity_ref(confirm_ref)
            .open(move || shell_store.confirm_open().get())
            .bind(move |dialog| {
                dialog.title = Arc::from(shell_store.confirm_title().get());
                dialog.message = Arc::from(shell_store.confirm_message().get());
                dialog.confirm_label = Some(Arc::from(shell_store.confirm_action_label().get()));
                dialog.danger = shell_store.confirm_danger().get();
            })
            .cancel(crate::target_ids::bind_target(
                button("取消").kind(ButtonKind::Ghost),
                crate::target_ids::CONFIRM_DIALOG_CANCEL,
            ))
            .confirm(crate::target_ids::bind_target(
                button(move || shell_store.confirm_action_label().get()).kind(move || {
                    if shell_store.confirm_danger().get() {
                        ButtonKind::Danger
                    } else {
                        ButtonKind::Primary
                    }
                }),
                crate::target_ids::CONFIRM_DIALOG_CONFIRM,
            ))
            .on_cx(|_, intent: &ConfirmIntent, cx| match intent {
                ConfirmIntent::Confirm { .. } => {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        ShellMsg::ConfirmPendingAction,
                    ));
                }
                ConfirmIntent::Cancel | ConfirmIntent::Secondary => {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        ShellMsg::CancelPendingAction,
                    ));
                }
            })
            .on_cx(move |_, toggled: &DialogToggled, cx| {
                if !toggled.open && shell_store.confirm_open().get_untracked() {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        ShellMsg::CancelPendingAction,
                    ));
                }
            });

        let command_palette = crate::target_ids::bind_target(
            widget(
                CommandPalette::new("命令面板", Vec::<CommandPaletteItem>::new())
                    .placeholder("搜索命令、项目、任务、模型或配置")
                    .empty_label("没有匹配的命令")
                    .filtered_items(true),
            )
            .entity_ref(palette_ref)
            .on_cx(|_, ev: &CommandPaletteEvent, cx| match ev {
                CommandPaletteEvent::Search(query) => {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        ShellMsg::CommandPaletteSearch(query.clone()),
                    ));
                }
                CommandPaletteEvent::Select(action) => {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        ShellMsg::CommandPaletteSelect(action.clone()),
                    ));
                }
                CommandPaletteEvent::Dismiss => {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        ShellMsg::CloseCommandPalette,
                    ));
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

        let image_viewer = crate::target_ids::bind_target(
            widget(ImageViewer::new(ImageViewerContent::None).close_label("关闭预览"))
                .entity_ref(image_viewer_ref)
                .bind(move |viewer| {
                    let slot = tools_store.browser_viewport_slot().get();
                    let size = tools_store.browser_viewport_size().get();
                    let tabs = tools_store.browser_tabs().get();
                    let active_key = tools_store.active_browser_tab_key().get();
                    let active = tabs
                        .iter()
                        .find(|t| t.key == active_key)
                        .or_else(|| tabs.first());
                    viewer.content = if slot.is_empty() {
                        ImageViewerContent::None
                    } else {
                        ImageViewerContent::host_texture(slot.as_str())
                    };
                    viewer.intrinsic_size = size.map(|[w, h]| (w, h));
                    viewer.name = active.map(|t| {
                        Arc::from(if t.title.trim().is_empty() {
                            "网页截图"
                        } else {
                            t.title.as_str()
                        })
                    });
                    viewer.metadata = active.and_then(|t| {
                        (!t.safe_url.trim().is_empty()).then(|| Arc::from(t.safe_url.as_str()))
                    });
                })
                .on_cx(|_, ev: &ImageViewerEvent, cx| match ev {
                    ImageViewerEvent::Close | ImageViewerEvent::Outside => {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            TerminalBrowserMsg::CloseBrowserImagePreview,
                        ));
                    }
                    ImageViewerEvent::Interaction
                    | ImageViewerEvent::Previous
                    | ImageViewerEvent::Next => {}
                }),
            crate::target_ids::BROWSER_IMAGE_VIEWER,
        );

        let markdown_image_viewer = crate::target_ids::bind_target(
            widget(ImageViewer::new(ImageViewerContent::None).close_label("关闭预览"))
                .entity_ref(markdown_image_viewer_ref)
                .bind(move |viewer| {
                    let slot = conv_store.markdown_lightbox_slot().get();
                    let size = conv_store.markdown_lightbox_size().get();
                    let title = conv_store.markdown_lightbox_title().get();
                    viewer.content = if slot.is_empty() {
                        ImageViewerContent::None
                    } else {
                        ImageViewerContent::host_texture(slot.as_str())
                    };
                    viewer.intrinsic_size = size;
                    viewer.name = Some(Arc::from(if title.trim().is_empty() {
                        "图片预览"
                    } else {
                        title.as_str()
                    }));
                    viewer.metadata = None;
                })
                .on_cx(|_, ev: &ImageViewerEvent, cx| match ev {
                    ImageViewerEvent::Close | ImageViewerEvent::Outside => {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ConversationMsg::CloseMarkdownLightbox,
                        ));
                    }
                    ImageViewerEvent::Interaction
                    | ImageViewerEvent::Previous
                    | ImageViewerEvent::Next => {}
                }),
            crate::target_ids::MARKDOWN_IMAGE_VIEWER,
        );

        let markdown_diagram_body = {
            let mut md_style = NodeStyle::default();
            {
                let layout = md_style.layout_mut();
                layout.width = Some(LengthSpec::Fill);
                layout.min_width = Some(LengthSpec::Px(0.0));
            }
            let mut last_mermaid = String::new();
            widget(
                ScrollView::new(ScrollAxes::Both)
                    .label("图表预览")
                    .with_layout(|layout| {
                        layout.width = Some(LengthSpec::Fill);
                        layout.max_height = Some(LengthSpec::Px(DIAGRAM_DIALOG_MAX_HEIGHT_PX));
                        layout.min_width = Some(LengthSpec::Px(0.0));
                        layout.min_height = Some(LengthSpec::Px(DIAGRAM_DIALOG_MIN_HEIGHT_PX));
                    }),
            )
            .children(
                widget(NativeMarkdown::new().style(md_style)).bind(move |md| {
                    let next = conv_store.markdown_lightbox_mermaid().get();
                    if next != last_mermaid {
                        *md = if next.trim().is_empty() {
                            NativeMarkdown::new().style(md.style.clone())
                        } else {
                            NativeMarkdown::from_blocks([MarkdownBlock::Mermaid(next.clone())])
                                .style(md.style.clone())
                        };
                        last_mermaid = next;
                    }
                }),
            )
        };

        let markdown_diagram_dialog = crate::target_ids::bind_target(
            widget(Dialog::new("图表预览").size(DialogSize::Wide))
                .entity_ref(markdown_diagram_dialog_ref)
                .open(move || {
                    conv_store.markdown_lightbox_open().get()
                        && !conv_store.markdown_lightbox_mermaid().get().is_empty()
                })
                .body(markdown_diagram_body)
                .close_action(
                    widget(IconButton::tool(tabler::X, "关闭")).on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ConversationMsg::CloseMarkdownLightbox,
                        ));
                    }),
                )
                .footer(
                    widget(
                        Stack::row(0.0)
                            .gap_step(SpacingRole::Buttons)
                            .justify(JustifySpec::End)
                            .align(AlignSpec::Center)
                            .width(LengthSpec::Fill),
                    )
                    .children(button("关闭").kind(ButtonKind::Primary).on_cx(
                        |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ConversationMsg::CloseMarkdownLightbox,
                            ));
                        },
                    )),
                )
                .on_cx(move |_, toggled: &DialogToggled, cx| {
                    if !toggled.open && conv_store.markdown_lightbox_open().get_untracked() {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ConversationMsg::MarkMarkdownLightboxClosed,
                        ));
                    }
                }),
            crate::target_ids::MARKDOWN_DIAGRAM_DIALOG,
        );

        let checkpoint_restore_body = {
            let loading_view = when(
                move || conv_store.checkpoint_restore_loading().get(),
                move || {
                    widget(
                        Stack::row(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center),
                    )
                    .children((
                        widget(
                            Spinner::new("加载检查点预览")
                                .label_visible(false)
                                .size(type_scale::HINT),
                        ),
                        widget(
                            Text::new("正在计算受影响文件与变更预览...")
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Muted),
                        ),
                    ))
                },
            );

            let error_view = when(
                move || !conv_store.checkpoint_restore_error().get().trim().is_empty(),
                move || {
                    nana_ui::runtime::view::callout(
                        tabler::ALERT_TRIANGLE,
                        StatusTone::Danger,
                        move || conv_store.checkpoint_restore_error().get(),
                    )
                },
            );

            let summary_scroll = widget(
                ScrollView::new(ScrollAxes::Vertical)
                    .label("检查点变更预览")
                    .with_layout(|layout| {
                        layout.width = Some(LengthSpec::Fill);
                        layout.min_width = Some(LengthSpec::Px(0.0));
                        layout.min_height = Some(LengthSpec::Px(CHECKPOINT_SUMMARY_MIN_HEIGHT_PX));
                        layout.max_height = Some(LengthSpec::Px(CHECKPOINT_SUMMARY_MAX_HEIGHT_PX));
                        layout.allow_shrink = true;
                    }),
            )
            .children(
                widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Sm)
                        .padding_step(SpacingStep::Md, SpacingStep::Sm)
                        .surface(SemanticColorRole::Subtle)
                        .border(SemanticColorRole::BorderSoft, HAIRLINE)
                        .radius(RadiusTier::Sm)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    widget({
                        let mut t = Text::new("")
                            .role(TypeRole::Hint)
                            .color(SemanticColorRole::Muted);
                        t.style.layout_mut().width = Some(LengthSpec::Fill);
                        t.style.layout_mut().white_space = WhiteSpaceSpec::Normal;
                        t
                    })
                    .value(move || {
                        let turns = conv_store.checkpoint_restore_reverted_turns().get();
                        let files = conv_store.checkpoint_restore_files().get();
                        if files.is_empty() {
                            String::from("将还原选定轮次及之后的工作区变更")
                        } else {
                            format!(
                                "将回退 {} 个轮次，共影响 {} 个文件：\n{}",
                                turns.len().max(1),
                                files.len(),
                                files.join("\n")
                            )
                        }
                    }),
                    when(
                        move || {
                            !conv_store
                                .checkpoint_restore_diff_summary()
                                .get()
                                .trim()
                                .is_empty()
                        },
                        move || {
                            dynamic(
                                move || conv_store.checkpoint_restore_diff_summary().get(),
                                move |diff_raw| {
                                    let hunks =
                                        crate::app::turn::parse_unified_diff_to_hunks(diff_raw);
                                    if hunks.is_empty() {
                                        widget({
                                            let mut t = Text::new(diff_raw.clone())
                                                .role(TypeRole::Meta)
                                                .color(SemanticColorRole::Text);
                                            t.style.layout_mut().width = Some(LengthSpec::Fill);
                                            t.style.layout_mut().white_space =
                                                WhiteSpaceSpec::PreWrap;
                                            t
                                        })
                                        .into_any()
                                    } else {
                                        widget(
                                            DiffView::new(hunks)
                                                .review_actions(DiffReviewActions::None)
                                                .layout(DiffLayout::Unified),
                                        )
                                        .into_any()
                                    }
                                },
                            )
                        },
                    ),
                )),
            );

            let rewind_checkbox = crate::target_ids::bind_target(
                widget(Checkbox::new("同时回退该轮次之后的对话记录", false))
                    .checked(move || conv_store.checkpoint_restore_rewind_conversation().get())
                    .on_cx(|_, ev: &ToggleChanged, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ConversationMsg::SetCheckpointRewindConversation(ev.checked),
                        ));
                    }),
                crate::target_ids::CHECKPOINT_RESTORE_REWIND_CHECK,
            );

            widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Md)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    Text::new("确认将工作区恢复到该轮次执行前的状态？当前未提交的对应修改将被覆盖或移除。")
                        .role(TypeRole::Body)
                        .color(SemanticColorRole::Text),
                ),
                loading_view,
                error_view,
                summary_scroll,
                rewind_checkbox,
            ))
        };

        let checkpoint_restore_dialog = crate::target_ids::bind_target(
            widget(
                Dialog::new("恢复代码检查点")
                    .size(DialogSize::Wide)
                    .danger(true),
            )
            .entity_ref(checkpoint_restore_dialog_ref)
            .open(move || conv_store.checkpoint_restore_open().get())
            .body(checkpoint_restore_body)
            .close_action(
                widget(IconButton::tool(tabler::X, "取消")).on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        ConversationMsg::CloseCheckpointRestoreDialog,
                    ));
                }),
            )
            .footer(
                widget(
                    Stack::row(0.0)
                        .gap_step(SpacingRole::Buttons)
                        .justify(JustifySpec::End)
                        .align(AlignSpec::Center)
                        .width(LengthSpec::Fill),
                )
                .children((
                    crate::target_ids::bind_target(
                        button("取消").kind(ButtonKind::Ghost).on_cx(
                            |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ConversationMsg::CloseCheckpointRestoreDialog,
                                ));
                            },
                        ),
                        crate::target_ids::CHECKPOINT_RESTORE_CANCEL,
                    ),
                    crate::target_ids::bind_target(
                        button("确认恢复")
                            .kind(ButtonKind::Danger)
                            .disabled(move || conv_store.checkpoint_restore_loading().get())
                            .on_cx(move |_, _: &Activate, cx| {
                                let turn_id = conv_store
                                    .checkpoint_restore_turn_id()
                                    .get_untracked();
                                let rewind = conv_store
                                    .checkpoint_restore_rewind_conversation()
                                    .get_untracked();
                                if !turn_id.is_empty() {
                                    cx.dispatch_program_all(
                                        crate::messages::DesktopMessage::from(
                                            ConversationMsg::ConfirmRestoreCodeCheckpoint {
                                                turn_id,
                                                rewind_conversation: rewind,
                                            },
                                        ),
                                    );
                                }
                            }),
                        crate::target_ids::CHECKPOINT_RESTORE_CONFIRM,
                    ),
                )),
            )
            .on_cx(move |_, toggled: &DialogToggled, cx| {
                if !toggled.open && conv_store.checkpoint_restore_open().get_untracked() {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        ConversationMsg::MarkCheckpointRestoreDialogClosed,
                    ));
                }
            }),
            crate::target_ids::CHECKPOINT_RESTORE_DIALOG,
        );

        let subagent_worktree_diff_body = widget(
            ScrollView::new(ScrollAxes::Both)
                .label("子代理工作区变更")
                .with_layout(|layout| {
                    layout.width = Some(LengthSpec::Fill);
                    layout.max_height = Some(LengthSpec::Px(DIAGRAM_DIALOG_MAX_HEIGHT_PX));
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.min_height = Some(LengthSpec::Px(DIAGRAM_DIALOG_MIN_HEIGHT_PX));
                    layout.allow_shrink = true;
                }),
        )
        .children(
            widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Sm)
                    .padding_step(SpacingStep::Md, SpacingStep::Sm)
                    .surface(SemanticColorRole::Subtle)
                    .border(SemanticColorRole::BorderSoft, HAIRLINE)
                    .radius(RadiusTier::Sm)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                when(
                    move || tools_store.subagent_worktree_diff_truncated().get(),
                    move || {
                        widget(
                            Text::new("变更内容较长，仅展示部分差异预览")
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Warning),
                        )
                    },
                ),
                dynamic(
                    move || tools_store.subagent_worktree_diff_text().get(),
                    move |text| {
                        let hunks = DiffHunk::parse_unified(text);
                        if hunks.is_empty() {
                            let label = if text.trim().is_empty() {
                                "工作区暂无文件差异"
                            } else {
                                text.as_str()
                            };
                            widget(
                                Text::new(label)
                                    .role(TypeRole::Meta)
                                    .color(SemanticColorRole::Muted),
                            )
                            .into_any()
                        } else {
                            widget(DiffView::new(hunks).layout(DiffLayout::Unified)).into_any()
                        }
                    },
                ),
            )),
        );

        let subagent_worktree_diff_dialog = crate::target_ids::bind_target(
            widget(Dialog::new("子代理工作区变更").size(DialogSize::Wide))
                .entity_ref(subagent_worktree_diff_dialog_ref)
                .open(move || tools_store.subagent_worktree_diff_open().get())
                .bind(move |dialog| {
                    let next_title = tools_store.subagent_worktree_diff_title().get();
                    let resolved = if next_title.trim().is_empty() {
                        "子代理工作区变更"
                    } else {
                        next_title.as_str()
                    };
                    if dialog.title.as_ref() != resolved {
                        dialog.title = Arc::from(resolved);
                    }
                })
                .body(subagent_worktree_diff_body)
                .close_action(
                    widget(IconButton::tool(tabler::X, "关闭")).on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::CloseSubagentWorktreeDiff,
                        ));
                    }),
                )
                .footer(
                    widget(
                        Stack::row(0.0)
                            .gap_step(SpacingRole::Buttons)
                            .justify(JustifySpec::End)
                            .align(AlignSpec::Center)
                            .width(LengthSpec::Fill),
                    )
                    .children(button("关闭").kind(ButtonKind::Primary).on_cx(
                        |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                CodingMsg::CloseSubagentWorktreeDiff,
                            ));
                        },
                    )),
                )
                .on_cx(move |_, toggled: &DialogToggled, cx| {
                    if !toggled.open && tools_store.subagent_worktree_diff_open().get_untracked() {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::CloseSubagentWorktreeDiff,
                        ));
                    }
                }),
            crate::target_ids::SUBAGENT_WORKTREE_DIFF_DIALOG,
        );

        let artifact_preview_body = widget(
            ScrollView::new(ScrollAxes::Both)
                .label("产物预览内容")
                .with_layout(|layout| {
                    layout.width = Some(LengthSpec::Fill);
                    layout.max_height = Some(LengthSpec::Px(DIAGRAM_DIALOG_MAX_HEIGHT_PX));
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.min_height = Some(LengthSpec::Px(DIAGRAM_DIALOG_MIN_HEIGHT_PX));
                    layout.allow_shrink = true;
                }),
        )
        .children(dynamic(
            move || {
                (
                    conv_store.artifact_preview_kind().get(),
                    conv_store.artifact_preview_source().get(),
                )
            },
            move |(kind, source)| {
                if kind == "mermaid" {
                    let mut md_style = NodeStyle::default();
                    md_style.layout_mut().width = Some(LengthSpec::Fill);
                    widget(
                        NativeMarkdown::from_blocks([MarkdownBlock::Mermaid(source.clone())])
                            .style(md_style),
                    )
                    .into_any()
                } else {
                    ().into_any()
                }
            },
        ));

        let artifact_preview_dialog = crate::target_ids::bind_target(
            widget(Dialog::new("产物预览").size(DialogSize::Wide))
                .entity_ref(artifact_preview_dialog_ref)
                .open(move || conv_store.artifact_preview_open().get())
                .bind(move |dialog| {
                    let next_title = conv_store.artifact_preview_title().get();
                    let resolved = if next_title.trim().is_empty() {
                        "产物预览"
                    } else {
                        next_title.as_str()
                    };
                    if dialog.title.as_ref() != resolved {
                        dialog.title = Arc::from(resolved);
                    }
                })
                .body(artifact_preview_body)
                .close_action(
                    widget(IconButton::tool(tabler::X, "关闭")).on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ConversationMsg::CloseArtifactPreview,
                        ));
                    }),
                )
                .footer(
                    widget(
                        Stack::row(0.0)
                            .gap_step(SpacingRole::Buttons)
                            .justify(JustifySpec::End)
                            .align(AlignSpec::Center)
                            .width(LengthSpec::Fill),
                    )
                    .children((
                        button("复制源码").kind(ButtonKind::Subtle).on_cx(
                            move |_, _: &Activate, cx| {
                                let source = conv_store.artifact_preview_source().get_untracked();
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ConversationMsg::CopyMarkdownCode(source),
                                ));
                            },
                        ),
                        button("关闭").kind(ButtonKind::Primary).on_cx(
                            |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ConversationMsg::CloseArtifactPreview,
                                ));
                            },
                        ),
                    )),
                )
                .on_cx(move |_, toggled: &DialogToggled, cx| {
                    if !toggled.open && conv_store.artifact_preview_open().get_untracked() {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ConversationMsg::MarkArtifactPreviewClosed,
                        ));
                    }
                }),
            crate::target_ids::ARTIFACT_PREVIEW_DIALOG,
        );

        let settings_editor_drawer = crate::target_ids::bind_target(
            widget(Drawer::new("编辑配置").side(DrawerSide::Right))
                .entity_ref(settings_editor_drawer_ref)
                .open(move || {
                    store.settings().active_editor().get() != SettingsEditor::None
                })
                .bind(move |drawer| {
                    let title = crate::panels::settings::editor_drawer_title(store);
                    if drawer.title.as_ref() != title {
                        drawer.title = Arc::from(title);
                    }
                })
                .body(crate::panels::settings::build_settings_editor_body(store))
                .footer(crate::panels::settings::build_settings_editor_footer(store))
                .on_cx(move |_, toggled: &DialogToggled, cx| {
                    if !toggled.open
                        && store.settings().active_editor().get_untracked() != SettingsEditor::None
                    {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            SettingsMsg::CloseEditor,
                        ));
                    }
                }),
            crate::target_ids::SETTINGS_EDITOR_DRAWER,
        );

        let shell = widget(
            DesktopShell::from_model(initial_model)
                .title("LiliaCode")
                .title_center_width(TITLE_BREADCRUMB_WIDTH)
                .title_window_controls(false)
                .workspace_corners(initial_workspace_corners)
                .style(shell_style),
        )
        .entity_ref(shell_ref)
        .bind(move |shell| {
            let sidebar_visible = shell_store.sidebar_visible().get();
            shell.workspace_corners = shell_store
                .appearance_settings()
                .get()
                .workspace_corners_enabled();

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
        })
        .title_leading(title_leading)
        .title_center(title_center)
        .title_trailing(title_trailing)
        .navigation(left_rail)
        .primary(center_stage)
        .overlay(confirm_dialog)
        .overlay(command_palette)
        .overlay(image_viewer)
        .overlay(markdown_image_viewer)
        .overlay(markdown_diagram_dialog)
        .overlay(checkpoint_restore_dialog)
        .overlay(subagent_worktree_diff_dialog)
        .overlay(artifact_preview_dialog)
        .overlay(settings_editor_drawer);

        let root = widget(Stack::fill_column(0.0).with_layout(|layout| {
            layout.position = PositionSpec::Relative;
        }))
        .children((shell, toast_stack));

        with_refs(
            root,
            (
                breadcrumb_ref,
                shell_ref,
                toast_stack_ref,
                confirm_ref,
                (
                    (
                        palette_ref,
                        image_viewer_ref,
                        markdown_image_viewer_ref,
                        markdown_diagram_dialog_ref,
                    ),
                    (
                        checkpoint_restore_dialog_ref,
                        subagent_worktree_diff_dialog_ref,
                        artifact_preview_dialog_ref,
                        settings_editor_drawer_ref,
                    ),
                ),
            ),
        )
    })?;

    let store = store_slot.get().expect("workbench store initialized");
    cx.flush_reactive()?;
    if let Some(overlay_id) = cx.read(shell, |s| s.overlay)? {
        let overlay_host = Entity::<OverlayHost>::from_stable_id(overlay_id);
        let palette_id = palette.stable_id();
        let image_viewer_id = image_viewer.stable_id();
        let markdown_image_viewer_id = markdown_image_viewer.stable_id();
        let markdown_diagram_dialog_id = markdown_diagram_dialog.stable_id();
        let checkpoint_restore_dialog_id = checkpoint_restore_dialog.stable_id();
        let subagent_worktree_diff_dialog_id = subagent_worktree_diff_dialog.stable_id();
        let artifact_preview_dialog_id = artifact_preview_dialog.stable_id();
        let settings_editor_drawer_id = settings_editor_drawer.stable_id();
        cx.on(overlay_host, move |_, closing: &OverlayClosing, view_cx| {
            if closing.root == settings_editor_drawer_id
                && store.settings().active_editor().get_untracked() != SettingsEditor::None
            {
                view_cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::CloseEditor,
                ));
            }
            if closing.root == artifact_preview_dialog_id
                && store.conversation().artifact_preview_open().get_untracked()
            {
                view_cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ConversationMsg::MarkArtifactPreviewClosed,
                ));
            }
            if closing.root == checkpoint_restore_dialog_id
                && store
                    .conversation()
                    .checkpoint_restore_open()
                    .get_untracked()
            {
                view_cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ConversationMsg::MarkCheckpointRestoreDialogClosed,
                ));
            }
            if closing.root == subagent_worktree_diff_dialog_id
                && store.tools().subagent_worktree_diff_open().get_untracked()
            {
                view_cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    CodingMsg::CloseSubagentWorktreeDiff,
                ));
            }
            if closing.root == palette_id && store.shell().command_palette_open().get_untracked() {
                view_cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ShellMsg::MarkCommandPaletteClosed,
                ));
            }
            if closing.root == image_viewer_id
                && store.tools().browser_image_preview_open().get_untracked()
            {
                view_cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    TerminalBrowserMsg::MarkBrowserImagePreviewClosed,
                ));
            }
            if (closing.root == markdown_image_viewer_id
                || closing.root == markdown_diagram_dialog_id)
                && store
                    .conversation()
                    .markdown_lightbox_open()
                    .get_untracked()
            {
                view_cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ConversationMsg::MarkMarkdownLightboxClosed,
                ));
            }
        })?;
        cx.on(overlay_host, move |_, changed: &OverlayChanged, view_cx| {
            if changed.active != Some(settings_editor_drawer_id)
                && store.settings().active_editor().get_untracked() != SettingsEditor::None
            {
                view_cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::CloseEditor,
                ));
            }
            if changed.active != Some(palette_id)
                && store.shell().command_palette_open().get_untracked()
            {
                view_cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ShellMsg::MarkCommandPaletteClosed,
                ));
            }
            if changed.active != Some(image_viewer_id)
                && store.tools().browser_image_preview_open().get_untracked()
            {
                view_cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    TerminalBrowserMsg::MarkBrowserImagePreviewClosed,
                ));
            }
            let mermaid_open = !store
                .conversation()
                .markdown_lightbox_mermaid()
                .get_untracked()
                .is_empty();
            let lightbox_active = if mermaid_open {
                changed.active == Some(markdown_diagram_dialog_id)
            } else {
                changed.active == Some(markdown_image_viewer_id)
            };
            if !lightbox_active
                && store
                    .conversation()
                    .markdown_lightbox_open()
                    .get_untracked()
            {
                view_cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ConversationMsg::MarkMarkdownLightboxClosed,
                ));
            }
        })?;
    }
    cx.set_breadcrumb_items(breadcrumb, compute_breadcrumb_items(store))?;

    Ok(MountedWorkbenchHandles {
        mounted,
        store,
        breadcrumb,
        shell,
        toast_stack,
        confirm_dialog,
        command_palette: palette,
        image_viewer,
        markdown_image_viewer,
        markdown_diagram_dialog,
        checkpoint_restore_dialog,
        subagent_worktree_diff_dialog,
        artifact_preview_dialog,
        targets,
        dispatcher,
    })
}
