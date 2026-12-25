use std::borrow::Cow;
use std::cell::LazyCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use lilia_plugin_workspace::WorkspaceSandbox;

use super::entries::{file_state, is_in, overlap, place, rebase, shown, slashed};
use super::{
    EXEC_SNAPSHOT_LIMIT_REACHED, MAX_CHECKPOINT_FILE_BYTES, StagedFileSnapshot, StagedPreState,
    sha256_hex, validate_checkpoint_rel_path,
};

const MAX_EXEC_SNAPSHOT_TOTAL_BYTES: usize = 64 * 1024 * 1024;
const MAX_EXEC_SNAPSHOT_FILES: usize = if cfg!(test) { 100 } else { 4096 };
const MAX_COMMAND_MOVES: usize = 500;
const MAX_LISTED_NAMES: usize = 1000;

/// The workspace as it was before a command, to find out what the command changed.
#[derive(Clone, Debug, Default)]
pub struct WorkspaceExecSnapshot {
    pub files: BTreeMap<String, Vec<u8>>,
    pub truncated_files: Vec<String>,
    /// Everything but directories, also the entries of `files`.
    entries: BTreeMap<String, ScannedEntry>,
    /// Paths at and below which there may be further entries.
    unlisted: Vec<String>,
    /// Directories whose names cannot be written down.
    unnamed_dirs: BTreeSet<String>,
    pub(super) taken_at: Option<SystemTime>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum EntryKind {
    File,
    Link(String),
    Other,
    /// Its path cannot be written down, so that it can be told but not recorded.
    Unnamed,
}

#[derive(Clone, Debug)]
struct ScannedEntry {
    kind: EntryKind,
    len: u64,
    modified: Option<SystemTime>,
    state: String,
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
        #[cfg(not(unix))]
        let id = None;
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
            state: file_state(meta),
            created: meta.created().ok(),
            id,
        }
    }

    fn read(path: &Path) -> Option<Self> {
        let meta = fs::symlink_metadata(path).ok()?;
        (!meta.is_dir()).then(|| Self::new(path, &meta))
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
}

impl WorkspaceExecSnapshot {
    pub(super) fn take(sandbox: &WorkspaceSandbox, max_entries: usize) -> Self {
        let mut out = Self {
            taken_at: Some(SystemTime::now()),
            ..Self::default()
        };
        let mut stack = vec![(sandbox.root().to_path_buf(), PathBuf::new())];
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
                if matches!(
                    name.to_str(),
                    Some(".git" | "target" | "node_modules" | ".lilia" | "agent-debug-runs")
                ) {
                    continue;
                }
                entry_count += 1;
                if entry_count > max_entries {
                    out.skip_unknown(String::new());
                    return out;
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
                        && let Ok(bytes) = fs::read(&path)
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
        out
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
                        lost.push((rel.clone(), before.state.clone()));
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
                        lost.push((rel.clone(), before.state.clone()));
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

    /// Names of entries that are not the same in both.
    fn changed_names<'a>(&'a self, post: &'a Self) -> BTreeSet<&'a String> {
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
        let mut places: HashMap<Identity, Option<&String>> = HashMap::new();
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
        for old in self.names_in(&to) {
            let Some(entry) = self.entries.remove(&old) else {
                continue;
            };
            let pre_state = match (entry.kind, self.files.remove(&old)) {
                (EntryKind::Link(target), _) => StagedPreState::ExistedLink { target },
                (EntryKind::File, Some(bytes)) => existed(&bytes),
                (EntryKind::File | EntryKind::Unnamed, _) => {
                    lost.push((old.clone(), entry.len));
                    StagedPreState::ExistedUnsaved { state: entry.state }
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
