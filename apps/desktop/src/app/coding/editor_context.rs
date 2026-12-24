//! What the editor holds when the user sends a message.

use std::collections::BTreeSet;

use lilia_harness::{EditorContext, EditorFile, EditorSelection};
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui::runtime::{AppContext, Entity, TextArea};
use nana_ui_platform::WindowId;

use super::files::compute_workspace_file_mtime_and_hash;
use crate::app::LiliaDesktopApp;
use crate::panels::files_view::byte_offset_to_lsp_position;
use crate::store::{
    ComposerStoreStoreFields, ConversationStoreStoreFields, FilesStoreStoreFields,
    ShellStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    composer_editor_files_untracked,
};
use crate::target_ids;

impl LiliaDesktopApp {
    /// The editor does not tell when its selection changes, so it is read when the user turns to
    /// the composer and when they send.
    pub(in crate::app) fn sync_editor_selection(&self, window_id: WindowId, cx: &AppContext) {
        let Some(session) = self.windows.get(&window_id) else {
            return;
        };
        let files = session.store.tools().files();
        let path = files.selected_file_path().get_untracked();
        let content = files.selected_file_content().get_untracked();
        let lines = session
            .targets
            .mounted_node_id(cx.world(), target_ids::FILES_EDITOR)
            .and_then(|node| {
                cx.read(Entity::<TextArea>::from_stable_id(node), |editor| {
                    let text = editor.state.value.as_ref();
                    let selection = editor.state.selection;
                    (text == content)
                        .then(|| selected_lines(text, selection.anchor, selection.focus))
                        .flatten()
                })
                .ok()
                .flatten()
            });
        let selected = lines.map(|(first, last)| (path, first, last));
        if files.editor_selected_lines().get_untracked() != selected {
            files.editor_selected_lines().set(selected);
        }
    }

    /// The files shown on the composer of the window, as they are now.
    pub(in crate::app) fn capture_editor_context(
        &self,
        window_id: WindowId,
        cx: &AppContext,
    ) -> Option<EditorContext> {
        self.sync_editor_selection(window_id, cx);
        let store = self.windows.get(&window_id)?.store;
        let shown = composer_editor_files_untracked(store);
        if shown.is_empty() {
            return None;
        }
        let root = self.active_workspace_root(store).ok()??;
        let files = store.tools().files();
        let selected_path = files.selected_file_path().get_untracked();
        let selected_text = files.selected_file_content().get_untracked();
        let tabs = files.open_files().get_untracked();
        let files: Vec<EditorFile> = shown
            .into_iter()
            .filter_map(|file| {
                let tab = tabs.iter().find(|tab| tab.path == file.path);
                let text = if file.path == selected_path {
                    &selected_text
                } else {
                    &tab?.content
                };
                Some(EditorFile {
                    selection: file.lines.map(|(first, last)| EditorSelection {
                        first_line: first,
                        last_line: last,
                        text: text
                            .split_inclusive('\n')
                            .skip(first as usize - 1)
                            .take((last - first + 1) as usize)
                            .collect(),
                    }),
                    unsaved_text: file.unsaved.then(|| text.clone()),
                    changed_on_disk: file.unsaved
                        && tab.is_some_and(|tab| {
                            compute_workspace_file_mtime_and_hash(&root, &file.path)
                                .is_ok_and(|(_, hash)| hash != tab.disk_hash)
                        }),
                    path: file.path,
                })
            })
            .collect();
        EditorContext::capture(&root, &files)
    }

    pub(in crate::app) fn skip_editor_file(&self, window_id: WindowId, path: String) {
        let Some(session) = self.windows.get(&window_id) else {
            return;
        };
        let store = session.store;
        let conversation = store.shell().active_conversation_id().get_untracked();
        skip_editor_files(store, &conversation, BTreeSet::from([path]));
    }
}

pub(in crate::app) fn skip_editor_files(
    store: Store<WorkbenchStore>,
    conversation: &str,
    paths: BTreeSet<String>,
) {
    if paths.is_empty() {
        return;
    }
    let skipped = store.conversation().composer().skipped_editor_files();
    let mut next = skipped.get_untracked();
    next.entry(conversation.to_owned())
        .or_default()
        .extend(paths);
    skipped.set(next);
}

/// What the user took off a message counts for that message only. Returns what it was.
pub(in crate::app) fn forget_skipped_editor_files(
    store: Store<WorkbenchStore>,
    conversation: &str,
) -> BTreeSet<String> {
    let skipped = store.conversation().composer().skipped_editor_files();
    let mut next = skipped.get_untracked();
    let Some(paths) = next.remove(conversation) else {
        return BTreeSet::new();
    };
    skipped.set(next);
    paths
}

/// The lines between two offsets, counted from 1. A selection that ends at the start of a line does
/// not hold that line.
fn selected_lines(text: &str, anchor: usize, focus: usize) -> Option<(u32, u32)> {
    let (start, end) = (anchor.min(focus), anchor.max(focus));
    if start == end {
        return None;
    }
    let (first, _) = byte_offset_to_lsp_position(text, start);
    let (last, column) = byte_offset_to_lsp_position(text, end);
    let last = if column == 0 && last > first {
        last - 1
    } else {
        last
    };
    Some((first + 1, last + 1))
}
