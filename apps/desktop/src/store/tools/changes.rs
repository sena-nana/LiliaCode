use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use lilia_harness::ConversationChange;
use nana_ui::runtime::view::{Store, StorePath};
use serde::{Deserialize, Serialize};

use super::super::{ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields};
use super::ToolsStoreStoreFields;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChangeView {
    #[default]
    Conversation,
    LastTurn,
    Repository,
}

/// A comment on a line of a change, kept until it is sent or deleted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewComment {
    /// Empty until the comment is saved for the first time.
    pub id: String,
    pub path: String,
    /// In the old file for a removed line, otherwise in the new one.
    pub line: u32,
    pub removed: bool,
    pub quote: String,
    pub body: String,
    /// The line is gone, so `line` is where it used to be.
    #[serde(default)]
    pub moved: bool,
    /// The lines around it when it was written.
    #[serde(default)]
    pub before: Option<String>,
    #[serde(default)]
    pub after: Option<String>,
}

/// The changes of one conversation and the comments waiting to be sent to it.
#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ChangesStore {
    pub view: ChangeView,
    pub conversation_id: String,
    pub files: Arc<Vec<ConversationChange>>,
    pub loaded: bool,
    pub load_error: String,
    pub incomplete: bool,
    /// The file shown without the line limit.
    pub full_path: String,
    pub comments: Vec<ReviewComment>,
    pub editing: Option<ReviewComment>,
    pub draft_body: String,
    /// Unsaved comments of the conversations shown before, by conversation.
    pub kept_drafts: BTreeMap<String, (ReviewComment, String)>,
    pub commit_open: bool,
    pub commit_excluded: BTreeSet<String>,
}

impl ChangesStore {
    pub fn initial() -> Self {
        Self {
            view: ChangeView::default(),
            conversation_id: String::new(),
            files: Arc::default(),
            loaded: false,
            load_error: String::new(),
            incomplete: false,
            full_path: String::new(),
            comments: Vec::new(),
            editing: None,
            draft_body: String::new(),
            kept_drafts: BTreeMap::new(),
            commit_open: false,
            commit_excluded: BTreeSet::new(),
        }
    }
}

/// Without a conversation there is only the repository to show.
pub fn shown_change_view(store: Store<WorkbenchStore>) -> ChangeView {
    if store.shell().active_conversation_id().get().is_empty() {
        ChangeView::Repository
    } else {
        store.tools().changes().view().get()
    }
}

const MAX_LISTED_FILES: usize = 300;

/// The rows of the file list. While committing it only holds what can be chosen.
pub fn listed_files(
    files: &[ConversationChange],
    committing: bool,
) -> impl Iterator<Item = &ConversationChange> + Clone {
    files
        .iter()
        .filter(move |file| file.uncommitted || !committing)
        .take(MAX_LISTED_FILES)
}

/// Files that committing the conversation would take, in list order.
pub fn files_to_commit(files: &[ConversationChange], excluded: &BTreeSet<String>) -> Vec<String> {
    listed_files(files, true)
        .filter(|file| !excluded.contains(&file.diff.path))
        .map(|file| file.diff.path.clone())
        .collect()
}
