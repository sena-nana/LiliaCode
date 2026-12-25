use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lilia_plugin_coding::LspManager;
use lilia_plugin_workspace::WorkspaceSandbox;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::HarnessError;

mod command_snapshot;
mod entries;
mod restore_plan;
#[cfg(test)]
mod tests;
mod undo_store;

pub use command_snapshot::WorkspaceExecSnapshot;
use entries::{Root, copy_tree, exists, file_state, is_in, is_real_dir, place, rebase, slashed};
use restore_plan::{RestorePlan, preview_change};
pub use undo_store::StoredUndo;
use undo_store::{Opened, ReadUndos, TakenBack, UndoStore};

pub const CHECKPOINTS_DIR_NAME: &str = "checkpoints";
/// In the directory of a turn that an undo began with.
const UNDONE_FILE_NAME: &str = "undone";
const PART_SEPARATOR: char = '~';
const MANIFEST_FILE_NAME: &str = "manifest.json";
const BLOBS_DIR_NAME: &str = "blobs";
/// Before version 2, a file that the snapshot before a command left out could be recorded as
/// created by the command. Before version 3, a moved file was recorded as created.
const MANIFEST_VERSION: u32 = 3;
/// A coarser diff is acceptable beyond this; blocking the caller is not.
const DIFF_TIMEOUT: Duration = Duration::from_millis(500);
pub(crate) const MAX_CHECKPOINT_FILE_BYTES: u64 = 16 * 1024 * 1024;

static CHECKPOINT_MANIFEST_SEQ: AtomicU64 = AtomicU64::new(1);

/// Summary of workspace files snapshotted before a turn mutated them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceCheckpointSummary {
    pub turn_id: String,
    pub session_id: String,
    pub created_at_unix_ms: u64,
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub truncated_files: Vec<String>,
}

/// Outcome of restoring a workspace to its pre-turn checkpoint state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointRestoreResult {
    pub turn_id: String,
    pub restored_files: Vec<String>,
    pub removed_files: Vec<String>,
    #[serde(default)]
    pub reverted_turns: Vec<String>,
    #[serde(default)]
    pub affected_files: Vec<String>,
    /// What had to stay as it was, by the name it has afterwards.
    #[serde(default)]
    pub not_undone: Vec<String>,
    /// The messages stay because not all files went back.
    #[serde(default)]
    pub rewind_skipped: bool,
}

/// Planned per-file action when previewing a checkpoint restore.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointFileAction {
    Restore,
    Remove,
    Unchanged,
}

/// Unified diff preview for one file affected by a checkpoint restore.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointFilePreview {
    pub path: String,
    pub action: CheckpointFileAction,
    pub unified_diff: String,
}

/// Dry-run preview of a cascading checkpoint restore back to `turn_id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointRestorePreview {
    pub turn_id: String,
    pub reverted_turns: Vec<String>,
    pub files: Vec<CheckpointFilePreview>,
    /// From where to where files and directories go back.
    #[serde(default)]
    pub moves: Vec<(String, String)>,
    #[serde(default)]
    pub not_undone: Vec<String>,
    /// What happens to which file or folder, by the name it has afterwards.
    #[serde(default)]
    pub changes: Vec<RestoreChange>,
    /// Some of these files were changed again after the last turn that touched them.
    #[serde(default)]
    pub changed_later: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreChange {
    pub path: String,
    pub kind: RestoreChangeKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreChangeKind {
    PutBack,
    Recreate,
    Remove,
    RemoveFolder,
    MoveBack {
        from: String,
        /// It gets its old content as well.
        is_edited: bool,
    },
}

/// Persisted original pre-turn state of one workspace file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PreTurnFileState {
    Existed {
        bytes_blob: String,
        sha256: String,
    },
    DidNotExist,
    ExistedLink {
        target: String,
    },
    DidNotExistLink,
    ExistedDir,
    DidNotExistDir,
    /// `state` is size and time of the copy.
    ExistedLarge {
        bytes_blob: String,
        state: String,
    },
    /// Its content was not saved before it was changed or removed. It had this size and time.
    ExistedUnsaved {
        state: String,
    },
}

/// In-memory pre-mutation file capture staged before a mutating tool executes.
#[derive(Clone, Debug)]
pub struct StagedFileSnapshot {
    pub rel_path: String,
    pub pre_state: StagedPreState,
}

#[derive(Clone, Debug)]
pub enum StagedPreState {
    Existed {
        bytes: Vec<u8>,
        sha256: String,
    },
    DidNotExist,
    ExistedLink {
        target: String,
    },
    DidNotExistLink,
    ExistedDir,
    DidNotExistDir,
    Kept(Arc<KeptCopy>),
    ExistedUnsaved {
        state: String,
    },
    /// The entry was moved here. `saved` is the content of what was moved, for showing the change,
    /// and of a file that was replaced.
    MovedFrom {
        from: String,
        saved: Vec<StagedFileSnapshot>,
        is_incomplete: bool,
    },
}

/// A copy of a file too large for the memory, in the directory of the turn. It goes away unless it
/// is recorded.
#[derive(Debug)]
pub struct KeptCopy {
    path: PathBuf,
}

impl Drop for KeptCopy {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub(crate) struct FirstTouch {
    /// `None` when the file did not exist.
    pub(crate) before: Option<Vec<u8>>,
    pub(crate) at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct TurnCheckpointManifest {
    version: u32,
    session_id: String,
    turn_id: String,
    created_at_unix_ms: u64,
    #[serde(default)]
    sequence: u64,
    /// Older checkpoints do not tell.
    #[serde(default)]
    root: Option<Root>,
    /// Touches after the last of `moves`.
    files: BTreeMap<String, PreTurnFileState>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    truncated_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    moves: Vec<MoveRecord>,
    /// Sizes of files that were changed or removed without their content being saved, each with
    /// the last time that happened. A file of such a size may be the only copy.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    lost_sizes: BTreeMap<u64, u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct MoveRecord {
    from: String,
    to: String,
    /// `files` and `truncated_files` of the time between the move before this one and this one.
    #[serde(default)]
    earlier: BTreeMap<String, PreTurnFileState>,
    #[serde(default)]
    earlier_truncated: Vec<String>,
    /// What was moved, by its old name. Undoing moves the files themselves and does not need it.
    #[serde(default)]
    moved: BTreeMap<String, PreTurnFileState>,
    #[serde(default)]
    is_incomplete: bool,
}

impl TurnCheckpointManifest {
    fn new(session_id: &str, turn_id: &str, created_at_unix_ms: u64) -> Self {
        Self {
            version: MANIFEST_VERSION,
            session_id: session_id.to_owned(),
            turn_id: turn_id.to_owned(),
            created_at_unix_ms,
            sequence: CHECKPOINT_MANIFEST_SEQ.fetch_add(1, Ordering::Relaxed),
            root: None,
            files: BTreeMap::new(),
            truncated_files: Vec::new(),
            moves: Vec::new(),
            lost_sizes: BTreeMap::new(),
        }
    }

    /// Every touch, the first ones first. What was moved is gone in one place and new in another.
    fn touches(&self) -> Vec<(Cow<'_, str>, &PreTurnFileState)> {
        let mut touches = Vec::new();
        for record in &self.moves {
            touches.extend(
                record
                    .earlier
                    .iter()
                    .map(|(path, state)| (Cow::Borrowed(path.as_str()), state)),
            );
            for (path, state) in &record.moved {
                touches.push((Cow::Borrowed(path.as_str()), state));
                if is_in(path, &record.from) {
                    let path = rebase(path, &record.from, &record.to);
                    touches.push((Cow::Owned(path), &PreTurnFileState::DidNotExist));
                }
            }
        }
        touches.extend(
            self.files
                .iter()
                .map(|(path, state)| (Cow::Borrowed(path.as_str()), state)),
        );
        touches
    }

    fn touched_paths(&self) -> BTreeSet<String> {
        let moved = self
            .moves
            .iter()
            .flat_map(|record| [&record.from, &record.to]);
        self.touches()
            .into_iter()
            .map(|(path, _)| path.into_owned())
            .chain(moved.cloned())
            .collect()
    }

    fn truncated(&self) -> BTreeSet<&String> {
        let unsaved = self
            .recorded()
            .filter(|(_, state)| matches!(state, PreTurnFileState::ExistedUnsaved { .. }))
            .map(|(path, _)| path);
        self.moves
            .iter()
            .flat_map(|record| &record.earlier_truncated)
            .chain(&self.truncated_files)
            .chain(unsaved)
            .collect()
    }

    /// Every state but those that only tell what was in a moved folder.
    fn recorded(&self) -> impl Iterator<Item = (&String, &PreTurnFileState)> {
        let earlier = self.moves.iter().flat_map(|record| &record.earlier);
        earlier.chain(&self.files)
    }

    /// Whether there are changes that cannot be shown.
    fn is_incomplete(&self) -> bool {
        !self.truncated().is_empty()
            || self.moves.iter().any(|record| record.is_incomplete)
            || self
                .recorded()
                .any(|(_, state)| matches!(state, PreTurnFileState::ExistedLarge { .. }))
    }

    fn record(
        &mut self,
        turn_dir: &Path,
        staged: StagedFileSnapshot,
    ) -> Result<bool, HarnessError> {
        validate_checkpoint_rel_path(&staged.rel_path)?;
        let StagedPreState::MovedFrom {
            from,
            saved,
            mut is_incomplete,
        } = staged.pre_state
        else {
            if self.files.contains_key(&staged.rel_path) {
                return Ok(false);
            }
            let state = save_pre_state(turn_dir, staged.pre_state)?;
            self.files.insert(staged.rel_path, state);
            return Ok(true);
        };
        validate_checkpoint_rel_path(&from)?;
        let mut earlier = std::mem::take(&mut self.files);
        let mut moved = BTreeMap::new();
        for file in saved {
            let is_replaced = !is_in(&file.rel_path, &from);
            let Ok(state) = save_pre_state(turn_dir, file.pre_state) else {
                is_incomplete = true;
                continue;
            };
            let files = if is_replaced {
                &mut earlier
            } else {
                &mut moved
            };
            files.entry(file.rel_path).or_insert(state);
        }
        self.moves.push(MoveRecord {
            from,
            to: staged.rel_path,
            earlier,
            earlier_truncated: std::mem::take(&mut self.truncated_files),
            moved,
            is_incomplete,
        });
        Ok(true)
    }

    fn record_lost(&mut self, lost: &[(String, u64)]) -> bool {
        let mut is_changed = false;
        for (path, size) in lost {
            let is_own = matches!(self.files.get(path), Some(PreTurnFileState::DidNotExist));
            if *size > 0 && !is_own {
                self.lost_sizes.insert(*size, now_unix_ms());
                is_changed = true;
            }
        }
        is_changed
    }

    fn record_truncated(&mut self, truncated: &[String]) -> bool {
        let before = self.truncated_files.len();
        let mut known: HashSet<String> = self.truncated_files.iter().cloned().collect();
        for item in truncated {
            // What has an entry can be undone.
            if !self.files.contains_key(item) && known.insert(item.clone()) {
                self.truncated_files.push(item.clone());
            }
        }
        self.truncated_files.len() > before
    }
}

/// Holds the undos of each conversation. No session has a directory of this name.
const UNDO_STORES_DIR_NAME: &str = "undone.d";

/// How many entries a snapshot looks at to learn which files exist.
const MAX_EXEC_SNAPSHOT_ENTRIES: usize = 200_000;
const EXEC_SNAPSHOT_LIMIT_REACHED: &str = "workspace_exec_snapshot:max_files_limit";
/// The clock from which files get their times may be that late.
const FILE_CLOCK_DELAY: Duration = Duration::from_millis(20);
const TMP_FILE_PREFIX: &str = ".tmp-ckpt-";
/// Nobody works on a temporary file of that age any more.
pub(crate) const STALE_TMP_AGE: Duration = Duration::from_secs(600);

/// Durable code-level workspace checkpoint store persisted under
/// `$LILIA_HOME/checkpoints/<session_id>/<turn_id>/manifest.json` + content blobs.
pub struct WorkspaceCheckpointStore {
    root_dir: PathBuf,
    io_lock: Mutex<()>,
    read_undos: ReadUndos,
}

impl std::fmt::Debug for WorkspaceCheckpointStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceCheckpointStore")
            .field("root_dir", &self.root_dir)
            .finish_non_exhaustive()
    }
}

/// The place of `raw` itself, also if it is a link.
fn entry_path(sandbox: &WorkspaceSandbox, raw: &str) -> Result<String, HarnessError> {
    let path = Path::new(raw);
    let name = path
        .file_name()
        .ok_or_else(|| HarnessError::Agent(format!("`{raw}` does not name an entry")))?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map_or(Ok(sandbox.root().to_path_buf()), |parent| {
            sandbox.resolve_existing(&parent.to_string_lossy())
        })
        .map_err(|err| HarnessError::Agent(err.to_string()))?;
    let rel_path = sandbox
        .relative_path(&parent.join(name))
        .map_err(|err| HarnessError::Agent(err.to_string()))?;
    validate_checkpoint_rel_path(&rel_path)?;
    Ok(rel_path)
}

impl WorkspaceCheckpointStore {
    pub fn from_lilia_home(lilia_home: impl AsRef<Path>) -> Self {
        Self::new(lilia_home.as_ref().join(CHECKPOINTS_DIR_NAME))
    }

    pub fn new(root_dir: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: root_dir.into(),
            io_lock: Mutex::new(()),
            read_undos: ReadUndos::default(),
        }
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    /// Captures the pre-mutation state of `raw_path` inside `sandbox` without writing to disk yet.
    /// Rejects any path or symlink escaping `sandbox`.
    pub fn capture_pre_mutation(
        sandbox: &WorkspaceSandbox,
        raw_path: &str,
    ) -> Result<StagedFileSnapshot, HarnessError> {
        Self::capture_pre_mutation_entry(sandbox, raw_path, false)
    }

    pub fn capture_pre_mutation_entry(
        sandbox: &WorkspaceSandbox,
        raw_path: &str,
        create_dir_intent: bool,
    ) -> Result<StagedFileSnapshot, HarnessError> {
        let target = sandbox
            .resolve_for_write(raw_path)
            .map_err(|err| HarnessError::Agent(err.to_string()))?;
        let rel_path = sandbox
            .relative_path(&target)
            .map_err(|err| HarnessError::Agent(err.to_string()))?;
        validate_checkpoint_rel_path(&rel_path)?;

        let meta = match fs::symlink_metadata(&target) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(StagedFileSnapshot {
                    rel_path,
                    pre_state: if create_dir_intent {
                        StagedPreState::DidNotExistDir
                    } else {
                        StagedPreState::DidNotExist
                    },
                });
            }
            Err(err) => return Err(HarnessError::Io(err)),
        };
        let (target, meta) = if meta.file_type().is_symlink() {
            let target = sandbox
                .resolve_existing(raw_path)
                .map_err(|err| HarnessError::Agent(err.to_string()))?;
            let meta = fs::metadata(&target)?;
            (target, meta)
        } else {
            (target, meta)
        };
        let pre_state = if meta.is_dir() {
            StagedPreState::ExistedDir
        } else if !meta.is_file() {
            return Err(HarnessError::Agent(format!(
                "checkpoint target `{rel_path}` is not a regular file"
            )));
        } else if meta.len() > MAX_CHECKPOINT_FILE_BYTES {
            return Err(HarnessError::Agent(format!(
                "checkpoint target `{rel_path}` exceeds {MAX_CHECKPOINT_FILE_BYTES} bytes"
            )));
        } else {
            let bytes = fs::read(&target)?;
            let sha256 = sha256_hex(&bytes);
            StagedPreState::Existed { bytes, sha256 }
        };
        Ok(StagedFileSnapshot {
            rel_path,
            pre_state,
        })
    }

    /// Keeps a file that is too large for [`Self::capture_pre_mutation`] and that a tool is about
    /// to remove or replace. `None` if it is something else or cannot be kept.
    pub(crate) fn capture_removed_file(
        &self,
        sandbox: &WorkspaceSandbox,
        (session_id, turn_id): (&str, &str),
        raw_path: &str,
    ) -> Option<StagedFileSnapshot> {
        let rel_path = entry_path(sandbox, raw_path).ok()?;
        let file = sandbox.root().join(&rel_path);
        let meta = fs::symlink_metadata(&file).ok()?;
        if !meta.is_file() || meta.len() <= MAX_CHECKPOINT_FILE_BYTES {
            return None;
        }
        let blobs = self
            .turn_dir(session_id, turn_id)
            .ok()?
            .join(BLOBS_DIR_NAME);
        fs::create_dir_all(&blobs).ok()?;
        let kept = KeptCopy {
            path: blobs.join(temporary_name()),
        };
        // Through another name of the file its content could still change.
        #[cfg(unix)]
        let has_one_name = std::os::unix::fs::MetadataExt::nlink(&meta) == 1;
        #[cfg(not(unix))]
        let has_one_name = true;
        if !(has_one_name && fs::hard_link(&file, &kept.path).is_ok()) {
            copy_tree(&file, &kept.path).ok()?;
        }
        Some(StagedFileSnapshot {
            rel_path,
            pre_state: StagedPreState::Kept(Arc::new(kept)),
        })
    }

    /// Captures pre-mutation snapshots for `raw_path`, recursively including regular files if
    /// `raw_path` is an existing directory being moved/renamed.
    pub fn capture_pre_mutation_recursive(
        sandbox: &WorkspaceSandbox,
        raw_path: &str,
        create_dir_intent: bool,
    ) -> Result<Vec<StagedFileSnapshot>, HarnessError> {
        let primary = Self::capture_pre_mutation_entry(sandbox, raw_path, create_dir_intent)?;
        if !matches!(primary.pre_state, StagedPreState::ExistedDir) || create_dir_intent {
            return Ok(vec![primary]);
        }
        let dir_path = sandbox
            .resolve_existing(raw_path)
            .map_err(|err| HarnessError::Agent(err.to_string()))?;
        let mut out = vec![primary];
        let mut stack = vec![dir_path];
        while let Some(dir) = stack.pop() {
            if out.len() >= 256 {
                break;
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                if out.len() >= 256 {
                    break;
                }
                let path = entry.path();
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if meta.file_type().is_symlink() {
                    continue;
                }
                if meta.is_dir() {
                    stack.push(path);
                } else if meta.is_file()
                    && let Some(rel) = path.strip_prefix(sandbox.root()).ok().and_then(slashed)
                    && validate_checkpoint_rel_path(&rel).is_ok()
                    && meta.len() <= MAX_CHECKPOINT_FILE_BYTES
                    && let Ok(bytes) = fs::read(&path)
                {
                    let sha256 = sha256_hex(&bytes);
                    out.push(StagedFileSnapshot {
                        rel_path: rel,
                        pre_state: StagedPreState::Existed { bytes, sha256 },
                    });
                }
            }
        }
        Ok(out)
    }

    /// Captures what moving `from` to `to` is about to do.
    pub fn capture_pre_move(
        sandbox: &WorkspaceSandbox,
        from: &str,
        to: &str,
    ) -> Result<StagedFileSnapshot, HarnessError> {
        let from = entry_path(sandbox, from)?;
        let to = sandbox
            .resolve_for_write(to)
            .and_then(|path| sandbox.relative_path(&path))
            .map_err(|err| HarnessError::Agent(err.to_string()))?;
        validate_checkpoint_rel_path(&to)?;
        let mut is_incomplete = false;
        let mut saved =
            Self::capture_pre_mutation_recursive(sandbox, &from, false).unwrap_or_else(|_| {
                is_incomplete = true;
                Vec::new()
            });
        is_incomplete |= saved.len() >= 256;
        // A link leads to files that stay where they are.
        saved.retain(|file| {
            is_in(&file.rel_path, &from) && !matches!(file.pre_state, StagedPreState::ExistedDir)
        });
        if !is_real_dir(&sandbox.root().join(&from))
            && let Ok(replaced) = Self::capture_pre_mutation(sandbox, &to)
        {
            saved.push(replaced);
        }
        Ok(StagedFileSnapshot {
            rel_path: to,
            pre_state: StagedPreState::MovedFrom {
                from,
                saved,
                is_incomplete,
            },
        })
    }

    /// Returns true if `(session_id, turn_id, rel_path)` already has a recorded pre-turn state.
    pub fn has_file_entry(
        &self,
        session_id: &str,
        turn_id: &str,
        rel_path: &str,
    ) -> Result<bool, HarnessError> {
        let _guard = self.lock_io()?;
        let turn_id = &self.open_part(session_id, turn_id)?;
        let turn_dir = self.turn_dir(session_id, turn_id)?;
        let Some(manifest) = read_manifest_if_exists(&turn_dir)? else {
            return Ok(false);
        };
        Ok(manifest.session_id == session_id
            && manifest.turn_id == *turn_id
            && manifest.files.contains_key(rel_path))
    }

    /// Commits a previously staged pre-mutation snapshot on first touch per
    /// `(session_id, turn_id, rel_path)`. Subsequent edits to the same file in the same turn
    /// preserve the original pre-turn state.
    pub fn record_staged_snapshot(
        &self,
        sandbox: &WorkspaceSandbox,
        session_id: &str,
        turn_id: &str,
        staged: StagedFileSnapshot,
    ) -> Result<bool, HarnessError> {
        validate_checkpoint_rel_path(&staged.rel_path)?;
        let owner = (session_id, turn_id);
        self.record_all(sandbox, owner, now_unix_ms(), |manifest, dir| {
            manifest.record(dir, staged)
        })
    }

    /// Under which name to record what `turn_id` does now. A turn that waited for an approval can go
    /// on after it was undone; what it does then is like another turn, which is not undone yet.
    fn open_part(&self, session_id: &str, turn_id: &str) -> Result<String, HarnessError> {
        let mut part = turn_id.to_owned();
        for number in 2.. {
            if !exists(&self.turn_dir(session_id, &part)?.join(UNDONE_FILE_NAME)) {
                break;
            }
            part = format!("{turn_id}{PART_SEPARATOR}{number}");
        }
        Ok(part)
    }

    /// Reads and writes the manifest once, however much `record` adds to it.
    fn record_all(
        &self,
        sandbox: &WorkspaceSandbox,
        (session_id, turn_id): (&str, &str),
        began_unix_ms: u64,
        record: impl FnOnce(&mut TurnCheckpointManifest, &Path) -> Result<bool, HarnessError>,
    ) -> Result<bool, HarnessError> {
        let session_id = validate_id("session_id", session_id)?;
        let turn_id = validate_id("turn_id", turn_id)?;
        let _guard = self.lock_io()?;
        let turn_id = &self.open_part(session_id, turn_id)?;
        let turn_dir = self.turn_dir(session_id, turn_id)?;
        let existing = read_manifest_if_exists(&turn_dir)?
            .filter(|manifest| manifest.session_id == session_id && manifest.turn_id == *turn_id);
        let is_new = existing.is_none();
        let mut manifest = existing
            .unwrap_or_else(|| TurnCheckpointManifest::new(session_id, turn_id, began_unix_ms));
        if manifest.root.is_none() {
            manifest.root = Some(Root::of(sandbox.root()));
        }
        let is_changed = record(&mut manifest, &turn_dir)?;
        if is_changed || is_new {
            let encoded = serde_json::to_vec_pretty(&manifest)?;
            write_file_atomic(&turn_dir.join(MANIFEST_FILE_NAME), &encoded)?;
        }
        Ok(is_changed)
    }

    /// Captures and persists the pre-turn state of `raw_path` in one step (first-touch-only).
    pub fn record_pre_turn_file(
        &self,
        sandbox: &WorkspaceSandbox,
        session_id: &str,
        turn_id: &str,
        raw_path: &str,
    ) -> Result<bool, HarnessError> {
        let target = sandbox
            .resolve_for_write(raw_path)
            .map_err(|err| HarnessError::Agent(err.to_string()))?;
        let rel_path = sandbox
            .relative_path(&target)
            .map_err(|err| HarnessError::Agent(err.to_string()))?;
        validate_checkpoint_rel_path(&rel_path)?;
        if self.has_file_entry(session_id, turn_id, &rel_path)? {
            return Ok(false);
        }
        let staged = Self::capture_pre_mutation(sandbox, raw_path)?;
        self.record_staged_snapshot(sandbox, session_id, turn_id, staged)
    }

    /// Lists all checkpoints recorded for `session_id` ordered chronologically
    /// by `(created_at_unix_ms, sequence, turn_id)`.
    pub fn list_session_checkpoints(
        &self,
        session_id: &str,
    ) -> Result<Vec<WorkspaceCheckpointSummary>, HarnessError> {
        let session_id = validate_id("session_id", session_id)?;
        let _guard = self.lock_io()?;
        let manifests = self.load_sorted_session_manifests(session_id)?;
        Ok(manifests
            .into_iter()
            .map(|manifest| {
                let files: Vec<String> = manifest.touched_paths().into_iter().collect();
                let truncated_files = manifest.truncated().into_iter().cloned().collect();
                (manifest, files, truncated_files)
            })
            .filter(|(_, files, truncated_files): &(_, _, Vec<String>)| {
                !files.is_empty() || !truncated_files.is_empty()
            })
            .map(
                |(manifest, files, truncated_files)| WorkspaceCheckpointSummary {
                    turn_id: turn_of(&manifest.turn_id).to_owned(),
                    session_id: manifest.session_id,
                    created_at_unix_ms: manifest.created_at_unix_ms,
                    files,
                    truncated_files,
                },
            )
            .collect())
    }

    /// Whether what `turn_id` changed is known: a damaged checkpoint is missing from every list.
    pub(crate) fn can_read_turn(&self, session_id: &str, turn_id: &str) -> bool {
        self.turn_dir(session_id, turn_id)
            .is_ok_and(|dir| read_manifest_if_exists(&dir).is_ok())
    }

    /// Files that `turn_id`, or every turn, of `session_id` touched, each with its content before
    /// the first touch, plus whether some files were too large or too many to follow.
    pub(crate) fn first_touches(
        &self,
        session_id: &str,
        turn_id: Option<&str>,
    ) -> Result<(BTreeMap<String, FirstTouch>, bool), HarnessError> {
        let session_id = validate_id("session_id", session_id)?;
        let _guard = self.lock_io()?;
        let manifests = self
            .load_sorted_session_manifests(session_id)?
            .into_iter()
            .filter(|manifest| turn_id.is_none_or(|turn| turn == turn_of(&manifest.turn_id)));

        let mut touches = BTreeMap::new();
        let mut incomplete = false;
        for manifest in manifests {
            incomplete |= manifest.is_incomplete();
            let turn_dir = self.turn_dir(&manifest.session_id, &manifest.turn_id)?;
            for (path, state) in manifest.touches() {
                if touches.contains_key(path.as_ref()) {
                    continue;
                }
                let before = match state {
                    PreTurnFileState::Existed { bytes_blob, sha256 } => {
                        Some(read_blob(&turn_dir, &path, bytes_blob, sha256)?)
                    }
                    PreTurnFileState::DidNotExist => None,
                    PreTurnFileState::ExistedLink { .. }
                    | PreTurnFileState::DidNotExistLink
                    | PreTurnFileState::ExistedDir
                    | PreTurnFileState::DidNotExistDir
                    | PreTurnFileState::ExistedLarge { .. }
                    | PreTurnFileState::ExistedUnsaved { .. } => continue,
                };
                validate_checkpoint_rel_path(&path)?;
                touches.insert(
                    path.into_owned(),
                    FirstTouch {
                        before,
                        at_unix_ms: manifest.created_at_unix_ms,
                    },
                );
            }
        }
        Ok((touches, incomplete))
    }

    /// Files that turns of `session_id` recorded at or after `since_unix_ms`, by turn.
    pub(crate) fn touched_since(
        &self,
        session_id: &str,
        since_unix_ms: u64,
    ) -> Result<BTreeMap<String, BTreeSet<String>>, HarnessError> {
        let session_dir = self.session_dir(validate_id("session_id", session_id)?)?;
        let _guard = self.lock_io()?;
        let mut touched = BTreeMap::new();
        if !session_dir.is_dir() {
            return Ok(touched);
        }
        let since = UNIX_EPOCH + Duration::from_millis(since_unix_ms);
        for entry in fs::read_dir(&session_dir)? {
            let turn_dir = entry?.path();
            // Reading only recent manifests keeps projects with many conversations cheap.
            let recent = fs::metadata(turn_dir.join(MANIFEST_FILE_NAME))
                .and_then(|meta| meta.modified())
                .is_ok_and(|modified| modified >= since);
            if recent && let Ok(Some(manifest)) = read_manifest_if_exists(&turn_dir) {
                touched
                    .entry(turn_of(&manifest.turn_id).to_owned())
                    .or_insert_with(BTreeSet::new)
                    .extend(manifest.touched_paths());
            }
        }
        Ok(touched)
    }

    /// Generates a dry-run unified diff preview of restoring `session_id` back to before `turn_id`
    /// (cascading all later turns in reverse chronological order).
    pub fn preview_checkpoint_restore(
        &self,
        sandbox: &WorkspaceSandbox,
        conversation_id: &str,
        session_id: &str,
        turn_id: &str,
    ) -> Result<CheckpointRestorePreview, HarnessError> {
        let session_id = validate_id("session_id", session_id)?;
        let turn_id = validate_id("turn_id", turn_id)?;
        let _guard = self.lock_io()?;

        let root = sandbox.root();
        let owner = (conversation_id, session_id);
        let plan = self.build_cascading_restore_plan(root, owner, turn_id)?;
        let mut files = Vec::new();
        for path in &plan.clear {
            files.push(preview_change(root, path, Some(path), None));
        }
        for (path, target) in &plan.files {
            files.push(preview_change(
                root,
                path,
                plan.now_at(path).as_deref(),
                target.as_ref(),
            ));
        }
        for path in &plan.dir_removals {
            let exists = place(root, path).is_some_and(|path| is_real_dir(&path));
            files.push(CheckpointFilePreview {
                path: path.clone(),
                action: if exists {
                    CheckpointFileAction::Remove
                } else {
                    CheckpointFileAction::Unchanged
                },
                unified_diff: String::new(),
            });
        }
        let changes = plan.changes(root, &files);
        let (sources, targets): (BTreeSet<&String>, BTreeSet<&String>) =
            plan.moves.iter().map(|(from, to)| (from, to)).unzip();
        // Names in between two moves are left out.
        for (paths, others, action) in [
            (&targets, &sources, CheckpointFileAction::Restore),
            (&sources, &targets, CheckpointFileAction::Remove),
        ] {
            for path in paths.difference(others) {
                let is_shown = files.iter().any(|file| {
                    file.path == **path && file.action != CheckpointFileAction::Unchanged
                });
                if !is_shown {
                    files.push(CheckpointFilePreview {
                        path: path.to_string(),
                        action,
                        unified_diff: String::new(),
                    });
                }
            }
        }

        let changed_later = self.is_changed_later(root, session_id, &plan, &changes)?;
        Ok(CheckpointRestorePreview {
            turn_id: turn_id.to_owned(),
            reverted_turns: turns_of(&plan.reverted_turns),
            files,
            moves: plan.moves,
            not_undone: plan.not_undone.into_iter().collect(),
            changes,
            changed_later,
        })
    }

    fn is_changed_later(
        &self,
        root: &Path,
        session_id: &str,
        plan: &RestorePlan,
        changes: &[RestoreChange],
    ) -> Result<bool, HarnessError> {
        let mut changed_at = BTreeMap::new();
        for change in changes {
            let path = match &change.kind {
                RestoreChangeKind::PutBack | RestoreChangeKind::Remove => &change.path,
                RestoreChangeKind::MoveBack { from, .. } => from,
                RestoreChangeKind::Recreate | RestoreChangeKind::RemoveFolder => continue,
            };
            let meta = fs::symlink_metadata(root.join(path)).ok();
            if let Some(meta) = meta.filter(|meta| !meta.is_dir())
                && let Ok(modified) = meta.modified()
            {
                changed_at.insert(path, unix_ms(modified));
            }
        }
        if changed_at.is_empty() {
            return Ok(false);
        }
        let mut touched_until = BTreeMap::new();
        for manifest in self.load_sorted_session_manifests(session_id)? {
            if plan.reverted_turns.contains(&manifest.turn_id) {
                let ended_at = self.turn_ended_at(session_id, turn_of(&manifest.turn_id));
                let paths = manifest.touched_paths().into_iter();
                touched_until.extend(paths.map(|path| (path, ended_at)));
            }
        }
        Ok(changed_at.into_iter().any(|(path, at)| {
            let until = touched_until.get(path).copied().flatten();
            until.is_some_and(|until| at > until)
        }))
    }

    /// Restores `turn_id` AND all later turns in `session_id` in reverse chronological order so
    /// workspace files match their exact state prior to `turn_id`, validating all jail boundaries
    /// and blob digests before mutating any file.
    pub fn restore_checkpoint(
        &self,
        sandbox: &WorkspaceSandbox,
        session_id: &str,
        turn_id: &str,
        lsp_manager: Option<&LspManager>,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        let owner = (session_id, session_id);
        self.restore_files(sandbox, owner, turn_id, lsp_manager)
    }

    /// Like [`Self::restore_checkpoint`], but remembers it as the last undo of `conversation_id`,
    /// which may go on in another session.
    pub fn restore_conversation_checkpoint(
        &self,
        sandbox: &WorkspaceSandbox,
        conversation_id: &str,
        session_id: &str,
        turn_id: &str,
        lsp_manager: Option<&LspManager>,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        let owner = (conversation_id, session_id);
        self.restore_files(sandbox, owner, turn_id, lsp_manager)
    }

    /// What is removed or overwritten moves into the undo store; what cannot be moved stays.
    fn restore_files(
        &self,
        sandbox: &WorkspaceSandbox,
        (conversation_id, session_id): (&str, &str),
        turn_id: &str,
        lsp_manager: Option<&LspManager>,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        let session_id = validate_id("session_id", session_id)?;
        let turn_id = validate_id("turn_id", turn_id)?;
        let _guard = self.lock_io()?;

        let root = sandbox.root();
        let undo_dir = self.undo_dir(conversation_id)?;
        let mut not_undone = finish_interrupted(&undo_dir, Some(root))?.unwrap_or_default();
        let owner = (conversation_id, session_id);
        let mut plan = self.build_cascading_restore_plan(root, owner, turn_id)?;
        let mut result = CheckpointRestoreResult {
            turn_id: turn_id.to_owned(),
            restored_files: Vec::new(),
            removed_files: Vec::new(),
            reverted_turns: turns_of(&plan.reverted_turns),
            affected_files: Vec::new(),
            not_undone: Vec::new(),
            rewind_skipped: false,
        };
        not_undone.append(&mut plan.not_undone);
        if plan.has_changes(root) {
            let parts = std::mem::take(&mut plan.reverted_turns);
            for part in &parts {
                fs::File::create(self.turn_dir(session_id, part)?.join(UNDONE_FILE_NAME))?;
            }
            let mut store = UndoStore::begin(&undo_dir, root, conversation_id, &parts)?;
            let (restored, removed) = store.carry_out(plan, &mut not_undone);
            store.finish(&not_undone)?;
            let affected: BTreeSet<&String> = restored.iter().chain(&removed).collect();
            result.affected_files = affected.into_iter().cloned().collect();
            result.restored_files = restored.into_iter().collect();
            result.removed_files = removed.into_iter().collect();
            notify_saved(sandbox, lsp_manager, &result.restored_files);
        }
        result.not_undone = not_undone.into_iter().collect();
        Ok(result)
    }

    /// Takes the undo `undo_id` of `conversation_id` back if it is the last one; after that the one
    /// before is the last. What has changed since stays and is named in `not_undone`; the rest of
    /// the undo can then still be taken back later.
    pub fn undo_last_restore(
        &self,
        sandbox: &WorkspaceSandbox,
        conversation_id: &str,
        undo_id: &str,
        lsp_manager: Option<&LspManager>,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        let _guard = self.lock_io()?;
        let taken = take_last_back(&self.undo_dir(conversation_id)?, sandbox.root(), undo_id)?;
        let restored_files: Vec<String> = taken.restored.iter().cloned().collect();
        notify_saved(sandbox, lsp_manager, &restored_files);
        Ok(CheckpointRestoreResult {
            turn_id: taken.turn_id,
            affected_files: taken.restored.union(&taken.removed).cloned().collect(),
            restored_files,
            removed_files: taken.removed.into_iter().collect(),
            reverted_turns: Vec::new(),
            not_undone: taken.not_done.into_iter().collect(),
            rewind_skipped: false,
        })
    }

    /// The undos of `conversation_id` that can be taken back, the last one at the end. Does not
    /// wait for one that is going on. `root` is where the project is now.
    pub(crate) fn undos(&self, conversation_id: &str, root: Option<&Path>) -> Vec<StoredUndo> {
        self.undo_dir(conversation_id)
            .map(|dir| self.read_undos.all(&dir, root))
            .unwrap_or_default()
    }

    pub(crate) fn has_undos(&self, conversation_id: &str) -> bool {
        self.undo_dir(conversation_id)
            .is_ok_and(|dir| !undo_store::undos_in(&dir).is_empty())
    }

    /// Notes that `turns` are no longer in the conversation.
    pub(crate) fn mark_undos_rewound(
        &self,
        conversation_id: &str,
        turns: &HashSet<&str>,
    ) -> Result<(), HarnessError> {
        let _guard = self.lock_io()?;
        for undo in undo_store::undos_in(&self.undo_dir(conversation_id)?) {
            if let Opened::Undo(undo) = UndoStore::open(&undo)? {
                undo.mark_rewound(|part| turns.contains(turn_of(part)))?;
            }
        }
        Ok(())
    }

    /// Whether undoing in `conversation_id` put something away that is still kept.
    pub(crate) fn has_undone_content(&self, conversation_id: &str) -> bool {
        let undos = self
            .undo_dir(conversation_id)
            .ok()
            .and_then(|dir| fs::read_dir(dir).ok());
        undos
            .into_iter()
            .flatten()
            .flatten()
            .any(|undo| undo_store::has_items(&undo.path()))
    }

    /// Forgets the undos of `conversation_id` with everything they had removed.
    pub(crate) fn discard_undos(&self, conversation_id: &str) -> Result<(), HarnessError> {
        let _guard = self.lock_io()?;
        let dir = self.undo_dir(conversation_id)?;
        if exists(&dir) {
            entries::remove_tree(&dir)?;
        }
        Ok(())
    }

    /// Undos that cannot be finished because their project folder is gone, unless the user was told:
    /// the conversation, the folder, and a file to create when the user is told.
    pub(crate) fn waiting_undos(&self) -> Vec<(String, PathBuf, PathBuf)> {
        let Ok(_guard) = self.lock_io() else {
            return Vec::new();
        };
        fs::read_dir(self.root_dir.join(UNDO_STORES_DIR_NAME))
            .into_iter()
            .flatten()
            .flatten()
            .flat_map(|entry| undo_store::undos_in(&entry.path()))
            .filter_map(|undo| match UndoStore::open(&undo).ok()? {
                Opened::Undo(undo) => {
                    let (root, told) = undo.missing_root()?;
                    Some((undo.header().conversation_id.clone(), root, told))
                }
                Opened::Empty | Opened::Damaged => None,
            })
            .collect()
    }

    /// Takes back the undos and take-backs that were interrupted when the program ended. Returns
    /// the conversations with the names of what could not be brought back.
    pub(crate) fn recover(&self) -> Vec<(String, BTreeSet<String>)> {
        let Ok(_guard) = self.lock_io() else {
            return Vec::new();
        };
        let mut recovered = Vec::new();
        for entry in fs::read_dir(self.root_dir.join(UNDO_STORES_DIR_NAME))
            .into_iter()
            .flatten()
            .flatten()
        {
            // One without a readable log is told about by the next undo.
            let Some(id) = undo_store::conversation_of(&entry.path()) else {
                continue;
            };
            if let Ok(Some(not_done)) = finish_interrupted(&entry.path(), None) {
                recovered.push((id, not_done));
            }
        }
        recovered
    }

    /// Removes what is left of writing checkpoints that was interrupted.
    pub(crate) fn remove_stale_files(root_dir: &Path, min_age: Duration) {
        let dirs_in = |dir: &Path| -> Vec<PathBuf> {
            let entries = fs::read_dir(dir).into_iter().flatten().flatten();
            entries
                .map(|entry| entry.path())
                .filter(|path| is_real_dir(path))
                .collect()
        };
        let sessions = dirs_in(root_dir);
        let turns = sessions
            .iter()
            .filter(|dir| !dir.ends_with(UNDO_STORES_DIR_NAME))
            .flat_map(|dir| dirs_in(dir));
        for dir in turns.flat_map(|turn| [turn.join(BLOBS_DIR_NAME), turn]) {
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                let made_at = entry
                    .file_name()
                    .to_str()
                    .and_then(|name| name.strip_prefix(TMP_FILE_PREFIX))
                    .and_then(|name| made_at(name).or_else(|| changed_at(&entry.path())));
                let age = made_at.and_then(|made_at| made_at.elapsed().ok());
                if age.is_some_and(|age| age >= min_age) {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }

    fn undo_dir(&self, conversation_id: &str) -> Result<PathBuf, HarnessError> {
        let conversation = safe_dir_segment(conversation_id)?;
        Ok(self.root_dir.join(UNDO_STORES_DIR_NAME).join(conversation))
    }

    /// Notes that a tool is about to change or replace `raw_paths` without a copy.
    pub(crate) fn record_unsaved(
        &self,
        sandbox: &WorkspaceSandbox,
        (session_id, turn_id): (&str, &str),
        raw_paths: &[String],
    ) -> Result<(), HarnessError> {
        let mut lost = Vec::new();
        let mut unsaved = Vec::new();
        let mut unknown = Vec::new();
        for raw in raw_paths {
            let file = sandbox.resolve_existing(raw).ok().and_then(|path| {
                let meta = fs::metadata(&path).ok().filter(fs::Metadata::is_file)?;
                Some((sandbox.relative_path(&path).ok()?, meta))
            });
            if let Some((rel_path, meta)) = file {
                lost.push((rel_path.clone(), meta.len()));
                unsaved.push(StagedFileSnapshot {
                    rel_path,
                    pre_state: StagedPreState::ExistedUnsaved {
                        state: file_state(&meta),
                    },
                });
            } else {
                unknown.push(raw.clone());
            }
        }
        let owner = (session_id, turn_id);
        self.record_all(sandbox, owner, now_unix_ms(), |manifest, turn_dir| {
            let mut is_changed = manifest.record_lost(&lost);
            for file in unsaved {
                is_changed |= manifest.record(turn_dir, file)?;
            }
            Ok(manifest.record_truncated(&unknown) || is_changed)
        })?;
        Ok(())
    }

    /// Captures a bounded snapshot of workspace files before `terminal.exec` runs.
    pub fn capture_workspace_exec_snapshot(sandbox: &WorkspaceSandbox) -> WorkspaceExecSnapshot {
        let began = Instant::now();
        let snapshot = WorkspaceExecSnapshot::take(sandbox, MAX_EXEC_SNAPSHOT_ENTRIES);
        // Otherwise files of the command could seem to be older than the snapshot.
        std::thread::sleep(FILE_CLOCK_DELAY.saturating_sub(began.elapsed()));
        snapshot
    }

    /// Diffs post-execution workspace state against `pre` and records first-touch snapshots for
    /// any modified, created, or deleted files during `terminal.exec`.
    pub fn commit_terminal_exec_delta(
        &self,
        sandbox: &WorkspaceSandbox,
        session_id: &str,
        turn_id: &str,
        pre: &WorkspaceExecSnapshot,
    ) -> Result<(), HarnessError> {
        let post = WorkspaceExecSnapshot::take(sandbox, MAX_EXEC_SNAPSHOT_ENTRIES);
        let began = pre.taken_at.map_or_else(now_unix_ms, unix_ms);
        self.record_all(
            sandbox,
            (session_id, turn_id),
            began,
            |manifest, turn_dir| {
                // The turn did not begin later than at the end of that millisecond.
                let turn_began =
                    UNIX_EPOCH + Duration::from_millis(manifest.created_at_unix_ms + 1);
                let changes = pre.changes(sandbox.root(), &post, turn_began);
                // Before the first move, which may have replaced one of them.
                let mut is_changed = manifest.record_truncated(&pre.truncated_files);
                for moved in changes.moves {
                    is_changed |= manifest.record(turn_dir, moved)?;
                }
                is_changed |= manifest.record_lost(&changes.lost);
                // Before their entries, so that both tell that they appeared but may be old.
                is_changed |= manifest.record_truncated(&changes.unsure);
                for touched in changes.touched {
                    is_changed |= manifest.record(turn_dir, touched)?;
                }
                Ok(manifest.record_truncated(&changes.unsaved) || is_changed)
            },
        )?;
        Ok(())
    }

    fn load_sorted_session_manifests(
        &self,
        session_id: &str,
    ) -> Result<Vec<TurnCheckpointManifest>, HarnessError> {
        let session_dir = self.session_dir(session_id)?;
        if !session_dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut manifests = Vec::new();
        for entry in fs::read_dir(&session_dir)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Ok(Some(manifest)) = read_manifest_if_exists(&path) else {
                continue;
            };
            if manifest.session_id != session_id {
                continue;
            }
            manifests.push(manifest);
        }
        manifests.sort_by(|a, b| {
            a.created_at_unix_ms
                .cmp(&b.created_at_unix_ms)
                .then_with(|| a.sequence.cmp(&b.sequence))
                .then_with(|| a.turn_id.cmp(&b.turn_id))
        });
        Ok(manifests)
    }

    fn build_cascading_restore_plan(
        &self,
        root: &Path,
        (conversation_id, session_id): (&str, &str),
        turn_id: &str,
    ) -> Result<RestorePlan, HarnessError> {
        let manifests = self.load_sorted_session_manifests(session_id)?;
        let Some(target_idx) = manifests.iter().position(|m| m.turn_id == turn_id) else {
            return Err(HarnessError::Agent(format!(
                "workspace checkpoint `{turn_id}` not found for session `{session_id}`"
            )));
        };

        let cascade = &manifests[target_idx..];
        for recorded in cascade.iter().filter_map(|manifest| manifest.root.as_ref()) {
            if !recorded.is(root) {
                return Err(HarnessError::Restore(format!(
                    "这些改动发生在另一个项目文件夹（{}），不能在当前项目中还原。{OTHER_FOLDER_ADVICE}",
                    recorded.path.display()
                )));
            }
        }
        let mut plan = RestorePlan {
            reverted_turns: cascade.iter().map(|m| m.turn_id.clone()).collect(),
            ..RestorePlan::default()
        };
        for (size, lost_at) in cascade.iter().flat_map(|manifest| &manifest.lost_sizes) {
            let last = plan.lost_sizes.entry(*size).or_default();
            *last = (*last).max(*lost_at);
        }
        let mut undone = Vec::new();
        for undo in undo_store::undos_in(&self.undo_dir(conversation_id)?) {
            if let Opened::Undo(undo) = UndoStore::open(&undo)? {
                undone.push(undo.into_undone());
            }
        }
        // Walk later turns -> target turn in reverse chronological order so the earliest
        // turn's pre-turn snapshot becomes the net final target state for each touched file.
        let left: Vec<&TurnCheckpointManifest> = cascade
            .iter()
            .rev()
            .filter(|manifest| {
                !undone
                    .iter()
                    .any(|undo| undo.is_complete && undo.turns.contains(&manifest.turn_id))
            })
            .collect();
        // The moves in the order of undoing them, and which incomplete undo did that already.
        let mut moves: Vec<(&MoveRecord, Option<usize>)> = Vec::new();
        for manifest in &left {
            for record in manifest.moves.iter().rev() {
                validate_checkpoint_rel_path(&record.from)?;
                validate_checkpoint_rel_path(&record.to)?;
                let moved = (record.from.clone(), record.to.clone());
                let undone_by = undone.iter_mut().position(|undo| {
                    let times = undo.moves.get_mut(&moved).filter(|times| **times > 0);
                    let is_done = undo.turns.contains(&manifest.turn_id) && times.is_some();
                    if let Some(times) = times.filter(|_| is_done) {
                        *times -= 1;
                    }
                    is_done
                });
                moves.push((record, undone_by));
            }
        }
        let mut next = 0;
        for manifest in left {
            let turn_dir = self.turn_dir(session_id, &manifest.turn_id)?;
            let is_done_in = |undo: usize| undone[undo].turns.contains(&manifest.turn_id);
            let undo_touches =
                |plan: &mut RestorePlan,
                 files: &BTreeMap<String, PreTurnFileState>,
                 truncated: &[String],
                 earlier: &[(&MoveRecord, Option<usize>)]| {
                    // An undo that this turn was part of may have moved it back already. What later
                    // turns touched has its present name.
                    let name_now = |path: &String| {
                        let moves = earlier
                            .iter()
                            .filter(|(_, undone_by)| undone_by.is_some_and(is_done_in));
                        old_name(path, moves.map(|(record, _)| *record))
                    };
                    let is_undone = |path: &String| {
                        let first_name = old_name(path, earlier.iter().map(|(record, _)| *record));
                        (0..undone.len()).any(|undo| {
                            is_done_in(undo) && undone[undo].paths.contains(&first_name)
                        })
                    };
                    let files = files
                        .iter()
                        .filter(|(path, _)| !is_undone(path))
                        .map(|(path, state)| (name_now(path), state.clone()))
                        .collect();
                    let truncated: Vec<String> = truncated.iter().map(name_now).collect();
                    plan.undo_touches(root, &turn_dir, (&files, &truncated), manifest.version)
                };
            undo_touches(
                &mut plan,
                &manifest.files,
                &manifest.truncated_files,
                &moves[next..],
            )?;
            for record in manifest.moves.iter().rev() {
                let is_undone = moves[next].1.is_some();
                next += 1;
                if !is_undone {
                    plan.undo_move(root, &record.from, &record.to);
                }
                undo_touches(
                    &mut plan,
                    &record.earlier,
                    &record.earlier_truncated,
                    &moves[next..],
                )?;
            }
        }
        plan.finish(root);
        Ok(plan)
    }

    /// Copies all checkpoints from `source_session_id` to `target_session_id` when a session is
    /// rebound to a new profile/mode, forked, or compacted so earlier turns remain rewindable.
    pub fn clone_session_checkpoints(
        &self,
        source_session_id: &str,
        target_session_id: &str,
    ) -> Result<usize, HarnessError> {
        self.clone_session_checkpoints_filtered(source_session_id, target_session_id, None)
    }

    /// Copies checkpoints from `source_session_id` to `target_session_id`, optionally restricting
    /// to `allowed_turn_ids` (used when forking or editing an earlier message).
    pub fn clone_session_checkpoints_filtered(
        &self,
        source_session_id: &str,
        target_session_id: &str,
        allowed_turn_ids: Option<&BTreeSet<String>>,
    ) -> Result<usize, HarnessError> {
        let source_session_id = validate_id("session_id", source_session_id)?;
        let target_session_id = validate_id("session_id", target_session_id)?;
        if source_session_id == target_session_id {
            return Ok(0);
        }
        let _guard = self.lock_io()?;
        let source_dir = self.session_dir(source_session_id)?;
        if !source_dir.is_dir() {
            return Ok(0);
        }
        let mut cloned = 0;
        for entry in fs::read_dir(&source_dir)? {
            let entry = entry?;
            let src_turn_dir = entry.path();
            if !src_turn_dir.is_dir() {
                continue;
            }
            crate::turn_summary::clone_turn_record(
                self,
                &src_turn_dir,
                target_session_id,
                allowed_turn_ids,
            )?;
            let Ok(Some(mut manifest)) = read_manifest_if_exists(&src_turn_dir) else {
                continue;
            };
            if manifest.session_id != source_session_id {
                continue;
            }
            if let Some(allowed) = allowed_turn_ids
                && !allowed.contains(turn_of(&manifest.turn_id))
            {
                continue;
            }
            let dst_turn_dir = self.turn_dir(target_session_id, &manifest.turn_id)?;
            if dst_turn_dir.join(MANIFEST_FILE_NAME).exists() {
                continue;
            }
            fs::create_dir_all(&dst_turn_dir)?;
            let src_blobs = src_turn_dir.join(BLOBS_DIR_NAME);
            if src_blobs.is_dir() {
                let dst_blobs = dst_turn_dir.join(BLOBS_DIR_NAME);
                fs::create_dir_all(&dst_blobs)?;
                for blob_entry in fs::read_dir(&src_blobs)? {
                    let blob_entry = blob_entry?;
                    let src_blob_path = blob_entry.path();
                    if src_blob_path.is_file() {
                        let dst_blob_path = dst_blobs.join(blob_entry.file_name());
                        if !dst_blob_path.exists() {
                            // Nobody changes a blob.
                            fs::hard_link(&src_blob_path, &dst_blob_path).or_else(|_| {
                                fs::copy(&src_blob_path, &dst_blob_path).map(|_| ())
                            })?;
                        }
                    }
                }
            }
            if exists(&src_turn_dir.join(UNDONE_FILE_NAME)) {
                fs::File::create(dst_turn_dir.join(UNDONE_FILE_NAME))?;
            }
            manifest.session_id = target_session_id.to_owned();
            let encoded = serde_json::to_vec_pretty(&manifest)?;
            let target = dst_turn_dir.join(MANIFEST_FILE_NAME);
            write_file_atomic(&target, &encoded)?;
            // `touched_since` reads the time of the last change from the file.
            let modified = fs::metadata(src_turn_dir.join(MANIFEST_FILE_NAME))?.modified()?;
            fs::File::options()
                .write(true)
                .open(&target)?
                .set_modified(modified)?;
            cloned += 1;
        }
        Ok(cloned)
    }

    pub(crate) fn lock_io(&self) -> Result<std::sync::MutexGuard<'_, ()>, HarnessError> {
        self.io_lock
            .lock()
            .map_err(|_| HarnessError::Runtime("checkpoint store mutex poisoned".into()))
    }

    pub(crate) fn session_dir(&self, session_id: &str) -> Result<PathBuf, HarnessError> {
        let seg = safe_dir_segment(session_id)?;
        Ok(self.root_dir.join(seg))
    }

    pub(crate) fn turn_dir(
        &self,
        session_id: &str,
        turn_id: &str,
    ) -> Result<PathBuf, HarnessError> {
        let session_seg = safe_dir_segment(session_id)?;
        let turn_seg = safe_dir_segment(turn_id)?;
        Ok(self.root_dir.join(session_seg).join(turn_seg))
    }
}

/// The name that `path` had before `moves`, the last of which comes first.
fn old_name<'a>(path: &str, moves: impl Iterator<Item = &'a MoveRecord>) -> String {
    moves.fold(path.to_owned(), |path, record| {
        if is_in(&path, &record.to) {
            rebase(&path, &record.to, &record.from)
        } else {
            path
        }
    })
}

/// Takes back the undos in `dir` that were interrupted, in `root` if they happened there. Returns
/// the names of what could not be brought back, or `None` if nothing was interrupted.
fn finish_interrupted(
    dir: &Path,
    root: Option<&Path>,
) -> Result<Option<BTreeSet<String>>, HarnessError> {
    let mut not_done = None;
    for undo in undo_store::undos_in(dir).into_iter().rev() {
        match UndoStore::open(&undo)? {
            Opened::Empty => entries::remove_tree(&undo)?,
            Opened::Damaged => {
                let retired = undo_store::retire(&undo).display().to_string();
                not_done.get_or_insert_with(BTreeSet::new).insert(retired);
            }
            Opened::Undo(store) if store.is_finished() => {}
            Opened::Undo(store) => {
                let old_root = &store.header().root;
                let root = root
                    .filter(|root| old_root.is(root))
                    .map_or_else(|| old_root.path.clone(), Path::to_path_buf);
                // Otherwise the folder may come back, or was renamed and is known by the next undo.
                if is_real_dir(&root) {
                    let mut taken = store.take_back(&root)?;
                    not_done
                        .get_or_insert_with(BTreeSet::new)
                        .append(&mut taken.not_done);
                }
            }
        }
    }
    Ok(not_done)
}

fn take_last_back(dir: &Path, root: &Path, id: &str) -> Result<TakenBack, HarnessError> {
    while let Some(undo) = undo_store::undos_in(dir).pop() {
        match UndoStore::open(&undo)? {
            Opened::Empty => entries::remove_tree(&undo)?,
            Opened::Damaged => {
                return Err(HarnessError::Restore(format!(
                    "最近一次还原的记录已损坏，无法撤回。还原时移走的文件保存在 {}",
                    undo_store::retire(&undo).display()
                )));
            }
            Opened::Undo(store) => {
                let is_wanted = store.header().tag == id;
                if !is_wanted && store.is_finished() {
                    break;
                }
                let old_root = &store.header().root;
                if !old_root.is(root) {
                    return Err(HarnessError::Restore(format!(
                        "最近一次还原发生在另一个项目文件夹（{}），不能在当前项目中撤回。{OTHER_FOLDER_ADVICE}",
                        old_root.path.display()
                    )));
                }
                // Another one that was interrupted has no end that the user could wish for.
                let taken = store.take_back(root)?;
                if is_wanted {
                    return Ok(taken);
                }
                if !taken.not_done.is_empty() {
                    let names: Vec<String> = taken.not_done.into_iter().collect();
                    return Err(HarnessError::Restore(format!(
                        "后来有一次还原没有完成，已经先撤回，但以下内容没有撤回：{}",
                        names.join("、")
                    )));
                }
            }
        }
    }
    Err(HarnessError::Restore("还原记录已有变化，请再试一次".into()))
}

fn read_manifest_if_exists(
    turn_dir: &Path,
) -> Result<Option<TurnCheckpointManifest>, HarnessError> {
    let manifest_path = turn_dir.join(MANIFEST_FILE_NAME);
    match fs::read(&manifest_path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(HarnessError::Io(err)),
    }
}

fn save_pre_state(
    turn_dir: &Path,
    pre_state: StagedPreState,
) -> Result<PreTurnFileState, HarnessError> {
    Ok(match pre_state {
        StagedPreState::DidNotExist => PreTurnFileState::DidNotExist,
        StagedPreState::ExistedLink { target } => PreTurnFileState::ExistedLink { target },
        StagedPreState::DidNotExistLink => PreTurnFileState::DidNotExistLink,
        StagedPreState::ExistedDir => PreTurnFileState::ExistedDir,
        StagedPreState::DidNotExistDir => PreTurnFileState::DidNotExistDir,
        StagedPreState::ExistedUnsaved { state } => PreTurnFileState::ExistedUnsaved { state },
        StagedPreState::Kept(kept) => {
            let blob_name = format!("{}.bin", uuid::Uuid::new_v4());
            let blob_path = turn_dir.join(BLOBS_DIR_NAME).join(&blob_name);
            let state = file_state(&fs::symlink_metadata(&kept.path)?);
            fs::rename(&kept.path, &blob_path)?;
            PreTurnFileState::ExistedLarge {
                bytes_blob: format!("{BLOBS_DIR_NAME}/{blob_name}"),
                state,
            }
        }
        StagedPreState::Existed { bytes, sha256 } => {
            let blobs_dir = turn_dir.join(BLOBS_DIR_NAME);
            fs::create_dir_all(&blobs_dir)?;
            let blob_name = format!("{sha256}.bin");
            let blob_path = blobs_dir.join(&blob_name);
            if !blob_path.exists() {
                write_file_atomic(&blob_path, &bytes)?;
            }
            PreTurnFileState::Existed {
                bytes_blob: format!("{BLOBS_DIR_NAME}/{blob_name}"),
                sha256,
            }
        }
        StagedPreState::MovedFrom { from, .. } => {
            return Err(HarnessError::Agent(format!(
                "`{from}` has no content to save"
            )));
        }
    })
}

fn read_blob(
    turn_dir: &Path,
    path: &str,
    bytes_blob: &str,
    sha256: &str,
) -> Result<Vec<u8>, HarnessError> {
    let bytes = fs::read(resolve_blob_path(turn_dir, bytes_blob)?).map_err(|err| {
        HarnessError::Agent(format!(
            "failed reading checkpoint blob for `{path}`: {err}"
        ))
    })?;
    let actual = sha256_hex(&bytes);
    if !actual.eq_ignore_ascii_case(sha256) {
        return Err(HarnessError::Agent(format!(
            "checkpoint blob digest mismatch for `{path}` (expected {sha256}, got {actual})"
        )));
    }
    Ok(bytes)
}

fn resolve_blob_path(turn_dir: &Path, bytes_blob: &str) -> Result<PathBuf, HarnessError> {
    let trimmed = bytes_blob.trim();
    let Some(file_name) = trimmed.strip_prefix(&format!("{BLOBS_DIR_NAME}/")) else {
        return Err(HarnessError::Agent(format!(
            "invalid checkpoint blob reference `{bytes_blob}`"
        )));
    };
    if file_name.is_empty()
        || file_name.contains('/')
        || file_name.contains('\\')
        || file_name.contains('\0')
        || file_name == "."
        || file_name == ".."
    {
        return Err(HarnessError::Agent(format!(
            "invalid checkpoint blob file name `{bytes_blob}`"
        )));
    }
    Ok(turn_dir.join(BLOBS_DIR_NAME).join(file_name))
}

/// The turn that `part` belongs to, see [`WorkspaceCheckpointStore::open_part`].
fn turn_of(part: &str) -> &str {
    part.split_once(PART_SEPARATOR)
        .map_or(part, |(turn, _)| turn)
}

fn turns_of(parts: &[String]) -> Vec<String> {
    let mut turns: Vec<String> = parts.iter().map(|part| turn_of(part).to_owned()).collect();
    turns.dedup();
    turns
}

fn validate_id<'a>(field: &str, raw: &'a str) -> Result<&'a str, HarnessError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(HarnessError::Agent(format!("{field} must not be empty")));
    }
    if trimmed.contains('\0') {
        return Err(HarnessError::Agent(format!(
            "{field} must not contain null bytes"
        )));
    }
    Ok(trimmed)
}

fn validate_checkpoint_rel_path(rel_path: &str) -> Result<(), HarnessError> {
    if rel_path.is_empty() || rel_path == "." || rel_path.contains('\0') {
        return Err(HarnessError::Agent(format!(
            "invalid checkpoint relative path `{rel_path}`"
        )));
    }
    if rel_path.starts_with('/') || rel_path.starts_with('\\') {
        return Err(HarnessError::Agent(format!(
            "checkpoint relative path `{rel_path}` must not be absolute"
        )));
    }
    let path = Path::new(rel_path);
    let mut has_normal = false;
    for comp in path.components() {
        match comp {
            Component::Normal(_) => has_normal = true,
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(HarnessError::Agent(format!(
                    "checkpoint relative path `{rel_path}` escapes workspace root"
                )));
            }
            Component::CurDir => {}
        }
    }
    if !has_normal {
        return Err(HarnessError::Agent(format!(
            "checkpoint relative path `{rel_path}` has no file component"
        )));
    }
    Ok(())
}

fn safe_dir_segment(raw: &str) -> Result<String, HarnessError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(HarnessError::Agent(
            "checkpoint identifier must not be empty".into(),
        ));
    }
    let is_simple = trimmed.len() <= 96
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && !is_windows_reserved_name(trimmed);
    if is_simple {
        return Ok(trimmed.to_owned());
    }
    let prefix: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(32)
        .collect();
    let digest = sha256_hex(trimmed.as_bytes());
    let head = if prefix.is_empty() || is_windows_reserved_name(&prefix) {
        "id".to_owned()
    } else {
        prefix
    };
    Ok(format!("{head}-{}", &digest[..16]))
}

fn is_windows_reserved_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Why files are not restored. `None` if there are only words for developers.
pub(crate) fn reason_in_words(err: &HarnessError) -> Option<String> {
    let HarnessError::Io(err) = err else {
        return matches!(err, HarnessError::Restore(_)).then(|| err.to_string());
    };
    let words = match err.kind() {
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => "磁盘空间不足",
        ErrorKind::PermissionDenied => "没有写入的权限",
        ErrorKind::ReadOnlyFilesystem => "磁盘是只读的",
        _ => return None,
    };
    Some(words.into())
}

const OTHER_FOLDER_ADVICE: &str = "请先把对话移回那个项目。如果是项目文件夹改了名称、换了位置或被复制过，请把它放回原来的位置再试。";

/// Tells since when it is there: a kept file has the times of the original.
fn temporary_name() -> String {
    format!(
        "{TMP_FILE_PREFIX}{}-{}",
        now_unix_ms(),
        uuid::Uuid::new_v4()
    )
}

/// The time in what [`temporary_name`] puts after the prefix.
fn made_at(name: &str) -> Option<SystemTime> {
    let (made_at, id) = name.split_once('-')?;
    uuid::Uuid::parse_str(id).ok()?;
    Some(UNIX_EPOCH + Duration::from_millis(made_at.parse().ok()?))
}

/// For names of older versions, which do not tell the time.
fn changed_at(path: &Path) -> Option<SystemTime> {
    let meta = fs::symlink_metadata(path).ok()?;
    #[cfg(unix)]
    {
        let changed = std::os::unix::fs::MetadataExt::ctime(&meta);
        Some(UNIX_EPOCH + Duration::from_secs(changed.max(0) as u64))
    }
    #[cfg(not(unix))]
    meta.modified().ok()
}

pub(crate) fn write_file_atomic(target: &Path, bytes: &[u8]) -> Result<(), HarnessError> {
    let parent = target
        .parent()
        .ok_or_else(|| HarnessError::Agent("target path has no parent directory".into()))?;
    fs::create_dir_all(parent)?;
    let tmp_path = parent.join(temporary_name());
    let mut file: File = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)?;
    let write_res = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(HarnessError::Io(err));
    }
    if let Err(err) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(HarnessError::Io(err));
    }
    Ok(())
}

fn now_unix_ms() -> u64 {
    unix_ms(SystemTime::now())
}

pub(crate) fn unix_ms(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    use std::fmt::Write as _;
    Sha256::digest(data)
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// Unified diff with three context lines; empty when both sides are equal.
pub(crate) fn render_unified_diff(
    rel_path: &str,
    old_bytes: Option<&[u8]>,
    new_bytes: Option<&[u8]>,
) -> String {
    let old_label = if old_bytes.is_some() {
        format!("a/{rel_path}")
    } else {
        "/dev/null".to_owned()
    };
    let new_label = if new_bytes.is_some() {
        format!("b/{rel_path}")
    } else {
        "/dev/null".to_owned()
    };
    let old_is_bin = old_bytes.is_some_and(|b| b.contains(&0) || std::str::from_utf8(b).is_err());
    let new_is_bin = new_bytes.is_some_and(|b| b.contains(&0) || std::str::from_utf8(b).is_err());
    if old_is_bin || new_is_bin {
        return format!("--- {old_label}\n+++ {new_label}\nBinary files differ\n");
    }
    let old_text = old_bytes
        .and_then(|b| std::str::from_utf8(b).ok())
        .unwrap_or("");
    let new_text = new_bytes
        .and_then(|b| std::str::from_utf8(b).ok())
        .unwrap_or("");
    let diff = similar::TextDiff::configure()
        .timeout(DIFF_TIMEOUT)
        .diff_lines(old_text, new_text);
    diff.unified_diff()
        .context_radius(3)
        .header(&old_label, &new_label)
        .to_string()
}

fn notify_saved(sandbox: &WorkspaceSandbox, lsp_manager: Option<&LspManager>, paths: &[String]) {
    let Some(lsp) = lsp_manager else { return };
    for path in paths {
        if sandbox.root().join(path).is_file() && lsp.has_active_client_for_path(sandbox, path) {
            let _ = lsp.notify_document_saved(sandbox, path);
        }
    }
}
