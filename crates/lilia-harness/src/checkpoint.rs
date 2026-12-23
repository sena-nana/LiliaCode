use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lilia_plugin_coding::LspManager;
use lilia_plugin_workspace::WorkspaceSandbox;
use serde::{Deserialize, Serialize};

use crate::HarnessError;

pub const CHECKPOINTS_DIR_NAME: &str = "checkpoints";
const MANIFEST_FILE_NAME: &str = "manifest.json";
const BLOBS_DIR_NAME: &str = "blobs";
const MANIFEST_VERSION: u32 = 1;
/// A coarser diff is acceptable beyond this; blocking the caller is not.
const DIFF_TIMEOUT: Duration = Duration::from_millis(500);
pub(crate) const MAX_CHECKPOINT_FILE_BYTES: u64 = 16 * 1024 * 1024;

static TMP_WRITE_SEQ: AtomicU64 = AtomicU64::new(0);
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
}

/// Pre-execution workspace snapshot used to capture file mutations caused by `terminal.exec`.
#[derive(Clone, Debug, Default)]
pub struct WorkspaceExecSnapshot {
    pub files: BTreeMap<String, Vec<u8>>,
    pub truncated_files: Vec<String>,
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
}

/// Persisted original pre-turn state of one workspace file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PreTurnFileState {
    Existed { bytes_blob: String, sha256: String },
    DidNotExist,
    ExistedDir,
    DidNotExistDir,
}

/// In-memory pre-mutation file capture staged before a mutating tool executes.
#[derive(Clone, Debug)]
pub struct StagedFileSnapshot {
    pub rel_path: String,
    pub pre_state: StagedPreState,
}

#[derive(Clone, Debug)]
pub enum StagedPreState {
    Existed { bytes: Vec<u8>, sha256: String },
    DidNotExist,
    ExistedDir,
    DidNotExistDir,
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
    files: BTreeMap<String, PreTurnFileState>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    truncated_files: Vec<String>,
}

const REDO_MANIFEST_FILE_NAME: &str = "redo.json";
const REDO_BLOBS_DIR_NAME: &str = "redo_blobs";
const MAX_EXEC_SNAPSHOT_TOTAL_BYTES: usize = 64 * 1024 * 1024;
const MAX_EXEC_SNAPSHOT_FILES: usize = 4096;

/// Durable code-level workspace checkpoint store persisted under
/// `$LILIA_HOME/checkpoints/<session_id>/<turn_id>/manifest.json` + content blobs.
pub struct WorkspaceCheckpointStore {
    root_dir: PathBuf,
    io_lock: Mutex<()>,
}

impl std::fmt::Debug for WorkspaceCheckpointStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceCheckpointStore")
            .field("root_dir", &self.root_dir)
            .finish_non_exhaustive()
    }
}

type NetRestorePlan = (
    Vec<String>,
    BTreeMap<String, Option<Vec<u8>>>,
    BTreeSet<String>,
);

impl WorkspaceCheckpointStore {
    pub fn from_lilia_home(lilia_home: impl AsRef<Path>) -> Self {
        Self::new(lilia_home.as_ref().join(CHECKPOINTS_DIR_NAME))
    }

    pub fn new(root_dir: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: root_dir.into(),
            io_lock: Mutex::new(()),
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

        match fs::symlink_metadata(&target) {
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(StagedFileSnapshot {
                rel_path,
                pre_state: if create_dir_intent {
                    StagedPreState::DidNotExistDir
                } else {
                    StagedPreState::DidNotExist
                },
            }),
            Err(err) => Err(HarnessError::Io(err)),
            Ok(sym_meta) => {
                if sym_meta.file_type().is_symlink() {
                    let resolved = sandbox
                        .resolve_existing(raw_path)
                        .map_err(|err| HarnessError::Agent(err.to_string()))?;
                    let meta = fs::metadata(&resolved)?;
                    if meta.is_dir() {
                        return Ok(StagedFileSnapshot {
                            rel_path,
                            pre_state: StagedPreState::ExistedDir,
                        });
                    }
                    if !meta.is_file() {
                        return Err(HarnessError::Agent(format!(
                            "checkpoint target `{rel_path}` is not a regular file"
                        )));
                    }
                    if meta.len() > MAX_CHECKPOINT_FILE_BYTES {
                        return Err(HarnessError::Agent(format!(
                            "checkpoint target `{rel_path}` exceeds {MAX_CHECKPOINT_FILE_BYTES} bytes"
                        )));
                    }
                    let bytes = fs::read(&resolved)?;
                    let sha256 = sha256_hex(&bytes);
                    Ok(StagedFileSnapshot {
                        rel_path,
                        pre_state: StagedPreState::Existed { bytes, sha256 },
                    })
                } else if sym_meta.is_dir() {
                    Ok(StagedFileSnapshot {
                        rel_path,
                        pre_state: StagedPreState::ExistedDir,
                    })
                } else {
                    if !sym_meta.is_file() {
                        return Err(HarnessError::Agent(format!(
                            "checkpoint target `{rel_path}` is not a regular file"
                        )));
                    }
                    if sym_meta.len() > MAX_CHECKPOINT_FILE_BYTES {
                        return Err(HarnessError::Agent(format!(
                            "checkpoint target `{rel_path}` exceeds {MAX_CHECKPOINT_FILE_BYTES} bytes"
                        )));
                    }
                    let bytes = fs::read(&target)?;
                    let sha256 = sha256_hex(&bytes);
                    Ok(StagedFileSnapshot {
                        rel_path,
                        pre_state: StagedPreState::Existed { bytes, sha256 },
                    })
                }
            }
        }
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
                    && let Ok(rel) = sandbox.relative_path(&path)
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

    /// Returns true if `(session_id, turn_id, rel_path)` already has a recorded pre-turn state.
    pub fn has_file_entry(
        &self,
        session_id: &str,
        turn_id: &str,
        rel_path: &str,
    ) -> Result<bool, HarnessError> {
        let _guard = self.lock_io()?;
        let turn_dir = self.turn_dir(session_id, turn_id)?;
        let Some(manifest) = read_manifest_if_exists(&turn_dir)? else {
            return Ok(false);
        };
        Ok(manifest.session_id == session_id
            && manifest.turn_id == turn_id
            && manifest.files.contains_key(rel_path))
    }

    /// Commits a previously staged pre-mutation snapshot on first touch per
    /// `(session_id, turn_id, rel_path)`. Subsequent edits to the same file in the same turn
    /// preserve the original pre-turn state.
    pub fn record_staged_snapshot(
        &self,
        session_id: &str,
        turn_id: &str,
        staged: StagedFileSnapshot,
    ) -> Result<bool, HarnessError> {
        let session_id = validate_id("session_id", session_id)?;
        let turn_id = validate_id("turn_id", turn_id)?;
        validate_checkpoint_rel_path(&staged.rel_path)?;

        let _guard = self.lock_io()?;
        let turn_dir = self.turn_dir(session_id, turn_id)?;
        let mut manifest = match read_manifest_if_exists(&turn_dir)? {
            Some(existing) if existing.session_id == session_id && existing.turn_id == turn_id => {
                existing
            }
            _ => TurnCheckpointManifest {
                version: MANIFEST_VERSION,
                session_id: session_id.to_owned(),
                turn_id: turn_id.to_owned(),
                created_at_unix_ms: now_unix_ms(),
                sequence: CHECKPOINT_MANIFEST_SEQ.fetch_add(1, Ordering::Relaxed),
                files: BTreeMap::new(),
                truncated_files: Vec::new(),
            },
        };

        if manifest.files.contains_key(&staged.rel_path) {
            return Ok(false);
        }

        let state = match staged.pre_state {
            StagedPreState::DidNotExist => PreTurnFileState::DidNotExist,
            StagedPreState::ExistedDir => PreTurnFileState::ExistedDir,
            StagedPreState::DidNotExistDir => PreTurnFileState::DidNotExistDir,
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
        };

        manifest.files.insert(staged.rel_path, state);
        fs::create_dir_all(&turn_dir)?;
        let encoded = serde_json::to_vec_pretty(&manifest)?;
        write_file_atomic(&turn_dir.join(MANIFEST_FILE_NAME), &encoded)?;
        Ok(true)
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
        self.record_staged_snapshot(session_id, turn_id, staged)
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
            .filter(|manifest| !manifest.files.is_empty() || !manifest.truncated_files.is_empty())
            .map(|manifest| WorkspaceCheckpointSummary {
                turn_id: manifest.turn_id,
                session_id: manifest.session_id,
                created_at_unix_ms: manifest.created_at_unix_ms,
                files: manifest.files.keys().cloned().collect(),
                truncated_files: manifest.truncated_files,
            })
            .collect())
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
            .filter(|manifest| turn_id.is_none_or(|turn| turn == manifest.turn_id));

        let mut touches = BTreeMap::new();
        let mut incomplete = false;
        for manifest in manifests {
            incomplete |= !manifest.truncated_files.is_empty();
            let turn_dir = self.turn_dir(&manifest.session_id, &manifest.turn_id)?;
            for (path, state) in manifest.files {
                if touches.contains_key(&path) {
                    continue;
                }
                let before = match state {
                    PreTurnFileState::Existed { bytes_blob, sha256 } => {
                        let bytes = fs::read(resolve_blob_path(&turn_dir, &bytes_blob)?)?;
                        if !sha256_hex(&bytes).eq_ignore_ascii_case(&sha256) {
                            return Err(HarnessError::Agent(format!(
                                "checkpoint blob digest mismatch for `{path}`"
                            )));
                        }
                        Some(bytes)
                    }
                    PreTurnFileState::DidNotExist => None,
                    PreTurnFileState::ExistedDir | PreTurnFileState::DidNotExistDir => continue,
                };
                validate_checkpoint_rel_path(&path)?;
                touches.insert(
                    path,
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
                touched.insert(manifest.turn_id, manifest.files.into_keys().collect());
            }
        }
        Ok(touched)
    }

    /// Generates a dry-run unified diff preview of restoring `session_id` back to before `turn_id`
    /// (cascading all later turns in reverse chronological order).
    pub fn preview_checkpoint_restore(
        &self,
        sandbox: &WorkspaceSandbox,
        session_id: &str,
        turn_id: &str,
    ) -> Result<CheckpointRestorePreview, HarnessError> {
        let session_id = validate_id("session_id", session_id)?;
        let turn_id = validate_id("turn_id", turn_id)?;
        let _guard = self.lock_io()?;

        let (reverted_turns, plan, dir_removals) =
            self.build_cascading_restore_plan(sandbox, session_id, turn_id)?;
        let mut files = Vec::with_capacity(plan.len() + dir_removals.len());
        for (rel_path, target_bytes) in plan {
            let target = sandbox
                .resolve_existing(&rel_path)
                .map_err(|err| HarnessError::Agent(err.to_string()));
            let current_bytes = match target {
                Ok(path) if path.is_file() => Some(fs::read(&path)?),
                _ => {
                    let candidate = sandbox.root().join(&rel_path);
                    if candidate.is_file() {
                        Some(fs::read(&candidate)?)
                    } else {
                        None
                    }
                }
            };

            let (action, unified_diff) = match (current_bytes, target_bytes) {
                (Some(cur), Some(tgt)) => {
                    if cur == tgt {
                        (CheckpointFileAction::Unchanged, String::new())
                    } else {
                        (
                            CheckpointFileAction::Restore,
                            render_unified_diff(&rel_path, Some(&cur), Some(&tgt)),
                        )
                    }
                }
                (None, Some(tgt)) => (
                    CheckpointFileAction::Restore,
                    render_unified_diff(&rel_path, None, Some(&tgt)),
                ),
                (Some(cur), None) => (
                    CheckpointFileAction::Remove,
                    render_unified_diff(&rel_path, Some(&cur), None),
                ),
                (None, None) => (CheckpointFileAction::Unchanged, String::new()),
            };
            files.push(CheckpointFilePreview {
                path: rel_path,
                action,
                unified_diff,
            });
        }
        for dir_rel in dir_removals {
            let exists = sandbox.root().join(&dir_rel).is_dir();
            files.push(CheckpointFilePreview {
                path: dir_rel,
                action: if exists {
                    CheckpointFileAction::Remove
                } else {
                    CheckpointFileAction::Unchanged
                },
                unified_diff: String::new(),
            });
        }

        Ok(CheckpointRestorePreview {
            turn_id: turn_id.to_owned(),
            reverted_turns,
            files,
        })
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
        self.restore_checkpoint_files(sandbox, session_id, turn_id, None, lsp_manager)
    }

    /// Restores either all affected files (`only_paths == None`) or a specific subset of files
    /// (`only_paths == Some(...)`) back to their state prior to `turn_id`, saving a forward Redo
    /// snapshot before mutating the workspace.
    pub fn restore_checkpoint_files(
        &self,
        sandbox: &WorkspaceSandbox,
        session_id: &str,
        turn_id: &str,
        only_paths: Option<&[String]>,
        lsp_manager: Option<&LspManager>,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        let session_id = validate_id("session_id", session_id)?;
        let turn_id = validate_id("turn_id", turn_id)?;
        let _guard = self.lock_io()?;

        let (reverted_turns, mut plan, mut dir_removals) =
            self.build_cascading_restore_plan(sandbox, session_id, turn_id)?;

        if let Some(filter_paths) = only_paths {
            let allow: BTreeSet<String> = filter_paths
                .iter()
                .map(|p| p.trim().replace('\\', "/"))
                .filter(|p| !p.is_empty())
                .collect();
            plan.retain(|rel, _| allow.contains(&rel.replace('\\', "/")));
            dir_removals.retain(|rel| allow.contains(&rel.replace('\\', "/")));
        }

        self.save_redo_snapshot_locked(sandbox, session_id, turn_id, &plan)?;

        // Phase 2: Execute validated net restores atomically within the sandbox jail.
        let mut restored_files = Vec::new();
        let mut removed_files = Vec::new();
        let mut affected_set = BTreeSet::new();
        for (rel_path, target_bytes) in plan {
            match target_bytes {
                Some(bytes) => {
                    let written = sandbox
                        .write_atomic(&rel_path, &bytes)
                        .map_err(|err| HarnessError::Agent(err.to_string()))?;
                    if let Some(lsp) = lsp_manager
                        && lsp.has_active_client_for_path(sandbox, &written.path)
                    {
                        let _ = lsp.notify_document_saved(sandbox, &written.path);
                    }
                    affected_set.insert(written.path.clone());
                    restored_files.push(written.path);
                }
                None => {
                    let target = sandbox
                        .resolve_for_write(&rel_path)
                        .map_err(|err| HarnessError::Agent(err.to_string()))?;
                    let Some(parent) = target.parent() else {
                        return Err(HarnessError::Agent(format!(
                            "checkpoint removal target `{rel_path}` has no parent"
                        )));
                    };
                    if parent.exists() {
                        let canon_parent = fs::canonicalize(parent)?;
                        if !canon_parent.starts_with(sandbox.root()) {
                            return Err(HarnessError::Agent(format!(
                                "checkpoint removal target `{rel_path}` escapes workspace root"
                            )));
                        }
                    }
                    match fs::symlink_metadata(&target) {
                        Err(err) if err.kind() == ErrorKind::NotFound => {}
                        Err(err) => return Err(HarnessError::Io(err)),
                        Ok(meta) => {
                            if meta.file_type().is_symlink() || !meta.is_file() {
                                return Err(HarnessError::Agent(format!(
                                    "refusing to remove non-regular file `{rel_path}`"
                                )));
                            }
                            fs::remove_file(&target)?;
                            affected_set.insert(rel_path.clone());
                            removed_files.push(rel_path);
                        }
                    }
                }
            }
        }

        let mut dirs_to_remove: Vec<String> = dir_removals.into_iter().collect();
        dirs_to_remove.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| b.cmp(a)));
        for dir_rel in dirs_to_remove {
            let target = sandbox
                .resolve_for_write(&dir_rel)
                .map_err(|err| HarnessError::Agent(err.to_string()))?;
            if let Ok(meta) = fs::symlink_metadata(&target) {
                if meta.file_type().is_symlink() {
                    return Err(HarnessError::Agent(format!(
                        "refusing to remove symlink `{dir_rel}` during checkpoint restore"
                    )));
                }
                if meta.is_dir() {
                    ensure_tree_has_no_symlinks(&target, &dir_rel)?;
                    fs::remove_dir_all(&target)?;
                    affected_set.insert(dir_rel.clone());
                    removed_files.push(dir_rel);
                }
            }
        }

        Ok(CheckpointRestoreResult {
            turn_id: turn_id.to_owned(),
            restored_files,
            removed_files,
            reverted_turns,
            affected_files: affected_set.into_iter().collect(),
        })
    }

    /// Re-applies the workspace state captured immediately prior to the most recent checkpoint restore.
    pub fn redo_last_restore(
        &self,
        sandbox: &WorkspaceSandbox,
        session_id: &str,
        lsp_manager: Option<&LspManager>,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        let session_id = validate_id("session_id", session_id)?;
        let _guard = self.lock_io()?;
        let session_dir = self.session_dir(session_id)?;
        let redo_path = session_dir.join(REDO_MANIFEST_FILE_NAME);
        let bytes = fs::read(&redo_path).map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                HarnessError::Agent(format!(
                    "no redo snapshot available for session `{session_id}`"
                ))
            } else {
                HarnessError::Io(err)
            }
        })?;
        let manifest: TurnCheckpointManifest = serde_json::from_slice(&bytes)?;
        let mut restored_files = Vec::new();
        let mut removed_files = Vec::new();
        let mut affected_set = BTreeSet::new();
        for (rel_path, state) in &manifest.files {
            validate_checkpoint_rel_path(rel_path)?;
            match state {
                PreTurnFileState::Existed { bytes_blob, .. } => {
                    let blob_name = bytes_blob
                        .strip_prefix(&format!("{REDO_BLOBS_DIR_NAME}/"))
                        .unwrap_or(bytes_blob);
                    let blob_path = session_dir.join(REDO_BLOBS_DIR_NAME).join(blob_name);
                    let file_bytes = fs::read(&blob_path)?;
                    let written = sandbox
                        .write_atomic(rel_path, &file_bytes)
                        .map_err(|err| HarnessError::Agent(err.to_string()))?;
                    if let Some(lsp) = lsp_manager
                        && lsp.has_active_client_for_path(sandbox, &written.path)
                    {
                        let _ = lsp.notify_document_saved(sandbox, &written.path);
                    }
                    affected_set.insert(written.path.clone());
                    restored_files.push(written.path);
                }
                PreTurnFileState::DidNotExist => {
                    let target = sandbox
                        .resolve_for_write(rel_path)
                        .map_err(|err| HarnessError::Agent(err.to_string()))?;
                    if let Ok(meta) = fs::symlink_metadata(&target)
                        && !meta.file_type().is_symlink()
                        && meta.is_file()
                    {
                        fs::remove_file(&target)?;
                        affected_set.insert(rel_path.clone());
                        removed_files.push(rel_path.clone());
                    }
                }
                PreTurnFileState::ExistedDir | PreTurnFileState::DidNotExistDir => {}
            }
        }
        let _ = fs::remove_file(&redo_path);
        let _ = fs::remove_dir_all(session_dir.join(REDO_BLOBS_DIR_NAME));
        Ok(CheckpointRestoreResult {
            turn_id: manifest.turn_id,
            restored_files,
            removed_files,
            reverted_turns: Vec::new(),
            affected_files: affected_set.into_iter().collect(),
        })
    }

    pub fn record_truncated_paths(
        &self,
        session_id: &str,
        turn_id: &str,
        truncated: &[String],
    ) -> Result<(), HarnessError> {
        if truncated.is_empty() {
            return Ok(());
        }
        let session_id = validate_id("session_id", session_id)?;
        let turn_id = validate_id("turn_id", turn_id)?;
        let _guard = self.lock_io()?;
        let turn_dir = self.turn_dir(session_id, turn_id)?;
        fs::create_dir_all(&turn_dir)?;
        let mut manifest = read_manifest_if_exists(&turn_dir)?.unwrap_or(TurnCheckpointManifest {
            version: MANIFEST_VERSION,
            session_id: session_id.to_owned(),
            turn_id: turn_id.to_owned(),
            created_at_unix_ms: now_unix_ms(),
            sequence: CHECKPOINT_MANIFEST_SEQ.fetch_add(1, Ordering::Relaxed),
            files: BTreeMap::new(),
            truncated_files: Vec::new(),
        });
        for item in truncated {
            if !manifest.truncated_files.contains(item) {
                manifest.truncated_files.push(item.clone());
            }
        }
        let encoded = serde_json::to_vec_pretty(&manifest)?;
        write_file_atomic(&turn_dir.join(MANIFEST_FILE_NAME), &encoded)?;
        Ok(())
    }

    /// Captures a bounded snapshot of workspace files before `terminal.exec` runs.
    pub fn capture_workspace_exec_snapshot(sandbox: &WorkspaceSandbox) -> WorkspaceExecSnapshot {
        let mut out = WorkspaceExecSnapshot::default();
        let mut stack = vec![sandbox.root().to_path_buf()];
        let mut total_bytes = 0usize;
        while let Some(dir) = stack.pop() {
            if out.files.len() >= MAX_EXEC_SNAPSHOT_FILES {
                break;
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                if out.files.len() >= MAX_EXEC_SNAPSHOT_FILES {
                    out.truncated_files
                        .push("workspace_exec_snapshot:max_files_limit".to_owned());
                    break;
                }
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if matches!(
                    name.as_str(),
                    ".git" | "target" | "node_modules" | ".lilia" | "agent-debug-runs"
                ) {
                    continue;
                }
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if meta.file_type().is_symlink() {
                    continue;
                }
                if meta.is_dir() {
                    stack.push(path);
                } else if meta.is_file()
                    && let Ok(rel) = sandbox.relative_path(&path)
                    && validate_checkpoint_rel_path(&rel).is_ok()
                {
                    if meta.len() > MAX_CHECKPOINT_FILE_BYTES
                        || total_bytes.saturating_add(meta.len() as usize)
                            > MAX_EXEC_SNAPSHOT_TOTAL_BYTES
                    {
                        out.truncated_files.push(rel);
                        continue;
                    }
                    if let Ok(bytes) = fs::read(&path) {
                        total_bytes = total_bytes.saturating_add(bytes.len());
                        out.files.insert(rel, bytes);
                    }
                }
            }
        }
        out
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
        let post = Self::capture_workspace_exec_snapshot(sandbox);
        for (rel, pre_bytes) in &pre.files {
            if self
                .has_file_entry(session_id, turn_id, rel)
                .unwrap_or(false)
            {
                continue;
            }
            let changed = match post.files.get(rel) {
                Some(post_bytes) => post_bytes != pre_bytes,
                None => !sandbox.root().join(rel).exists(),
            };
            if changed {
                let sha256 = sha256_hex(pre_bytes);
                let _ = self.record_staged_snapshot(
                    session_id,
                    turn_id,
                    StagedFileSnapshot {
                        rel_path: rel.clone(),
                        pre_state: StagedPreState::Existed {
                            bytes: pre_bytes.clone(),
                            sha256,
                        },
                    },
                );
            }
        }
        for rel in post.files.keys() {
            if !pre.files.contains_key(rel)
                && !pre.truncated_files.contains(rel)
                && !self
                    .has_file_entry(session_id, turn_id, rel)
                    .unwrap_or(false)
            {
                let _ = self.record_staged_snapshot(
                    session_id,
                    turn_id,
                    StagedFileSnapshot {
                        rel_path: rel.clone(),
                        pre_state: StagedPreState::DidNotExist,
                    },
                );
            }
        }
        let mut combined_truncated = pre.truncated_files.clone();
        for item in post.truncated_files {
            if !combined_truncated.contains(&item) {
                combined_truncated.push(item);
            }
        }
        self.record_truncated_paths(session_id, turn_id, &combined_truncated)
    }

    fn save_redo_snapshot_locked(
        &self,
        sandbox: &WorkspaceSandbox,
        session_id: &str,
        turn_id: &str,
        plan: &BTreeMap<String, Option<Vec<u8>>>,
    ) -> Result<(), HarnessError> {
        let session_dir = self.session_dir(session_id)?;
        let redo_blobs_dir = session_dir.join(REDO_BLOBS_DIR_NAME);
        let _ = fs::remove_dir_all(&redo_blobs_dir);
        fs::create_dir_all(&redo_blobs_dir)?;
        let mut files = BTreeMap::new();
        for rel_path in plan.keys() {
            let current_path = sandbox.root().join(rel_path);
            match fs::symlink_metadata(&current_path) {
                Ok(meta) if !meta.file_type().is_symlink() && meta.is_file() => {
                    if meta.len() <= MAX_CHECKPOINT_FILE_BYTES
                        && let Ok(bytes) = fs::read(&current_path)
                    {
                        let sha256 = sha256_hex(&bytes);
                        let blob_name = format!("{sha256}.bin");
                        let blob_path = redo_blobs_dir.join(&blob_name);
                        if !blob_path.exists() {
                            write_file_atomic(&blob_path, &bytes)?;
                        }
                        files.insert(
                            rel_path.clone(),
                            PreTurnFileState::Existed {
                                bytes_blob: format!("{REDO_BLOBS_DIR_NAME}/{blob_name}"),
                                sha256,
                            },
                        );
                    }
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    files.insert(rel_path.clone(), PreTurnFileState::DidNotExist);
                }
                _ => {}
            }
        }
        let manifest = TurnCheckpointManifest {
            version: MANIFEST_VERSION,
            session_id: session_id.to_owned(),
            turn_id: turn_id.to_owned(),
            created_at_unix_ms: now_unix_ms(),
            sequence: CHECKPOINT_MANIFEST_SEQ.fetch_add(1, Ordering::Relaxed),
            files,
            truncated_files: Vec::new(),
        };
        let encoded = serde_json::to_vec_pretty(&manifest)?;
        write_file_atomic(&session_dir.join(REDO_MANIFEST_FILE_NAME), &encoded)?;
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
        sandbox: &WorkspaceSandbox,
        session_id: &str,
        turn_id: &str,
    ) -> Result<NetRestorePlan, HarnessError> {
        let manifests = self.load_sorted_session_manifests(session_id)?;
        let Some(target_idx) = manifests.iter().position(|m| m.turn_id == turn_id) else {
            return Err(HarnessError::Agent(format!(
                "workspace checkpoint `{turn_id}` not found for session `{session_id}`"
            )));
        };

        let cascade = &manifests[target_idx..];
        let reverted_turns: Vec<String> = cascade.iter().map(|m| m.turn_id.clone()).collect();
        // Walk later turns -> target turn in reverse chronological order so the earliest
        // turn's pre-turn snapshot becomes the net final target state for each touched file.
        let mut net_plan: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
        let mut dir_removals: BTreeSet<String> = BTreeSet::new();
        for manifest in cascade.iter().rev() {
            if manifest.session_id != session_id {
                return Err(HarnessError::Agent(format!(
                    "checkpoint manifest identity mismatch for `{session_id}/{}`",
                    manifest.turn_id
                )));
            }
            let turn_dir = self.turn_dir(session_id, &manifest.turn_id)?;
            for (rel_path, state) in &manifest.files {
                validate_checkpoint_rel_path(rel_path)?;
                let target = sandbox
                    .resolve_for_write(rel_path)
                    .map_err(|err| HarnessError::Agent(err.to_string()))?;
                let normalized = sandbox
                    .relative_path(&target)
                    .map_err(|err| HarnessError::Agent(err.to_string()))?;
                validate_checkpoint_rel_path(&normalized)?;

                match state {
                    PreTurnFileState::Existed { bytes_blob, sha256 } => {
                        dir_removals.remove(&normalized);
                        if let Ok(sym_meta) = fs::symlink_metadata(&target)
                            && sym_meta.file_type().is_symlink()
                        {
                            return Err(HarnessError::Agent(format!(
                                "refusing to overwrite symlink `{normalized}` during checkpoint restore"
                            )));
                        }
                        let blob_path = resolve_blob_path(&turn_dir, bytes_blob)?;
                        let bytes = fs::read(&blob_path).map_err(|err| {
                            HarnessError::Agent(format!(
                                "failed reading checkpoint blob for `{normalized}`: {err}"
                            ))
                        })?;
                        let actual = sha256_hex(&bytes);
                        if !actual.eq_ignore_ascii_case(sha256) {
                            return Err(HarnessError::Agent(format!(
                                "checkpoint blob digest mismatch for `{normalized}` (expected {sha256}, got {actual})"
                            )));
                        }
                        net_plan.insert(normalized, Some(bytes));
                    }
                    PreTurnFileState::DidNotExist => {
                        dir_removals.remove(&normalized);
                        if let Ok(sym_meta) = fs::symlink_metadata(&target) {
                            if sym_meta.file_type().is_symlink() {
                                return Err(HarnessError::Agent(format!(
                                    "refusing to remove symlink `{normalized}` during checkpoint restore"
                                )));
                            }
                            if sym_meta.is_dir() {
                                return Err(HarnessError::Agent(format!(
                                    "refusing to remove directory `{normalized}` during checkpoint restore"
                                )));
                            }
                        }
                        net_plan.insert(normalized, None);
                    }
                    PreTurnFileState::ExistedDir => {
                        dir_removals.remove(&normalized);
                    }
                    PreTurnFileState::DidNotExistDir => {
                        if let Ok(sym_meta) = fs::symlink_metadata(&target)
                            && sym_meta.file_type().is_symlink()
                        {
                            return Err(HarnessError::Agent(format!(
                                "refusing to remove symlink `{normalized}` during checkpoint restore"
                            )));
                        }
                        net_plan.remove(&normalized);
                        dir_removals.insert(normalized);
                    }
                }
            }
        }
        Ok((reverted_turns, net_plan, dir_removals))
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
                && !allowed.contains(&manifest.turn_id)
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
                            fs::copy(&src_blob_path, &dst_blob_path)?;
                        }
                    }
                }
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

fn ensure_tree_has_no_symlinks(root: &Path, root_rel: &str) -> Result<(), HarnessError> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                return Err(HarnessError::Agent(format!(
                    "refusing to remove directory tree `{root_rel}` containing symlink `{}`",
                    path.display()
                )));
            }
            if meta.is_dir() {
                stack.push(path);
            }
        }
    }
    Ok(())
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

pub(crate) fn write_file_atomic(target: &Path, bytes: &[u8]) -> Result<(), HarnessError> {
    let parent = target
        .parent()
        .ok_or_else(|| HarnessError::Agent("target path has no parent directory".into()))?;
    fs::create_dir_all(parent)?;
    let pid = std::process::id();
    let seq = TMP_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".tmp-ckpt-{pid}-{seq}"));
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
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Pure-Rust FIPS 180-4 SHA-256 hex digest (lowercase 64 hex characters).
pub(crate) fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let (chunks, _) = padded.as_chunks::<64>();
    for chunk in chunks {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn checkpoint_preserves_first_touch_and_restores_existed_and_removes_created() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let sandbox = WorkspaceSandbox::new(workspace.path()).expect("sandbox");
        let store = WorkspaceCheckpointStore::from_lilia_home(home.path());

        sandbox
            .write_atomic("src/main.rs", b"fn main() { println!(\"v0\"); }\n")
            .expect("seed main.rs");

        // First touch on existing file + first touch on newly created file
        assert!(
            store
                .record_pre_turn_file(&sandbox, "sess-1", "turn-1", "src/main.rs")
                .expect("record existing")
        );
        sandbox
            .write_atomic("src/main.rs", b"fn main() { println!(\"v1\"); }\n")
            .expect("write v1");

        // Second touch in the same turn MUST preserve v0 (first-touch semantics)
        assert!(
            !store
                .record_pre_turn_file(&sandbox, "sess-1", "turn-1", "src/main.rs")
                .expect("second touch ignored")
        );
        sandbox
            .write_atomic("src/main.rs", b"fn main() { println!(\"v2\"); }\n")
            .expect("write v2");

        // New file created in the same turn
        assert!(
            store
                .record_pre_turn_file(&sandbox, "sess-1", "turn-1", "src/new_file.rs")
                .expect("record new file")
        );
        sandbox
            .write_atomic("src/new_file.rs", b"pub const X: i32 = 1;\n")
            .expect("create new_file.rs");

        let summaries = store
            .list_session_checkpoints("sess-1")
            .expect("list checkpoints");
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].turn_id, "turn-1");
        assert_eq!(summaries[0].files, vec!["src/main.rs", "src/new_file.rs"]);

        let restored = store
            .restore_checkpoint(&sandbox, "sess-1", "turn-1", None)
            .expect("restore checkpoint");
        assert_eq!(restored.turn_id, "turn-1");
        assert_eq!(restored.restored_files, vec!["src/main.rs"]);
        assert_eq!(restored.removed_files, vec!["src/new_file.rs"]);
        assert_eq!(
            fs::read_to_string(workspace.path().join("src/main.rs")).expect("read main.rs"),
            "fn main() { println!(\"v0\"); }\n"
        );
        assert!(!workspace.path().join("src/new_file.rs").exists());
    }

    #[test]
    fn checkpoint_restore_refuses_jail_escape_and_corrupted_manifest() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let sandbox = WorkspaceSandbox::new(workspace.path()).expect("sandbox");
        let store = WorkspaceCheckpointStore::from_lilia_home(home.path());

        let turn_dir = store.root_dir().join("sess-evil").join("turn-evil");
        fs::create_dir_all(&turn_dir).expect("mkdir");
        let mut files = BTreeMap::new();
        files.insert("../outside.txt".to_owned(), PreTurnFileState::DidNotExist);
        let manifest = TurnCheckpointManifest {
            version: MANIFEST_VERSION,
            session_id: "sess-evil".to_owned(),
            turn_id: "turn-evil".to_owned(),
            created_at_unix_ms: 1,
            sequence: 1,
            files,
            truncated_files: Vec::new(),
        };
        fs::write(
            turn_dir.join(MANIFEST_FILE_NAME),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .expect("write evil manifest");

        let err = store
            .restore_checkpoint(&sandbox, "sess-evil", "turn-evil", None)
            .expect_err("must reject parent traversal");
        assert!(err.to_string().contains("escapes"));
    }

    #[test]
    fn cascading_checkpoint_restore_and_preview_revert_later_turns() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let sandbox = WorkspaceSandbox::new(workspace.path()).expect("sandbox");
        let store = WorkspaceCheckpointStore::from_lilia_home(home.path());

        sandbox.write_atomic("a.txt", b"base\n").expect("seed a");

        // Turn 1: edits a.txt
        store
            .record_pre_turn_file(&sandbox, "sess-cascade", "turn-1", "a.txt")
            .expect("t1");
        sandbox.write_atomic("a.txt", b"turn1\n").expect("write t1");

        // Turn 2: edits a.txt and creates b.txt
        store
            .record_pre_turn_file(&sandbox, "sess-cascade", "turn-2", "a.txt")
            .expect("t2 a");
        store
            .record_pre_turn_file(&sandbox, "sess-cascade", "turn-2", "b.txt")
            .expect("t2 b");
        sandbox
            .write_atomic("a.txt", b"turn2\n")
            .expect("write t2 a");
        sandbox.write_atomic("b.txt", b"new\n").expect("write t2 b");

        let preview = store
            .preview_checkpoint_restore(&sandbox, "sess-cascade", "turn-1")
            .expect("preview");
        assert_eq!(preview.reverted_turns, vec!["turn-1", "turn-2"]);
        assert_eq!(preview.files.len(), 2);
        let a_prev = preview.files.iter().find(|f| f.path == "a.txt").unwrap();
        assert_eq!(a_prev.action, CheckpointFileAction::Restore);
        assert!(a_prev.unified_diff.contains("-turn2"));
        assert!(a_prev.unified_diff.contains("+base"));

        let res = store
            .restore_checkpoint(&sandbox, "sess-cascade", "turn-1", None)
            .expect("cascade restore");
        assert_eq!(res.reverted_turns, vec!["turn-1", "turn-2"]);
        assert_eq!(res.restored_files, vec!["a.txt"]);
        assert_eq!(res.removed_files, vec!["b.txt"]);
        assert_eq!(res.affected_files, vec!["a.txt", "b.txt"]);
        assert_eq!(
            fs::read_to_string(workspace.path().join("a.txt")).unwrap(),
            "base\n"
        );
        assert!(!workspace.path().join("b.txt").exists());
    }

    #[test]
    fn terminal_exec_delta_subset_restore_and_redo_work() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let sandbox = WorkspaceSandbox::new(workspace.path()).expect("sandbox");
        let store = WorkspaceCheckpointStore::from_lilia_home(home.path());

        sandbox
            .write_atomic("keep.txt", b"v1\n")
            .expect("seed keep");
        sandbox
            .write_atomic("edit.txt", b"v1\n")
            .expect("seed edit");

        let pre_snap = WorkspaceCheckpointStore::capture_workspace_exec_snapshot(&sandbox);
        sandbox
            .write_atomic("edit.txt", b"v2\n")
            .expect("mutate edit");
        sandbox
            .write_atomic("keep.txt", b"v2\n")
            .expect("mutate keep");
        sandbox
            .write_atomic("created.txt", b"new\n")
            .expect("create file");
        store
            .commit_terminal_exec_delta(&sandbox, "sess-exec", "turn-exec", &pre_snap)
            .expect("commit delta");

        // Partial restore only reverts edit.txt & created.txt, leaving keep.txt untouched.
        let subset = vec!["edit.txt".to_owned(), "created.txt".to_owned()];
        let restored = store
            .restore_checkpoint_files(&sandbox, "sess-exec", "turn-exec", Some(&subset), None)
            .expect("subset restore");
        assert_eq!(restored.restored_files, vec!["edit.txt"]);
        assert_eq!(restored.removed_files, vec!["created.txt"]);
        assert_eq!(
            fs::read_to_string(workspace.path().join("edit.txt")).unwrap(),
            "v1\n"
        );
        assert_eq!(
            fs::read_to_string(workspace.path().join("keep.txt")).unwrap(),
            "v2\n"
        );
        assert!(!workspace.path().join("created.txt").exists());

        // Redo brings back v2 on edit.txt and recreates created.txt!
        let redone = store
            .redo_last_restore(&sandbox, "sess-exec", None)
            .expect("redo");
        assert!(redone.restored_files.contains(&"edit.txt".to_owned()));
        assert!(redone.restored_files.contains(&"created.txt".to_owned()));
        assert_eq!(
            fs::read_to_string(workspace.path().join("edit.txt")).unwrap(),
            "v2\n"
        );
        assert_eq!(
            fs::read_to_string(workspace.path().join("created.txt")).unwrap(),
            "new\n"
        );
    }
}
