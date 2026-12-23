//! 会话的工作位置与独立工作树的生命周期，见 `docs/design/v1-product-plan.md` 第 3.1、3.5 节。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, TryLockError};

use lilia_contracts::{
    ConversationId, ConversationWorkspace, ConversationWorktree, ExpectedRevision,
    ProductConversation, ProductEntity, ProductEntityKind, ProductError, ProjectId, TaskId,
};
use lilia_plugin_coding::{
    CodingError, GhCli, MergeOutcome, MergePreflight, MergeRequest, PullRequest, PullRequestDraft,
    PullRequestSupport, SessionWorktreeBase, WorktreeUnfinished, create_session_worktree,
    git_branch_delete, git_default_remote, git_push, git_worktree_remove_under, merge_execute,
    merge_preflight, session_worktree_base, suggest_branch_name, worktree_unfinished,
};
use lilia_plugin_workspace::WorkspaceSandbox;
use lilia_storage::{ProductRepository, SqliteProductStore};

use crate::runtime::project_workspace_sandbox_for_store;
use crate::task_bridge::is_default_task_title;
use crate::{
    ChangeScope, CheckKind, CheckOutcome, ConversationRunState, ConversationRunStates,
    HarnessError, LiliaHarnessRuntime,
};

const CONVERSATION_PREFIX: &str = "conversation:";

/// Names a directory to work in: that of a project, or the worktree of a conversation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum WorkspaceRef {
    Project(ProjectId),
    Conversation(TaskId),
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
            Some(id) => Self::Conversation(TaskId::new(id)?),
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
    pub base_branch: String,
    pub files: Vec<MergeFile>,
    pub uncommitted_files: Vec<String>,
    /// The error says why the project directory cannot take the merge at all.
    pub preflight: Result<MergePreflight, String>,
    pub tests: Option<CheckOutcome>,
    /// Files that no commit contains and that go away with the worktree.
    pub ignored_files: Vec<String>,
    pub remote: Option<String>,
    /// A pull request can be opened on `remote`; see [`ConversationWorkspaces::supports_pull_request`].
    pub pull_request: bool,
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
    /// Refuses when edits or commits would be lost.
    Finished,
    /// Refuses when edits would be lost; the commits stay on the branch.
    KeepBranch,
    /// Removes the worktree and the branch with everything in them, provided that this is still
    /// all there is to lose.
    Discard(WorktreeUnfinished),
}

/// One lock for each conversation, so that its directory is not removed while it is prepared.
fn directory_lock(conversation: &TaskId) -> Arc<Mutex<()>> {
    static LOCKS: LazyLock<Mutex<HashMap<TaskId, Arc<Mutex<()>>>>> = LazyLock::new(Mutex::default);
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

/// Work on conversation worktrees that may take long, such as pushing. It does not need the
/// runtime, so a host can run it without keeping the runtime locked.
#[derive(Clone)]
pub struct ConversationWorkspaces {
    store: Arc<SqliteProductStore>,
    run_states: Arc<ConversationRunStates>,
}

impl ConversationWorkspaces {
    /// What would be lost with the worktree of `conversation`; `None` when it has none on disk.
    pub fn unfinished(
        &self,
        conversation: &TaskId,
    ) -> Result<Option<WorktreeUnfinished>, HarnessError> {
        let ConversationWorkspace::Worktree(worktree) = load_workspace(&self.store, conversation)?
        else {
            return Ok(None);
        };
        if !Path::new(&worktree.path).exists() {
            return Ok(None);
        }
        Ok(Some(unfinished(&worktree)?))
    }

    /// Removes the worktree of `conversation`. A later message gets a new one from the branch the
    /// project then has checked out.
    pub fn remove(
        &self,
        conversation: &TaskId,
        removal: WorktreeRemoval,
    ) -> Result<(), HarnessError> {
        hold_directory!(conversation);
        if matches!(
            self.run_states.state(conversation),
            ConversationRunState::Running | ConversationRunState::WaitingUser
        ) {
            return Err(HarnessError::ConversationRunning);
        }
        let worktree = self.worktree_of(conversation)?;
        let sandbox = open_project_directory(&worktree)?;
        let discard = matches!(removal, WorktreeRemoval::Discard(_));
        let path = Path::new(&worktree.path);
        if path.exists() {
            let unfinished = unfinished(&worktree)?;
            match &removal {
                WorktreeRemoval::Finished if !unfinished.is_finished() => {
                    return Err(HarnessError::WorktreeUnfinished);
                }
                WorktreeRemoval::KeepBranch
                    if !unfinished.uncommitted_files.is_empty()
                        || unfinished.commits_off_branch > 0 =>
                {
                    return Err(HarnessError::WorktreeUnfinished);
                }
                WorktreeRemoval::Discard(seen) if *seen != unfinished => {
                    return Err(HarnessError::WorktreeChanged);
                }
                _ => {}
            }
            // Refuses edits made since the check above unless they are to be discarded.
            git_worktree_remove_under(&sandbox, path.parent().unwrap_or(path), path, discard)?;
        }
        if removal != WorktreeRemoval::KeepBranch {
            // The branch may be gone or have moved; the worktree is what counts here.
            let _ = git_branch_delete(&sandbox, &worktree.branch, discard);
        }
        self.save_workspace(
            conversation,
            ConversationWorkspace::PlannedWorktree {
                branch: None,
                from: None,
            },
        )
    }

    pub fn preflight_merge(&self, conversation: &TaskId) -> Result<MergePreflight, HarnessError> {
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
        conversation: &TaskId,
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

    pub fn push(&self, conversation: &TaskId, remote: &str) -> Result<(), HarnessError> {
        let worktree = self.worktree_of(conversation)?;
        let sandbox = open_worktree(&worktree)?;
        git_push(&sandbox, Some(remote), Some(&worktree.branch), true)?;
        Ok(())
    }

    /// Whether `gh` can open a pull request on `remote`. Starts a process, so it takes a moment.
    pub fn supports_pull_request(&self, conversation: &TaskId, remote: &str) -> bool {
        let support = || -> Result<PullRequestSupport, HarnessError> {
            let sandbox = open_worktree(&self.worktree_of(conversation)?)?;
            Ok(GhCli::discover().support(&sandbox, remote)?)
        };
        matches!(support(), Ok(PullRequestSupport::Available { .. }))
    }

    /// Opens a pull request for the pushed branch, unless it already has one.
    pub fn create_pull_request(
        &self,
        conversation: &TaskId,
        remote: &str,
        title: &str,
        body: &str,
    ) -> Result<PullRequest, HarnessError> {
        let worktree = self.worktree_of(conversation)?;
        let sandbox = open_worktree(&worktree)?;
        Ok(GhCli::discover().create_pull_request(
            &sandbox,
            &PullRequestDraft {
                remote: remote.to_owned(),
                title: title.to_owned(),
                body: body.to_owned(),
                base: worktree.base_branch,
                head: worktree.branch,
            },
        )?)
    }

    fn worktree_of(&self, conversation: &TaskId) -> Result<ConversationWorktree, HarnessError> {
        match load_workspace(&self.store, conversation)? {
            ConversationWorkspace::Worktree(worktree) => Ok(worktree),
            _ => Err(HarnessError::NoWorktree),
        }
    }

    fn save_workspace(
        &self,
        conversation: &TaskId,
        workspace: ConversationWorkspace,
    ) -> Result<(), HarnessError> {
        save_workspace(&self.store, conversation, workspace)
    }
}

impl LiliaHarnessRuntime {
    pub fn workspaces(&self) -> ConversationWorkspaces {
        ConversationWorkspaces {
            store: self.shared_product_store(),
            run_states: Arc::clone(self.run_states()),
        }
    }

    pub fn conversation_workspace(
        &self,
        conversation: &TaskId,
    ) -> Result<ConversationWorkspace, HarnessError> {
        load_workspace(self.product_store(), conversation)
    }

    /// The directory whose files belong to `conversation`: its worktree, or its project's.
    pub fn conversation_workspace_ref(
        &self,
        conversation: &TaskId,
    ) -> Result<WorkspaceRef, HarnessError> {
        Ok(match self.conversation_workspace(conversation)? {
            ConversationWorkspace::Worktree(_) => WorkspaceRef::Conversation(conversation.clone()),
            _ => WorkspaceRef::Project(self.product_store().get_task(conversation)?.project_id),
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
        conversation: &TaskId,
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
        self.save_workspace(
            conversation,
            if worktree {
                ConversationWorkspace::PlannedWorktree {
                    branch: None,
                    from: None,
                }
            } else {
                ConversationWorkspace::ProjectDirectory
            },
        )
    }

    /// Moves `conversation` to another project. Its worktree belongs to the repository of the
    /// current one, so it has to go first.
    pub fn move_conversation(
        &self,
        conversation: &TaskId,
        project: &ProjectId,
    ) -> Result<(), HarnessError> {
        hold_directory!(conversation, or HarnessError::ConversationRunning);
        if self.product_store().get_task(conversation)?.project_id == *project {
            return Ok(());
        }
        if has_worktree_on_disk(self.product_store(), conversation)? {
            return Err(HarnessError::WorktreeInUse);
        }
        self.product_store()
            .move_task_project(conversation, project)?;
        match self.conversation_workspace(conversation)? {
            ConversationWorkspace::ProjectDirectory => Ok(()),
            _ => self.save_workspace(
                conversation,
                ConversationWorkspace::PlannedWorktree {
                    branch: None,
                    from: None,
                },
            ),
        }
    }

    pub fn conversation_started(&self, conversation: &TaskId) -> Result<bool, HarnessError> {
        Ok(!self.task_messages(conversation)?.is_empty())
    }

    /// Creates the worktree planned for `conversation`, and fails when an existing one has
    /// disappeared.
    pub fn prepare_conversation_workspace(
        &self,
        conversation: &TaskId,
        prompt: &str,
    ) -> Result<PreparedWorkspace, HarnessError> {
        prepare_workspace(
            self.product_store(),
            self.paths().home(),
            conversation,
            prompt,
        )
    }

    fn save_workspace(
        &self,
        conversation: &TaskId,
        workspace: ConversationWorkspace,
    ) -> Result<(), HarnessError> {
        save_workspace(self.product_store(), conversation, workspace)
    }

    /// Every conversation that has a worktree of its own.
    pub fn conversation_worktrees(
        &self,
    ) -> Result<Vec<(TaskId, ConversationWorktree)>, HarnessError> {
        Ok(self
            .product_store()
            .list_entities(ProductEntityKind::Conversation)?
            .into_iter()
            .filter_map(|entity| match entity {
                ProductEntity::Conversation(ProductConversation {
                    task_id: Some(task),
                    workspace: ConversationWorkspace::Worktree(worktree),
                    ..
                }) => Some((task, worktree)),
                _ => None,
            })
            .collect())
    }

    /// Replaces the branch name of a worktree that does not exist yet; empty leaves it to the title.
    pub fn name_planned_branch(
        &self,
        conversation: &TaskId,
        branch: &str,
    ) -> Result<(), HarnessError> {
        match self.conversation_workspace(conversation)? {
            ConversationWorkspace::PlannedWorktree { from, .. } => self.save_workspace(
                conversation,
                ConversationWorkspace::PlannedWorktree {
                    branch: chosen_branch(branch),
                    from,
                },
            ),
            _ => Err(HarnessError::WorkspaceFixed),
        }
    }

    /// Everything to decide on before the work of `conversation` leaves its worktree.
    pub fn conversation_merge_overview(
        &self,
        conversation: &TaskId,
    ) -> Result<MergeOverview, HarnessError> {
        let worktree = self.workspaces().worktree_of(conversation)?;
        let sandbox = open_worktree(&worktree)?;
        let changes = self.conversation_changes(conversation, ChangeScope::Conversation)?;
        let remote = git_default_remote(&sandbox)?;
        let unfinished = unfinished(&worktree)?;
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
                .workspaces()
                .preflight_merge(conversation)
                .map_err(|error| error.to_string()),
            tests: self.latest_test_outcome(conversation)?,
            branch: worktree.branch,
            base_branch: worktree.base_branch,
            remote,
            pull_request: false,
        })
    }

    /// The outcome of the tests run last, unless files were changed in a later turn.
    fn latest_test_outcome(
        &self,
        conversation: &TaskId,
    ) -> Result<Option<CheckOutcome>, HarnessError> {
        let summaries = self.turn_summaries(conversation)?;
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
    conversation: &TaskId,
    prompt: &str,
) -> Result<PreparedWorkspace, HarnessError> {
    hold_directory!(conversation);
    let task = store.get_task(conversation)?;
    let (branch, from) = match load_workspace(store, conversation)? {
        ConversationWorkspace::ProjectDirectory => {
            return Ok(PreparedWorkspace {
                directory: project_workspace_sandbox_for_store(store, &task.project_id)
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
    };
    let sandbox = project_workspace_sandbox_for_store(store, &task.project_id)?;
    let branch = match branch {
        Some(branch) => branch,
        None if is_default_task_title(&task.title) => suggest_branch_name(&sandbox, prompt)?,
        None => suggest_branch_name(&sandbox, &task.title)?,
    };
    let root = worktrees_dir(home, &task.project_id);
    let created = create_session_worktree(&sandbox, &root, &branch, from.as_deref())?;
    let workspace = ConversationWorkspace::Worktree(ConversationWorktree {
        path: created.path.display().to_string(),
        directory: created.directory.display().to_string(),
        project_directory: sandbox.root().display().to_string(),
        branch: created.branch.clone(),
        base_branch: created.base_branch,
        base_commit: created.base_commit,
    });
    if let Err(error) = save_workspace(store, conversation, workspace) {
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

fn save_workspace(
    store: &SqliteProductStore,
    conversation: &TaskId,
    workspace: ConversationWorkspace,
) -> Result<(), HarnessError> {
    if let Some(mut record) = load_record(store, conversation)? {
        if record.workspace != workspace {
            let expected = ExpectedRevision::new(record.revision.get())?;
            record.workspace = workspace;
            store.update_entity(ProductEntity::Conversation(record), expected)?;
        }
    } else if workspace != ConversationWorkspace::default() {
        let task = store.get_task(conversation)?;
        let mut record = ProductConversation::new(
            record_id(conversation)?,
            task.project_id,
            Some(task.id),
            task.title,
        )?;
        record.workspace = workspace;
        store.create_entity(ProductEntity::Conversation(record))?;
    }
    Ok(())
}

pub(crate) fn load_workspace(
    store: &SqliteProductStore,
    conversation: &TaskId,
) -> Result<ConversationWorkspace, HarnessError> {
    Ok(load_record(store, conversation)?
        .map(|record| record.workspace)
        .unwrap_or_default())
}

fn load_record(
    store: &SqliteProductStore,
    conversation: &TaskId,
) -> Result<Option<ProductConversation>, HarnessError> {
    match store.get_entity(
        ProductEntityKind::Conversation,
        record_id(conversation)?.as_str(),
    ) {
        Ok(ProductEntity::Conversation(record)) => Ok(Some(record)),
        Ok(_) | Err(ProductError::NotFound { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn record_id(conversation: &TaskId) -> Result<ConversationId, HarnessError> {
    Ok(ConversationId::new(format!(
        "workspace-{}",
        conversation.as_str()
    ))?)
}

fn chosen_branch(branch: &str) -> Option<String> {
    let branch = branch.trim();
    (!branch.is_empty()).then(|| branch.to_owned())
}

pub(crate) fn has_worktree_on_disk(
    store: &SqliteProductStore,
    conversation: &TaskId,
) -> Result<bool, HarnessError> {
    Ok(matches!(
        load_workspace(store, conversation)?,
        ConversationWorkspace::Worktree(worktree) if Path::new(&worktree.path).exists()
    ))
}

/// Gives `fork` a worktree of its own when `source` has one, starting from the same commits.
pub(crate) fn inherit_workspace(
    store: &SqliteProductStore,
    source: &TaskId,
    fork: &TaskId,
) -> Result<(), HarnessError> {
    let from = match load_workspace(store, source)? {
        ConversationWorkspace::ProjectDirectory => return Ok(()),
        ConversationWorkspace::PlannedWorktree { from, .. } => from,
        ConversationWorkspace::Worktree(worktree) => Some(worktree.branch),
    };
    save_workspace(
        store,
        fork,
        ConversationWorkspace::PlannedWorktree { branch: None, from },
    )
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

fn open_worktree(worktree: &ConversationWorktree) -> Result<WorkspaceSandbox, HarnessError> {
    WorkspaceSandbox::new(&worktree.directory)
        .map_err(|_| HarnessError::WorktreeMissing(worktree.directory.clone()))
}

fn open_project_directory(
    worktree: &ConversationWorktree,
) -> Result<WorkspaceSandbox, HarnessError> {
    Ok(WorkspaceSandbox::new(&worktree.project_directory).map_err(CodingError::from)?)
}

fn unfinished(worktree: &ConversationWorktree) -> Result<WorktreeUnfinished, HarnessError> {
    let root = WorkspaceSandbox::new(&worktree.path).map_err(CodingError::from)?;
    Ok(worktree_unfinished(
        &root,
        &worktree.branch,
        &worktree.base_branch,
    )?)
}
