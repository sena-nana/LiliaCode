use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::entries::{
    Content, exists, files_in, fingerprint_at, is_in, is_in_any, is_real_dir, is_same_entry,
    link_fingerprint, overlap, place, rebase, slashed,
};
use super::{
    CheckpointFileAction, CheckpointFilePreview, EXEC_SNAPSHOT_LIMIT_REACHED,
    MAX_CHECKPOINT_FILE_BYTES, PreTurnFileState, RestoreChange, RestoreChangeKind, read_blob,
    render_unified_diff, resolve_blob_path, unix_ms, validate_checkpoint_rel_path,
};
use crate::HarnessError;

/// First `clear` goes into the undo store, then `moves` happen, then `files` and `dir_removals`
/// apply to the paths as they are after that.
#[derive(Default)]
pub(super) struct RestorePlan {
    pub(super) reverted_turns: Vec<String>,
    /// What is in the way of a move, by its current name.
    pub(super) clear: Vec<String>,
    pub(super) moves: Vec<(String, String)>,
    /// The content to restore, or `None` to remove the file.
    pub(super) files: BTreeMap<String, Option<Content>>,
    pub(super) dir_removals: BTreeSet<String>,
    /// What may have existed before without its content being saved.
    pub(super) unsure: BTreeSet<String>,
    pub(super) not_undone: BTreeSet<String>,
    /// Everything at and below these paths stays as it is.
    pub(super) blocked: Vec<String>,
    pub(super) lost_sizes: BTreeMap<u64, u64>,
    /// Fingerprints of what cannot be written to its old place.
    pub(super) not_written: HashSet<String>,
}

impl RestorePlan {
    /// Where the file is now that will be at `path` after the moves.
    pub(super) fn now_at(&self, path: &str) -> Option<String> {
        let mut path = path.to_owned();
        for (src, dst) in self.moves.iter().rev() {
            if is_in(&path, dst) {
                path = rebase(&path, dst, src);
            } else if is_in(&path, src) {
                return None;
            }
        }
        Some(path)
    }

    /// Where the file that is at `path` now will be after the moves.
    fn then_at(&self, path: &str) -> String {
        self.moves.iter().fold(path.to_owned(), |path, (src, dst)| {
            if is_in(&path, src) {
                rebase(&path, src, dst)
            } else {
                path
            }
        })
    }

    /// What happens to each name, given what happens to the content. What is in the way of a file
    /// that moves back is a change of its own.
    pub(super) fn changes(
        &self,
        root: &Path,
        contents: &[CheckpointFilePreview],
    ) -> Vec<RestoreChange> {
        let mut changes = BTreeMap::new();
        for file in contents {
            let kind = match file.action {
                CheckpointFileAction::Unchanged => continue,
                CheckpointFileAction::Remove if self.dir_removals.contains(&file.path) => {
                    RestoreChangeKind::RemoveFolder
                }
                CheckpointFileAction::Remove => RestoreChangeKind::Remove,
                CheckpointFileAction::Restore
                    if self
                        .existing(root, &file.path)
                        .is_some_and(|place| !is_real_dir(&place)) =>
                {
                    RestoreChangeKind::PutBack
                }
                CheckpointFileAction::Restore => RestoreChangeKind::Recreate,
            };
            changes.insert(file.path.clone(), kind);
        }
        // Some go back by way of other names.
        let mut origins: BTreeMap<&String, &String> = BTreeMap::new();
        for (from, to) in &self.moves {
            let origin = origins.remove(from).unwrap_or(from);
            origins.insert(to, origin);
        }
        let mut all = Vec::new();
        for (to, from) in origins {
            let content = changes.remove(to);
            if self.clear.contains(to) {
                all.push(RestoreChange {
                    path: to.clone(),
                    kind: RestoreChangeKind::Remove,
                });
            }
            all.push(RestoreChange {
                path: to.clone(),
                kind: RestoreChangeKind::MoveBack {
                    from: from.clone(),
                    is_edited: content == Some(RestoreChangeKind::PutBack),
                },
            });
        }
        let others = changes.into_iter();
        all.extend(others.map(|(path, kind)| RestoreChange { path, kind }));
        all.sort_by(|a, b| a.path.cmp(&b.path));
        all
    }

    fn is_blocked(&self, path: &str) -> bool {
        self.blocked.iter().any(|dir| is_in(path, dir))
    }

    fn existing(&self, root: &Path, path: &str) -> Option<PathBuf> {
        let place = place(root, &self.now_at(path)?)?;
        exists(&place).then_some(place)
    }

    fn block(&mut self, from: &str, to: &str) {
        self.not_undone.insert(to.to_owned());
        for dir in [from, to] {
            self.files.retain(|path, _| !is_in(path, dir));
            self.dir_removals.retain(|path| !is_in(path, dir));
            self.blocked.push(dir.to_owned());
        }
    }

    /// Goes back to the time before `from` was moved to `to`.
    pub(super) fn undo_move(&mut self, root: &Path, from: &str, to: &str) {
        let old_place = self.existing(root, from);
        let new_place = self.existing(root, to);
        let comes_back = self
            .files
            .iter()
            .any(|(path, target)| target.is_some() && is_in(path, to));
        if new_place.is_none() && !comes_back {
            // It never happened, somebody moved it back already, or it is gone from here.
            if old_place.is_none() {
                self.not_undone.insert(from.to_owned());
            }
            return;
        }
        let is_same = matches!((&old_place, &new_place), (Some(a), Some(b)) if is_same_entry(a, b));
        let touches_blocked = self
            .blocked
            .iter()
            .any(|path| overlap(path, from) || overlap(path, to));
        let is_free = is_same
            || !self.is_cut_off(root, from) && self.is_free(root, from, old_place.as_deref());
        if touches_blocked || !is_free {
            self.block(from, to);
            return;
        }
        if !is_same {
            let in_the_way: Vec<String> = self
                .files
                .keys()
                .filter(|path| overlap(path, from))
                .cloned()
                .collect();
            for path in in_the_way {
                self.files.remove(&path);
                if self
                    .existing(root, &path)
                    .is_some_and(|place| !is_real_dir(&place))
                {
                    self.clear.extend(self.now_at(&path));
                }
            }
            self.dir_removals.retain(|path| !is_in(path, from));
        }
        let old_name = |path: String| {
            if is_in(&path, to) {
                rebase(&path, to, from)
            } else {
                path
            }
        };
        let files = std::mem::take(&mut self.files);
        self.files = files
            .into_iter()
            .map(|(path, target)| (old_name(path), target))
            .collect();
        for paths in [&mut self.dir_removals, &mut self.unsure] {
            *paths = std::mem::take(paths).into_iter().map(old_name).collect();
        }
        if new_place.is_some() {
            self.moves.push((to.to_owned(), from.to_owned()));
        }
    }

    /// Whether `path` holds nothing but files that this plan removes.
    fn is_free(&self, root: &Path, path: &str, place: Option<&Path>) -> bool {
        let is_removed = |path: &str| matches!(self.files.get(path), Some(None));
        self.files
            .keys()
            .filter(|file| is_in(file, path))
            .all(|file| is_removed(file))
            && self
                .moves
                .iter()
                .filter(|(_, dst)| is_in(dst, path))
                .all(|(_, dst)| is_removed(dst))
            && place.is_none_or(|place| {
                self.files_after(root, place).is_some_and(|files| {
                    files
                        .iter()
                        .filter(|file| is_in(file, path))
                        .all(|file| is_removed(file))
                })
            })
    }

    /// The files that are at or in `place` now, as they are called after the moves. `None` if they
    /// cannot be listed.
    fn files_after(&self, root: &Path, place: &Path) -> Option<Vec<String>> {
        files_in(place)
            .ok()?
            .iter()
            .map(|file| Some(self.then_at(&slashed(file.strip_prefix(root).ok()?)?)))
            .collect()
    }

    /// Whether the file may be a copy of one whose content is lost otherwise.
    fn may_be_only_copy(&self, root: &Path, path: &str) -> bool {
        self.existing(root, path)
            .and_then(|path| fs::symlink_metadata(path).ok())
            .filter(|meta| meta.is_file())
            .is_some_and(|meta| {
                self.lost_sizes.get(&meta.len()).is_some_and(|lost_at| {
                    meta.created()
                        .map_or(true, |created| unix_ms(created) <= *lost_at)
                })
            })
    }

    /// Goes back to the time before the touches `files`.
    pub(super) fn undo_touches(
        &mut self,
        root: &Path,
        turn_dir: &Path,
        (files, truncated): (&BTreeMap<String, PreTurnFileState>, &[String]),
        version: u32,
    ) -> Result<(), HarnessError> {
        let mut later = BTreeMap::new();
        for (path, state) in files {
            validate_checkpoint_rel_path(path)?;
            if self.is_blocked(path) {
                self.not_written.extend(match state {
                    PreTurnFileState::Existed { sha256, .. } => Some(sha256.to_ascii_lowercase()),
                    PreTurnFileState::ExistedLink { target } => Some(link_fingerprint(target)),
                    PreTurnFileState::ExistedLarge { state, .. }
                    | PreTurnFileState::ExistedUnsaved { state } => Some(state.clone()),
                    _ => None,
                });
                continue;
            }
            self.dir_removals.remove(path);
            let target = match state {
                PreTurnFileState::Existed { bytes_blob, sha256 } => Some(Content::File(read_blob(
                    turn_dir, path, bytes_blob, sha256,
                )?)),
                PreTurnFileState::ExistedLarge { bytes_blob, state } => {
                    let copy = resolve_blob_path(turn_dir, bytes_blob)?;
                    // It may have changed through another name of the same file.
                    Some(if fingerprint_at(&copy).as_ref() == Some(state) {
                        Content::Kept(copy)
                    } else {
                        Content::Lost(state.clone())
                    })
                }
                PreTurnFileState::ExistedUnsaved { state } => Some(Content::Lost(state.clone())),
                PreTurnFileState::ExistedLink { target } => Some(Content::Link(target.clone())),
                PreTurnFileState::DidNotExist | PreTurnFileState::DidNotExistLink => None,
                PreTurnFileState::ExistedDir => continue,
                PreTurnFileState::DidNotExistDir => {
                    self.files.remove(path);
                    self.dir_removals.insert(path.clone());
                    continue;
                }
            };
            let is_created = target.is_none();
            if let Some(Some(content)) = self.files.insert(path.clone(), target)
                && is_created
            {
                later.insert(path, content);
            }
        }

        let unsaved: HashSet<&Path> = truncated.iter().map(Path::new).collect();
        let is_unreliable = version < 2 && unsaved.contains(Path::new(EXEC_SNAPSHOT_LIMIT_REACHED));
        let has_lost_one = version < 3
            && truncated.iter().any(|path| {
                path != EXEC_SNAPSHOT_LIMIT_REACHED
                    && !self.files.contains_key(path)
                    && self.existing(root, path).is_none()
            });
        let mut unsure = Vec::new();
        for (path, target) in &self.files {
            let is_created = || matches!(files.get(path), Some(PreTurnFileState::DidNotExist));
            let is_large = || {
                self.existing(root, path)
                    .and_then(|path| fs::symlink_metadata(path).ok())
                    .is_some_and(|meta| meta.len() > MAX_CHECKPOINT_FILE_BYTES)
            };
            if target.is_none()
                && (is_in_any(path, &unsaved)
                    || is_unreliable && is_created()
                    || has_lost_one && is_created() && is_large()
                    || files.contains_key(path) && self.may_be_only_copy(root, path))
            {
                unsure.push(path.clone());
            }
        }
        unsure.extend(
            self.dir_removals
                .iter()
                .filter(|path| is_in_any(path, &unsaved))
                .cloned(),
        );
        for path in unsure {
            self.dir_removals.remove(&path);
            // It stays, but goes back to what it was before the later turns.
            if let Some(content) = later.remove(&path) {
                self.files.insert(path, Some(content));
            } else {
                self.files.remove(&path);
                self.unsure.insert(path);
            }
        }
        Ok(())
    }

    /// Whether a link or file stays that is where a directory above `path` was.
    fn is_cut_off(&self, root: &Path, path: &str) -> bool {
        Path::new(path)
            .ancestors()
            .skip(1)
            .filter_map(Path::to_str)
            .filter(|dir| !dir.is_empty() && !matches!(self.files.get(*dir), Some(None)))
            .filter_map(|dir| self.now_at(dir))
            .filter(|dir| !self.clear.contains(dir))
            .any(|dir| fs::symlink_metadata(root.join(dir)).is_ok_and(|meta| !meta.is_dir()))
    }

    /// Finds out what cannot be done because of what others did.
    pub(super) fn finish(&mut self, root: &Path) {
        let lost: Vec<String> = self
            .files
            .iter()
            .filter(|(_, target)| matches!(target, Some(Content::Lost(_))))
            .map(|(path, _)| path.clone())
            .collect();
        for path in lost {
            let target = self.files.remove(&path).flatten();
            let now = self.existing(root, &path);
            if let Some(target) = target
                && !now.is_some_and(|now| target.is_at(&now))
            {
                self.not_written.insert(target.fingerprint());
                self.not_undone.insert(path);
            }
        }
        let cut_off: Vec<String> = self
            .files
            .keys()
            .filter(|path| self.is_cut_off(root, path))
            .cloned()
            .collect();
        for path in cut_off {
            let is_there = exists(&root.join(&path));
            let target = self.files.remove(&path).flatten();
            self.not_written
                .extend(target.as_ref().map(Content::fingerprint));
            if target.is_some() || is_there {
                self.not_undone.insert(path);
            }
        }
        self.keep_only_copies(root);
        for path in std::mem::take(&mut self.unsure) {
            if !self.files.contains_key(&path) && self.existing(root, &path).is_some() {
                self.not_undone.insert(path);
            }
        }
        for dir in self.dir_removals.clone() {
            let Some(place) = self.existing(root, &dir).filter(|place| is_real_dir(place)) else {
                continue;
            };
            let mut stays = false;
            match self.files_after(root, &place) {
                Some(files) => {
                    for file in files.into_iter().filter(|file| is_in(file, &dir)) {
                        if self.is_restored_elsewhere(root, &file, &dir) {
                            self.files.insert(file, None);
                        } else {
                            stays |= !matches!(self.files.get(&file), Some(None));
                        }
                    }
                }
                None => stays = true,
            }
            if stays {
                self.dir_removals.remove(&dir);
                self.not_undone.insert(dir);
            }
        }
        let taken: Vec<String> = self
            .files
            .iter()
            .filter(|(path, target)| {
                target.is_some()
                    && self
                        .existing(root, path)
                        .filter(|place| is_real_dir(place))
                        .is_some_and(|place| {
                            self.files_after(root, &place).is_none_or(|files| {
                                files
                                    .iter()
                                    .filter(|file| is_in(file, path))
                                    .any(|file| !matches!(self.files.get(file), Some(None)))
                            })
                        })
            })
            .map(|(path, _)| path.clone())
            .collect();
        for path in taken {
            let target = self.files.remove(&path).flatten();
            self.not_written
                .extend(target.as_ref().map(Content::fingerprint));
            self.not_undone.insert(path);
        }
        self.keep_only_copies(root);
    }

    /// Does not remove what a turn moved away from a place to which it cannot go back.
    fn keep_only_copies(&mut self, root: &Path) {
        if self.not_written.is_empty() {
            return;
        }
        let copies: Vec<String> = self
            .files
            .iter()
            .filter(|(path, target)| {
                target.is_none()
                    && self
                        .existing(root, path)
                        .and_then(|place| fingerprint_at(&place))
                        .is_some_and(|content| self.not_written.contains(&content))
            })
            .map(|(path, _)| path.clone())
            .collect();
        for path in copies {
            self.files.remove(&path);
            self.not_undone.insert(path);
        }
    }

    /// Before version 3, a renamed folder was recorded as a new one plus the content of its old
    /// files. A file in it may go if just that content comes back under the old name.
    fn is_restored_elsewhere(&self, root: &Path, file: &str, dir: &str) -> bool {
        let Some(place) = self.existing(root, file) else {
            return false;
        };
        let name = Path::new(file).strip_prefix(dir).unwrap_or(Path::new(file));
        self.files.iter().any(|(path, target)| {
            !is_in(path, dir)
                && Path::new(path).ends_with(name)
                && target.as_ref().is_some_and(|target| target.is_at(&place))
        })
    }

    pub(super) fn has_changes(&self, root: &Path) -> bool {
        !self.clear.is_empty()
            || !self.moves.is_empty()
            || self.files.iter().any(|(path, target)| {
                let now = self.existing(root, path);
                match target {
                    Some(target) => now.is_none_or(|now| !target.is_at(&now)),
                    None => now.is_some_and(|now| !is_real_dir(&now)),
                }
            })
            || self
                .dir_removals
                .iter()
                .any(|path| place(root, path).is_some_and(|path| is_real_dir(&path)))
    }
}

pub(super) fn preview_change(
    root: &Path,
    path: &str,
    now: Option<&str>,
    target: Option<&Content>,
) -> CheckpointFilePreview {
    let now = now
        .and_then(|now| place(root, now))
        .filter(|now| exists(now) && !is_real_dir(now));
    let is_done = match (&now, target) {
        (Some(now), Some(target)) => target.is_at(now),
        (now, target) => now.is_none() && target.is_none(),
    };
    let text = |content: &Content| match content {
        Content::File(bytes) => Some(bytes.clone()),
        Content::Kept(_) | Content::Lost(_) | Content::Link(_) => None,
    };
    let before = now.as_deref().and_then(|now| {
        let meta = fs::symlink_metadata(now).ok()?;
        let is_shown = meta.is_file() && meta.len() <= MAX_CHECKPOINT_FILE_BYTES;
        fs::read(now).ok().filter(|_| is_shown)
    });
    let after = target.and_then(text);
    CheckpointFilePreview {
        path: path.to_owned(),
        action: match target {
            _ if is_done => CheckpointFileAction::Unchanged,
            Some(_) => CheckpointFileAction::Restore,
            None => CheckpointFileAction::Remove,
        },
        unified_diff: if is_done || before.is_none() && after.is_none() {
            String::new()
        } else {
            render_unified_diff(path, before.as_deref(), after.as_deref())
        },
    }
}
