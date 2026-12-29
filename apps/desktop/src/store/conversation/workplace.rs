use std::sync::Arc;

use lilia_contracts::ConversationWorkspace;
use lilia_harness::{MergeOverview, PullRequestSupport};
use nana_ui::runtime::view::Store;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Workplace {
    #[default]
    ProjectDirectory,
    PlannedWorktree,
    Worktree,
}

/// Another conversation is at work in the project directory a message was about to go to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParallelWork {
    pub conversation_id: String,
    pub title: String,
}

/// Where the shown conversation works.
#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct WorkplaceStore {
    pub kind: Workplace,
    /// The branch of the worktree. For a planned one, the name the user typed, if any.
    pub branch: String,
    /// What the worktree starts from. Empty for a planned one that starts from the branch the project
    /// has checked out by then.
    pub base_branch: String,
    /// The place can no longer be chosen.
    pub started: bool,
    pub parallel: Option<ParallelWork>,
    pub merge: MergeStore,
}

impl WorkplaceStore {
    pub fn new(workspace: &ConversationWorkspace, started: bool) -> Self {
        let (kind, branch, base_branch) = match workspace {
            // Sending to an unreadable one is refused with the reason.
            ConversationWorkspace::ProjectDirectory | ConversationWorkspace::Unreadable => {
                (Workplace::ProjectDirectory, String::new(), String::new())
            }
            ConversationWorkspace::PlannedWorktree { branch, from } => (
                Workplace::PlannedWorktree,
                branch.clone().unwrap_or_default(),
                from.clone().unwrap_or_default(),
            ),
            ConversationWorkspace::Worktree(worktree) => (
                Workplace::Worktree,
                worktree.branch.clone(),
                worktree.base_branch.clone(),
            ),
        };
        Self {
            kind,
            branch,
            base_branch,
            started,
            parallel: None,
            merge: MergeStore::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MergeTarget {
    #[default]
    BaseBranch,
    PullRequest,
    Push,
}

/// The dialog that takes the work of a conversation out of its worktree.
#[derive(Clone, Debug, Default, PartialEq, Eq, Store)]
pub struct MergeStore {
    pub open: bool,
    pub conversation_id: String,
    pub title: String,
    pub overview: Option<Arc<MergeOverview>>,
    pub target: MergeTarget,
    /// Creating a pull request was chosen and turned out impossible, so `target` became pushing.
    pub pull_request_lost: bool,
    pub remove_worktree: bool,
    /// Edits in open files, in any window, that would go with the worktree.
    pub unsaved_files: Vec<String>,
    pub pull_request_title: String,
    pub pull_request_text: String,
    pub busy: bool,
    pub error: String,
}

impl MergeStore {
    /// Only once merged, and never when something would go that no commit contains.
    pub fn removes_by_default(&self) -> bool {
        self.target == MergeTarget::BaseBranch
            && self.unsaved_files.is_empty()
            && self
                .overview
                .as_ref()
                .is_some_and(|overview| overview.ignored_files.is_empty())
    }

    /// Why the chosen way to publish is closed right now.
    fn publish_blocked(&self) -> Option<String> {
        let overview = self.overview.as_ref()?;
        match self.target {
            MergeTarget::BaseBranch => None,
            _ if overview.remote.is_none() => Some(String::from("没有可以推送的远端")),
            MergeTarget::Push => None,
            MergeTarget::PullRequest => no_pull_request(overview),
        }
    }

    /// What the user has to know about the chosen way to publish.
    pub fn publish_note(&self) -> Option<String> {
        self.publish_blocked().or_else(|| {
            let overview = self.overview.as_ref()?;
            let lost = self.pull_request_lost && self.target == MergeTarget::Push;
            let reason = no_pull_request(overview).filter(|_| lost)?;
            Some(format!("{reason}，改为只推送分支"))
        })
    }

    /// Whether the chosen way out is open right now.
    pub fn can_confirm(&self) -> bool {
        !self.busy && self.overview.is_some() && self.confirm_blocked().is_none()
    }

    /// What keeps the chosen way out closed, once it is known what there is to take out.
    pub fn confirm_blocked(&self) -> Option<String> {
        let overview = self.overview.as_ref()?;
        if let Some(blocked) = self.publish_blocked() {
            return Some(blocked);
        }
        if !overview.uncommitted_files.is_empty() {
            return Some(String::from("先提交还没有提交的文件"));
        }
        match self.target {
            MergeTarget::Push => None,
            MergeTarget::PullRequest => self
                .pull_request_title
                .trim()
                .is_empty()
                .then(|| String::from("先填写标题")),
            MergeTarget::BaseBranch => match &overview.preflight {
                Err(reason) => Some(reason.clone()),
                Ok(preflight) if preflight.can_merge() => None,
                Ok(preflight) if !preflight.conflicts.is_empty() => {
                    Some(format!("先处理与 {} 的冲突", overview.base_branch))
                }
                Ok(preflight) if !preflight.blocking_files.is_empty() => {
                    Some(String::from("先处理当前目录中没有提交的改动"))
                }
                Ok(_) => Some(format!("没有需要合入 {} 的提交", overview.base_branch)),
            },
        }
    }

    /// Fills in the text for a new pull request, unless the user changed what was filled in for the
    /// commits known before.
    pub fn suggest_text(&mut self, overview: &MergeOverview) {
        let known = self.overview.as_deref();
        if self.pull_request_text == known.map(suggested_text).unwrap_or_default() {
            self.pull_request_text = suggested_text(overview);
        }
    }
}

fn suggested_text(overview: &MergeOverview) -> String {
    let titles = overview.commit_titles.iter();
    let lines: Vec<_> = titles.map(|title| format!("- {title}")).collect();
    lines.join("\n")
}

/// Why no pull request can be created, as far as that is known.
fn no_pull_request(overview: &MergeOverview) -> Option<String> {
    match overview.pull_request.as_ref()? {
        PullRequestSupport::Available { .. } => None,
        PullRequestSupport::NotInstalled => {
            Some(String::from("没有找到 GitHub CLI（gh），不能创建 PR"))
        }
        PullRequestSupport::NotSignedIn { host } => {
            Some(format!("GitHub CLI 没有登录 {host}，不能创建 PR"))
        }
        PullRequestSupport::UnsupportedRemote => Some(format!(
            "不能在 {} 上创建 PR",
            overview.remote.as_deref().unwrap_or_default()
        )),
    }
}

/// A worktree on disk, as listed for cleaning up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeRow {
    pub conversation_id: String,
    pub title: String,
    pub branch: String,
    pub bytes: u64,
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}
