mod dialogs;
mod merge_dialog;
mod overlays;
mod path_lists;
mod plugin_offer_dialog;
mod project_commands_dialog;
mod replace_answers_dialog;
mod restore_dialog;
mod titlebar;

use std::time::Duration;

use nana_ui::runtime::view::{
    DesktopShellElExt, Store, StorePath, entity_ref, provide, store, widget, with_refs,
};
use nana_ui::runtime::{
    AnchoredActionMenu, AppContext, Breadcrumb, BreadcrumbItem, BreadcrumbTone, CommandPalette,
    ConfirmDialog, DesktopShell, Dialog, DocumentId, Drawer, Entity, FrameworkError, ImageViewer,
    LanguageTag, LayoutBox, LengthSpec, MountedView, NodeStyle, OverlayChanged, OverlayClosing,
    OverlayHost, PanelInsets, PopoverAlignment, PositionSpec, Stack, TITLE_BAR_HEIGHT, ToastStack,
    ToastTone, WorkspaceModel, WorkspaceMutation,
};
use nana_ui::theme::space;
use nana_ui::{RegionId, RegionRole, RegionState, WorkspaceLayout};

pub use crate::messages::{
    AutomationMsg, CodingMsg, ConversationMsg, DesktopMessage, MemoryMsg, MilestoneMsg,
    PendingConfirmAction, ProjectPageMsg, SettingsMsg, ShellMsg, TerminalBrowserMsg, WorkplaceMsg,
};
use crate::panels::{
    build_automation_editor, build_center_stage, build_complete_early_dialog,
    build_enlarged_diagram, build_left_rail, build_merge_memories_dialog,
    build_new_milestone_dialog, build_new_task_dialog, build_start_early_dialog,
    left_rail::build_sidebar_context_menu,
};
use crate::store::{
    AssetsStoreStoreFields, AutomationsStoreStoreFields, BrowserStoreStoreFields,
    ConversationOverlaysStoreStoreFields, ConversationStoreStoreFields, MemoriesStoreStoreFields,
    MergeStoreStoreFields, PluginsStoreStoreFields, ProjectPageStoreStoreFields, SettingsEditor,
    SettingsStoreStoreFields, ShellStoreStoreFields, SubagentsStoreStoreFields,
    ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
    WorkplaceStoreStoreFields, activate_dock_tab, dock_id_for_tab, normalize_right_panel,
};

const TOAST_MAX_WIDTH: f32 = 460.0;
const TOAST_MAX_HEIGHT: f32 = 360.0;
const TOAST_STACK_Z_INDEX: i32 = 1_100;
const TOAST_BOTTOM_CLEARANCE_PX: f32 = 124.0;
const DEFAULT_TOAST_VIEWPORT: (f32, f32) = (1280.0, 800.0);
pub(crate) const SIDEBAR_MIN_WIDTH_PX: f32 = 180.0;
pub(crate) const SIDEBAR_MAX_WIDTH_PX: f32 = 360.0;
const SIDEBAR_WIDTH_PX: f32 = 240.0;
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
            *guard = Some(context);
        }
        let queued: Vec<DesktopMessage> = if let Ok(mut pending) = self.pending.lock() {
            std::mem::take(&mut *pending)
        } else {
            Vec::new()
        };
        for message in queued {
            self.dispatch(message);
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
    pub workspace_settings_dialog: Entity<Dialog>,
    pub merge_dialog: Entity<Dialog>,
    pub project_commands_dialog: Entity<Dialog>,
    pub plugin_offer_dialog: Entity<Dialog>,
    pub replace_answers_dialog: Entity<Dialog>,
    pub new_task_dialog: Entity<Dialog>,
    pub start_early_dialog: Entity<Dialog>,
    pub new_milestone_dialog: Entity<Dialog>,
    pub merge_memories_dialog: Entity<Dialog>,
    pub automation_editor: Entity<Dialog>,
    pub complete_early_dialog: Entity<Dialog>,
    pub enlarged_diagram_dialog: Entity<Dialog>,
    pub sidebar_context_menu: Entity<AnchoredActionMenu>,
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

    if active_tab == WorkbenchTab::Tasks {
        let project_id = store.project_page().project_id().get_untracked();
        let projects = shell.projects().get_untracked();
        let project = projects.into_iter().find(|row| row.id == project_id);
        let name = project.map(|row| row.name).unwrap_or_default();
        return vec![BreadcrumbItem::new(name).tone(BreadcrumbTone::Current)];
    }

    let project_id = shell.active_project_id().get_untracked();
    let conversation_id = shell.active_conversation_id().get_untracked();
    let project_name = shell
        .projects()
        .get_untracked()
        .into_iter()
        .find(|row| row.id == project_id)
        .map(|row| row.name);
    let is_archived = matches!(
        crate::store::conversation_read_only_reason_untracked(store, &conversation_id),
        Some(
            lilia_harness::ConversationReadOnlyReason::ConversationArchived
                | lilia_harness::ConversationReadOnlyReason::ProjectArchived
        )
    );
    let conversation_title = shell
        .conversations()
        .get_untracked()
        .into_iter()
        .find(|row| row.id == conversation_id)
        .map(|row| {
            if is_archived {
                format!("{}（已归档）", row.title)
            } else {
                row.title
            }
        });

    match (project_name, conversation_title) {
        (Some(project), Some(conversation)) => vec![
            BreadcrumbItem::new(project).tone(BreadcrumbTone::Parent),
            BreadcrumbItem::new(conversation).tone(BreadcrumbTone::Current),
        ],
        (Some(project), None) => vec![BreadcrumbItem::new(project).tone(BreadcrumbTone::Current)],
        (None, Some(conversation)) => {
            vec![BreadcrumbItem::new(conversation).tone(BreadcrumbTone::Current)]
        }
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
    if initial_state.tools.terminal.right_terminal_dock_open {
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
                (palette, image_viewer, markdown_image_viewer, markdown_diagram_dialog),
                (
                    checkpoint_restore_dialog,
                    subagent_worktree_diff_dialog,
                    artifact_preview_dialog,
                    settings_editor_drawer,
                    (
                        workspace_settings_dialog,
                        merge_dialog,
                        new_task_dialog,
                        start_early_dialog,
                        (
                            new_milestone_dialog,
                            automation_editor,
                            (complete_early_dialog, enlarged_diagram_dialog, merge_memories_dialog),
                            (project_commands_dialog, plugin_offer_dialog),
                            replace_answers_dialog,
                        ),
                        sidebar_context_menu,
                    ),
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
        let workspace_settings_dialog_ref = entity_ref::<Dialog>();
        let merge_dialog_ref = entity_ref::<Dialog>();
        let project_commands_dialog_ref = entity_ref::<Dialog>();
        let plugin_offer_dialog_ref = entity_ref::<Dialog>();
        let replace_answers_dialog_ref = entity_ref::<Dialog>();
        let new_task_dialog_ref = entity_ref::<Dialog>();
        let start_early_dialog_ref = entity_ref::<Dialog>();
        let new_milestone_dialog_ref = entity_ref::<Dialog>();
        let automation_editor_ref = entity_ref::<Dialog>();
        let merge_memories_dialog_ref = entity_ref::<Dialog>();
        let complete_early_dialog_ref = entity_ref::<Dialog>();
        let enlarged_diagram_dialog_ref = entity_ref::<Dialog>();
        let sidebar_context_menu_ref = entity_ref::<AnchoredActionMenu>();

        let title_leading = titlebar::build_title_leading(store, breadcrumb_ref);
        let title_trailing = titlebar::build_title_trailing(store);
        let left_rail = build_left_rail(store);
        let center_stage = build_center_stage(store);

        let mut initial_toast_stack = ToastStack::new().max_visible(3).label("通知");
        initial_toast_stack.style.layout_mut().z_index = Some(TOAST_STACK_Z_INDEX);
        place_toast_stack(&mut initial_toast_stack, DEFAULT_TOAST_VIEWPORT);
        let toast_stack = widget(initial_toast_stack).entity_ref(toast_stack_ref);

        let confirm_dialog = overlays::build_confirm_dialog(store, confirm_ref);
        let command_palette = overlays::build_command_palette(palette_ref);
        let image_viewer = overlays::build_browser_image_viewer(store, image_viewer_ref);
        let markdown_image_viewer =
            overlays::build_markdown_image_viewer(store, markdown_image_viewer_ref);
        let markdown_diagram_dialog =
            dialogs::build_markdown_diagram_dialog(store, markdown_diagram_dialog_ref);
        let checkpoint_restore_dialog =
            restore_dialog::build_checkpoint_restore_dialog(store, checkpoint_restore_dialog_ref);
        let subagent_worktree_diff_dialog =
            dialogs::build_subagent_worktree_diff_dialog(store, subagent_worktree_diff_dialog_ref);
        let artifact_preview_dialog =
            dialogs::build_artifact_preview_dialog(store, artifact_preview_dialog_ref);
        let settings_editor_drawer =
            overlays::build_settings_editor_drawer(store, settings_editor_drawer_ref);
        let workspace_settings_dialog =
            dialogs::build_workspace_settings_dialog(store, workspace_settings_dialog_ref);
        let merge_dialog = merge_dialog::build_merge_dialog(store, merge_dialog_ref);
        let replace_answers_dialog =
            replace_answers_dialog::build_replace_answers_dialog(store, replace_answers_dialog_ref);
        let project_commands_dialog = project_commands_dialog::build_project_commands_dialog(
            store,
            project_commands_dialog_ref,
        );
        let plugin_offer_dialog =
            plugin_offer_dialog::build_plugin_offer_dialog(store, plugin_offer_dialog_ref);
        let new_task_dialog = build_new_task_dialog(store, new_task_dialog_ref);
        let start_early_dialog = build_start_early_dialog(store, start_early_dialog_ref);
        let merge_memories_dialog = build_merge_memories_dialog(store, merge_memories_dialog_ref);
        let new_milestone_dialog = build_new_milestone_dialog(store, new_milestone_dialog_ref);
        let automation_editor = build_automation_editor(store, automation_editor_ref);
        let complete_early_dialog = build_complete_early_dialog(store, complete_early_dialog_ref);
        let enlarged_diagram_dialog = build_enlarged_diagram(store, enlarged_diagram_dialog_ref);
        let sidebar_context_menu = build_sidebar_context_menu(store, sidebar_context_menu_ref);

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
                .title("")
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
        .overlay(settings_editor_drawer)
        .overlay(workspace_settings_dialog)
        .overlay(merge_dialog)
        .overlay(new_task_dialog)
        .overlay(start_early_dialog)
        .overlay(new_milestone_dialog)
        .overlay(merge_memories_dialog)
        .overlay(automation_editor)
        .overlay(complete_early_dialog)
        .overlay(enlarged_diagram_dialog)
        .overlay(sidebar_context_menu)
        .overlay(replace_answers_dialog)
        .overlay(plugin_offer_dialog)
        .overlay(project_commands_dialog);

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
                        (
                            workspace_settings_dialog_ref,
                            merge_dialog_ref,
                            new_task_dialog_ref,
                            start_early_dialog_ref,
                            (
                                new_milestone_dialog_ref,
                                automation_editor_ref,
                                (
                                    complete_early_dialog_ref,
                                    enlarged_diagram_dialog_ref,
                                    merge_memories_dialog_ref,
                                ),
                                (project_commands_dialog_ref, plugin_offer_dialog_ref),
                                replace_answers_dialog_ref,
                            ),
                            sidebar_context_menu_ref,
                        ),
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
        let workspace_settings_dialog_id = workspace_settings_dialog.stable_id();
        let merge_dialog_id = merge_dialog.stable_id();
        let replace_answers_dialog_id = replace_answers_dialog.stable_id();
        let project_commands_dialog_id = project_commands_dialog.stable_id();
        let plugin_offer_dialog_id = plugin_offer_dialog.stable_id();
        let new_task_dialog_id = new_task_dialog.stable_id();
        let start_early_dialog_id = start_early_dialog.stable_id();
        let new_milestone_dialog_id = new_milestone_dialog.stable_id();
        let automation_editor_id = automation_editor.stable_id();
        let merge_memories_dialog_id = merge_memories_dialog.stable_id();
        let complete_early_dialog_id = complete_early_dialog.stable_id();
        let enlarged_diagram_dialog_id = enlarged_diagram_dialog.stable_id();
        let sidebar_context_menu_id = sidebar_context_menu.stable_id();
        cx.on(overlay_host, move |_, closing: &OverlayClosing, view_cx| {
            if closing.root == sidebar_context_menu_id
                && store.shell().sidebar_menu_kind().get_untracked()
                    != crate::store::SidebarMenuKind::None
            {
                view_cx.dispatch_program_all(DesktopMessage::from(
                    ShellMsg::MarkSidebarContextMenuClosed,
                ));
            }
            if closing.root == new_task_dialog_id
                && store.project_page().new_task_open().get_untracked()
            {
                view_cx.dispatch_program_all(DesktopMessage::from(ProjectPageMsg::HideNewTask));
            }
            if closing.root == start_early_dialog_id
                && store.project_page().start_early().get_untracked().is_some()
            {
                store.project_page().start_early().set(None);
            }
            if closing.root == new_milestone_dialog_id
                && store.project_page().new_milestone_open().get_untracked()
            {
                view_cx.dispatch_program_all(DesktopMessage::from(MilestoneMsg::HideNew));
            }
            if closing.root == merge_memories_dialog_id
                && store.memories().merging_open().get_untracked()
            {
                view_cx.dispatch_program_all(DesktopMessage::from(MemoryMsg::HideMerge));
            }
            if closing.root == automation_editor_id
                && store
                    .project_page()
                    .automations()
                    .editor_open()
                    .get_untracked()
            {
                view_cx.dispatch_program_all(DesktopMessage::from(AutomationMsg::HideEditor));
            }
            if closing.root == complete_early_dialog_id
                && store
                    .project_page()
                    .complete_early()
                    .get_untracked()
                    .is_some()
            {
                store.project_page().complete_early().set(None);
            }
            if closing.root == enlarged_diagram_dialog_id
                && store
                    .project_page()
                    .assets()
                    .enlarged()
                    .get_untracked()
                    .is_some()
            {
                store.project_page().assets().enlarged().set(None);
            }
            if closing.root == project_commands_dialog_id
                && store.shell().project_commands().get_untracked().is_some()
            {
                view_cx.dispatch_program_all(DesktopMessage::from(
                    ShellMsg::AnswerProjectCommands(false),
                ));
            }
            if closing.root == plugin_offer_dialog_id
                && store.plugins().offer().get_untracked().is_some()
            {
                view_cx.dispatch_program_all(DesktopMessage::from(
                    crate::messages::PluginMsg::AnswerOffer { allowed: false },
                ));
            }
            if closing.root == replace_answers_dialog_id
                && store
                    .conversation()
                    .overlays()
                    .answer_replacement()
                    .get_untracked()
                    .is_some_and(|replacement| replacement.asked().is_some())
            {
                view_cx.dispatch_program_all(DesktopMessage::from(
                    ConversationMsg::CancelReplaceAnswers,
                ));
            }
            if closing.root == merge_dialog_id
                && store
                    .conversation()
                    .workplace()
                    .merge()
                    .open()
                    .get_untracked()
            {
                view_cx.dispatch_program_all(DesktopMessage::from(WorkplaceMsg::CloseMerge));
            }
            if closing.root == workspace_settings_dialog_id
                && store.shell().workspace_settings_open().get_untracked()
            {
                view_cx
                    .dispatch_program_all(DesktopMessage::from(ShellMsg::CloseWorkspaceSettings));
            }
            if closing.root == settings_editor_drawer_id
                && store.settings().active_editor().get_untracked() != SettingsEditor::None
            {
                view_cx.dispatch_program_all(DesktopMessage::from(SettingsMsg::CloseEditor));
            }
            if closing.root == artifact_preview_dialog_id
                && store
                    .conversation()
                    .overlays()
                    .artifact_preview_open()
                    .get_untracked()
            {
                view_cx.dispatch_program_all(DesktopMessage::from(
                    ConversationMsg::MarkArtifactPreviewClosed,
                ));
            }
            if closing.root == checkpoint_restore_dialog_id
                && store
                    .conversation()
                    .overlays()
                    .checkpoint_restore_open()
                    .get_untracked()
            {
                view_cx.dispatch_program_all(DesktopMessage::from(
                    ConversationMsg::MarkCheckpointRestoreDialogClosed,
                ));
            }
            if closing.root == subagent_worktree_diff_dialog_id
                && store
                    .tools()
                    .subagents()
                    .subagent_worktree_diff_open()
                    .get_untracked()
            {
                view_cx.dispatch_program_all(DesktopMessage::from(
                    CodingMsg::CloseSubagentWorktreeDiff,
                ));
            }
            if closing.root == palette_id && store.shell().command_palette_open().get_untracked() {
                view_cx
                    .dispatch_program_all(DesktopMessage::from(ShellMsg::MarkCommandPaletteClosed));
            }
            if closing.root == image_viewer_id
                && store
                    .tools()
                    .browser()
                    .browser_image_preview_open()
                    .get_untracked()
            {
                view_cx.dispatch_program_all(DesktopMessage::from(
                    TerminalBrowserMsg::MarkBrowserImagePreviewClosed,
                ));
            }
            if (closing.root == markdown_image_viewer_id
                || closing.root == markdown_diagram_dialog_id)
                && store
                    .conversation()
                    .overlays()
                    .markdown_lightbox_open()
                    .get_untracked()
            {
                view_cx.dispatch_program_all(DesktopMessage::from(
                    ConversationMsg::MarkMarkdownLightboxClosed,
                ));
            }
        })?;
        cx.on(overlay_host, move |_, changed: &OverlayChanged, view_cx| {
            if changed.active != Some(sidebar_context_menu_id)
                && store.shell().sidebar_menu_kind().get_untracked()
                    != crate::store::SidebarMenuKind::None
            {
                view_cx.dispatch_program_all(DesktopMessage::from(
                    ShellMsg::MarkSidebarContextMenuClosed,
                ));
            }
            if changed.active != Some(workspace_settings_dialog_id)
                && store.shell().workspace_settings_open().get_untracked()
            {
                view_cx
                    .dispatch_program_all(DesktopMessage::from(ShellMsg::CloseWorkspaceSettings));
            }
            if changed.active != Some(settings_editor_drawer_id)
                && store.settings().active_editor().get_untracked() != SettingsEditor::None
            {
                view_cx.dispatch_program_all(DesktopMessage::from(SettingsMsg::CloseEditor));
            }
            if changed.active != Some(palette_id)
                && store.shell().command_palette_open().get_untracked()
            {
                view_cx
                    .dispatch_program_all(DesktopMessage::from(ShellMsg::MarkCommandPaletteClosed));
            }
            if changed.active != Some(image_viewer_id)
                && store
                    .tools()
                    .browser()
                    .browser_image_preview_open()
                    .get_untracked()
            {
                view_cx.dispatch_program_all(DesktopMessage::from(
                    TerminalBrowserMsg::MarkBrowserImagePreviewClosed,
                ));
            }
            let mermaid_open = !store
                .conversation()
                .overlays()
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
                    .overlays()
                    .markdown_lightbox_open()
                    .get_untracked()
            {
                view_cx.dispatch_program_all(DesktopMessage::from(
                    ConversationMsg::MarkMarkdownLightboxClosed,
                ));
            }
        })?;
    }
    Breadcrumb::set_items(cx, breadcrumb, compute_breadcrumb_items(store))?;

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
        workspace_settings_dialog,
        merge_dialog,
        project_commands_dialog,
        plugin_offer_dialog,
        replace_answers_dialog,
        new_task_dialog,
        start_early_dialog,
        new_milestone_dialog,
        merge_memories_dialog,
        automation_editor,
        complete_early_dialog,
        enlarged_diagram_dialog,
        sidebar_context_menu,
        targets,
        dispatcher,
    })
}
