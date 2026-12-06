use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use lilia_plugin_coding::LspManager;
use lilia_plugin_workspace::WorkspaceSandbox;
use serde::{Deserialize, Serialize};

use crate::HarnessError;

pub const CHECKPOINTS_DIR_NAME: &str = "checkpoints";
const MANIFEST_FILE_NAME: &str = "manifest.json";
const BLOBS_DIR_NAME: &str = "blobs";
const MANIFEST_VERSION: u32 = 1;
const MAX_CHECKPOINT_FILE_BYTES: u64 = 16 * 1024 * 1024;

static TMP_WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Summary of workspace files snapshotted before a turn mutated them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceCheckpointSummary {
    pub turn_id: String,
    pub session_id: String,
    pub created_at_unix_ms: u64,
    pub files: Vec<String>,
}

/// Outcome of restoring a workspace to its pre-turn checkpoint state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointRestoreResult {
    pub turn_id: String,
    pub restored_files: Vec<String>,
    pub removed_files: Vec<String>,
}

/// Persisted original pre-turn state of one workspace file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PreTurnFileState {
    Existed { bytes_blob: String, sha256: String },
    DidNotExist,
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
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct TurnCheckpointManifest {
    version: u32,
    session_id: String,
    turn_id: String,
    created_at_unix_ms: u64,
    files: BTreeMap<String, PreTurnFileState>,
}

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
                pre_state: StagedPreState::DidNotExist,
            }),
            Err(err) => Err(HarnessError::Io(err)),
            Ok(sym_meta) => {
                if sym_meta.file_type().is_symlink() {
                    let resolved = sandbox
                        .resolve_existing(raw_path)
                        .map_err(|err| HarnessError::Agent(err.to_string()))?;
                    let meta = fs::metadata(&resolved)?;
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
                files: BTreeMap::new(),
            },
        };

        if manifest.files.contains_key(&staged.rel_path) {
            return Ok(false);
        }

        let state = match staged.pre_state {
            StagedPreState::DidNotExist => PreTurnFileState::DidNotExist,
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

    /// Lists all checkpoints recorded for `session_id` ordered by `(created_at_unix_ms, turn_id)`.
    pub fn list_session_checkpoints(
        &self,
        session_id: &str,
    ) -> Result<Vec<WorkspaceCheckpointSummary>, HarnessError> {
        let session_id = validate_id("session_id", session_id)?;
        let _guard = self.lock_io()?;
        let session_dir = self.session_dir(session_id)?;
        if !session_dir.is_dir() {
            return Ok(Vec::new());
        }

        let mut summaries = Vec::new();
        for entry in fs::read_dir(&session_dir)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Ok(Some(manifest)) = read_manifest_if_exists(&path) else {
                continue;
            };
            if manifest.session_id != session_id || manifest.files.is_empty() {
                continue;
            }
            summaries.push(WorkspaceCheckpointSummary {
                turn_id: manifest.turn_id,
                session_id: manifest.session_id,
                created_at_unix_ms: manifest.created_at_unix_ms,
                files: manifest.files.keys().cloned().collect(),
            });
        }

        summaries.sort_by(|a, b| {
            a.created_at_unix_ms
                .cmp(&b.created_at_unix_ms)
                .then_with(|| a.turn_id.cmp(&b.turn_id))
        });
        Ok(summaries)
    }

    /// Restores every file recorded in `(session_id, turn_id)` to its pre-turn state inside
    /// `sandbox`, validating all jail boundaries and blob digests before mutating any file.
    pub fn restore_checkpoint(
        &self,
        sandbox: &WorkspaceSandbox,
        session_id: &str,
        turn_id: &str,
        lsp_manager: Option<&LspManager>,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        let session_id = validate_id("session_id", session_id)?;
        let turn_id = validate_id("turn_id", turn_id)?;
        let _guard = self.lock_io()?;

        let turn_dir = self.turn_dir(session_id, turn_id)?;
        let manifest = read_manifest_if_exists(&turn_dir)?.ok_or_else(|| {
            HarnessError::Agent(format!(
                "workspace checkpoint `{turn_id}` not found for session `{session_id}`"
            ))
        })?;
        if manifest.session_id != session_id || manifest.turn_id != turn_id {
            return Err(HarnessError::Agent(format!(
                "checkpoint manifest identity mismatch for `{session_id}/{turn_id}`"
            )));
        }

        enum PlannedAction {
            Write { rel_path: String, bytes: Vec<u8> },
            Remove { rel_path: String },
        }

        // Phase 1: Validate every path jail & blob integrity before mutating the workspace.
        let mut plan = Vec::with_capacity(manifest.files.len());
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
                    plan.push(PlannedAction::Write {
                        rel_path: normalized,
                        bytes,
                    });
                }
                PreTurnFileState::DidNotExist => {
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
                    plan.push(PlannedAction::Remove {
                        rel_path: normalized,
                    });
                }
            }
        }

        // Phase 2: Execute validated restores atomically within the sandbox jail.
        let mut restored_files = Vec::new();
        let mut removed_files = Vec::new();
        for action in plan {
            match action {
                PlannedAction::Write { rel_path, bytes } => {
                    let written = sandbox
                        .write_atomic(&rel_path, &bytes)
                        .map_err(|err| HarnessError::Agent(err.to_string()))?;
                    if let Some(lsp) = lsp_manager
                        && lsp.has_active_client_for_path(sandbox, &written.path)
                    {
                        let _ = lsp.notify_document_saved(sandbox, &written.path);
                    }
                    restored_files.push(written.path);
                }
                PlannedAction::Remove { rel_path } => {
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
                            removed_files.push(rel_path);
                        }
                    }
                }
            }
        }

        Ok(CheckpointRestoreResult {
            turn_id: turn_id.to_owned(),
            restored_files,
            removed_files,
        })
    }

    /// Copies all checkpoints from `source_session_id` to `target_session_id` when a session is
    /// rebound to a new profile/mode so earlier turns remain rewindable.
    pub fn clone_session_checkpoints(
        &self,
        source_session_id: &str,
        target_session_id: &str,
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
            let Ok(Some(mut manifest)) = read_manifest_if_exists(&src_turn_dir) else {
                continue;
            };
            if manifest.session_id != source_session_id {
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
            write_file_atomic(&dst_turn_dir.join(MANIFEST_FILE_NAME), &encoded)?;
            cloned += 1;
        }
        Ok(cloned)
    }

    fn lock_io(&self) -> Result<std::sync::MutexGuard<'_, ()>, HarnessError> {
        self.io_lock
            .lock()
            .map_err(|_| HarnessError::Runtime("checkpoint store mutex poisoned".into()))
    }

    fn session_dir(&self, session_id: &str) -> Result<PathBuf, HarnessError> {
        let seg = safe_dir_segment(session_id)?;
        Ok(self.root_dir.join(seg))
    }

    fn turn_dir(&self, session_id: &str, turn_id: &str) -> Result<PathBuf, HarnessError> {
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

fn write_file_atomic(target: &Path, bytes: &[u8]) -> Result<(), HarnessError> {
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
            files,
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
}
