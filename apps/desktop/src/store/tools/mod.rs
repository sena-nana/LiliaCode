pub mod browser;
pub mod changes;
pub mod files;
pub mod git;
pub mod subagents;
pub mod terminal;

use nana_ui::runtime::view::Store;

pub use browser::*;
pub use changes::*;
pub use files::*;
pub use git::*;
pub use subagents::*;
pub use terminal::*;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ToolsStore {
    pub files: FilesStore,
    pub git: GitStore,
    pub changes: ChangesStore,
    pub terminal: TerminalStore,
    pub browser: BrowserStore,
    pub subagents: SubagentsStore,
}

impl ToolsStore {
    pub fn initial(git_status_summary: String) -> Self {
        Self {
            files: FilesStore::initial(),
            git: GitStore::initial(git_status_summary),
            changes: ChangesStore::initial(),
            terminal: TerminalStore::initial(),
            browser: BrowserStore::initial(),
            subagents: SubagentsStore::initial(),
        }
    }
}
