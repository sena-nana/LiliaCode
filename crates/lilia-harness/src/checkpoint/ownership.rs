//! What a conversation left where, to tell its own changes from those of others.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use super::authorship::Authorship;
use super::command_snapshot::{EntryKind, Seen};
use super::entries::{
    exists, file_state, files_in, fingerprint_at, is_in, is_real_dir, link_fingerprint, place,
    rebase, renamed, slashed,
};
use super::undo_store::Undone;
use super::{
    KeptReason, MAX_CHECKPOINT_FILE_BYTES, MoveRecord, PreTurnFileState, TurnCheckpointManifest,
    sha256_hex,
};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum EntryState {
    /// Nothing, or a directory.
    Absent,
    File {
        /// See [`file_state`].
        state: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sha256: Option<String>,
    },
    Link {
        target: String,
    },
    Other,
}

impl EntryState {
    pub(super) fn of(seen: Option<Seen<'_>>) -> Self {
        let Some(seen) = seen else {
            return Self::Absent;
        };
        match &seen.entry.kind {
            EntryKind::File => Self::File {
                state: seen.entry.state(),
                sha256: seen.content.map(|bytes| sha256_hex(bytes)),
            },
            EntryKind::Link(target) => Self::Link {
                target: target.clone(),
            },
            EntryKind::Other | EntryKind::Unnamed => Self::Other,
        }
    }

    pub(super) fn at(root: &Path, rel: &str) -> Self {
        Self::read(root, rel, true)
    }

    fn read(root: &Path, rel: &str, with_content: bool) -> Self {
        let Some(path) = place(root, rel) else {
            return Self::Absent;
        };
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return Self::Absent;
        };
        if meta.is_dir() {
            Self::Absent
        } else if meta.is_file() {
            let is_read = with_content && meta.len() <= MAX_CHECKPOINT_FILE_BYTES;
            Self::File {
                state: file_state(&meta),
                sha256: is_read
                    .then(|| fs::read(&path).ok().map(|bytes| sha256_hex(&bytes)))
                    .flatten(),
            }
        } else {
            match fs::read_link(&path) {
                Ok(target) => Self::Link {
                    target: target.to_string_lossy().into_owned(),
                },
                Err(_) => Self::Other,
            }
        }
    }

    pub(super) fn is_same(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::File {
                    sha256: Some(a), ..
                },
                Self::File {
                    sha256: Some(b), ..
                },
            ) => a == b,
            (Self::File { state: a, .. }, Self::File { state: b, .. }) => a == b,
            _ => self == other,
        }
    }

    pub(super) fn fingerprint(&self) -> Option<String> {
        match self {
            Self::File { state, sha256 } => Some(sha256.as_ref().unwrap_or(state).clone()),
            Self::Link { target } => Some(link_fingerprint(target)),
            Self::Absent | Self::Other => None,
        }
    }

    pub(super) fn is_at(&self, root: &Path, rel: &str) -> bool {
        let with_content = matches!(
            self,
            Self::File {
                sha256: Some(_),
                ..
            }
        );
        self.is_same(&Self::read(root, rel, with_content))
    }
}

/// From what to what a call changed a path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Touch {
    pub(super) found: EntryState,
    pub(super) left: EntryState,
    /// Perhaps somebody else did it, or changed the path in between.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) is_mixed: bool,
    /// It happened while a hook ran and the turn had not changed the path before, so that perhaps the
    /// user did it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) is_during_hook: bool,
    /// Where the file went if it was only moved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) moved_to: Option<String>,
    /// Orders the touches of a path.
    #[serde(default)]
    pub(super) found_at: u64,
}

/// By path, in the order in which they happened.
pub(super) type Touches = BTreeMap<String, Vec<Touch>>;

pub(super) fn in_order(touches: &Touches) -> impl Iterator<Item = (&String, &Touch)> {
    let by_path = touches.iter();
    by_path.flat_map(|(path, touches)| touches.iter().map(move |touch| (path, touch)))
}

/// When `turn` first looked at what it changed, which is before its checkpoint was made.
pub(super) fn began_at(turn: &TurnCheckpointManifest) -> u64 {
    let earlier = turn.moves.iter().map(|record| &record.earlier_touches);
    let touches = earlier.chain([&turn.touches]).flat_map(in_order);
    touches
        .map(|(_, touch)| touch.found_at)
        .chain(turn.moves.iter().map(|record| record.moved_at))
        .filter(|at| *at > 0)
        .chain([turn.created_at_unix_ms * 1_000_000])
        .min()
        .unwrap_or_default()
}

/// Calls of one conversation can run beside each other, so that `touch` may come before what is
/// there already. Returns whether it does.
pub(super) fn add_touch(touches: &mut Touches, path: &str, touch: Touch) -> bool {
    let known = touches.entry(path.to_owned()).or_default();
    let at = known.partition_point(|known| known.found_at <= touch.found_at);
    known.insert(at, touch);
    at == 0 && known.len() > 1
}

/// How a path should be now if nobody else changed it.
struct Expected<'a> {
    state: EntryState,
    /// What undoing leads back to, unless that is a matter of moves.
    original: Option<EntryState>,
    /// Somebody else changed it before the conversation did so again.
    is_foreign: bool,
    /// See [`Touch::is_during_hook`].
    is_during_hook: bool,
    /// The turns that are to be undone and changed it, unless an undo has restored it since.
    wanted: BTreeSet<&'a str>,
    /// Fingerprints of what others had left here before the conversation changed it again.
    replaced: BTreeSet<String>,
    /// A folder came to where it was, of which it is not known whether it has such a file.
    is_moved_over: bool,
}

impl Expected<'_> {
    /// Whether undoing it would lose what somebody else did until `found`.
    fn is_changed_until(&self, found: &EntryState) -> bool {
        let is_original = || matches!(&self.original, Some(original) if original.is_same(found));
        let is_as_left = || self.is_moved_over || self.state.is_same(found) || is_original();
        !self.wanted.is_empty() && (self.is_foreign || !is_as_left())
    }

    fn merge(&mut self, other: Self) {
        self.is_foreign |= other.is_foreign;
        self.is_during_hook |= other.is_during_hook;
        self.wanted.extend(other.wanted);
        self.replaced.extend(other.replaced);
    }
}

pub(super) enum TurnPlan {
    Undo,
    /// It is undone already.
    Skip,
    /// The conversation does not tell it any more, so what it did stays.
    Keep,
}

/// The time and sequence of a turn and the number of a move in it, in the order in which they
/// happened.
pub(super) type MoveKey = (u64, u64, usize);

/// What a turn moved, by its present names.
struct Moved<'a> {
    record: &'a MoveRecord,
    from: String,
    to: String,
    /// Older checkpoints do not tell what the turn left.
    is_untold: bool,
}

/// Something that turns had moved is back in its place although they did not move it there.
pub(super) struct Return {
    /// It came back before that move at the latest, or at any time.
    pub(super) before: Option<MoveKey>,
    pub(super) home: String,
    pub(super) away: String,
}

/// Follows the changes of a conversation in the order in which they happened.
#[derive(Default)]
pub(super) struct Trail<'a> {
    root: PathBuf,
    paths: BTreeMap<String, Expected<'a>>,
    /// Where files were that commands have moved to these places.
    came_from: BTreeMap<String, BTreeSet<String>>,
    /// In the order in which that happened.
    moved: Vec<Moved<'a>>,
    pub(super) returns: Vec<Return>,
    pub(super) authorship: Authorship,
}

impl<'a> Trail<'a> {
    pub(super) fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            ..Self::default()
        }
    }

    pub(super) fn turn(&mut self, turn: &'a TurnCheckpointManifest, plan: TurnPlan) {
        let by = matches!(plan, TurnPlan::Undo).then_some(turn.turn_id.as_str());
        let is_undone = !matches!(plan, TurnPlan::Keep);
        for (number, record) in turn.moves.iter().enumerate() {
            self.find_authors(&record.earlier_touches, is_undone);
            self.touch(&record.earlier_touches, by);
            let expected = self.paths.get(&record.from);
            self.authorship
                .move_away(record, expected.map(|expected| &expected.state));
            let key = (turn.created_at_unix_ms, turn.sequence, number);
            self.find_returns(Some((key, record)));
            // It does not go back to where it was.
            let of_others = record.state.as_ref().filter(|state| {
                let known = self.paths.get(&record.from);
                matches!(plan, TurnPlan::Keep)
                    && !known.is_some_and(|known| known.state.is_same(state))
            });
            self.follow((&record.from, &record.to), record.state.as_ref(), by);
            if let Some(state) = of_others
                && let Some(expected) = self.paths.get_mut(&record.to)
            {
                expected.is_foreign = true;
                expected.replaced.extend(state.fingerprint());
            }
            for path in [&record.from, &record.to] {
                if let Some(expected) = self.paths.get_mut(path) {
                    expected.is_foreign |= record.is_mixed;
                    expected.is_during_hook |= record.is_during_hook;
                } else if record.is_mixed || record.is_during_hook {
                    let expected = Expected {
                        state: EntryState::Absent,
                        original: None,
                        is_foreign: record.is_mixed,
                        is_during_hook: record.is_during_hook,
                        wanted: by.into_iter().collect(),
                        replaced: BTreeSet::new(),
                        is_moved_over: false,
                    };
                    self.paths.insert(path.clone(), expected);
                }
            }
            let is_opposite = |moved: &Moved<'_>| moved.from == record.to && moved.to == record.to;
            if matches!(plan, TurnPlan::Keep)
                && let Some(first) = self.moved.iter().rposition(is_opposite)
            {
                self.forget_moves(first);
                self.returns.push(Return {
                    before: Some(key),
                    home: record.to.clone(),
                    away: record.from.clone(),
                });
            } else {
                self.moved.push(Moved {
                    record,
                    from: record.from.clone(),
                    to: record.to.clone(),
                    is_untold: record.moved_at == 0 || !turn.is_told(),
                });
            }
        }
        self.find_authors(&turn.touches, is_undone);
        self.touch(&turn.touches, by);
    }

    fn find_authors(&mut self, touches: &Touches, is_undone: bool) {
        let paths = &self.paths;
        let expected = |path: &str| paths.get(path).map(|expected| &expected.state);
        self.authorship.touch(touches, is_undone, expected);
    }

    pub(super) fn undo(&mut self, undone: &Undone) {
        self.authorship.restore(&undone.left);
        for (from, to) in &undone.moved {
            self.follow((from, to), None, None);
            let is_undone = |moved: &Moved<'_>| moved.from == *to && moved.to == *to;
            if let Some(at) = self.moved.iter().rposition(is_undone) {
                self.moved.remove(at);
            }
        }
        for (path, state) in &undone.left {
            if let Some(expected) = self.paths.get_mut(path) {
                expected.state = state.clone();
                expected.is_moved_over = false;
                expected.wanted.retain(|turn| !undone.turns.contains(*turn));
                expected.is_foreign &= !expected.wanted.is_empty();
                expected.is_during_hook &= !expected.wanted.is_empty();
            }
        }
    }

    fn touch(&mut self, touches: &Touches, by: Option<&'a str>) {
        for (path, touch) in in_order(touches) {
            let before = self.paths.remove(path);
            let is_changed = before
                .as_ref()
                .is_some_and(|before| before.is_changed_until(&touch.found));
            let before = before.filter(|before| !before.wanted.is_empty());
            let was_during_hook = before.as_ref().is_some_and(|before| before.is_during_hook);
            let (mut wanted, original, mut replaced) = before
                .map(|before| (before.wanted, before.original, before.replaced))
                .unwrap_or_else(|| (BTreeSet::new(), Some(touch.found.clone()), BTreeSet::new()));
            if is_changed || was_during_hook {
                replaced.extend(touch.found.fingerprint());
            }
            wanted.extend(by);
            let expected = Expected {
                state: touch.left.clone(),
                original,
                is_foreign: touch.is_mixed || is_changed,
                is_during_hook: touch.is_during_hook || was_during_hook,
                wanted,
                replaced,
                is_moved_over: false,
            };
            self.paths.insert(path.clone(), expected);
        }
        let mut gone: Vec<_> = in_order(touches)
            .filter(|(_, touch)| touch.left == EntryState::Absent)
            .collect();
        gone.sort_by_key(|(_, touch)| touch.found_at);
        for (path, touch) in gone {
            let mut origins = self.came_from.remove(path).unwrap_or_default();
            if let Some(to) = &touch.moved_to {
                origins.insert(path.clone());
                self.came_from.insert(to.clone(), origins);
            }
        }
    }

    fn follow(
        &mut self,
        (from, to): (&str, &str),
        moved: Option<&EntryState>,
        by: Option<&'a str>,
    ) {
        let replaced = self.paths.remove(to);
        // What was in a folder that another one takes the place of.
        for path in self.known_in(to) {
            if let Some(expected) = self.paths.get_mut(&path) {
                expected.is_moved_over = true;
            }
        }
        let inside = self.known_in(from);
        let mut gone = Expected {
            state: EntryState::Absent,
            original: moved.cloned(),
            is_foreign: false,
            is_during_hook: false,
            wanted: by.into_iter().collect(),
            replaced: BTreeSet::new(),
            is_moved_over: false,
        };
        for path in inside {
            let Some(mut expected) = self.paths.remove(&path) else {
                continue;
            };
            if path == from
                && let Some(state) = moved
            {
                expected.is_foreign = expected.is_changed_until(state);
                if expected.is_foreign {
                    expected.replaced.extend(state.fingerprint());
                }
                expected.state = state.clone();
            }
            let original = expected.original.take();
            if path == from && !expected.wanted.is_empty() {
                gone.original = original;
                gone.wanted.extend(&expected.wanted);
            }
            let path = rebase(&path, from, to);
            if let Some(replaced) = self.paths.remove(&path) {
                expected.merge(replaced);
            }
            self.paths.insert(path, expected);
        }
        if let Some(state) = moved {
            let expected = self.paths.entry(to.to_owned()).or_insert(Expected {
                state: state.clone(),
                original: None,
                is_foreign: false,
                is_during_hook: false,
                wanted: BTreeSet::new(),
                replaced: BTreeSet::new(),
                is_moved_over: false,
            });
            expected.wanted.extend(by);
            if let Some(replaced) = replaced.filter(|replaced| !replaced.wanted.is_empty()) {
                expected.merge(replaced);
            }
        }
        self.paths.insert(from.to_owned(), gone);
        self.rename_moved(from, to);
    }

    fn rename_moved(&mut self, from: &str, to: &str) {
        let name = |path: String| renamed(&path, from, to);
        self.came_from = std::mem::take(&mut self.came_from)
            .into_iter()
            .map(|(path, origins)| (name(path), origins.into_iter().map(name).collect()))
            .collect();
        for moved in &mut self.moved {
            moved.to = renamed(&moved.to, from, to);
            // The place itself stays where it is.
            if moved.from != from {
                moved.from = renamed(&moved.from, from, to);
            }
        }
    }

    /// The moves from number `first` on of what was moved then are not in effect any more.
    fn forget_moves(&mut self, first: usize) {
        let to = self.moved[first].to.clone();
        self.moved
            .extract_if(first.., |moved| moved.to == to)
            .for_each(drop);
    }

    /// Finds what somebody else moved back before the move `next`, or until now.
    pub(super) fn find_returns(&mut self, next: Option<(MoveKey, &MoveRecord)>) {
        let next_move = next.map(|(_, record)| record);
        while let Some(first) = (0..self.moved.len())
            .rev()
            .find(|at| self.is_back(&self.moved[*at], next_move))
        {
            let Moved { from, to, .. } = &self.moved[first];
            let (home, away) = (from.clone(), to.clone());
            self.forget_moves(first);
            self.come_back(&home, &away, next.is_none());
            self.returns.push(Return {
                before: next.map(|(key, _)| key),
                home,
                away,
            });
        }
    }

    fn is_back(&self, moved: &Moved<'_>, next: Option<&MoveRecord>) -> bool {
        let (home, away) = (moved.from.as_str(), moved.to.as_str());
        if home == away || !self.is_expected(moved) {
            return false;
        }
        match next {
            Some(next) => {
                let is_known = |path: &String| self.has_file(path);
                is_in(&next.from, home)
                    && (next.to == away
                        || self.is_missing(away) && !self.known_in(&next.from).iter().any(is_known))
            }
            None => {
                self.is_missing(away)
                    && self.has_unknown(home)
                    && (!moved.is_untold || self.is_as_moved(moved))
            }
        }
    }

    /// Whether files are back in their old place, all of them with the content they had when they
    /// were moved.
    fn is_as_moved(&self, moved: &Moved<'_>) -> bool {
        let is_same = |(path, state): (&String, &PreTurnFileState)| {
            let content = match state {
                PreTurnFileState::Existed { sha256, .. } => sha256.clone(),
                PreTurnFileState::ExistedLink { target } => link_fingerprint(target),
                PreTurnFileState::ExistedLarge { state, .. }
                | PreTurnFileState::ExistedUnsaved { state } => state.clone(),
                _ => return None,
            };
            let home = rebase(path, &moved.record.from, &moved.from);
            let now = place(&self.root, &home).filter(|place| exists(place))?;
            Some(fingerprint_at(&now) == Some(content))
        };
        let had = moved.record.moved.iter();
        let had = had.filter(|(path, _)| is_in(path, &moved.record.from));
        let same: Vec<bool> = had.filter_map(is_same).collect();
        !same.is_empty() && !same.contains(&false)
    }

    fn has_file(&self, path: &str) -> bool {
        let expected = self.paths.get(path);
        expected.is_some_and(|expected| expected.state != EntryState::Absent)
    }

    /// Whether the turns have left something of it.
    fn is_expected(&self, moved: &Moved<'_>) -> bool {
        if moved.record.state.is_some() {
            return self.has_file(&moved.to);
        }
        let is_left = |path: &String| {
            let path = rebase(path, &moved.record.from, &moved.to);
            !self.paths.contains_key(&path) || self.has_file(&path)
        };
        moved.record.is_incomplete
            || moved.record.moved.is_empty()
            || moved.record.moved.keys().any(is_left)
            || self
                .known_in(&moved.to)
                .iter()
                .any(|path| self.has_file(path))
    }

    fn is_missing(&self, path: &str) -> bool {
        !place(&self.root, path).is_some_and(|place| exists(&place))
    }

    /// Whether there is a file at or in `path` that should not be there.
    fn has_unknown(&self, path: &str) -> bool {
        let files = place(&self.root, path)
            .filter(|place| exists(place))
            .and_then(|place| files_in(&place).ok());
        files.into_iter().flatten().any(|file| {
            let name = file.strip_prefix(&self.root).ok().and_then(slashed);
            name.is_some_and(|name| !self.has_file(&name))
        })
    }

    fn come_back(&mut self, home: &str, away: &str, is_now: bool) {
        for path in self.known_in(away) {
            let Some(mut left) = self.paths.remove(&path) else {
                continue;
            };
            let path = rebase(&path, away, home);
            let Some(mut since) = self.paths.remove(&path) else {
                self.paths.insert(path, left);
                continue;
            };
            let is_older = path == home && since.state == EntryState::Absent
                || is_now
                    && left.state.is_at(&self.root, &path)
                    && !since.state.is_at(&self.root, &path);
            let original = since.original.take();
            if is_older {
                left.original = original;
                left.merge(since);
                self.paths.insert(path, left);
            } else {
                if let Some(found) = original.filter(|found| left.is_changed_until(found)) {
                    since.is_foreign = true;
                    since.replaced.extend(found.fingerprint());
                }
                since.original = left.original.take();
                since.merge(left);
                self.paths.insert(path, since);
            }
        }
        self.rename_moved(away, home);
    }

    fn known_in(&self, dir: &str) -> Vec<String> {
        self.paths
            .range(dir.to_owned()..)
            .map(|(path, _)| path)
            .take_while(|path| path.starts_with(dir))
            .filter(|path| is_in(path, dir))
            .cloned()
            .collect()
    }

    /// The old places of files that a command moved and that somebody has removed since.
    fn removed(&self, root: &Path) -> BTreeSet<&String> {
        let is_removed = |path: &str| {
            let expected = self.paths.get(path);
            expected.is_some_and(|expected| expected.state != EntryState::Absent)
                && EntryState::Absent.is_at(root, path)
        };
        let removed = self.came_from.iter().filter(|(path, _)| is_removed(path));
        removed.flat_map(|(_, origins)| origins).collect()
    }

    /// The paths that are to be undone although others changed them, or perhaps did, each with the
    /// fingerprints of what of others was replaced there.
    pub(super) fn foreign(&self, root: &Path) -> Vec<(&String, KeptReason, &BTreeSet<String>)> {
        let removed = self.removed(root);
        self.paths
            .iter()
            .filter(|(_, expected)| !expected.wanted.is_empty())
            .filter_map(|(path, expected)| {
                let is_as_left = || {
                    let original = expected.original.as_ref();
                    expected.is_moved_over
                        || expected.state.is_at(root, path)
                        || original.is_some_and(|original| original.is_at(root, path))
                };
                let reason = if expected.is_foreign || removed.contains(path) || !is_as_left() {
                    KeptReason::ChangedSince
                } else if expected.is_during_hook {
                    KeptReason::DuringHook
                } else {
                    return None;
                };
                Some((path, reason, &expected.replaced))
            })
            .collect()
    }

    /// Whether somebody else changed `path` before the conversation did so again.
    pub(super) fn is_foreign_within(&self, path: &str) -> bool {
        self.paths.get(path).is_some_and(|path| path.is_foreign)
    }

    /// What is to be undone.
    pub(super) fn wanted(&self) -> BTreeSet<String> {
        let wanted = self.paths.iter();
        let wanted = wanted.filter(|(_, expected)| !expected.wanted.is_empty());
        wanted.map(|(path, _)| path.clone()).collect()
    }

    /// By their old names, the present ones of the files that commands have moved.
    pub(super) fn moved_by_commands(&self) -> BTreeMap<String, String> {
        let moved = self.came_from.iter();
        moved
            .flat_map(|(path, origins)| origins.iter().map(|origin| (origin.clone(), path.clone())))
            .collect()
    }

    pub(super) fn known(&self) -> BTreeSet<String> {
        self.paths.keys().cloned().collect()
    }

    pub(super) fn knows(&self, path: &str) -> bool {
        self.paths.contains_key(path)
    }
}

/// What other conversations changed in a directory lately.
#[derive(Default)]
pub(super) struct OthersWork {
    touches: Touches,
    /// Since when one of their commands runs, whose changes are not known yet.
    pub(super) running_since: Option<SystemTime>,
}

impl OthersWork {
    /// Adds what `turn` did since then. `name` tells what a path is called in the directory.
    pub(super) fn add(
        &mut self,
        turn: &TurnCheckpointManifest,
        since_unix_ns: u64,
        name: impl Fn(&str) -> Option<String>,
    ) {
        let mut add = |path: &str, touch: &Touch| {
            if touch.found_at >= since_unix_ns
                && let Some(path) = name(path)
            {
                add_touch(&mut self.touches, &path, touch.clone());
            }
        };
        for record in &turn.moves {
            for (path, touch) in in_order(&record.earlier_touches) {
                add(path, touch);
            }
            if let Some(state) = &record.state {
                let touch = |found: &EntryState, left: &EntryState| Touch {
                    found: found.clone(),
                    left: left.clone(),
                    is_mixed: record.is_mixed,
                    is_during_hook: record.is_during_hook,
                    moved_to: None,
                    found_at: record.moved_at,
                };
                add(&record.from, &touch(state, &EntryState::Absent));
                add(&record.to, &touch(&EntryState::Absent, state));
            }
        }
        for (path, touch) in in_order(&turn.touches) {
            add(path, touch);
        }
    }

    /// Whether `path` is now as another conversation made it.
    pub(super) fn is_at(&self, root: &Path, path: &str) -> bool {
        let is_left = self.touches.get(path).is_some_and(|touches| {
            touches
                .iter()
                .any(|touch| !touch.left.is_same(&touch.found) && touch.left.is_at(root, path))
        });
        is_left
            || self.running_since.is_some_and(|since| {
                place(root, path)
                    .and_then(|path| fs::symlink_metadata(path).ok())
                    .filter(|meta| !meta.is_dir())
                    .and_then(|meta| meta.modified().ok())
                    .is_some_and(|modified| modified >= since)
            })
    }

    fn last(&self, path: &str) -> Option<&Touch> {
        self.touches.get(path)?.last()
    }

    /// Whether another conversation left something with this fingerprint at `path`.
    pub(super) fn has_made(&self, path: &str, fingerprint: &str) -> bool {
        self.touches.get(path).is_some_and(|touches| {
            touches.iter().any(|touch| {
                !touch.left.is_same(&touch.found)
                    && touch.left.fingerprint().as_deref() == Some(fingerprint)
            })
        })
    }

    pub(super) fn has_touched(&self, path: &str) -> bool {
        self.touches.contains_key(path)
    }

    /// Whether something they made is at `dir` or in it.
    pub(super) fn is_in(&self, root: &Path, dir: &str) -> bool {
        self.made_in(root, dir).next().is_some()
    }

    /// What they made in the folder `dir`.
    pub(super) fn made_below(&self, root: &Path, dir: &str) -> Vec<String> {
        let made = self.made_in(root, dir);
        made.filter(|path| path != dir).collect()
    }

    fn made_in<'a>(&'a self, root: &'a Path, dir: &'a str) -> impl Iterator<Item = String> + 'a {
        let known = self.touches.keys().filter(move |path| {
            is_in(path, dir)
                && self
                    .last(path)
                    .is_some_and(|touch| touch.left != EntryState::Absent)
                && self.is_at(root, path)
        });
        let found_now = move || {
            place(root, dir)
                .filter(|dir| self.running_since.is_some() && is_real_dir(dir))
                .and_then(|dir| files_in(&dir).ok())
                .into_iter()
                .flatten()
                .filter_map(move |file| slashed(file.strip_prefix(root).ok()?))
                .filter(move |file| self.is_at(root, file))
        };
        known
            .cloned()
            .chain(std::iter::once_with(found_now).flatten())
    }
}
