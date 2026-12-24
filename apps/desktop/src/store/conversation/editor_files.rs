use nana_ui::runtime::view::{Store, StorePath, untrack};

use super::{ComposerStoreStoreFields, ConversationStoreStoreFields};
use crate::store::{
    FilesStoreStoreFields, ShellStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab, is_dock_pane_front,
};

/// A file of the editor that goes along with the next message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerEditorFile {
    pub path: String,
    /// First and last selected line, counted from 1.
    pub lines: Option<(u32, u32)>,
    pub unsaved: bool,
}

/// The file on screen and every other file with unsaved edits, without those the user took off the
/// message and those that are private.
pub fn composer_editor_files(store: Store<WorkbenchStore>) -> Vec<ComposerEditorFile> {
    let files = store.tools().files();
    let shown = files.selected_file_path().get();
    let shown_unsaved = files.selected_file_dirty().get();
    let on_screen = !store.shell().active_tab().get().is_full_page()
        && is_dock_pane_front(store, WorkbenchTab::Files);
    let mut found = Vec::new();
    if !shown.is_empty() && (shown_unsaved || on_screen) {
        found.push(ComposerEditorFile {
            lines: files
                .editor_selected_lines()
                .get()
                .filter(|(path, ..)| *path == shown)
                .map(|(_, first, last)| (first, last)),
            path: shown.clone(),
            unsaved: shown_unsaved,
        });
    }
    files.open_files().with(|tabs| {
        found.retain(|file| !tabs.iter().any(|tab| tab.path == file.path && tab.private));
        found.extend(
            tabs.iter()
                .filter(|tab| tab.dirty && !tab.private && tab.path != shown)
                .map(|tab| ComposerEditorFile {
                    path: tab.path.clone(),
                    lines: None,
                    unsaved: true,
                }),
        );
    });
    let conversation = store.shell().active_conversation_id().get();
    store
        .conversation()
        .composer()
        .skipped_editor_files()
        .with(|skipped| {
            let skipped = skipped.get(&conversation);
            found.retain(|file| !skipped.is_some_and(|paths| paths.contains(&file.path)));
        });
    found
}

pub fn composer_editor_files_untracked(store: Store<WorkbenchStore>) -> Vec<ComposerEditorFile> {
    untrack(|| composer_editor_files(store))
}
