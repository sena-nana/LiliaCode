use nana_ui::runtime::view::{Store, StorePath};

use super::{
    AutomationsStoreStoreFields, BrowserStoreStoreFields, ConversationOverlaysStoreStoreFields,
    ConversationStoreStoreFields, MemoriesStoreStoreFields, MergeStoreStoreFields,
    PluginsStoreStoreFields, ProjectPageStoreStoreFields, SettingsEditor, SettingsStoreStoreFields,
    ShellStoreStoreFields, SubagentsStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkplaceStoreStoreFields,
};

/// Every surface that takes the workbench out of keyboard and pointer reach while open.
/// Shortcut gating, `Escape` handling and input routing all read this one list, so a new
/// overlay only has to be added here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ModalSurface {
    ProjectCommands,
    PluginOffer,
    CommandPalette,
    WorkspaceSettings,
    MarkdownLightbox,
    BrowserImagePreview,
    ArtifactPreview,
    CheckpointRestore,
    ReplaceAnswers,
    SubagentWorktreeDiff,
    MergeConversation,
    NewTask,
    AutomationEditor,
    MergeMemories,
    Confirm,
    SettingsEditor,
}

impl ModalSurface {
    /// Front-most first: `Escape` closes the first open entry.
    pub const ALL: [Self; 16] = [
        Self::ProjectCommands,
        Self::PluginOffer,
        Self::CommandPalette,
        Self::WorkspaceSettings,
        Self::MarkdownLightbox,
        Self::BrowserImagePreview,
        Self::ArtifactPreview,
        Self::CheckpointRestore,
        Self::ReplaceAnswers,
        Self::SubagentWorktreeDiff,
        Self::MergeConversation,
        Self::NewTask,
        Self::AutomationEditor,
        Self::MergeMemories,
        Self::Confirm,
        Self::SettingsEditor,
    ];

    pub fn is_open_untracked(self, store: Store<WorkbenchStore>) -> bool {
        let shell = store.shell();
        let overlays = store.conversation().overlays();
        let tools = store.tools();
        match self {
            Self::ProjectCommands => shell.project_commands().get_untracked().is_some(),
            Self::PluginOffer => store.plugins().offer().get_untracked().is_some(),
            Self::CommandPalette => shell.command_palette_open().get_untracked(),
            Self::WorkspaceSettings => shell.workspace_settings_open().get_untracked(),
            Self::MarkdownLightbox => overlays.markdown_lightbox_open().get_untracked(),
            Self::BrowserImagePreview => {
                tools.browser().browser_image_preview_open().get_untracked()
            }
            Self::ArtifactPreview => overlays.artifact_preview_open().get_untracked(),
            Self::CheckpointRestore => overlays.checkpoint_restore_open().get_untracked(),
            Self::ReplaceAnswers => overlays
                .answer_replacement()
                .get_untracked()
                .is_some_and(|replacement| replacement.asked().is_some()),
            Self::SubagentWorktreeDiff => tools
                .subagents()
                .subagent_worktree_diff_open()
                .get_untracked(),
            Self::MergeConversation => store
                .conversation()
                .workplace()
                .merge()
                .open()
                .get_untracked(),
            Self::NewTask => store.project_page().new_task_open().get_untracked(),
            Self::AutomationEditor => store
                .project_page()
                .automations()
                .editor_open()
                .get_untracked(),
            Self::MergeMemories => store.memories().merging_open().get_untracked(),
            Self::Confirm => shell.confirm_open().get_untracked(),
            Self::SettingsEditor => {
                store.settings().active_editor().get_untracked() != SettingsEditor::None
            }
        }
    }
}

pub fn active_modal_untracked(store: Store<WorkbenchStore>) -> Option<ModalSurface> {
    ModalSurface::ALL
        .into_iter()
        .find(|surface| surface.is_open_untracked(store))
}

/// Same as [`active_modal_untracked`], ignoring the command palette, which must keep the
/// workbench actions it lists searchable.
pub fn active_modal_below_palette_untracked(store: Store<WorkbenchStore>) -> Option<ModalSurface> {
    ModalSurface::ALL
        .into_iter()
        .filter(|surface| *surface != ModalSurface::CommandPalette)
        .find(|surface| surface.is_open_untracked(store))
}
