//! Which files the turns of a session made or changed, without reading what they hold.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::entries::{exists, fingerprint_at, is_in, place, rebase};
use super::ownership::{EntryState, Touch, Touches};
use super::{
    PreTurnFileState, TurnCheckpointManifest, UNDONE_FILE_NAME, WorkspaceCheckpointStore, in_order,
    turn_of, unix_ms, validate_id,
};
use crate::HarnessError;

/// A larger file of the same size counts as the same.
const MAX_COMPARED_BYTES: u64 = 1024 * 1024;

/// The last time a conversation changed a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LeftFile {
    pub(crate) root: PathBuf,
    pub(crate) path: String,
    pub(crate) location: PathBuf,
    pub(crate) turn_id: String,
    /// It did not exist before the conversation.
    pub(crate) is_new: bool,
    /// The conversation removed it again.
    pub(crate) is_removed: bool,
    /// While the call that changed it was running, `None` in older checkpoints.
    pub(crate) changed_at_unix_ms: Option<u64>,
    pub(crate) turn_at_unix_ms: u64,
}

#[derive(Clone, PartialEq)]
struct Known {
    found: Option<EntryState>,
    /// `None` in older checkpoints.
    left: Option<EntryState>,
    turn_id: String,
    is_new: bool,
    changed_at: u64,
    turn_at_unix_ms: u64,
}

type Files = BTreeMap<(PathBuf, String), Known>;

impl WorkspaceCheckpointStore {
    /// What the conversation of `sessions` left, without files that were only moved or are as they
    /// were. The session it works in now comes first; the replaced ones hold copies of the same
    /// turns. `workspace` is where it works now. Also returns whether all checkpoints were read.
    pub(crate) fn left_files(
        &self,
        sessions: &[&str],
        workspace: Option<&Path>,
    ) -> Result<(Vec<LeftFile>, bool), HarnessError> {
        let mut turns = BTreeMap::new();
        let mut is_whole = true;
        for session in sessions {
            let _guard = self.lock_io()?;
            for manifest in self.read_session_manifests(validate_id("session_id", session)?)? {
                match manifest {
                    Ok(turn) => {
                        turns.entry(turn.turn_id.clone()).or_insert(turn);
                    }
                    Err(_) => is_whole = false,
                }
            }
        }
        let mut files = Files::new();
        for turn in in_order(turns.into_values().collect()) {
            let root = match (&turn.root, workspace) {
                (Some(root), Some(workspace)) if root.is(workspace) => workspace,
                (Some(root), _) => &root.path,
                (None, Some(workspace)) => workspace,
                (None, None) => continue,
            };
            let is_undone = exists(
                &self
                    .turn_dir(&turn.session_id, &turn.turn_id)?
                    .join(UNDONE_FILE_NAME),
            );
            let before = is_undone.then(|| files.clone());
            follow(&mut files, root, &turn);
            if let Some(before) = before {
                drop_undone(&mut files, before);
            }
        }
        let mut made = BTreeMap::new();
        let left = files.into_iter().filter_map(|((root, path), known)| {
            // The directory of a conversation goes away after its work was merged or discarded, and
            // its next worktree may get the same path.
            let made_at = *made
                .entry(root.clone())
                .or_insert_with(|| directory_made_at(&root));
            let location = match workspace {
                Some(workspace) if known.turn_at_unix_ms < made_at => {
                    let left = known.left.as_ref()?;
                    is_there(left, workspace, &path).then(|| workspace.join(&path))?
                }
                _ => root.join(&path),
            };
            let is_removed = known.left == Some(EntryState::Absent);
            let is_file = matches!(known.left, Some(EntryState::File { .. }));
            // Older checkpoints do not tell whether the turn removed it.
            let is_left = is_file || known.left.is_none() && root.join(&path).is_file();
            let is_same = match (&known.found, &known.left) {
                (Some(found), Some(left)) => found.is_same(left),
                _ => false,
            };
            let changed_at = Some(known.changed_at / 1_000_000).filter(|at| *at > 0);
            (is_removed || is_left && !is_same).then_some(LeftFile {
                root,
                path,
                location,
                turn_id: known.turn_id,
                is_new: known.is_new,
                is_removed,
                changed_at_unix_ms: changed_at,
                turn_at_unix_ms: known.turn_at_unix_ms,
            })
        });
        Ok((left.collect(), is_whole))
    }
}

/// Turns before this worked in another directory, which is gone. Git writes the `.git` file of a
/// worktree when it makes it.
fn directory_made_at(root: &Path) -> u64 {
    if !root.is_dir() {
        return u64::MAX;
    }
    let made_at = || {
        let git = root
            .ancestors()
            .map(|dir| dir.join(".git"))
            .find(|git| exists(git))?;
        let meta = fs::symlink_metadata(&git).ok()?;
        let is_worktree = meta.is_file() && fs::read_to_string(&git).ok()?.contains("/worktrees/");
        is_worktree.then_some(unix_ms(meta.modified().ok()?))
    };
    made_at().unwrap_or(0)
}

fn follow(files: &mut Files, root: &Path, turn: &TurnCheckpointManifest) {
    for record in &turn.moves {
        follow_calls(files, root, turn, &record.earlier, &record.earlier_touches);
        rename(files, root, &record.from, &record.to);
    }
    follow_calls(files, root, turn, &turn.files, &turn.touches);
}

fn follow_calls(
    files: &mut Files,
    root: &Path,
    turn: &TurnCheckpointManifest,
    states: &BTreeMap<String, PreTurnFileState>,
    touches: &Touches,
) {
    let turn_id = turn_of(&turn.turn_id);
    if touches.is_empty() {
        for (path, state) in states {
            let is_new = match state {
                PreTurnFileState::DidNotExist => true,
                PreTurnFileState::Existed { .. }
                | PreTurnFileState::ExistedLarge { .. }
                | PreTurnFileState::ExistedUnsaved { .. } => false,
                _ => continue,
            };
            let key = (root.to_path_buf(), path.clone());
            let known = files.entry(key).or_insert_with(|| Known {
                found: None,
                left: None,
                turn_id: String::new(),
                is_new,
                changed_at: 0,
                turn_at_unix_ms: 0,
            });
            known.left = None;
            known.changed_at = 0;
            turn_id.clone_into(&mut known.turn_id);
            known.turn_at_unix_ms = turn.created_at_unix_ms;
        }
        return;
    }
    let mut steps: Vec<(&String, &Touch)> = touches
        .iter()
        .flat_map(|(path, touches)| touches.iter().map(move |touch| (path, touch)))
        .collect();
    steps.sort_by_key(|(_, touch)| touch.found_at);
    let moved: Vec<(&String, &EntryState)> = steps
        .iter()
        .filter_map(|(_, touch)| Some((touch.moved_to.as_ref()?, &touch.found)))
        .collect();
    let is_arrival = |path: &String, touch: &Touch| {
        touch.found == EntryState::Absent
            && moved
                .iter()
                .any(|(to, state)| *to == path && state.is_same(&touch.left))
    };
    for (path, touch) in steps {
        if let Some(to) = &touch.moved_to {
            rename(files, root, path, to);
            continue;
        }
        if is_arrival(path, touch) {
            continue;
        }
        let key = (root.to_path_buf(), path.clone());
        if let Some(known) = files.get_mut(&key) {
            known.left = Some(touch.left.clone());
            // A hook follows the call that it belongs to.
            if !touch.is_during_hook {
                known.changed_at = touch.found_at;
                turn_id.clone_into(&mut known.turn_id);
                known.turn_at_unix_ms = turn.created_at_unix_ms;
            }
        } else if !touch.is_during_hook && !touch.found.is_same(&touch.left) {
            let known = Known {
                found: Some(touch.found.clone()),
                left: Some(touch.left.clone()),
                turn_id: turn_id.to_owned(),
                is_new: touch.found == EntryState::Absent,
                changed_at: touch.found_at,
                turn_at_unix_ms: turn.created_at_unix_ms,
            };
            files.insert(key, known);
        }
    }
}

fn rename(files: &mut Files, root: &Path, from: &str, to: &str) {
    let of_root = files.keys().filter(|(own, _)| own == root);
    let moved: Vec<_> = of_root
        .filter(|(_, path)| is_in(path, from))
        .cloned()
        .collect();
    for key in moved {
        if let Some(known) = files.remove(&key) {
            files.insert((key.0, rebase(&key.1, from, to)), known);
        }
    }
}

/// Keeps what an undone turn did only where it is there, because the undo itself was undone or left
/// something out.
fn drop_undone(files: &mut Files, mut before: Files) {
    let changed: BTreeSet<(PathBuf, String)> = files
        .keys()
        .chain(before.keys())
        .filter(|key| files.get(key) != before.get(key))
        .cloned()
        .collect();
    for key in changed {
        let (root, path) = &key;
        let is_kept = match files.get(&key).map(|known| &known.left) {
            Some(Some(left)) => is_there(left, root, path),
            Some(None) => false,
            None => !exists(&root.join(path)),
        };
        if is_kept {
            continue;
        }
        match before.remove(&key) {
            Some(known) => files.insert(key, known),
            None => files.remove(&key),
        };
    }
}

fn is_there(left: &EntryState, root: &Path, path: &str) -> bool {
    let (state, sha256) = match left {
        EntryState::File { state, sha256 } => (state, sha256),
        EntryState::Absent => return !exists(&root.join(path)),
        _ => return false,
    };
    let Some(place) = place(root, path) else {
        return false;
    };
    let size = fs::symlink_metadata(&place)
        .ok()
        .filter(fs::Metadata::is_file)
        .map(|meta| meta.len());
    size.is_some_and(|size| {
        state.starts_with(&format!("{size} "))
            && (size > MAX_COMPARED_BYTES || sha256.is_none() || *sha256 == fingerprint_at(&place))
    })
}
