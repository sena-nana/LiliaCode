use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::entries::{
    Content, Contents, Now, exists, file_state, files_in, fingerprint_at, is_in, is_in_any,
    is_real_dir, is_same_entry, overlap, place, rebase, renamed, slashed,
};
use super::ownership::{EntryState, OthersWork, Return};
use super::{
    CheckpointFileAction, CheckpointFilePreview, EXEC_SNAPSHOT_LIMIT_REACHED, KeptPath, KeptReason,
    MAX_CHECKPOINT_FILE_BYTES, MoveRecord, PreTurnFileState, RestoreChange, RestoreChangeKind,
    read_blob, render_unified_diff, resolve_blob_path, sha256_hex, unix_ms,
    validate_checkpoint_rel_path,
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
    /// The old names of what cannot be moved back because it is not there any more.
    pub(super) gone: BTreeSet<String>,
    pub(super) not_undone: BTreeSet<String>,
    pub(super) kept: Vec<KeptGroup>,
    /// Places in which what others did is replaced all the same.
    pub(super) forced: Vec<String>,
    pub(super) others: OthersWork,
    /// What older checkpoints changed without telling how they left it.
    pub(super) untold: BTreeSet<String>,
    pub(super) lost_sizes: BTreeMap<u64, u64>,
    /// Fingerprints of what cannot be written to its old place.
    pub(super) not_written: HashSet<String>,
    /// Fingerprints of what others had left where nothing stays for them.
    pub(super) replaced: HashSet<String>,
    /// What the turns are known to have changed, by its present name. Older checkpoints do not tell.
    pub(super) wanted: Option<BTreeSet<String>>,
    /// The present names of what the conversation changed or moved.
    pub(super) known: BTreeSet<String>,
    /// Fingerprints of what the turns had found and did not write.
    pub(super) found: HashSet<String>,
    /// Where something of others would come back that something else takes the place of. In the
    /// finished plan, only what then is nowhere any more.
    pub(super) superseded: BTreeMap<String, Content>,
    pub(super) contents: Rc<Contents>,
    /// By their old names, the present ones of the files that commands have moved. In the finished
    /// plan, both as they are after the moves.
    pub(super) moved_by_commands: BTreeMap<String, String>,
    /// Numbers among `moves` of those that do not happen. They only tell what is called how before
    /// something came back that is not moved away any more.
    pub(super) returned: Vec<usize>,
    /// The present names of what is not cleared away, each with a place of what it belongs to if
    /// that stays, too.
    pub(super) held: BTreeMap<String, Option<String>>,
}

/// What stays because others changed something in it: a file, or everything that was moved between
/// some places.
#[derive(Default)]
pub(super) struct KeptGroup {
    /// Everything at and below these paths stays as it is.
    places: BTreeSet<String>,
    /// From where to where it was moved.
    moves: Vec<(String, String)>,
    /// What would be restored in these places.
    targets: BTreeMap<String, Option<Content>>,
    reason: Option<KeptReason>,
    /// Fingerprints of what others had left in these places before.
    replaced: BTreeSet<String>,
    /// The files that were moved the first time, by their names before.
    moved: BTreeSet<String>,
    /// When that was, unless `moved` names all of them.
    moved_unlisted_at: Option<u64>,
    /// Fingerprints of what the turns had found in these places at any time.
    found: BTreeSet<String>,
    /// Nothing is left there of what others had made, and there was nothing before the turns.
    is_lost: bool,
}

impl KeptGroup {
    pub(super) fn new(path: String, reason: KeptReason, replaced: BTreeSet<String>) -> Self {
        Self {
            replaced,
            places: BTreeSet::from([path]),
            reason: Some(reason),
            ..Self::default()
        }
    }

    pub(super) fn places(&self) -> impl Iterator<Item = &String> {
        self.places.iter()
    }

    pub(super) fn has_place_of(&self, path: &str) -> bool {
        self.places.iter().any(|place| is_in(path, place))
    }

    fn is_of(&self, content: &Now) -> bool {
        let is_target = |target: &Content| content.has(&target.fingerprint());
        let mut known = self.replaced.iter().chain(&self.found);
        known.any(|known| content.has(known)) || self.targets.values().flatten().any(is_target)
    }

    /// The files that came to the folder `path` since it was moved, but not by the conversation.
    fn arrived_in(&self, root: &Path, path: &str) -> Vec<String> {
        let files = place(root, path)
            .filter(|dir| !self.moves.is_empty() && is_real_dir(dir))
            .and_then(|dir| files_in(&dir).ok());
        let has_arrived = |file: &PathBuf| {
            let name = slashed(file.strip_prefix(root).ok()?)?;
            let old_name = self.moves.iter().fold(name.clone(), |name, (from, to)| {
                if is_in(&name, to) {
                    rebase(&name, to, from)
                } else {
                    name
                }
            });
            let is_known = self.moved.contains(&old_name) || self.targets.contains_key(&old_name);
            let was_there = self.moved_unlisted_at.is_some_and(|moved_at| {
                let created = fs::symlink_metadata(file).and_then(|meta| meta.created());
                created.map_or(true, |created| super::nanos(created) <= moved_at)
            });
            (!is_known && !was_there).then_some(name)
        };
        files.iter().flatten().filter_map(has_arrived).collect()
    }

    fn overlaps(&self, path: &str) -> bool {
        self.places.iter().any(|place| overlap(place, path))
    }
}

impl RestorePlan {
    /// Where the file is now that will be at `path` after the moves.
    pub(super) fn now_at(&self, path: &str) -> Option<String> {
        path_before(&self.moves, path)
    }

    /// Goes back to the time before something came back that turns had moved.
    pub(super) fn undo_return(&mut self, returned: &Return) {
        let (home, away) = (returned.home.as_str(), returned.away.as_str());
        for kept in &mut self.kept {
            kept.places
                .extend(other_names(kept.places.iter(), home, away));
        }
        self.forced
            .extend(other_names(self.forced.iter(), home, away));
        self.rename(home, away);
        self.returned.push(self.moves.len());
        self.moves.push((home.to_owned(), away.to_owned()));
    }

    /// Goes back to the time before something was moved that is back already. Returns whether it is.
    pub(super) fn undo_returned_move(&mut self, root: &Path, record: &MoveRecord) -> bool {
        let is_moved = |at: &usize| {
            let then = |path: &str| path_before(&self.moves[at + 1..], path);
            let to = then(&record.to).filter(|to| *to == self.moves[*at].1)?;
            Some((*at, to, then(&record.from)?))
        };
        let Some((at, to, from)) = self.returned.iter().rev().find_map(is_moved) else {
            return false;
        };
        self.rename_returned(at, to, from);
        let is_back = |state: &EntryState| {
            let now = self.now_at(&record.from);
            now.is_some_and(|now| state.is_at(root, &now))
        };
        let has_target = |path| {
            let mut kept = self.kept.iter();
            self.files.contains_key(path) || kept.any(|kept| kept.targets.contains_key(path))
        };
        match &record.state {
            // What came to this place in the meantime is gone again.
            Some(state) if is_back(state) => {
                self.files.remove(&record.from);
            }
            // Perhaps this is something else.
            Some(_) if !has_target(&record.from) => {
                self.gone.insert(record.from.clone());
            }
            _ => {}
        }
        self.name_missing(root, record, &record.from);
        true
    }

    /// Calls what came back with move number `at` `new` before that instead of `old`.
    fn rename_returned(&mut self, at: usize, mut old: String, mut new: String) {
        self.moves[at].1 = new.clone();
        for (from, to) in &mut self.moves[at + 1..] {
            let old_after = renamed(&old, from, to);
            *from = renamed(from, &old, &new);
            let new_after = renamed(&new, from, to);
            *to = renamed(to, &old_after, &new_after);
            (old, new) = (old_after, new_after);
        }
        if self.moves[at].0 == self.moves[at].1 {
            self.moves.remove(at);
            self.returned.retain(|returned| *returned != at);
            for returned in self.returned.iter_mut().filter(|returned| **returned > at) {
                *returned -= 1;
            }
        }
        for kept in &mut self.kept {
            kept.places
                .extend(other_names(kept.places.iter(), &old, &new));
            for (from, to) in &mut kept.moves {
                *from = renamed(from, &old, &new);
                *to = renamed(to, &old, &new);
            }
            let names = std::mem::take(&mut kept.moved).into_iter();
            kept.moved = names.map(|path| renamed(&path, &old, &new)).collect();
            rename_keys(&mut kept.targets, &old, &new);
        }
        self.forced
            .extend(other_names(self.forced.iter(), &old, &new));
        self.rename(&old, &new);
    }

    fn rename(&mut self, old: &str, new: &str) {
        rename_keys(&mut self.files, old, new);
        rename_keys(&mut self.superseded, old, new);
        for paths in [&mut self.dir_removals, &mut self.unsure, &mut self.gone] {
            let names = std::mem::take(paths).into_iter();
            *paths = names.map(|path| renamed(&path, old, new)).collect();
        }
    }

    /// Whether something that `kept` holds back is at `path` before or after the moves.
    pub(super) fn is_at_kept(&self, kept: &KeptGroup, path: &str) -> bool {
        let is_there = |path: &str| kept.has_place_of(path);
        is_there(path) || self.now_at(path).is_some_and(|path| is_there(&path))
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
        self.kept.iter().any(|kept| kept.has_place_of(path))
    }

    pub(super) fn existing(&self, root: &Path, path: &str) -> Option<PathBuf> {
        let place = place(root, &self.now_at(path)?)?;
        exists(&place).then_some(place)
    }

    /// Whether something that others made is at `dir` or in it, or comes back to there.
    fn holds_others(&self, root: &Path, dir: &str) -> bool {
        let comes_back = self.files.iter().any(|(path, target)| {
            let made = |target: &Content| self.others.has_made(path, &target.fingerprint());
            is_in(path, dir) && target.as_ref().is_some_and(made)
        });
        comes_back
            || self
                .now_at(dir)
                .is_some_and(|now| self.others.is_in(root, &now))
    }

    fn block(&mut self, root: &Path, record: &MoveRecord) {
        let (from, to) = (record.from.as_str(), record.to.as_str());
        let mut group = KeptGroup {
            reason: (self.holds_others(root, from) || self.holds_others(root, to))
                .then_some(KeptReason::OtherConversation),
            ..KeptGroup::default()
        };
        // What was moved through several places stays as a whole.
        for other in self
            .kept
            .extract_if(.., |kept| kept.overlaps(from) || kept.overlaps(to))
        {
            group.places.extend(other.places);
            group.moves.extend(other.moves);
            group.targets.extend(other.targets);
            group.reason = [group.reason, other.reason]
                .into_iter()
                .flatten()
                .min_by_key(|reason| match reason {
                    KeptReason::OtherConversation => 0,
                    KeptReason::ChangedSince => 1,
                    KeptReason::DuringHook => 2,
                });
            group.replaced.extend(other.replaced);
            group.moved.extend(other.moved);
            group.found.extend(other.found);
        }
        group.moved.retain(|path| !is_in(path, to));
        group.moved.extend(record.moved.keys().cloned());
        group.moved_unlisted_at = record.is_incomplete.then_some(record.moved_at);
        group.places.extend([from.to_owned(), to.to_owned()]);
        group.moves.push((from.to_owned(), to.to_owned()));
        for dir in [from, to] {
            let dropped = self.files.extract_if(.., |path, _| is_in(path, dir));
            group.targets.extend(dropped);
            self.dir_removals.retain(|path| !is_in(path, dir));
        }
        // What is undone from here on was done before the move.
        let moved: Vec<_> = group
            .targets
            .extract_if(.., |path, _| is_in(path, to))
            .map(|(path, target)| (rebase(&path, to, from), target))
            .collect();
        group.targets.extend(moved);
        self.kept.push(group);
    }

    /// Goes back to the time before `from` was moved to `to`.
    pub(super) fn undo_move(&mut self, root: &Path, record: &MoveRecord) {
        let (from, to) = (record.from.as_str(), record.to.as_str());
        let old_place = self.existing(root, from);
        let new_place = self.existing(root, to);
        // A folder where a file was moved to, or the other way round, came there later.
        let is_other = new_place.as_ref().is_some_and(|place| match &record.state {
            Some(_) => is_real_dir(place),
            None => record.moved_at > 0 && !is_real_dir(place),
        });
        let new_place = new_place.filter(|_| !is_other);
        let kept = self.kept.iter().flat_map(|kept| &kept.targets);
        let comes_back = self
            .files
            .iter()
            .chain(kept)
            .any(|(path, target)| target.is_some() && is_in(path, to));
        if new_place.is_none() && !comes_back {
            // It never happened, somebody moved it back already, or it is gone from here.
            let is_back = match (&record.state, self.now_at(from)) {
                (Some(state), Some(now)) => state.is_at(root, &now),
                _ => old_place.is_some(),
            };
            if is_back && record.state.is_some() {
                // What came to this place later is gone again.
                self.files.remove(from);
            }
            if is_back {
                self.name_missing(root, record, from);
            } else if self.kept.iter().any(|kept| kept.overlaps(to)) {
                self.block(root, record);
            } else {
                self.gone.insert(from.to_owned());
            }
            return;
        }
        let is_same = matches!((&old_place, &new_place), (Some(a), Some(b)) if is_same_entry(a, b));
        let is_forced = self
            .forced
            .iter()
            .any(|path| overlap(path, from) || overlap(path, to));
        let is_held = !is_forced && !is_same && self.join_held(from);
        let is_kept = self
            .kept
            .iter()
            .any(|kept| kept.overlaps(from) || kept.overlaps(to));
        let in_old_place = old_place.as_deref().filter(|_| !is_forced);
        let is_free = is_same
            || !is_held
                && !self.is_cut_off(root, from)
                && (is_forced || self.is_restored_empty(from))
                && self.is_free(root, from, in_old_place);
        if is_kept || !is_free || !is_forced && self.holds_others(root, to) {
            self.block(root, record);
            return;
        }
        if is_forced
            && !is_same
            && let Some(files) = old_place.as_deref().and_then(|place| files_in(place).ok())
        {
            for file in files {
                let name = file.strip_prefix(root).ok().and_then(slashed);
                let is_planned = |name: &String| self.files.contains_key(&self.then_at(name));
                let name = name.filter(|name| !is_planned(name) && !self.clear.contains(name));
                self.clear.extend(name);
            }
        }
        self.name_missing(root, record, to);
        if !is_same {
            let in_the_way: Vec<String> = self
                .files
                .keys()
                .filter(|path| overlap(path, from))
                .cloned()
                .collect();
            for path in in_the_way {
                if let Some(target) = self.files.remove(&path).flatten() {
                    self.superseded.insert(path.clone(), target);
                }
                if self
                    .existing(root, &path)
                    .is_some_and(|place| !is_real_dir(&place))
                {
                    self.clear.extend(self.now_at(&path));
                }
            }
            self.dir_removals.retain(|path| !is_in(path, from));
        }
        let is_file = record.state.is_some();
        let is_apart = |path: &String| is_other && is_in(path, to) && (path == to) != is_file;
        let files: Vec<_> = self
            .files
            .extract_if(.., |path, _| is_apart(path))
            .collect();
        let dirs: Vec<_> = self.dir_removals.extract_if(.., is_apart).collect();
        self.rename(to, from);
        self.files.extend(files);
        self.dir_removals.extend(dirs);
        if new_place.is_some() {
            self.moves.push((to.to_owned(), from.to_owned()));
        }
    }

    /// Whether something in the way of `path` is held. What it belongs to then stays together with it.
    fn join_held(&mut self, path: &str) -> bool {
        let is_there = |now: &&String| overlap(self.then_at(now), path);
        let held: Vec<_> = self.held.keys().filter(is_there).cloned().collect();
        for owner in held.iter().filter_map(|now| self.held[now].as_ref()) {
            let kept = self.kept.iter_mut().find(|kept| kept.has_place_of(owner));
            if let Some(kept) = kept {
                kept.places.insert(path.to_owned());
            }
        }
        !held.is_empty()
    }

    /// What would be cleared away although a file with another target would stay in its place.
    pub(super) fn cleared_to_hold(&self, root: &Path) -> BTreeMap<String, Option<String>> {
        if self.clear.is_empty() {
            return BTreeMap::new();
        }
        let mut originals = self.originals();
        originals.extend(self.last_copies(root));
        let held = self.clear.iter().filter_map(|now| {
            let is_forced = self.forced.iter().any(|forced| is_in(now, forced));
            let content = self
                .contents
                .at(&place(root, now)?)
                .filter(|_| !is_forced)?;
            let is_wanted = self
                .wanted
                .as_ref()
                .is_none_or(|wanted| wanted.contains(now));
            let is_copy = content.is_in(&originals) || content.is_in(&self.not_written);
            let owner = self.kept.iter().find(|kept| kept.is_of(&content));
            let owner = owner.and_then(|kept| kept.places.first().cloned());
            (is_copy || !is_wanted).then(|| (now.clone(), owner))
        });
        held.collect()
    }

    /// Fingerprints of what is not to be lost.
    fn originals(&self) -> HashSet<String> {
        let mut originals = self.replaced.clone();
        for kept in &self.kept {
            originals.extend(kept.replaced.iter().cloned());
            originals.extend(kept.targets.values().flatten().map(Content::fingerprint));
        }
        originals
    }

    /// Whether the turns wrote it. Older checkpoints do not tell.
    fn is_own(&self, content: &str) -> bool {
        self.wanted.is_some() && !self.found.contains(content)
    }

    /// Fingerprints of what the turns had found that would not be anywhere after this plan.
    fn last_copies(&self, root: &Path) -> HashSet<String> {
        if self.found.is_empty() {
            return HashSet::new();
        }
        let mut last = Sought::new();
        let mut staying = HashSet::new();
        let planned = self.files.iter().filter_map(|(path, target)| {
            let place = place(root, &self.now_at(path)?)?;
            Some((self.contents.at(&place)?, place, target.as_ref()))
        });
        let cleared = self.clear.iter().filter_map(|path| {
            let place = place(root, path)?;
            Some((self.contents.at(&place)?, place, None))
        });
        for (now, place, target) in planned.chain(cleared) {
            if now.len <= MAX_CHECKPOINT_FILE_BYTES
                && target.is_some_and(|target| now.has(&target.fingerprint()))
            {
                staying.insert(now.content);
            } else if now.is_in(&self.found) {
                let (_, places) = last.entry(now.content).or_insert((now.len, Vec::new()));
                places.push(place);
            }
        }
        last.retain(|content, _| !staying.contains(content));
        self.remove_staying(root, &mut last);
        last.into_keys().collect()
    }

    /// Whether `target`, which the turns had found, would not be anywhere after this plan.
    fn is_last_copy(&self, root: &Path, target: &Content) -> bool {
        let (len, places) = match target {
            Content::File(bytes, _) => (bytes.len() as u64, Vec::new()),
            Content::Kept(copy) => {
                let len = fs::symlink_metadata(copy).map_or(0, |meta| meta.len());
                (len, vec![copy.clone()])
            }
            Content::Link(_) | Content::Lost(_) => return false,
        };
        let content = target.fingerprint();
        self.found.contains(&content) && {
            let mut sought = Sought::from([(content, (len, places))]);
            self.remove_staying(root, &mut sought);
            !sought.is_empty()
        }
    }

    /// Removes from `sought` what this plan restores or leaves in a file that the conversation or
    /// this plan has to do with.
    fn remove_staying(&self, root: &Path, sought: &mut Sought) {
        for target in self.files.values().flatten() {
            let content = target.fingerprint();
            let is_same = |(_, places): &(u64, Vec<PathBuf>)| match target {
                Content::Kept(copy) => self.is_copy_of(copy, places),
                Content::File(..) | Content::Link(_) => true,
                Content::Lost(_) => false,
            };
            if sought.get(&content).is_some_and(is_same) {
                sought.remove(&content);
            }
        }
        if sought.is_empty() {
            return;
        }
        let kept = self.kept.iter().flat_map(|kept| &kept.places);
        let folders: BTreeSet<PathBuf> = kept
            .chain(self.moves.iter().map(|(_, to)| to))
            .filter_map(|path| self.existing(root, path))
            .collect();
        let inside = folders.iter().filter_map(|place| files_in(place).ok());
        let known = self.known.iter().filter_map(|path| place(root, path));
        let clear: HashSet<&String> = self.clear.iter().collect();
        for path in inside.flatten().chain(known) {
            let len = self.contents.len(&path);
            if !sought.values().any(|(sought, _)| Some(*sought) == len) {
                continue;
            }
            let name = path.strip_prefix(root).ok().and_then(slashed);
            let is_staying = |name: String| {
                !clear.contains(&name) && !self.files.contains_key(&self.then_at(&name))
            };
            if name.is_some_and(is_staying)
                && let Some(now) = self.contents.at(&path)
                && let Some((_, places)) = sought.get(&now.content)
                && !places.iter().any(|place| is_same_entry(place, &path))
                && (now.len <= MAX_CHECKPOINT_FILE_BYTES || self.is_copy_of(&path, places))
            {
                sought.remove(&now.content);
            }
        }
    }

    /// Whether the large file `path` holds the same as all of `places`. Their fingerprints only tell
    /// size and time.
    fn is_copy_of(&self, path: &Path, places: &[PathBuf]) -> bool {
        let mut places = places.iter();
        places.all(|place| self.contents.are_equal(path, place))
    }

    /// Finds what is no longer in a folder that was moved and is called `dir` at this point.
    fn name_missing(&mut self, root: &Path, record: &MoveRecord, dir: &str) {
        let is_file = |state: &PreTurnFileState| {
            matches!(
                state,
                PreTurnFileState::Existed { .. }
                    | PreTurnFileState::ExistedLink { .. }
                    | PreTurnFileState::ExistedLarge { .. }
                    | PreTurnFileState::ExistedUnsaved { .. }
            )
        };
        let had = record.moved.iter().filter(|(_, state)| is_file(state));
        let had = had.filter(|(path, _)| record.state.is_none() && is_in(path, &record.from));
        let names = had.map(|(path, _)| rebase(path, &record.from, dir));
        let is_missing = |name: &String| match self.files.get(name) {
            Some(target) => target.is_none(),
            None => self.existing(root, name).is_none(),
        };
        let missing: Vec<String> = names.filter(is_missing).collect();
        self.gone.extend(missing);
    }

    /// Whether this plan brings no file back to `path`.
    fn is_restored_empty(&self, path: &str) -> bool {
        let mut files = self.files.iter();
        files.all(|(file, target)| target.is_none() || !is_in(file, path))
    }

    /// Whether `path` holds nothing but files that this plan removes.
    fn is_free(&self, root: &Path, path: &str, place: Option<&Path>) -> bool {
        let is_removed = |path: &str| matches!(self.files.get(path), Some(None));
        self.moves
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

    /// The files that are at or in `place` now and are not cleared away, as they are called after the
    /// moves. `None` if they cannot be listed.
    fn files_after(&self, root: &Path, place: &Path) -> Option<Vec<String>> {
        let names = files_in(place).ok()?;
        let names: Option<Vec<String>> = names
            .iter()
            .map(|file| slashed(file.strip_prefix(root).ok()?))
            .collect();
        let staying = names?.into_iter().filter(|now| !self.clear.contains(now));
        Some(staying.map(|now| self.then_at(&now)).collect())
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
            let is_blocked = self.is_blocked(path);
            if !is_blocked {
                self.dir_removals.remove(path);
            }
            let target = match state {
                PreTurnFileState::Existed { bytes_blob, sha256 } => Some(Content::File(
                    read_blob(turn_dir, path, bytes_blob, sha256)?,
                    sha256.to_ascii_lowercase(),
                )),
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
                PreTurnFileState::DidNotExistDir if is_blocked => continue,
                PreTurnFileState::DidNotExistDir => {
                    self.files.remove(path);
                    self.dir_removals.insert(path.clone());
                    continue;
                }
            };
            if is_blocked {
                self.not_written
                    .extend(target.as_ref().map(Content::fingerprint));
                let kept = self.kept.iter_mut().find(|kept| kept.has_place_of(path));
                if let Some(kept) = kept {
                    kept.found.extend(target.as_ref().map(Content::fingerprint));
                    kept.targets.insert(path.clone(), target);
                }
                continue;
            }
            let is_created = target.is_none();
            if is_created {
                self.gone.remove(path);
            }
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

    /// Whether this plan makes a file or link where a directory above `path` was.
    fn is_below_file(&self, path: &str) -> bool {
        let mut dirs = Path::new(path).ancestors().skip(1);
        dirs.any(|dir| {
            let target = dir.to_str().and_then(|dir| self.files.get(dir));
            matches!(target, Some(Some(_)))
        })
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
        while let Some(at) = self.returned.last().copied() {
            let (home, away) = self.moves[at].clone();
            self.rename_returned(at, away, home);
        }
        self.keep_unexpected(root);
        let mut kept = std::mem::take(&mut self.kept);
        for kept in &mut kept {
            kept.is_lost = self.is_lost(root, kept);
        }
        kept.retain(|kept| {
            let names = self.names_of(root, kept);
            self.not_undone.extend(names.iter().cloned());
            if names.is_empty() {
                self.replaced.extend(kept.replaced.iter().cloned());
            }
            !names.is_empty()
        });
        self.kept = kept;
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
        self.hold_back(root);
        let mut superseded = std::mem::take(&mut self.superseded);
        superseded.retain(|_, target| self.is_last_copy(root, target));
        self.not_undone.extend(superseded.keys().cloned());
        self.superseded = superseded;
        for path in std::mem::take(&mut self.gone) {
            if !matches!(self.files.get(&path), Some(Some(_))) {
                self.not_undone.insert(path);
            }
        }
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
        self.hold_back(root);
        let moved = self.moved_by_commands.iter();
        self.moved_by_commands = moved
            .map(|(old, now)| (self.then_at(old), self.then_at(now)))
            .collect();
    }

    /// How many files are to change, and how many of them are to have content.
    fn planned(&self) -> (usize, usize) {
        let restored = self.files.values().flatten().count();
        (self.files.len(), restored)
    }

    /// Holds back what cannot be done where folders or files stay, and the only copies of what thus
    /// is not written. Each may be the reason for more of the others.
    fn hold_back(&mut self, root: &Path) {
        loop {
            let before = self.planned();
            self.hold_back_at_folders(root);
            self.hold_back_below_files(root);
            self.keep_only_copies(root);
            if self.planned() == before {
                return;
            }
        }
    }

    fn hold_back_below_files(&mut self, root: &Path) {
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
        let below_files: Vec<String> = self
            .files
            .iter()
            .filter(|(path, target)| target.is_some() && self.is_below_file(path))
            .map(|(path, _)| path.clone())
            .collect();
        for path in below_files {
            let target = self.files.insert(path.clone(), None).flatten();
            let content = target.as_ref().map(Content::fingerprint);
            // There is no need to bring back what the turns wrote themselves.
            if let Some(content) = content.filter(|content| !self.is_own(content)) {
                self.not_written.insert(content);
                self.not_undone.insert(path);
            }
        }
    }

    /// Where folders stay there is no place for a file.
    fn hold_back_at_folders(&mut self, root: &Path) {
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
    }

    /// Nothing is written or removed where something is that the turns are not known to have left.
    fn keep_unexpected(&mut self, root: &Path) {
        let Some(wanted) = &self.wanted else {
            return;
        };
        let is_forced = |path: &String| self.forced.iter().any(|forced| is_in(path, forced));
        let unexpected = self.files.iter().filter_map(|(path, target)| {
            let now = self.now_at(path)?;
            let place = place(root, &now).filter(|place| exists(place) && !is_real_dir(place))?;
            let is_done = target.as_ref().is_some_and(|target| target.is_at(&place));
            let stays = !is_done && !wanted.contains(&now) && !is_forced(&now) && !is_forced(path);
            stays.then(|| (path.clone(), self.others.is_at(root, &now)))
        });
        for (path, is_of_others) in unexpected.collect::<Vec<_>>() {
            let reason = if is_of_others {
                KeptReason::OtherConversation
            } else {
                KeptReason::ChangedSince
            };
            let target = self.files.remove(&path).flatten();
            self.not_written
                .extend(target.as_ref().map(Content::fingerprint));
            let mut kept = KeptGroup::new(path.clone(), reason, BTreeSet::new());
            kept.targets.insert(path, target);
            self.kept.push(kept);
        }
    }

    /// Whether the conversation removed what others had made and no other copy is known.
    fn is_lost(&self, root: &Path, kept: &KeptGroup) -> bool {
        let is_gone = |path: &String| self.existing(root, path).is_none();
        let is_copy = |path: &String| {
            let place = self.existing(root, path);
            place
                .and_then(|place| self.contents.at(&place))
                .is_some_and(|now| kept.replaced.iter().any(|content| now.has(content)))
        };
        !kept.replaced.is_empty()
            && kept.moves.is_empty()
            && kept.targets.values().all(Option::is_none)
            && kept.places.iter().all(is_gone)
            && !self.files.keys().any(is_copy)
    }

    /// What to tell that stays in `kept`, by the names it has after the moves. Nothing if it is as
    /// it should be.
    fn names_of(&self, root: &Path, kept: &KeptGroup) -> Vec<String> {
        if kept.is_lost {
            return kept.places.iter().cloned().collect();
        }
        if kept.moves.is_empty() {
            let is_done = |(path, target): &(&String, &Option<Content>)| {
                let now = self
                    .existing(root, path)
                    .filter(|_| !self.is_cut_off(root, path));
                match target {
                    Some(target) => now.is_some_and(|now| target.is_at(&now)),
                    None => now.is_none(),
                }
            };
            let left = kept.targets.iter().filter(|target| !is_done(target));
            return left.map(|(path, _)| path.clone()).collect();
        }
        let new_names: BTreeSet<&String> = kept.moves.iter().map(|(_, to)| to).collect();
        let old_names: BTreeSet<&String> = kept.moves.iter().map(|(from, _)| from).collect();
        let is_there = |name: &&String| self.existing(root, name).is_some();
        // Something may have moved back since.
        let names = [&new_names, &old_names]
            .into_iter()
            .map(|names| names.iter().copied().filter(is_there).collect())
            .find(|names: &Vec<&String>| !names.is_empty())
            .unwrap_or_else(|| new_names.iter().copied().collect());
        names.into_iter().cloned().collect()
    }

    /// What stays and why, once the plan is finished.
    pub(super) fn kept_paths(&self, root: &Path) -> Vec<(KeptPath, &KeptGroup)> {
        let mut paths: Vec<_> = self
            .kept
            .iter()
            .filter_map(|kept| {
                let path = self.names_of(root, kept).into_iter().next()?;
                let is_other = |place: &&String| {
                    !is_in(place, &path)
                        && self.existing(root, place).is_some_and(|place| {
                            !is_real_dir(&place)
                                || files_in(&place).is_ok_and(|files| !files.is_empty())
                        })
                };
                let others: BTreeSet<String> = kept
                    .places
                    .iter()
                    .filter(is_other)
                    .cloned()
                    .chain(self.others.made_below(root, &path))
                    .collect();
                let mut others: Vec<String> = others.into_iter().collect();
                let mut arrived = kept.arrived_in(root, &path);
                arrived.retain(|file| !others.contains(file));
                arrived.sort();
                others.append(&mut arrived);
                let is_named = |name: &&String| kept.has_place_of(name);
                let goes_back = kept.moves.iter().find(|(_, to)| *to == path);
                let kept_path = KeptPath {
                    reason: kept.reason.unwrap_or(KeptReason::ChangedSince),
                    digest: self.digest_of(root, kept),
                    moved_from: goes_back.map(|(from, _)| from.clone()),
                    others,
                    changes: Vec::new(),
                    names: self.not_undone.iter().filter(is_named).cloned().collect(),
                    path,
                };
                Some((kept_path, kept))
            })
            .collect();
        paths.sort_by(|(a, _), (b, _)| a.path.cmp(&b.path));
        paths
    }

    /// Changes with everything that is in the places of `kept` now.
    fn digest_of(&self, root: &Path, kept: &KeptGroup) -> String {
        let mut found = BTreeSet::new();
        for place in kept
            .places
            .iter()
            .filter_map(|path| self.existing(root, path))
        {
            for file in files_in(&place).unwrap_or_else(|_| vec![place]) {
                let state = fs::symlink_metadata(&file).map(|meta| file_state(&meta));
                let content = fs::read_link(&file).ok();
                found.insert(format!(
                    "{file:?} {content:?} {}",
                    state.unwrap_or_default()
                ));
            }
        }
        sha256_hex(found.into_iter().collect::<Vec<_>>().join("\n").as_bytes())
    }

    /// Everything that is there now and will be moved, replaced or removed.
    pub(super) fn changed_now(&self, root: &Path) -> BTreeSet<String> {
        let files = self.files.iter().filter_map(|(path, target)| {
            let now = self.existing(root, path)?;
            let is_done = target.as_ref().is_some_and(|target| target.is_at(&now));
            (!is_done).then(|| self.now_at(path))?
        });
        let mut before = Self::default();
        let mut moved = Vec::new();
        for (from, to) in &self.moves {
            moved.extend(before.now_at(from));
            before.moves.push((from.clone(), to.clone()));
        }
        self.clear
            .iter()
            .cloned()
            .chain(files)
            .chain(moved)
            .collect()
    }

    /// Does not remove what a turn moved away from a place to which it cannot go back.
    fn keep_only_copies(&mut self, root: &Path) {
        let originals = self.originals();
        let last_copies = self.last_copies(root);
        if self.not_written.is_empty() && originals.is_empty() && last_copies.is_empty() {
            return;
        }
        let is_forced = |path: &String| {
            let is_in_forced = |path: &String| self.forced.iter().any(|forced| is_in(path, forced));
            is_in_forced(path) || self.now_at(path).is_some_and(|now| is_in_forced(&now))
        };
        let copies: Vec<(String, Now)> = self
            .files
            .iter()
            .filter_map(|(path, target)| {
                let content = self.contents.at(&self.existing(root, path)?)?;
                let is_wanted = match target {
                    Some(target) => {
                        content.is_in(&originals) && !content.has(&target.fingerprint())
                    }
                    None => content.is_in(&originals) || content.is_in(&self.not_written),
                } || last_copies.contains(&content.content) && !is_forced(path);
                is_wanted.then(|| (path.clone(), content))
            })
            .collect();
        for (path, content) in copies {
            let held_back = self.files.remove(&path).flatten();
            let not_written = held_back.as_ref().map(Content::fingerprint);
            self.replaced.extend(not_written.clone());
            let kept = self.kept.iter_mut().find(|kept| kept.is_of(&content));
            if let Some(kept) = kept {
                // Without it nothing would hold the copy back.
                kept.places.insert(path.clone());
                kept.found.extend(not_written);
            } else if last_copies.contains(&content.content) {
                let reason = KeptReason::ChangedSince;
                let mut kept = KeptGroup::new(path.clone(), reason, BTreeSet::new());
                kept.targets.insert(path.clone(), held_back);
                self.kept.push(kept);
            }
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

/// Contents by their fingerprints, each with its size and the places in which a copy does not count.
type Sought = BTreeMap<String, (u64, Vec<PathBuf>)>;

/// What `path` was called before `moves`. `None` if it was moved away.
fn path_before(moves: &[(String, String)], path: &str) -> Option<String> {
    let mut path = path.to_owned();
    for (src, dst) in moves.iter().rev() {
        if is_in(&path, dst) {
            path = rebase(&path, dst, src);
        } else if is_in(&path, src) {
            return None;
        }
    }
    Some(path)
}

/// What is in `old` is called so when `old` is called `new`.
fn other_names<'a>(paths: impl Iterator<Item = &'a String>, old: &str, new: &str) -> Vec<String> {
    let inside = paths.filter(|path| is_in(path, old));
    inside.map(|path| rebase(path, old, new)).collect()
}

/// What was called `old` takes the place of what is called `new` already.
fn rename_keys<T>(paths: &mut BTreeMap<String, T>, old: &str, new: &str) {
    let moved: Vec<_> = paths.extract_if(.., |path, _| is_in(path, old)).collect();
    let moved = moved.into_iter();
    paths.extend(moved.map(|(path, value)| (rebase(&path, old, new), value)));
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
        Content::File(bytes, _) => Some(bytes.clone()),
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
