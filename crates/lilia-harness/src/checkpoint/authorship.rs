//! Whose content the turns moved around: their own, or what they had found.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::entries::link_fingerprint;
use super::ownership::{EntryState, Touches, in_order};
use super::{MoveRecord, PreTurnFileState};

/// A file keeps its size and time when it is moved, so that its state tells one that a turn wrote
/// from one with the same content that somebody else wrote.
#[derive(Default)]
struct Versions(HashMap<String, HashSet<Option<String>>>);

impl Versions {
    fn key(state: &EntryState) -> Option<(String, Option<String>)> {
        match state {
            EntryState::File { state, sha256 } => Some((state.clone(), sha256.clone())),
            _ => Some((state.fingerprint()?, None)),
        }
    }

    fn insert(&mut self, state: &EntryState) {
        if let Some((state, content)) = Self::key(state) {
            self.0.entry(state).or_default().insert(content);
        }
    }

    /// The content of large files is not known, nor that of any file once there is too much of it.
    fn contains(&self, state: &EntryState) -> bool {
        Self::key(state).is_some_and(|(state, content)| {
            self.0.get(&state).is_some_and(|known| {
                content.is_none() || known.contains(&None) || known.contains(&content)
            })
        })
    }
}

#[derive(Default)]
pub(super) struct Authorship {
    /// What the turns to be undone wrote.
    written: Versions,
    written_contents: HashSet<String>,
    found: Versions,
    /// Fingerprints of what they had found and did not write.
    found_contents: HashSet<String>,
}

impl Authorship {
    /// `expected` tells what should be at a path before `touches`. What turns wrote that are not to
    /// be undone counts as found.
    pub(super) fn touch<'a>(
        &mut self,
        touches: &'a Touches,
        is_undone: bool,
        expected: impl Fn(&str) -> Option<&'a EntryState>,
    ) {
        let mut steps: Vec<_> = in_order(touches).collect();
        steps.sort_by_key(|(_, touch)| touch.found_at);
        let mut last: HashMap<&String, &EntryState> = HashMap::new();
        // What a command moved was in its old place before it was in the new one.
        for steps in steps.chunk_by(|(_, a), (_, b)| a.found_at == b.found_at) {
            for (path, touch) in steps {
                let expected = last.get(path).copied().or_else(|| expected(path));
                self.find(&touch.found, expected);
            }
            for (path, touch) in steps {
                last.insert(path, &touch.left);
                if is_undone && !touch.is_mixed && !touch.is_during_hook {
                    self.write(&touch.left);
                }
            }
        }
    }

    pub(super) fn move_away(&mut self, record: &MoveRecord, expected: Option<&EntryState>) {
        if let Some(state) = &record.state {
            self.find(state, expected);
            return;
        }
        let contents = record.moved.values().filter_map(|state| match state {
            PreTurnFileState::Existed { sha256, .. } => Some(sha256.clone()),
            PreTurnFileState::ExistedLink { target } => Some(link_fingerprint(target)),
            PreTurnFileState::ExistedLarge { state, .. }
            | PreTurnFileState::ExistedUnsaved { state } => Some(state.clone()),
            _ => None,
        });
        let found = contents.filter(|content| !self.written_contents.contains(content));
        self.found_contents.extend(found.collect::<Vec<_>>());
    }

    /// An undo wrote `left` again.
    pub(super) fn restore(&mut self, left: &BTreeMap<String, EntryState>) {
        for state in left.values() {
            if state
                .fingerprint()
                .is_some_and(|content| self.written_contents.contains(&content))
            {
                self.write(state);
            }
        }
    }

    fn find(&mut self, found: &EntryState, expected: Option<&EntryState>) {
        let Some(content) = found.fingerprint() else {
            return;
        };
        let is_as_expected = expected.is_some_and(|expected| expected.is_same(found));
        let is_own = self.written.contains(found)
            || is_as_expected && self.written_contents.contains(&content);
        if !is_own {
            self.found.insert(found);
            self.found_contents.insert(content);
        }
    }

    fn write(&mut self, left: &EntryState) {
        if let Some(content) = left.fingerprint().filter(|_| !self.found.contains(left)) {
            self.written.insert(left);
            self.written_contents.insert(content);
        }
    }

    pub(super) fn into_found_contents(self) -> HashSet<String> {
        self.found_contents
    }
}
