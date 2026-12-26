use std::borrow::Cow;
use std::cell::LazyCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lilia_plugin_workspace::WorkspaceSandbox;

use super::entries::{is_in, overlap, place, rebase, shown, slashed, state_of};
use super::ownership::EntryState;
use super::running_calls::nanos;
use super::{
    EXEC_SNAPSHOT_LIMIT_REACHED, FILE_CLOCK_DELAY, MAX_CHECKPOINT_FILE_BYTES, StagedFileSnapshot,
    StagedPreState, sha256_hex, validate_checkpoint_rel_path,
};

const MAX_EXEC_SNAPSHOT_TOTAL_BYTES: usize = 64 * 1024 * 1024;
const MAX_EXEC_SNAPSHOT_FILES: usize = if cfg!(test) { 100 } else { 4096 };
const MAX_COMMAND_MOVES: usize = 500;
const MAX_LISTED_NAMES: usize = 1000;

/// Directories with what tools produce.
const SKIPPED_DIRS: [&str; 5] = [
    ".git",
    "target",
    "node_modules",
    ".lilia",
    "agent-debug-runs",
];

/// The workspace at one time, to find out what a call changed.
#[derive(Clone, Debug, Default)]
pub(super) struct WorkspaceExecSnapshot {
    pub(super) files: BTreeMap<String, Arc<Vec<u8>>>,
    pub(super) truncated_files: Vec<String>,
    /// Only what is at or in these paths was looked at, if there are any.
    scope: Option<Arc<BTreeSet<String>>>,
    /// Everything but directories, also the entries of `files`.
    entries: BTreeMap<String, ScannedEntry>,
    /// Paths at and below which there may be further entries.
    unlisted: Vec<String>,
    /// Directories whose names cannot be written down.
    unnamed_dirs: BTreeSet<String>,
    pub(super) taken_at: Option<SystemTime>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum EntryKind {
    File,
    Link(String),
    Other,
    /// Its path cannot be written down, so that it can be told but not recorded.
    Unnamed,
}

#[derive(Clone, Debug)]
pub(super) struct ScannedEntry {
    pub(super) kind: EntryKind,
    len: u64,
    modified: Option<SystemTime>,
    /// When anything about it changed, where that is known.
    changed: Option<(i64, i64)>,
    created: Option<SystemTime>,
    /// Device and number of the file, where there is such a thing.
    id: Option<(u64, u64)>,
}

/// Equal for a file before and after it was moved.
type Identity = (
    Option<(u64, u64)>,
    Option<SystemTime>,
    Option<(u64, Option<SystemTime>)>,
);

impl ScannedEntry {
    fn new(path: &Path, meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        let id = {
            use std::os::unix::fs::MetadataExt;
            Some((meta.dev(), meta.ino()))
        };
        #[cfg(unix)]
        let changed = {
            use std::os::unix::fs::MetadataExt;
            Some((meta.ctime(), meta.ctime_nsec()))
        };
        #[cfg(not(unix))]
        let (id, changed) = (None, None);
        let kind = if meta.is_file() {
            EntryKind::File
        } else if meta.file_type().is_symlink()
            && let Ok(target) = fs::read_link(path)
            && let Some(target) = target.to_str()
        {
            EntryKind::Link(target.to_owned())
        } else {
            EntryKind::Other
        };
        Self {
            kind,
            len: meta.len(),
            modified: meta.modified().ok(),
            changed,
            created: meta.created().ok(),
            id,
        }
    }

    fn read(path: &Path) -> Option<Self> {
        let meta = fs::symlink_metadata(path).ok()?;
        (!meta.is_dir()).then(|| Self::new(path, &meta))
    }

    /// See [`file_state`].
    pub(super) fn state(&self) -> String {
        state_of(self.len, self.modified)
    }

    fn identity(&self) -> Identity {
        // The number of a deleted file is soon given to another one.
        let is_enough = self.id.is_some() && self.created.is_some();
        let state = (!is_enough).then_some((self.len, self.modified));
        (self.id, self.created, state)
    }

    fn is_unchanged(&self, before: &Self) -> bool {
        self.identity() == before.identity()
            && (self.len, self.modified) == (before.len, before.modified)
    }
}

/// An entry and, if it was saved, its content.
#[derive(Clone, Copy)]
pub(super) struct Seen<'a> {
    pub(super) entry: &'a ScannedEntry,
    pub(super) content: Option<&'a Arc<Vec<u8>>>,
}

impl Seen<'_> {
    fn is_same(&self, other: &Self) -> bool {
        match (self.content, other.content) {
            (Some(a), Some(b)) => a == b,
            _ if self.entry.kind != other.entry.kind => false,
            _ => {
                matches!(self.entry.kind, EntryKind::Link(_))
                    || self.entry.is_unchanged(other.entry)
            }
        }
    }
}

/// See [`Seen`].
struct Changed {
    entry: ScannedEntry,
    content: Option<Arc<Vec<u8>>>,
}

/// What a snapshot of the whole workspace shows that the one before it did not.
pub(super) struct Difference {
    entries: BTreeMap<String, Option<Changed>>,
    unlisted: Vec<String>,
    pub(super) taken_at: Option<SystemTime>,
}

impl Difference {
    pub(super) fn names(&self) -> impl Iterator<Item = &String> {
        self.entries.keys()
    }

    /// See [`WorkspaceExecSnapshot::seen`]. `last` is what the snapshot before it told; without it
    /// there is only an answer for what has changed.
    pub(super) fn seen<'a>(
        &'a self,
        rel: &str,
        last: Option<Option<Option<Seen<'a>>>>,
    ) -> Option<Option<Option<Seen<'a>>>> {
        if let Some(seen) = self.entries.get(rel) {
            return Some(Some(seen.as_ref().map(|seen| Seen {
                entry: &seen.entry,
                content: seen.content.as_ref(),
            })));
        }
        if is_skipped(rel) || self.unlisted.iter().any(|dir| is_in(rel, dir)) {
            return Some(None);
        }
        last.map(|last| Some(last.flatten()))
    }
}

fn is_skipped(rel: &str) -> bool {
    rel.split('/').any(|part| SKIPPED_DIRS.contains(&part))
}

/// `None` if it cannot be restored.
pub(super) fn pre_state_of(seen: Option<Seen<'_>>) -> Option<StagedPreState> {
    let Some(seen) = seen else {
        return Some(StagedPreState::DidNotExist);
    };
    match (&seen.entry.kind, seen.content) {
        (EntryKind::File, Some(bytes)) => Some(existed(bytes)),
        (EntryKind::Link(target), _) => Some(StagedPreState::ExistedLink {
            target: target.clone(),
        }),
        _ => None,
    }
}

/// Whether both are the same or there is nothing in either.
pub(super) fn is_same_seen(a: Option<Seen<'_>>, b: Option<Seen<'_>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.is_same(&b),
        (a, b) => a.is_none() && b.is_none(),
    }
}

/// To be recorded in this order.
#[derive(Default)]
pub(super) struct CommandChanges {
    pub(super) moves: Vec<StagedFileSnapshot>,
    /// Names of files that are new, but may be old files from elsewhere.
    pub(super) unsure: Vec<String>,
    pub(super) touched: Vec<StagedFileSnapshot>,
    /// Names of files whose old content is not known.
    pub(super) unsaved: Vec<String>,
    /// Files that no longer have an old content which was not saved, with its size.
    pub(super) lost: Vec<(String, u64)>,
    /// What was at a path after the moves and after the command.
    pub(super) states: Vec<(String, EntryState, EntryState)>,
    /// From where to where files went, besides `moves`.
    pub(super) moved: HashMap<String, String>,
}

impl WorkspaceExecSnapshot {
    /// Everything in the workspace. Files that are as they are in `last` are not read again.
    pub(super) fn take(
        sandbox: &WorkspaceSandbox,
        max_entries: usize,
        last: Option<&Self>,
    ) -> Self {
        let mut out = Self {
            taken_at: Some(SystemTime::now()),
            ..Self::default()
        };
        let stack = vec![(sandbox.root().to_path_buf(), PathBuf::new())];
        out.scan(stack, max_entries, last);
        out
    }

    /// What is at the paths `names`, and in them if `is_deep`.
    pub(super) fn take_at(root: &Path, names: BTreeSet<String>, is_deep: bool) -> Self {
        let mut out = Self {
            taken_at: Some(SystemTime::now()),
            ..Self::default()
        };
        let mut stack = Vec::new();
        for rel in &names {
            let Some(path) = place(root, rel) else {
                continue;
            };
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_dir() {
                let entry = ScannedEntry::new(&path, &meta);
                let is_small = meta.is_file() && meta.len() <= MAX_CHECKPOINT_FILE_BYTES;
                if is_small && let Ok(bytes) = fs::read(&path) {
                    out.files.insert(rel.clone(), Arc::new(bytes));
                }
                out.entries.insert(rel.clone(), entry);
            } else if is_deep {
                stack.push((path, PathBuf::from(rel)));
            }
        }
        out.scope = Some(Arc::new(names));
        out.scan(stack, super::MAX_EXEC_SNAPSHOT_ENTRIES, None);
        out
    }

    /// Looks into the directories in `stack`, each with its name.
    fn scan(
        &mut self,
        mut stack: Vec<(PathBuf, PathBuf)>,
        max_entries: usize,
        last: Option<&Self>,
    ) {
        let out = self;
        let mut total_bytes = 0usize;
        let mut entry_count = 0usize;
        let mut limit_reached = false;
        while let Some((dir, dir_rel)) = stack.pop() {
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(err) if err.kind() == ErrorKind::NotFound => continue,
                Err(_) => {
                    out.skip_unknown(shown(&dir_rel));
                    continue;
                }
            };
            for entry in entries {
                let Ok(entry) = entry else {
                    out.skip_unknown(shown(&dir_rel));
                    break;
                };
                let name = entry.file_name();
                if name
                    .to_str()
                    .is_some_and(|name| SKIPPED_DIRS.contains(&name))
                {
                    continue;
                }
                entry_count += 1;
                if entry_count > max_entries {
                    out.skip_unknown(String::new());
                    return;
                }
                let path = entry.path();
                let rel_path = dir_rel.join(&name);
                let rel = shown(&rel_path);
                let meta = match entry.metadata() {
                    Ok(meta) => meta,
                    Err(err) if err.kind() == ErrorKind::NotFound => continue,
                    Err(_) => {
                        out.skip_unknown(rel);
                        continue;
                    }
                };
                if meta.is_dir() {
                    if slashed(&rel_path).as_ref() != Some(&rel) {
                        out.unnamed_dirs.insert(rel);
                    }
                    stack.push((path, rel_path));
                    continue;
                }
                let mut scanned = ScannedEntry::new(&path, &meta);
                if slashed(&rel_path).as_ref() != Some(&rel) {
                    scanned.kind = EntryKind::Unnamed;
                    out.truncated_files.push(rel.clone());
                } else if meta.is_file() {
                    if out.files.len() >= MAX_EXEC_SNAPSHOT_FILES {
                        limit_reached = true;
                    } else if meta.len() <= MAX_CHECKPOINT_FILE_BYTES
                        && total_bytes.saturating_add(meta.len() as usize)
                            <= MAX_EXEC_SNAPSHOT_TOTAL_BYTES
                        && validate_checkpoint_rel_path(&rel).is_ok()
                        && let Some(bytes) = last
                            .and_then(|last| last.content_of(&rel, &scanned))
                            .or_else(|| fs::read(&path).ok().map(Arc::new))
                    {
                        total_bytes = total_bytes.saturating_add(bytes.len());
                        out.files.insert(rel.clone(), bytes);
                    } else {
                        out.truncated_files.push(rel.clone());
                    }
                }
                out.entries.insert(rel, scanned);
            }
        }
        if limit_reached {
            out.truncated_files
                .push(EXEC_SNAPSHOT_LIMIT_REACHED.to_owned());
        }
    }

    /// The content of a file that has not changed since this snapshot.
    fn content_of(&self, rel: &str, now: &ScannedEntry) -> Option<Arc<Vec<u8>>> {
        let (seconds, nanos) = now.changed?;
        let changed = Duration::new(seconds.try_into().ok()?, nanos.try_into().ok()?);
        // A later change could have the same time.
        let is_settled = UNIX_EPOCH + changed + 2 * FILE_CLOCK_DELAY < self.taken_at?;
        let before = self.entries.get(rel)?;
        (is_settled && before.changed == now.changed && now.is_unchanged(before))
            .then(|| self.files.get(rel).cloned())?
    }

    /// What was at `rel`, or `None` if the snapshot does not tell.
    pub(super) fn seen(&self, rel: &str) -> Option<Option<Seen<'_>>> {
        if let Some(entry) = self.entries.get(rel) {
            let content = self.files.get(rel);
            return Some(Some(Seen { entry, content }));
        }
        let is_known = match &self.scope {
            Some(scope) => Path::new(rel)
                .ancestors()
                .filter_map(Path::to_str)
                .any(|dir| scope.contains(dir)),
            None => !is_skipped(rel),
        } && !self.unlisted.iter().any(|dir| is_in(rel, dir));
        is_known.then_some(None)
    }

    /// Both are of the whole workspace.
    pub(super) fn since(&self, before: &Self) -> Difference {
        let changed = before.changed_names(self).into_iter();
        let entries = changed.filter_map(|rel| {
            let seen = self.seen(rel)?;
            let seen = seen.map(|seen| Changed {
                entry: seen.entry.clone(),
                content: seen.content.cloned(),
            });
            Some((rel.clone(), seen))
        });
        Difference {
            entries: entries.collect(),
            unlisted: self.unlisted.clone(),
            taken_at: self.taken_at,
        }
    }

    pub(super) fn state_of(&self, rel: &str) -> EntryState {
        EntryState::of(self.seen(rel).flatten())
    }

    /// Makes `rel` look like it was when `seen` was taken.
    pub(super) fn set(&mut self, rel: &str, seen: Option<Seen<'_>>) {
        self.entries.remove(rel);
        self.files.remove(rel);
        self.truncated_files.retain(|path| path != rel);
        if let Some(seen) = seen {
            self.entries.insert(rel.to_owned(), seen.entry.clone());
            match seen.content {
                Some(content) => {
                    self.files.insert(rel.to_owned(), Arc::clone(content));
                }
                None if seen.entry.kind == EntryKind::File => {
                    self.truncated_files.push(rel.to_owned());
                }
                None => {}
            }
        }
    }

    fn skip_unknown(&mut self, rel: String) {
        self.truncated_files.push(if rel.is_empty() {
            EXEC_SNAPSHOT_LIMIT_REACHED.to_owned()
        } else {
            rel.clone()
        });
        self.unlisted.push(rel);
    }

    fn entry(&self, root: &Path, rel: &str) -> Option<Cow<'_, ScannedEntry>> {
        match self.entries.get(rel) {
            Some(entry) => Some(Cow::Borrowed(entry)),
            None if self.unlisted.is_empty() => None,
            None => ScannedEntry::read(&place(root, rel)?).map(Cow::Owned),
        }
    }

    fn has_entries_in(&self, dir: &str) -> bool {
        let inside = format!("{dir}/");
        self.entries.contains_key(dir)
            || self
                .entries
                .range(inside.clone()..)
                .next()
                .is_some_and(|(rel, _)| rel.starts_with(&inside))
    }

    /// What a command changed between `self` and `post`. The turn began at `turn_began` at the
    /// latest.
    pub(super) fn changes(
        &self,
        root: &Path,
        post: &Self,
        turn_began: SystemTime,
    ) -> CommandChanges {
        let mut pre = Cow::Borrowed(self);
        let mut out = CommandChanges::default();
        let mut changed = self.changed_names(post);
        for (from, to) in self.moves(root, post, &changed) {
            let moved = pre.to_mut().apply_move(from, to, &mut out.lost);
            out.moves.push(moved);
        }
        if !out.moves.is_empty() {
            changed = pre.changed_names(post);
        }
        let places = pre.arrivals(post, &changed);
        for rel in &changed {
            let now = post.entry(root, rel);
            if now.is_none()
                && let Some(before) = pre.entries.get(*rel)
                && let Some(Some(to)) = places.get(&before.identity())
            {
                out.moved.insert((*rel).clone(), (*to).clone());
            }
            let left = EntryState::of(now.as_deref().map(|entry| Seen {
                entry,
                content: post.files.get(*rel),
            }));
            let found = pre.state_of(rel);
            let has_name = pre.has_name(rel) && post.has_name(rel);
            if has_name && validate_checkpoint_rel_path(rel).is_ok() && !found.is_same(&left) {
                out.states.push(((*rel).clone(), found, left));
            }
        }
        let mut lost: Vec<(String, String)> = Vec::new();
        let mut identities = HashSet::new();
        for (rel, before) in changed
            .iter()
            .filter_map(|rel| pre.entries.get_key_value(*rel))
        {
            let now = post.entry(root, rel);
            let is_file = now.as_ref().is_some_and(|now| now.kind == EntryKind::File);
            let is_unchanged = now.as_ref().is_some_and(|now| now.is_unchanged(before));
            let pre_state = match (&before.kind, pre.files.get(rel)) {
                (EntryKind::Unnamed, _) => {
                    if !is_unchanged {
                        lost.push((rel.clone(), before.state()));
                    }
                    None
                }
                (EntryKind::File, Some(bytes)) => {
                    let is_same =
                        is_file && post.files.get(rel).map_or(is_unchanged, |now| now == bytes);
                    (!is_same).then(|| existed(bytes))
                }
                (EntryKind::File, None) => {
                    if !is_unchanged {
                        out.lost.push((rel.clone(), before.len));
                        identities.insert(before.identity());
                        lost.push((rel.clone(), before.state()));
                    }
                    None
                }
                (EntryKind::Link(target), _) if validate_checkpoint_rel_path(rel).is_ok() => now
                    .is_none_or(|now| now.kind != before.kind)
                    .then(|| StagedPreState::ExistedLink {
                        target: target.clone(),
                    }),
                (EntryKind::Link(_) | EntryKind::Other, _) => None,
            };
            out.touched
                .extend(pre_state.map(|pre_state| StagedFileSnapshot {
                    rel_path: rel.clone(),
                    pre_state,
                }));
        }
        out.unsaved.clone_from(&pre.truncated_files);
        out.unsaved.extend(
            post.truncated_files
                .iter()
                .filter(|path| {
                    // The others are either in `pre` or new.
                    !post.entries.contains_key(*path)
                })
                .cloned(),
        );
        out.touched
            .extend(
                shorten(root, lost)
                    .into_iter()
                    .map(|(rel_path, state)| StagedFileSnapshot {
                        rel_path,
                        pre_state: StagedPreState::ExistedUnsaved { state },
                    }),
            );

        // Renaming `a` to `A` creates nothing where both are the same name.
        let is_case_blind = cfg!(any(windows, target_os = "macos"));
        let old_names: HashSet<String> = if is_case_blind {
            pre.entries.keys().map(|rel| rel.to_lowercase()).collect()
        } else {
            HashSet::new()
        };
        let saved = LazyCell::new(|| -> HashSet<Identity> {
            pre.entries
                .iter()
                .filter(|(rel, before)| {
                    matches!(before.kind, EntryKind::Link(_)) || pre.files.contains_key(*rel)
                })
                .map(|(_, before)| before.identity())
                .collect()
        });
        let began = self
            .taken_at
            .map_or(turn_began, |taken| taken.min(turn_began));
        for (rel, now) in changed
            .iter()
            .filter_map(|rel| post.entries.get_key_value(*rel))
        {
            if now.kind == EntryKind::Unnamed && !pre.entries.contains_key(rel) {
                // Nothing that is recorded can remove it, but it is told that it stays.
                out.touched.push(StagedFileSnapshot {
                    rel_path: rel.clone(),
                    pre_state: StagedPreState::ExistedUnsaved {
                        state: String::new(),
                    },
                });
            }
            if matches!(now.kind, EntryKind::Other | EntryKind::Unnamed)
                || pre.entries.contains_key(rel)
                || is_case_blind && old_names.contains(&rel.to_lowercase())
                || validate_checkpoint_rel_path(rel).is_err()
            {
                continue;
            }
            let is_new = if saved.contains(&now.identity()) {
                true
            } else if identities.contains(&now.identity()) {
                // An old file under a new name, but it is not known from where it was moved.
                false
            } else {
                match now.created {
                    // An older one was somewhere the snapshots do not look.
                    Some(created) => created >= began,
                    None => !pre.unlisted.iter().any(|dir| is_in(rel, dir)),
                }
            };
            if !is_new {
                out.unsure.push(rel.clone());
            }
            out.touched.push(StagedFileSnapshot {
                rel_path: rel.clone(),
                pre_state: if now.kind == EntryKind::File {
                    StagedPreState::DidNotExist
                } else {
                    StagedPreState::DidNotExistLink
                },
            });
        }
        out
    }

    /// What was at `rel`, to restore it.
    pub(super) fn pre_state(&self, rel: &str) -> Option<StagedPreState> {
        pre_state_of(self.seen(rel)?)
    }

    /// Names of entries that are not the same in both.
    pub(super) fn changed_names<'a>(&'a self, post: &'a Self) -> BTreeSet<&'a String> {
        let mut changed = BTreeSet::new();
        let mut later = post.entries.iter().peekable();
        for (rel, before) in &self.entries {
            while let Some((new, _)) = later.next_if(|(new, _)| *new < rel) {
                changed.insert(new);
            }
            let now = later.next_if(|(new, _)| *new == rel);
            if now.is_none_or(|(_, now)| !now.is_unchanged(before))
                || self.files.get(rel) != post.files.get(rel)
            {
                changed.insert(rel);
            }
        }
        changed.extend(later.map(|(new, _)| new));
        changed
    }

    /// The new places of files, without a place if there are several.
    fn arrivals<'a>(
        &self,
        post: &'a Self,
        changed: &BTreeSet<&String>,
    ) -> HashMap<Identity, Option<&'a String>> {
        let mut places = HashMap::new();
        for (rel, now) in changed
            .iter()
            .filter_map(|rel| post.entries.get_key_value(*rel))
        {
            let before = self.entries.get(rel);
            if matches!(now.kind, EntryKind::File | EntryKind::Unnamed)
                && before.is_none_or(|before| before.identity() != now.identity())
                && validate_checkpoint_rel_path(rel).is_ok()
            {
                places
                    .entry(now.identity())
                    .and_modify(|place| *place = None)
                    .or_insert(Some(rel));
            }
        }
        places
    }

    /// The moves of files whose content is not saved, or of directories with such files, in an
    /// order in which they can be done one after the other.
    fn moves(
        &self,
        root: &Path,
        post: &Self,
        changed: &BTreeSet<&String>,
    ) -> Vec<(String, String)> {
        let gone: Vec<(&String, Identity)> = changed
            .iter()
            .filter_map(|rel| self.entries.get_key_value(*rel))
            .filter(|(rel, before)| {
                matches!(before.kind, EntryKind::File | EntryKind::Unnamed)
                    && !self.files.contains_key(*rel)
                    && validate_checkpoint_rel_path(rel).is_ok()
                    && {
                        let now = post.entry(root, rel);
                        now.is_none_or(|now| now.identity() != before.identity())
                    }
            })
            .map(|(rel, before)| (rel, before.identity()))
            .collect();
        if gone.is_empty() {
            return Vec::new();
        }
        let places = self.arrivals(post, changed);
        let mut moves: Vec<(String, String)> = Vec::new();
        for (old, identity) in gone {
            let Some(Some(new)) = places.get(&identity) else {
                continue;
            };
            let is_covered = moves
                .iter()
                .any(|(from, to)| is_in(old, from) && rebase(old, from, to) == **new);
            if !is_covered {
                let (from, to) = self.whole_move(root, old, new);
                if self.has_name(&from) && post.has_name(&to) {
                    moves.push((from, to));
                }
            }
            if moves.len() > MAX_COMMAND_MOVES {
                return Vec::new();
            }
        }
        let mut ordered = Vec::new();
        while !moves.is_empty() {
            let others = |at: usize| {
                moves
                    .iter()
                    .enumerate()
                    .filter(move |(other, _)| *other != at)
            };
            // What was in a directory left it before the directory was moved, and nothing came
            // into a directory before it was there.
            let is_innermost =
                |at: usize| others(at).all(|(_, (other, _))| !is_in(other, &moves[at].0));
            let is_free = |at: usize| {
                let (from, to) = &moves[at];
                is_innermost(at)
                    && !overlap(from, to)
                    && others(at).all(|(_, (other_from, other_to))| {
                        !overlap(to, other_from) && !is_in(to, other_to)
                    })
            };
            if let Some(next) = (0..moves.len()).find(|at| is_free(*at)) {
                ordered.push(moves.remove(next));
                continue;
            }
            // Files that swapped their places, or one that is now inside of its old place. Once
            // every file is in between, all of them are free.
            let is_between = |at: usize| ordered.iter().any(|(_, to)| *to == moves[at].0);
            let Some(next) = (0..moves.len()).find(|at| is_innermost(*at) && !is_between(*at))
            else {
                return Vec::new();
            };
            let between = format!(".lilia-undo-{}", uuid::Uuid::new_v4());
            let from = std::mem::replace(&mut moves[next].0, between.clone());
            ordered.push((from, between));
        }
        ordered
    }

    /// Whether `path` can be written down.
    fn has_name(&self, path: &str) -> bool {
        self.entries
            .get(path)
            .is_none_or(|entry| entry.kind != EntryKind::Unnamed)
            && !self.unnamed_dirs.iter().any(|dir| is_in(path, dir))
    }

    /// The highest directories that can have been moved when `old` became `new`.
    fn whole_move(&self, root: &Path, old: &str, new: &str) -> (String, String) {
        let (old_parts, new_parts): (Vec<_>, Vec<_>) =
            (old.split('/').collect(), new.split('/').collect());
        let common = old_parts
            .iter()
            .rev()
            .zip(new_parts.iter().rev())
            .take_while(|(old, new)| old == new)
            .count();
        for strip in (1..=common).rev() {
            let from = old_parts[..old_parts.len() - strip].join("/");
            let to = new_parts[..new_parts.len() - strip].join("/");
            if !from.is_empty()
                && !to.is_empty()
                && !overlap(&from, &to)
                && !root.join(&from).is_dir()
                && !self.has_entries_in(&to)
            {
                return (from, to);
            }
        }
        (old.to_owned(), new.to_owned())
    }

    fn names_in(&self, dir: &str) -> Vec<String> {
        self.entries
            .range(dir.to_owned()..)
            .map(|(rel, _)| rel)
            // Names like `a-b` sort between `a` and `a/b`.
            .take_while(|rel| rel.starts_with(dir))
            .filter(|rel| is_in(rel, dir))
            .cloned()
            .collect()
    }

    /// Makes this the snapshot from after the move.
    fn apply_move(
        &mut self,
        from: String,
        to: String,
        lost: &mut Vec<(String, u64)>,
    ) -> StagedFileSnapshot {
        let mut saved = Vec::new();
        let mut is_incomplete = false;
        let state = self
            .entries
            .contains_key(&from)
            .then(|| self.state_of(&from));
        let mut replaced = Vec::new();
        for old in self.names_in(&to) {
            replaced.push((old.clone(), self.state_of(&old)));
            let Some(entry) = self.entries.remove(&old) else {
                continue;
            };
            let pre_state = match (&entry.kind, self.files.remove(&old)) {
                (EntryKind::Link(target), _) => StagedPreState::ExistedLink {
                    target: target.clone(),
                },
                (EntryKind::File, Some(bytes)) => existed(&bytes),
                (EntryKind::File | EntryKind::Unnamed, _) => {
                    lost.push((old.clone(), entry.len));
                    StagedPreState::ExistedUnsaved {
                        state: entry.state(),
                    }
                }
                (EntryKind::Other, _) => continue,
            };
            saved.push(StagedFileSnapshot {
                rel_path: old,
                pre_state,
            });
        }
        self.truncated_files.retain(|path| !is_in(path, &to));
        for old in self.names_in(&from) {
            let new = rebase(&old, &from, &to);
            if let Some(entry) = self.entries.remove(&old) {
                self.entries.insert(new.clone(), entry);
            }
            if let Some(bytes) = self.files.remove(&old) {
                saved.push(StagedFileSnapshot {
                    rel_path: old,
                    pre_state: existed(&bytes),
                });
                self.files.insert(new, bytes);
            } else {
                is_incomplete = true;
                self.truncated_files.push(new);
            }
        }
        self.truncated_files.retain(|path| !is_in(path, &from));
        StagedFileSnapshot {
            rel_path: to,
            pre_state: StagedPreState::MovedFrom {
                from,
                saved,
                is_incomplete,
                state,
                replaced,
                moved_at: self.taken_at.map_or(0, nanos),
            },
        }
    }
}

fn existed(bytes: &[u8]) -> StagedPreState {
    StagedPreState::Existed {
        bytes: bytes.to_vec(),
        sha256: sha256_hex(bytes),
    }
}

/// Names the directories that are gone instead of very many files in them.
fn shorten(root: &Path, lost: Vec<(String, String)>) -> Vec<(String, String)> {
    if lost.len() <= MAX_LISTED_NAMES {
        return lost;
    }
    let mut short: Vec<(String, String)> = Vec::new();
    for (rel, state) in lost {
        if short.last().is_some_and(|(dir, _)| is_in(&rel, dir)) {
            continue;
        }
        let top = Path::new(&rel)
            .ancestors()
            .take_while(|dir| {
                !dir.as_os_str().is_empty() && fs::symlink_metadata(root.join(dir)).is_err()
            })
            .last()
            .map(|dir| dir.to_string_lossy().into_owned());
        short.push((top.unwrap_or(rel), state));
    }
    short
}
