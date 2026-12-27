//! The versions of something the user looks through, whatever it is.

use std::time::{Duration, Instant};

use lilia_contracts::{AssetVersion, MemoryVersion};

pub trait Version: Clone + PartialEq + Send + Sync + 'static {
    fn number(&self) -> u32;
    fn created_at(&self) -> i64;
    fn restored_from(&self) -> Option<u32>;
}

impl Version for AssetVersion {
    fn number(&self) -> u32 {
        self.number
    }

    fn created_at(&self) -> i64 {
        self.created_at
    }

    fn restored_from(&self) -> Option<u32> {
        self.restored_from
    }
}

impl Version for MemoryVersion {
    fn number(&self) -> u32 {
        self.number
    }

    fn created_at(&self) -> i64 {
        self.created_at
    }

    fn restored_from(&self) -> Option<u32> {
        self.restored_from
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct VersionHistory<V> {
    pub id: String,
    /// The newest first.
    pub versions: Vec<V>,
    pub has_older: bool,
    pub reading: bool,
    pub read_failed: bool,
    pub chosen: Option<V>,
    /// The number of the current version the user compares with.
    pub compared_with: u32,
    /// When another version took the place of that one.
    pub moved_on: Option<Instant>,
    pub restoring: bool,
    pub restore_failed: bool,
    /// The user moves by keyboard, so the focus has to go on from somewhere.
    pub by_keyboard: bool,
    /// The row of the current version is to get the focus.
    pub takes_focus: bool,
}

/// So that reactive reads can fall back to it.
impl<V> Default for VersionHistory<V> {
    fn default() -> Self {
        Self {
            id: String::new(),
            versions: Vec::new(),
            has_older: false,
            reading: false,
            read_failed: false,
            chosen: None,
            compared_with: 0,
            moved_on: None,
            restoring: false,
            restore_failed: false,
            by_keyboard: false,
            takes_focus: false,
        }
    }
}

impl<V: Version> VersionHistory<V> {
    pub fn of(id: String, current: u32, by_keyboard: bool) -> Self {
        let mut history = Self {
            id,
            by_keyboard,
            ..Self::default()
        };
        history.compare_with(current);
        history
    }

    /// The user's own change made this the current version.
    pub fn compare_with(&mut self, current: u32) {
        self.compared_with = current;
        self.chosen = None;
        self.moved_on = None;
        self.takes_focus = self.by_keyboard;
    }

    /// Others may have made `current` the current version. Returns whether to read it.
    pub fn follow(&mut self, current: u32) -> bool {
        // What the user restores is on its way to become the current version.
        if self.compared_with != current && !self.restoring {
            self.compared_with = current;
            if self.chosen.is_some() {
                self.moved_on = Some(Instant::now());
            }
        }
        let first = self.versions.first();
        first.is_some_and(|first| first.number() < current)
    }

    /// Below which version to read on, `Some(None)` to begin with the newest. `None` while one
    /// read is on its way.
    pub fn next_to_read(&self) -> Option<Option<u32>> {
        if self.reading {
            return None;
        }
        let first = self.versions.first();
        let is_newest = first.is_some_and(|first| first.number() >= self.compared_with);
        let last = self.versions.last().filter(|_| is_newest);
        Some(last.map(V::number))
    }

    /// Takes in the versions below `before`, or the newest ones. `None` if they could not be read.
    pub fn take_in(&mut self, before: Option<u32>, read: Option<(Vec<V>, bool)>) {
        self.reading = false;
        self.read_failed = read.is_none();
        let Some((items, has_older)) = read else {
            return;
        };
        let mut below = Vec::new();
        if before.is_none() {
            below = std::mem::take(&mut self.versions);
        }
        self.versions.extend(items);
        let last = self.versions.last().map(V::number);
        below.retain(|version| Some(version.number()) < last);
        if below
            .first()
            .is_some_and(|next| Some(next.number() + 1) == last)
        {
            self.versions.extend(below);
        } else {
            self.has_older = has_older;
        }
    }

    /// The chosen version, if it may be restored now. The second press of a double click does not
    /// take what just appeared.
    pub fn to_restore(&self, double_click: Duration) -> Option<u32> {
        let was_seen = self.moved_on.is_none_or(|at| at.elapsed() >= double_click);
        let chosen = self.chosen.as_ref()?;
        (was_seen && !self.restoring).then(|| chosen.number())
    }

    pub fn begin_restoring(&mut self, by_keyboard: bool) {
        self.by_keyboard = by_keyboard;
        self.restoring = true;
        self.restore_failed = false;
    }
}
