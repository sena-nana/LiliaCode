//! 会话的工作位置与独立工作树的生命周期，见 `docs/design/v1-product-plan.md` 第 3.1、3.5 节。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, TryLockError};

use lilia_contracts::{
    ConversationId, ConversationWorkspace, ConversationWorktree, ProductError, ProjectId,
};
use lilia_plugin_coding::{
    CodingError, GhCli, MergeOutcome, MergePreflight, MergeRejection, MergeRequest, PullRequest,
    PullRequestDraft, PullRequestSupport, SessionWorktreeBase, WorktreeUnavailable,
    WorktreeUnfinished, branch_commit_titles, create_session_worktree, git_branch_commit,
    git_branch_delete, git_default_remote, git_publish_branch, git_worktree_remove_under,
    merge_execute, merge_preflight, session_worktree_base, suggest_branch_name,
    unpublished_base_commits, worktree_unfinished,
};
use lilia_plugin_workspace::WorkspaceSandbox;
use lilia_storage::SqliteProductStore;

use crate::conversation_bridge::is_default_conversation_title;
use crate::mcp_directories::DirectoryRemoval;
use crate::runtime::project_workspace_sandbox_for_store;
use crate::turn_summary::turn_summaries;
use crate::{
    ChangeScope, CheckKind, CheckOutcome, ConversationRunState, HarnessError, LiliaAgentEngine,
    LiliaHarnessRuntime,
};

const CONVERSATION_PREFIX: &str = "conversation:";

/// Names a directory to work in: that of a project, or the worktree of a conversation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum WorkspaceRef {
    Project(ProjectId),
    Conversation(ConversationId),
}

impl WorkspaceRef {
    /// A stable text form, read back by [`Self::parse`].
    pub fn key(&self) -> String {
        match self {
            Self::Project(id) => id.as_str().to_owned(),
            Self::Conversation(id) => format!("{CONVERSATION_PREFIX}{}", id.as_str()),
        }
    }

    pub fn parse(key: &str) -> Result<Self, HarnessError> {
        Ok(match key.strip_prefix(CONVERSATION_PREFIX) {
            Some(id) => Self::Conversation(ConversationId::new(id)?),
            None => Self::Project(ProjectId::new(key)?),
        })
    }
}

impl From<&ProjectId> for WorkspaceRef {
    fn from(id: &ProjectId) -> Self {
        Self::Project(id.clone())
    }
}

impl From<&WorkspaceRef> for WorkspaceRef {
    fn from(workspace: &WorkspaceRef) -> Self {
        workspace.clone()
    }
}

/// What the user sees before merging or publishing a branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeOverview {
    pub branch: String,
    /// What the branch points to, and the only commit that is pushed once the user agrees.
    pub source_commit: String,
    pub base_branch: String,
    /// See [`branch_commit_titles`].
    pub commit_titles: Vec<String>,
    pub files: Vec<MergeFile>,
    pub uncommitted_files: Vec<String>,
    /// The error says why the project directory cannot take the merge at all.
    pub preflight: Result<MergePreflight, String>,
    pub tests: Option<CheckOutcome>,
    /// See [`WorktreeUnfinished::ignored_files`].
    pub ignored_files: Vec<String>,
    pub remote: Option<String>,
    /// Commits of the base branch that `remote` lacks and that pushing the branch brings along.
    pub unpublished_base_commits: usize,
    /// Whether a pull request can be opened on `remote`, or `None` as long as nobody knows; see
    /// [`ConversationWorkspaces::pull_request_support`].
    pub pull_request: Option<PullRequestSupport>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeFile {
    pub path: String,
    pub added_lines: usize,
    pub removed_lines: usize,
}

/// What becomes of the branch when its worktree is removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorktreeRemoval {
    /// Refuses when edits or commits would be lost, or ignored files other than these.
    Finished { ignored: Vec<String> },
    /// Refuses when edits would be lost, or ignored files other than these; the commits stay on
    /// the branch.
    KeepBranch { ignored: Vec<String> },
    /// Removes the worktree and the branch with everything in them, provided that this is still
    /// all there is to lose.
    Discard(WorktreeUnfinished),
    /// Only gives up the worktree and keeps its files and its branch where they are. For one that
    /// Git cannot look into, for example because it or the repository was moved. A later message
    /// goes on from that branch in a new worktree.
    LeaveBehind,
    /// Only gives up the worktree, which other conversations keep using. Refuses once none does.
    KeepForOthers,
}

impl WorktreeRemoval {
    fn check(&self, left: &WorktreeUnfinished) -> Result<(), HarnessError> {
        let nothing_but = |seen: &[String]| {
            if left.ignored_files.iter().all(|path| seen.contains(path)) {
                Ok(())
            } else {
                Err(HarnessError::WorktreeChanged)
            }
        };
        match self {
            Self::Finished { ignored } if left.is_finished() => nothing_but(ignored),
            Self::KeepBranch { ignored }
                if left.uncommitted_files.is_empty() && left.commits_off_branch == 0 =>
            {
                nothing_but(ignored)
            }
            Self::Finished { .. } | Self::KeepBranch { .. } => {
                Err(HarnessError::WorktreeUnfinished)
            }
            Self::Discard(seen) if seen == left => Ok(()),
            Self::Discard(_) | Self::LeaveBehind | Self::KeepForOthers => {
                Err(HarnessError::WorktreeChanged)
            }
        }
    }
}

/// One lock for each conversation, so that its directory is not removed while it is prepared.
fn directory_lock(conversation: &ConversationId) -> Arc<Mutex<()>> {
    static LOCKS: LazyLock<Mutex<HashMap<ConversationId, Arc<Mutex<()>>>>> =
        LazyLock::new(Mutex::default);
    let mut locks = LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks.retain(|_, lock| Arc::strong_count(lock) > 1);
    Arc::clone(locks.entry(conversation.clone()).or_default())
}

macro_rules! hold_directory {
    ($conversation:expr) => {
        let lock = directory_lock($conversation);
        let _held = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    };
    // For callers that must not wait until git is done.
    ($conversation:expr, or $busy:expr) => {
        let lock = directory_lock($conversation);
        let _held = match lock.try_lock() {
            Ok(held) => held,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => return Err($busy),
        };
    };
}

struct Occupant {
    conversation: ConversationId,
    title: String,
    worktree: OccupiedWorktree,
}

/// How the worktree of an occupant lies to the directory it occupies.
#[derive(PartialEq, Eq)]
enum OccupiedWorktree {
    None,
    Same,
    Inside,
}

fn titles_sharing(occupants: &[Occupant], conversation: &ConversationId) -> Vec<String> {
    occupants
        .iter()
        .filter(|occupant| {
            occupant.worktree == OccupiedWorktree::Same && occupant.conversation != *conversation
        })
        .map(|occupant| occupant.title.clone())
        .collect()
}

/// What a conversation changed and work on its worktree, which may take long. It does not need the
/// runtime, so a host can run it without keeping the runtime locked.
#[derive(Clone)]
pub struct ConversationWorkspaces {
    pub(crate) store: Arc<SqliteProductStore>,
    pub(crate) engine: Arc<LiliaAgentEngine>,
    github_cli: Option<PathBuf>,
}

impl ConversationWorkspaces {
    /// What would be lost with the worktree of `conversation`; `None` when it has none. Fails
    /// when that cannot be told, for example because the directory was deleted or renamed.
    pub fn unfinished(
        &self,
        conversation: &ConversationId,
    ) -> Result<Option<WorktreeUnfinished>, HarnessError> {
        let ConversationWorkspace::Worktree(worktree) = load_workspace(&self.store, conversation)?
        else {
            return Ok(None);
        };
        Ok(Some(unfinished(&worktree)?))
    }

    /// The other conversations that have the worktree of `conversation` as their own, by title.
    pub fn sharing_worktree(
        &self,
        conversation: &ConversationId,
    ) -> Result<Vec<String>, HarnessError> {
        let ConversationWorkspace::Worktree(worktree) = load_workspace(&self.store, conversation)?
        else {
            return Ok(Vec::new());
        };
        let occupants = self.occupants(&worktree.path)?;
        Ok(titles_sharing(&occupants, conversation))
    }

    /// Every conversation that works in `path` or below it, in its own worktree or its project's
    /// directory.
    fn occupants(&self, path: &str) -> Result<Vec<Occupant>, HarnessError> {
        let Ok(root) = Path::new(path).canonicalize() else {
            return Ok(Vec::new());
        };
        let mut projects = HashMap::new();
        let mut occupants = Vec::new();
        for conversation in self.store.list_conversations()? {
            let (directory, own_worktree) = match &conversation.workspace {
                ConversationWorkspace::Worktree(worktree) => {
                    (Path::new(&worktree.path).canonicalize().ok(), true)
                }
                _ => {
                    let directory = projects
                        .entry(conversation.project_id.clone())
                        .or_insert_with(|| {
                            project_workspace_sandbox_for_store(
                                &self.store,
                                &conversation.project_id,
                            )
                            .ok()
                            .map(|sandbox| sandbox.root().to_path_buf())
                        });
                    (directory.clone(), false)
                }
            };
            let Some(directory) = directory.filter(|directory| directory.starts_with(&root)) else {
                continue;
            };
            occupants.push(Occupant {
                conversation: conversation.id,
                title: conversation.title,
                worktree: match (own_worktree, directory == root) {
                    (false, _) => OccupiedWorktree::None,
                    (true, true) => OccupiedWorktree::Same,
                    (true, false) => OccupiedWorktree::Inside,
                },
            });
        }
        Ok(occupants)
    }

    /// Fails while a conversation works in the directory of `worktree`, or has its worktree in it.
    fn check_unoccupied(&self, worktree: &ConversationWorktree) -> Result<(), HarnessError> {
        for occupant in self.occupants(&worktree.path)? {
            self.check_idle(&occupant.conversation)?;
            if occupant.worktree == OccupiedWorktree::Inside {
                return Err(HarnessError::WorktreeInUse);
            }
        }
        Ok(())
    }

    fn check_idle(&self, conversation: &ConversationId) -> Result<(), HarnessError> {
        match self.engine.run_states().state(conversation) {
            ConversationRunState::Running | ConversationRunState::WaitingUser => {
                Err(HarnessError::ConversationRunning)
            }
            ConversationRunState::Idle | ConversationRunState::Failed => Ok(()),
        }
    }

    /// Removes the worktree of `conversation`. A later message gets a new one from the branch the
    /// project then has checked out. A worktree that other conversations have as their own stays
    /// with its branch, whatever `removal` says; their titles are returned.
    pub fn remove(
        &self,
        conversation: &ConversationId,
        removal: WorktreeRemoval,
    ) -> Result<Vec<String>, HarnessError> {
        // One order for all, so that two removals never wait for each other.
        let occupants = self.occupants(&self.worktree_of(conversation)?.path)?;
        let mut held: Vec<_> = occupants
            .into_iter()
            .map(|occupant| occupant.conversation)
            .chain([conversation.clone()])
            .collect();
        held.sort();
        held.dedup();
        let locks: Vec<_> = held.iter().map(directory_lock).collect();
        let _held: Vec<_> = locks
            .iter()
            .map(|lock| lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
            .collect();

        self.check_idle(conversation)?;
        let worktree = self.worktree_of(conversation)?;
        let sharing = titles_sharing(&self.occupants(&worktree.path)?, conversation);
        let mut from = None;
        if !sharing.is_empty() {
            self.engine
                .agent_processes()
                .stop_session(conversation.as_str());
        } else if removal == WorktreeRemoval::LeaveBehind {
            if unfinished(&worktree).is_ok() {
                return Err(HarnessError::WorktreeChanged);
            }
            let _no_servers = self.end_processes(conversation, &worktree);
            from = Some(worktree.branch.clone());
        } else {
            self.check_unoccupied(&worktree)?;
            removal.check(&unfinished(&worktree)?)?;
            let _no_servers = self.end_processes(conversation, &worktree);
            delete_worktree(&worktree, &removal, || self.check_unoccupied(&worktree))?;
        }
        replace_workspace(
            &self.store,
            conversation,
            &ConversationWorkspace::Worktree(worktree),
            ConversationWorkspace::PlannedWorktree { branch: None, from },
        )?;
        Ok(sharing)
    }

    /// Windows does not remove a directory that a process works in. MCP servers stay away until the
    /// result is dropped.
    fn end_processes(
        &self,
        conversation: &ConversationId,
        worktree: &ConversationWorktree,
    ) -> DirectoryRemoval {
        self.engine
            .agent_processes()
            .stop_session(conversation.as_str());
        let removal = self
            .engine
            .mcp()
            .clear_for_removal(Path::new(&worktree.path));
        let Ok(root) = Path::new(&worktree.path).canonicalize() else {
            return removal;
        };
        let terminals = self.engine.terminal_service();
        for terminal in terminals.list_sessions() {
            if Path::new(&terminal.cwd)
                .canonicalize()
                .is_ok_and(|cwd| cwd.starts_with(&root))
            {
                let _ = terminals.close_session(&terminal.session_id);
            }
        }
        removal
    }

    pub fn preflight_merge(
        &self,
        conversation: &ConversationId,
    ) -> Result<MergePreflight, HarnessError> {
        let worktree = self.worktree_of(conversation)?;
        let target = open_project_directory(&worktree)?;
        Ok(merge_preflight(
            &target,
            &worktree.base_branch,
            &worktree.branch,
        )?)
    }

    /// Merges the branch of `conversation` into its base branch, as `preflight` showed it.
    pub fn merge(
        &self,
        conversation: &ConversationId,
        preflight: &MergePreflight,
    ) -> Result<MergeOutcome, HarnessError> {
        let worktree = self.worktree_of(conversation)?;
        let target = open_project_directory(&worktree)?;
        Ok(merge_execute(
            &target,
            &MergeRequest {
                base_branch: worktree.base_branch,
                source_branch: worktree.branch,
                expected_source: preflight.source_commit.clone(),
                expected_target: preflight.target_commit.clone(),
                message: None,
            },
        )?)
    }

    /// Pushes the branch of `conversation` to the branch of that name on `remote`. Refuses when it
    /// no longer points to `commit`.
    pub fn push(
        &self,
        conversation: &ConversationId,
        remote: &str,
        commit: &str,
    ) -> Result<(), HarnessError> {
        let worktree = self.worktree_of(conversation)?;
        let sandbox = open_worktree(&worktree)?;
        Ok(git_publish_branch(
            &sandbox,
            remote,
            &worktree.branch,
            commit,
        )?)
    }

    fn gh(&self) -> GhCli {
        self.github_cli
            .as_ref()
            .map_or_else(GhCli::discover, GhCli::with_program)
    }

    /// Whether `gh` can open a pull request on `remote`. Starts a process, so it takes a moment.
    pub fn pull_request_support(
        &self,
        conversation: &ConversationId,
        remote: &str,
    ) -> Result<PullRequestSupport, HarnessError> {
        let sandbox = open_worktree(&self.worktree_of(conversation)?)?;
        Ok(self.gh().support(&sandbox, remote)?)
    }

    /// Opens a pull request for the pushed `commit`, unless there already is one.
    pub fn create_pull_request(
        &self,
        conversation: &ConversationId,
        remote: &str,
        commit: &str,
        title: &str,
        body: &str,
    ) -> Result<PullRequest, HarnessError> {
        let worktree = self.worktree_of(conversation)?;
        let sandbox = open_worktree(&worktree)?;
        Ok(self.gh().create_pull_request(
            &sandbox,
            &PullRequestDraft {
                remote: remote.to_owned(),
                title: title.to_owned(),
                body: body.to_owned(),
                base: worktree.base_branch,
                head: worktree.branch,
                commit: commit.to_owned(),
            },
        )?)
    }

    fn worktree_of(
        &self,
        conversation: &ConversationId,
    ) -> Result<ConversationWorktree, HarnessError> {
        match load_workspace(&self.store, conversation)? {
            ConversationWorkspace::Worktree(worktree) => Ok(worktree),
            _ => Err(HarnessError::NoWorktree),
        }
    }
}

impl LiliaHarnessRuntime {
    pub fn workspaces(&self) -> ConversationWorkspaces {
        ConversationWorkspaces {
            store: self.shared_product_store(),
            engine: self.shared_engine(),
            github_cli: self.github_cli(),
        }
    }

    pub fn conversation_workspace(
        &self,
        conversation: &ConversationId,
    ) -> Result<ConversationWorkspace, HarnessError> {
        load_workspace(self.product_store(), conversation)
    }

    /// The directory whose files belong to `conversation`: its worktree, or its project's.
    pub fn conversation_workspace_ref(
        &self,
        conversation: &ConversationId,
    ) -> Result<WorkspaceRef, HarnessError> {
        Ok(match self.conversation_workspace(conversation)? {
            ConversationWorkspace::Worktree(_) => WorkspaceRef::Conversation(conversation.clone()),
            _ => WorkspaceRef::Project(
                self.product_store()
                    .get_conversation(conversation)?
                    .project_id,
            ),
        })
    }

    pub fn workspace_sandbox(
        &self,
        workspace: impl Into<WorkspaceRef>,
    ) -> Result<WorkspaceSandbox, HarnessError> {
        let store = self.product_store();
        match workspace.into() {
            WorkspaceRef::Project(project) => project_workspace_sandbox_for_store(store, &project),
            WorkspaceRef::Conversation(conversation) => {
                match load_workspace(store, &conversation)? {
                    ConversationWorkspace::Worktree(worktree) => open_worktree(&worktree),
                    // Whoever still shows the worktree must not change the project directory.
                    _ => Err(HarnessError::NoWorktree),
                }
            }
        }
    }

    /// What a new worktree of the project would start from, or why it cannot have one.
    pub fn worktree_base(&self, project: &ProjectId) -> Result<SessionWorktreeBase, HarnessError> {
        Ok(session_worktree_base(&self.workspace_sandbox(project)?)?)
    }

    /// Chooses where `conversation` works. Impossible once it has worked somewhere. Whether the
    /// project can have worktrees shows in [`Self::worktree_base`] or when a message is sent.
    pub fn choose_conversation_workspace(
        &self,
        conversation: &ConversationId,
        worktree: bool,
    ) -> Result<(), HarnessError> {
        hold_directory!(conversation, or HarnessError::ConversationRunning);
        let current = self.conversation_workspace(conversation)?;
        let planned = matches!(current, ConversationWorkspace::PlannedWorktree { .. });
        if worktree && planned {
            return Ok(());
        }
        if !planned && self.conversation_started(conversation)? {
            return Err(HarnessError::WorkspaceFixed);
        }
        let workspace = if worktree {
            ConversationWorkspace::PlannedWorktree {
                branch: None,
                from: None,
            }
        } else {
            ConversationWorkspace::ProjectDirectory
        };
        if planned {
            // Started or not, nothing has worked in a directory that does not exist yet.
            return replace_workspace(self.product_store(), conversation, &current, workspace);
        }
        let expected = self
            .product_store()
            .get_conversation(conversation)?
            .revision;
        self.set_conversation_workspace(conversation, workspace, expected.into())?;
        Ok(())
    }

    /// Moves `conversation` to another project. Its worktree belongs to the repository of the
    /// current one, so it has to go first.
    pub fn move_conversation(
        &self,
        conversation: &ConversationId,
        project: &ProjectId,
    ) -> Result<(), HarnessError> {
        hold_directory!(conversation, or HarnessError::ConversationRunning);
        if self
            .product_store()
            .get_conversation(conversation)?
            .project_id
            == *project
        {
            return Ok(());
        }
        let workspace = self.conversation_workspace(conversation)?;
        if has_worktree(self.product_store(), conversation)? {
            return Err(HarnessError::WorktreeInUse);
        }
        self.product_store()
            .move_conversation(conversation, project)?;
        match workspace {
            ConversationWorkspace::ProjectDirectory => Ok(()),
            _ => replace_workspace(
                self.product_store(),
                conversation,
                &workspace,
                ConversationWorkspace::PlannedWorktree {
                    branch: None,
                    from: None,
                },
            ),
        }
    }

    pub fn conversation_started(
        &self,
        conversation: &ConversationId,
    ) -> Result<bool, HarnessError> {
        Ok(!self.conversation_messages(conversation)?.is_empty())
    }

    /// Creates the worktree planned for `conversation`, and fails when an existing one has
    /// disappeared.
    pub fn prepare_conversation_workspace(
        &self,
        conversation: &ConversationId,
        prompt: &str,
    ) -> Result<PreparedWorkspace, HarnessError> {
        prepare_workspace(
            self.product_store(),
            self.paths().home(),
            conversation,
            prompt,
        )
    }

    /// Every conversation that has a worktree of its own.
    pub fn conversation_worktrees(
        &self,
    ) -> Result<Vec<(ConversationId, ConversationWorktree)>, HarnessError> {
        Ok(self
            .product_store()
            .list_conversations()?
            .into_iter()
            .filter_map(|conversation| match conversation.workspace {
                ConversationWorkspace::Worktree(worktree) => Some((conversation.id, worktree)),
                _ => None,
            })
            .collect())
    }

    /// Replaces the branch name of a worktree that does not exist yet; empty leaves it to the title.
    pub fn name_planned_branch(
        &self,
        conversation: &ConversationId,
        branch: &str,
    ) -> Result<(), HarnessError> {
        hold_directory!(conversation, or HarnessError::ConversationRunning);
        let current = self.conversation_workspace(conversation)?;
        let ConversationWorkspace::PlannedWorktree { from, .. } = &current else {
            return Err(HarnessError::WorkspaceFixed);
        };
        let named = ConversationWorkspace::PlannedWorktree {
            branch: chosen_branch(branch),
            from: from.clone(),
        };
        replace_workspace(self.product_store(), conversation, &current, named)
    }
}

impl ConversationWorkspaces {
    /// Everything to decide on before the work of `conversation` leaves its worktree.
    pub fn merge_overview(
        &self,
        conversation: &ConversationId,
    ) -> Result<MergeOverview, HarnessError> {
        let worktree = self.worktree_of(conversation)?;
        let sandbox = open_worktree(&worktree)?;
        // Read first, so that a commit made in between is noticed later on.
        let source_commit = git_branch_commit(&sandbox, &worktree.branch)?.ok_or_else(|| {
            CodingError::from(MergeRejection::SourceMissing {
                branch: worktree.branch.clone(),
            })
        })?;
        let changes = self.conversation_changes(conversation, ChangeScope::Conversation)?;
        let remote = git_default_remote(&sandbox)?;
        let unfinished = unfinished(&worktree)?;
        let unpublished_base_commits = match &remote {
            Some(remote) => {
                unpublished_base_commits(&sandbox, &worktree.branch, &worktree.base_branch, remote)?
            }
            None => 0,
        };
        Ok(MergeOverview {
            files: changes
                .files
                .into_iter()
                .map(|file| MergeFile {
                    path: file.diff.path,
                    added_lines: file.added_lines,
                    removed_lines: file.removed_lines,
                })
                .collect(),
            uncommitted_files: unfinished.uncommitted_files,
            ignored_files: unfinished.ignored_files,
            preflight: self
                .preflight_merge(conversation)
                .map_err(|error| error.to_string()),
            tests: self.latest_test_outcome(conversation)?,
            commit_titles: branch_commit_titles(&sandbox, &worktree.branch, &worktree.base_branch)?,
            branch: worktree.branch,
            source_commit,
            base_branch: worktree.base_branch,
            remote,
            unpublished_base_commits,
            pull_request: None,
        })
    }

    /// The outcome of the tests run last, unless files were changed in a later turn.
    fn latest_test_outcome(
        &self,
        conversation: &ConversationId,
    ) -> Result<Option<CheckOutcome>, HarnessError> {
        let summaries = turn_summaries(&self.store, &self.engine, conversation)?;
        for turn in self.conversation_turns(conversation)?.iter().rev() {
            let Some(summary) = summaries.get(turn) else {
                continue;
            };
            let outcomes: Vec<CheckOutcome> = summary
                .checks
                .iter()
                .filter(|check| matches!(check.kind, CheckKind::Tests | CheckKind::TestsAndChecks))
                .map(|check| check.outcome)
                .collect();
            if !outcomes.is_empty() {
                return Ok(Some(
                    [
                        CheckOutcome::Failed,
                        CheckOutcome::Unfinished,
                        CheckOutcome::Unknown,
                    ]
                    .into_iter()
                    .find(|outcome| outcomes.contains(outcome))
                    .unwrap_or(CheckOutcome::Passed),
                ));
            }
            if summary.files_changed > 0 {
                break;
            }
        }
        Ok(None)
    }
}

/// The directory a message is about to work in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedWorkspace {
    /// `None` when the project is not bound to a directory.
    pub directory: Option<PathBuf>,
    /// The worktree did not exist before.
    pub created: bool,
}

/// Makes the directory of `conversation` ready for `prompt`. Creates a planned worktree, named
/// after the title of the conversation or, while that is the default one, after `prompt`. Fails
/// when an existing worktree has disappeared.
pub(crate) fn prepare_workspace(
    store: &SqliteProductStore,
    home: &Path,
    conversation: &ConversationId,
    prompt: &str,
) -> Result<PreparedWorkspace, HarnessError> {
    hold_directory!(conversation);
    let stored = store.get_conversation(conversation)?;
    let planned = load_workspace(store, conversation)?;
    let (branch, from) = match planned.clone() {
        ConversationWorkspace::ProjectDirectory => {
            return Ok(PreparedWorkspace {
                directory: project_workspace_sandbox_for_store(store, &stored.project_id)
                    .ok()
                    .map(|sandbox| sandbox.root().to_path_buf()),
                created: false,
            });
        }
        ConversationWorkspace::Worktree(worktree) => {
            return Ok(PreparedWorkspace {
                directory: Some(open_worktree(&worktree)?.root().to_path_buf()),
                created: false,
            });
        }
        ConversationWorkspace::PlannedWorktree { branch, from } => (branch, from),
        ConversationWorkspace::Unreadable => return Err(HarnessError::WorkspaceUnreadable),
    };
    let sandbox = project_workspace_sandbox_for_store(store, &stored.project_id)?;
    let named = branch.clone();
    let branch = match branch {
        Some(branch) => branch,
        None if is_default_conversation_title(&stored.title) => {
            suggest_branch_name(&sandbox, prompt)?
        }
        None => suggest_branch_name(&sandbox, &stored.title)?,
    };
    let root = worktrees_dir(home, &stored.project_id);
    let created = match create_session_worktree(&sandbox, &root, &branch, from.as_deref()) {
        Err(error @ CodingError::WorktreeUnavailable(WorktreeUnavailable::StartMissing { .. })) => {
            // Told once; the next message starts from the project's branch.
            let fresh = ConversationWorkspace::PlannedWorktree {
                branch: named,
                from: None,
            };
            replace_workspace(store, conversation, &planned, fresh)?;
            return Err(error.into());
        }
        created => created?,
    };
    let workspace = ConversationWorkspace::Worktree(ConversationWorktree {
        path: created.path.display().to_string(),
        directory: created.directory.display().to_string(),
        project_directory: sandbox.root().display().to_string(),
        branch: created.branch.clone(),
        base_branch: created.base_branch,
        base_commit: created.base_commit,
    });
    if let Err(error) = replace_workspace(store, conversation, &planned, workspace) {
        let _ = git_worktree_remove_under(&sandbox, &root, &created.path, true);
        let _ = git_branch_delete(&sandbox, &created.branch, true);
        return Err(error);
    }
    Ok(PreparedWorkspace {
        directory: Some(created.directory),
        created: true,
    })
}

pub(crate) fn worktrees_dir(home: &Path, project: &ProjectId) -> PathBuf {
    let name: String = project
        .as_str()
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    home.join("worktrees").join(name)
}

/// Fails when the place is no longer the one that was `seen`. Other changes to the conversation,
/// such as a new title, do not matter.
fn replace_workspace(
    store: &SqliteProductStore,
    conversation: &ConversationId,
    seen: &ConversationWorkspace,
    workspace: ConversationWorkspace,
) -> Result<(), HarnessError> {
    loop {
        let current = store.get_conversation(conversation)?;
        if current.workspace != *seen {
            return Err(HarnessError::WorktreeChanged);
        }
        let saved = store.set_conversation_workspace(
            conversation,
            workspace.clone(),
            current.revision.into(),
        );
        match saved {
            Err(ProductError::Conflict { .. }) => {}
            saved => return Ok(saved.map(|_| ())?),
        }
    }
}

pub(crate) fn load_workspace(
    store: &SqliteProductStore,
    conversation: &ConversationId,
) -> Result<ConversationWorkspace, HarnessError> {
    match store.get_conversation(conversation)?.workspace {
        ConversationWorkspace::Unreadable => Err(HarnessError::WorkspaceUnreadable),
        workspace => Ok(workspace),
    }
}

fn chosen_branch(branch: &str) -> Option<String> {
    let branch = branch.trim();
    (!branch.is_empty()).then(|| branch.to_owned())
}

pub(crate) fn has_worktree(
    store: &SqliteProductStore,
    conversation: &ConversationId,
) -> Result<bool, HarnessError> {
    Ok(matches!(
        store.get_conversation(conversation)?.workspace,
        ConversationWorkspace::Worktree(_)
    ))
}

/// Where a fork of a conversation in `source` works: in a worktree of its own when the source has
/// one, starting from the same commits.
pub(crate) fn forked_workspace(
    source: ConversationWorkspace,
) -> Result<ConversationWorkspace, HarnessError> {
    let from = match source {
        ConversationWorkspace::ProjectDirectory => {
            return Ok(ConversationWorkspace::ProjectDirectory);
        }
        ConversationWorkspace::PlannedWorktree { from, .. } => from,
        ConversationWorkspace::Worktree(worktree) => Some(worktree.branch),
        ConversationWorkspace::Unreadable => return Err(HarnessError::WorkspaceUnreadable),
    };
    Ok(ConversationWorkspace::PlannedWorktree { branch: None, from })
}

/// Bytes below `path`, without following links.
pub fn directory_size(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.metadata() {
            Ok(metadata) if metadata.is_dir() => directory_size(&entry.path()),
            Ok(metadata) => metadata.len(),
            Err(_) => 0,
        })
        .sum()
}

/// Whether the worktree still is one. Git would otherwise go on in a repository further up, such as
/// one that the data directory lies in.
pub(crate) fn is_worktree(worktree: &ConversationWorktree) -> bool {
    Path::new(&worktree.path).join(".git").exists()
}

pub(crate) fn open_worktree(
    worktree: &ConversationWorktree,
) -> Result<WorkspaceSandbox, HarnessError> {
    WorkspaceSandbox::new(&worktree.directory)
        .ok()
        .filter(|_| is_worktree(worktree))
        .ok_or_else(|| HarnessError::WorktreeMissing(worktree.directory.clone()))
}

fn delete_worktree(
    worktree: &ConversationWorktree,
    removal: &WorktreeRemoval,
    check_unoccupied: impl FnOnce() -> Result<(), HarnessError>,
) -> Result<(), HarnessError> {
    // A process that just ended may have written something.
    let left = unfinished(worktree)?;
    removal.check(&left)?;
    let sandbox = open_project_directory(worktree)?;
    let discard = matches!(removal, WorktreeRemoval::Discard(_));
    let path = Path::new(&worktree.path);
    check_unoccupied()?;
    let remove =
        |force| git_worktree_remove_under(&sandbox, path.parent().unwrap_or(path), path, force);
    if let Err(error) = remove(discard) {
        // Git also refuses worktrees that merely contain submodules.
        if discard || unfinished(worktree)? != left {
            return Err(error.into());
        }
        remove(true)?;
    }
    if !matches!(removal, WorktreeRemoval::KeepBranch { .. }) {
        // The branch may be gone or have moved; the worktree is what counts here.
        let _ = git_branch_delete(&sandbox, &worktree.branch, discard);
    }
    Ok(())
}

fn open_project_directory(
    worktree: &ConversationWorktree,
) -> Result<WorkspaceSandbox, HarnessError> {
    Ok(WorkspaceSandbox::new(&worktree.project_directory).map_err(CodingError::from)?)
}

fn unfinished(worktree: &ConversationWorktree) -> Result<WorktreeUnfinished, HarnessError> {
    if !is_worktree(worktree) {
        return Err(HarnessError::WorktreeMissing(worktree.path.clone()));
    }
    let root = WorkspaceSandbox::new(&worktree.path).map_err(CodingError::from)?;
    Ok(worktree_unfinished(
        &root,
        &worktree.branch,
        &worktree.base_branch,
    )?)
}
