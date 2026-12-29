use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use nana_ui::runtime::view::{Store, StorePath};

use super::ToolsStoreStoreFields;
use crate::store::{WorkbenchStore, WorkbenchStoreStoreFields};

pub const WORKSPACE_SEARCH_PAGE_SIZE: usize = 50;
pub const WORKSPACE_SEARCH_MAX_FILE_BYTES: usize = 256 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct WorkspaceSearchHitRow {
    pub id: String,
    pub path: String,
    pub line: u32,
    pub column: u32,
    pub text: String,
    pub context_preview: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct OpenFileTab {
    pub path: String,
    pub content: String,
    pub language: String,
    pub truncated: bool,
    pub readonly: bool,
    pub dirty: bool,
    pub is_image: bool,
    /// Its text never goes along with a message.
    pub private: bool,
    pub image_slot: String,
    pub image_size: Option<[u32; 2]>,
    pub disk_mtime_nanos: u128,
    pub disk_hash: u64,
    pub conflict_detected: bool,
    pub conflict_disk_content: String,
    pub conflict_disk_mtime_nanos: u128,
    pub conflict_disk_hash: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct StashedProjectTabs {
    pub project_id: String,
    pub active_path: String,
    pub tabs: Vec<OpenFileTab>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct LspLocationRow {
    pub path: String,
    pub line: u32,
    pub character: u32,
    pub preview: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct WorkspaceFileEntryRow {
    pub path: String,
    pub name: String,
    pub parent_path: String,
    pub is_dir: bool,
    pub depth: usize,
}

/// The files with unsaved edits by workspace and path, those of projects not shown now included.
pub fn unsaved_files(store: Store<WorkbenchStore>) -> BTreeSet<(String, String)> {
    let files = store.tools().files();
    let shown = files.open_files_project_id().get_untracked();
    let dirty = |workspace: &str, tabs: Vec<OpenFileTab>| -> Vec<(String, String)> {
        tabs.into_iter()
            .filter(|tab| tab.dirty)
            .map(|tab| (workspace.to_owned(), tab.path))
            .collect()
    };
    let mut unsaved = BTreeSet::from_iter(dirty(&shown, files.open_files().get_untracked()));
    for stash in files.stashed_open_files().get_untracked() {
        unsaved.extend(dirty(&stash.project_id, stash.tabs));
    }
    if files.selected_file_dirty().get_untracked() {
        unsaved.insert((shown, files.selected_file_path().get_untracked()));
    }
    unsaved
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceTreeSnapshot {
    pub project_id: String,
    pub dir_children: BTreeMap<String, Arc<[WorkspaceFileEntryRow]>>,
    pub loading_dirs: BTreeSet<String>,
    pub filter_query: String,
    pub filter_entries: Arc<[WorkspaceFileEntryRow]>,
    pub filter_truncated: bool,
    pub filter_loading: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct FileOutlineRow {
    pub name: String,
    pub kind: String,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct LspCompletionOptionRow {
    pub label: String,
    pub detail: String,
    pub kind: String,
    pub insert_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct LspDiagnosticRow {
    pub path: String,
    pub line: u32,
    pub character: u32,
    pub end_line: u32,
    pub end_character: u32,
    pub severity: String,
    pub message: String,
}

/// Whether language services may run in the shown project.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Store)]
pub enum CodeHints {
    /// The user has not answered yet. They are off.
    Unanswered,
    #[default]
    Off,
    On,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct FilesStore {
    pub workspace_files: Vec<WorkspaceFileEntryRow>,
    pub workspace_files_truncated: bool,
    pub workspace_tree: Arc<WorkspaceTreeSnapshot>,
    pub files_sidebar_mode: String,
    pub workspace_search_query: String,
    pub workspace_search_offset: usize,
    pub workspace_search_hits: Vec<WorkspaceSearchHitRow>,
    pub workspace_search_has_more: bool,
    pub workspace_search_skipped_files: usize,
    pub workspace_search_loading: bool,
    pub workspace_search_error: String,
    pub pending_editor_jump: Option<(String, u32, u32, u64)>,
    pub selected_file_path: String,
    pub selected_file_content: String,
    pub selected_file_truncated: bool,
    pub selected_file_dirty: bool,
    pub selected_file_readonly: bool,
    pub selected_file_language: String,
    pub selected_dir_path: String,
    pub new_file_form_open: bool,
    pub draft_new_file_path: String,
    pub new_dir_form_open: bool,
    pub draft_new_dir_path: String,
    pub rename_path_target: String,
    pub draft_rename_path: String,
    pub lsp_diagnostics: Vec<LspDiagnosticRow>,
    pub open_files_project_id: String,
    pub open_files: Vec<OpenFileTab>,
    pub stashed_open_files: Vec<StashedProjectTabs>,
    pub pending_close_dirty_tab: String,
    pub pending_close_panel_confirm: bool,
    pub selected_file_is_image: bool,
    pub selected_file_image_slot: String,
    pub selected_file_image_size: Option<[u32; 2]>,
    pub selected_file_disk_conflict: bool,
    pub workspace_search_case_sensitive: bool,
    pub workspace_search_use_regex: bool,
    pub workspace_search_file_glob: String,
    pub files_find_open_seq: u64,
    pub code_hints: CodeHints,
    /// Extensions of the files a language service is set up for.
    pub code_hint_extensions: Vec<String>,
    pub selected_file_outline: Vec<FileOutlineRow>,
    pub lsp_completions_path: String,
    pub lsp_completions: Vec<LspCompletionOptionRow>,
    pub lsp_hover_location: String,
    pub lsp_hover_contents: String,
    pub lsp_references_query: String,
    pub lsp_references: Vec<LspLocationRow>,
    pub files_expanded_dirs: Vec<String>,
    pub files_tree_filter: String,
    pub files_show_all_diagnostics: bool,
    /// Path, first and last line of the selection in the editor, counted from 1.
    pub editor_selected_lines: Option<(String, u32, u32)>,
}

impl FilesStore {
    pub fn initial() -> Self {
        Self {
            workspace_files: Vec::new(),
            workspace_files_truncated: false,
            workspace_tree: Arc::default(),
            files_sidebar_mode: String::from("tree"),
            workspace_search_query: String::new(),
            workspace_search_offset: 0,
            workspace_search_hits: Vec::new(),
            workspace_search_has_more: false,
            workspace_search_skipped_files: 0,
            workspace_search_loading: false,
            workspace_search_error: String::new(),
            pending_editor_jump: None,
            selected_file_path: String::new(),
            selected_file_content: String::new(),
            selected_file_truncated: false,
            selected_file_dirty: false,
            selected_file_readonly: false,
            selected_file_language: String::new(),
            selected_dir_path: String::new(),
            new_file_form_open: false,
            draft_new_file_path: String::new(),
            new_dir_form_open: false,
            draft_new_dir_path: String::new(),
            rename_path_target: String::new(),
            draft_rename_path: String::new(),
            lsp_diagnostics: Vec::new(),
            open_files_project_id: String::new(),
            open_files: Vec::new(),
            stashed_open_files: Vec::new(),
            pending_close_dirty_tab: String::new(),
            pending_close_panel_confirm: false,
            selected_file_is_image: false,
            selected_file_image_slot: String::new(),
            selected_file_image_size: None,
            selected_file_disk_conflict: false,
            workspace_search_case_sensitive: false,
            workspace_search_use_regex: false,
            workspace_search_file_glob: String::new(),
            files_find_open_seq: 0,
            code_hints: CodeHints::Off,
            code_hint_extensions: Vec::new(),
            selected_file_outline: Vec::new(),
            lsp_completions_path: String::new(),
            lsp_completions: Vec::new(),
            lsp_hover_location: String::new(),
            lsp_hover_contents: String::new(),
            lsp_references_query: String::new(),
            lsp_references: Vec::new(),
            files_expanded_dirs: Vec::new(),
            files_tree_filter: String::new(),
            files_show_all_diagnostics: false,
            editor_selected_lines: None,
        }
    }
}
