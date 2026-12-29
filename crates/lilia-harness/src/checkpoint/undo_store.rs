//! What undoing removed or replaced, with a log of how to bring it back.
//!
//! Each undo has a directory of its own below that of its conversation. Every step is in the log,
//! on the disk, before it is done, so that an undo can be taken back wherever it was interrupted.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use super::entries::{
    Content, Root, Transfer, empty_tree, exists, faults, files_in, fingerprint_at, is_in,
    is_real_dir, is_same_entry, overlap, place, rebase, remove_empty_tree, remove_tree,
    rename_to_free, slashed, sync_parent,
};
use super::now_unix_ms;
use super::ownership::{EntryState, OthersWork};
use super::restore_plan::RestorePlan;
use crate::HarnessError;

const STEPS_FILE_NAME: &str = "steps.jsonl";
/// What a step moved here is called like the number of the step.
const ITEMS_DIR_NAME: &str = "items";
/// What an undo had written and taking it back removed again; checkpoints have the same content.
const WRITTEN_DIR_NAME: &str = "written";
/// Stands for the end of a complete undo when the log could not take that line.
const COMPLETE_FILE_NAME: &str = "complete";
/// The user knows that the undo waits for its project folder.
const TOLD_FILE_NAME: &str = "told";

/// So many files are noted that were moved back.
const MAX_FILES_CAME_BACK: usize = 10_000;

/// Something undoing did.
#[derive(Clone, Debug, Serialize, Deserialize)]
enum UndoStep {
    /// `path` moved into the store.
    Stashed {
        path: String,
    },
    Wrote {
        path: String,
        fingerprint: String,
        /// Where the file is that was there and moved away with its folder.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instead_of: Option<String>,
        /// Where it was stashed because a command had moved it there.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        moved_from: Option<String>,
    },
    Moved {
        from: String,
        to: String,
    },
    RemovedDir {
        path: String,
    },
}

impl UndoStep {
    /// Where that is after taking it back.
    fn path(&self) -> &String {
        match self {
            Self::Stashed { path } | Self::Wrote { path, .. } | Self::RemovedDir { path } => path,
            Self::Moved { from, .. } => from,
        }
    }

    /// Where that is until it is taken back.
    fn place_now(&self) -> &String {
        match self {
            Self::Moved { to, .. } => to,
            step => step.path(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct UndoHeader {
    pub(super) root: Root,
    pub(super) conversation_id: String,
    pub(super) turn_id: String,
    /// Every turn that is undone.
    turns: HashSet<String>,
    #[serde(default)]
    pub(super) at_unix_ms: u64,
    /// Part of all temporary names in the workspace.
    pub(super) tag: String,
    /// See [`super::CheckpointRestoreResult::later_lost`].
    #[serde(default)]
    later_lost: Vec<String>,
}

#[derive(Serialize, Deserialize)]
enum Line {
    Undo(UndoHeader),
    Step(usize, UndoStep),
    /// These steps are not in effect: they failed, or were taken back.
    Cancelled(Vec<usize>),
    TakingBack,
    /// What is in the places of the undone files after an undo.
    Left(BTreeMap<String, EntryState>),
    /// The files that were moved back, also those in folders.
    CameBack(BTreeSet<String>),
    /// The messages of the turns were dropped as well.
    Rewound,
    /// Nothing is going on any more. After an undo, with the names of what could not be undone.
    End(Option<Vec<String>>),
}

struct UndoLog {
    file: File,
    /// Up to the end of the last whole line.
    len: u64,
    steps: BTreeMap<usize, UndoStep>,
    /// The number of the next step.
    next: usize,
    /// These steps are not in effect.
    cancelled: HashSet<usize>,
    has_unreadable_lines: bool,
    is_finished: bool,
    not_undone: Option<Vec<String>>,
    left: BTreeMap<String, EntryState>,
    came_back: BTreeSet<String>,
    is_rewound: bool,
    /// Nothing can be added any more.
    is_broken: bool,
}

impl Drop for UndoLog {
    fn drop(&mut self) {
        // A program that is just being started may still have the file.
        let _ = self.file.unlock();
    }
}

impl UndoLog {
    fn new(file: File) -> Self {
        Self {
            file,
            len: 0,
            steps: BTreeMap::new(),
            next: 0,
            cancelled: HashSet::new(),
            has_unreadable_lines: false,
            is_finished: false,
            not_undone: None,
            left: BTreeMap::new(),
            came_back: BTreeSet::new(),
            is_rewound: false,
            is_broken: false,
        }
    }

    /// Reads the log of the undo in `dir`. `None` if `bytes` do not tell which undo it is.
    fn read(dir: &Path, file: File, bytes: &[u8]) -> Option<(UndoHeader, Self)> {
        let len = bytes
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |end| end + 1);
        let mut lines = bytes[..len]
            .split_inclusive(|byte| *byte == b'\n')
            .map(|line| serde_json::from_slice::<Line>(line).ok());
        let Some(Some(Line::Undo(mut header))) = lines.next() else {
            return None;
        };
        if header.at_unix_ms == 0 {
            // Older versions did not note it. The log grows when something is taken back.
            let meta = file.metadata().ok()?;
            let written = meta.modified().ok()?;
            let begun = meta.created().map_or(written, |at| at.min(written));
            header.at_unix_ms = super::unix_ms(begun);
        }
        let mut log = Self::new(file);
        log.len = len as u64;
        let mut was_taking_back = false;
        for line in lines {
            match line {
                Some(Line::Step(at, step)) => {
                    log.next = log.next.max(at + 1);
                    log.steps.insert(at, step);
                }
                Some(Line::Cancelled(steps)) => log.cancelled.extend(steps),
                Some(Line::TakingBack) => {
                    log.is_finished = false;
                    was_taking_back = true;
                }
                Some(Line::Left(left)) => log.left = left,
                Some(Line::CameBack(files)) => log.came_back = files,
                Some(Line::Rewound) => log.is_rewound = true,
                Some(Line::End(not_undone)) => {
                    log.is_finished = true;
                    log.not_undone = not_undone;
                }
                Some(Line::Undo(_)) | None => log.has_unreadable_lines = true,
            }
        }
        if !log.is_finished && !was_taking_back && exists(&dir.join(COMPLETE_FILE_NAME)) {
            log.is_finished = true;
            log.not_undone = Some(Vec::new());
        }
        Some((header, log))
    }

    /// Returns once `lines` are on the disk.
    fn append(&mut self, lines: &[Line]) -> Result<(), HarnessError> {
        let mut text = Vec::new();
        for line in lines {
            serde_json::to_writer(&mut text, line)?;
            text.push(b'\n');
        }
        if self.is_broken {
            return Err(std::io::Error::other("the log of the undo is damaged").into());
        }
        if let Err(err) = self.write(&text) {
            // Otherwise the next line would continue half of one.
            self.is_broken = self.file.set_len(self.len).is_err();
            return Err(err.into());
        }
        self.len += text.len() as u64;
        faults::may_crash();
        Ok(())
    }

    fn write(&mut self, text: &[u8]) -> std::io::Result<()> {
        self.file.seek(SeekFrom::Start(self.len))?;
        if let Some(fits) = faults::full_disk_after(text.len()) {
            self.file.write_all(&text[..fits])?;
            return Err(ErrorKind::StorageFull.into());
        }
        self.file.write_all(text)?;
        self.file.sync_data()
    }

    fn cancel(&mut self, steps: impl IntoIterator<Item = usize>) -> Result<(), HarnessError> {
        let steps: Vec<usize> = steps.into_iter().collect();
        if steps.is_empty() {
            return Ok(());
        }
        self.cancelled.extend(&steps);
        self.append(&[Line::Cancelled(steps)])
    }

    fn in_effect(&self) -> impl DoubleEndedIterator<Item = (usize, &UndoStep)> {
        self.steps
            .iter()
            .filter(|(at, _)| !self.cancelled.contains(at))
            .map(|(at, step)| (*at, step))
    }
}

#[derive(Default)]
pub(super) struct TakenBack {
    pub(super) turn_id: String,
    pub(super) restored: BTreeSet<String>,
    pub(super) removed: BTreeSet<String>,
    pub(super) not_done: BTreeSet<String>,
}

/// What an undo did that was not taken back. It must not be done again: what is in these places
/// now is what was there before the turns, or what somebody made of it since.
#[derive(Default)]
pub(super) struct Undone {
    pub(super) turns: HashSet<String>,
    /// Nothing is left of the turns.
    pub(super) is_complete: bool,
    /// By the names from before the turns.
    pub(super) paths: HashSet<String>,
    /// From where to where a turn had moved something, and how often.
    pub(super) moves: HashMap<(String, String), usize>,
    pub(super) at_unix_ms: u64,
    /// What it moved itself, in that order.
    pub(super) moved: Vec<(String, String)>,
    /// What it left where, unless that was taken back.
    pub(super) left: BTreeMap<String, EntryState>,
}

/// An undo that can be taken back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredUndo {
    pub id: String,
    pub at_unix_ms: u64,
    /// The last turn before it that is still in the conversation.
    pub after_turn: Option<String>,
    /// How many files it brought back or put away.
    pub files: usize,
    /// How many folders it removed.
    pub folders: usize,
    /// What could not be undone.
    pub not_undone: Vec<String>,
    /// See [`super::CheckpointRestoreResult::later_lost`].
    pub later_lost: Vec<String>,
    /// The messages of the turns are gone too.
    pub is_rewound: bool,
    /// What stayed undone when it was taken back.
    pub not_taken_back: Vec<String>,
    /// The folder that has to be the project folder again before it can be taken back.
    pub other_folder: Option<PathBuf>,
    /// The same for a newer undo, which was interrupted and has to be brought to an end first.
    pub newer_in_other_folder: Option<PathBuf>,
}

/// What the log of an undo says as long as it stays the same.
#[derive(Clone)]
struct ReadUndo {
    root: Root,
    is_finished: bool,
    /// `None` unless something can be taken back.
    undo: Option<StoredUndo>,
}

/// The size of the log, its time, and whether there is a mark beside it.
type LogState = (u64, SystemTime, bool);

/// Keeps what was read, because a log can be long.
#[derive(Default)]
pub(super) struct ReadUndos(Mutex<HashMap<PathBuf, (LogState, Option<ReadUndo>)>>);

impl ReadUndos {
    fn read(&self, dir: &Path) -> Option<ReadUndo> {
        let meta = fs::metadata(dir.join(STEPS_FILE_NAME)).ok()?;
        let has_mark = exists(&dir.join(COMPLETE_FILE_NAME));
        let state = (meta.len(), meta.modified().ok()?, has_mark);
        let mut known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((read_at, undo)) = known.get(dir)
            && *read_at == state
        {
            return undo.clone();
        }
        let undo = ReadUndo::read(dir);
        known.insert(dir.to_path_buf(), (state, undo.clone()));
        undo
    }

    /// The undos in `dir` that can be taken back, the last one at the end. `root` is where the
    /// project is now. Another undo may be going on meanwhile.
    pub(super) fn all(&self, dir: &Path, root: Option<&Path>) -> Vec<StoredUndo> {
        let dirs = undos_in(dir);
        let mut undos = Vec::new();
        let mut waits_for = None;
        for undo in &dirs {
            let Some(read) = self.read(undo) else {
                continue;
            };
            let other_folder =
                (!root.is_some_and(|root| read.root.is(root))).then_some(read.root.path);
            if let Some(undo) = read.undo {
                undos.push(StoredUndo {
                    other_folder,
                    ..undo
                });
                waits_for = None;
            } else if !read.is_finished {
                waits_for = other_folder;
            }
        }
        if let Some(last) = undos.last_mut() {
            last.newer_in_other_folder = waits_for;
        }
        let mut known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        known.retain(|undo, _| !undo.starts_with(dir) || dirs.contains(undo));
        undos
    }
}

impl ReadUndo {
    fn read(dir: &Path) -> Option<Self> {
        let mut file = File::open(dir.join(STEPS_FILE_NAME)).ok()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).ok()?;
        let (header, log) = UndoLog::read(dir, file, &bytes)?;
        Some(Self {
            root: header.root.clone(),
            is_finished: log.is_finished,
            undo: log
                .is_finished
                .then(|| StoredUndo::of(dir, header, &log))
                .flatten(),
        })
    }
}

impl StoredUndo {
    fn of(dir: &Path, header: UndoHeader, log: &UndoLog) -> Option<Self> {
        let mut files = BTreeSet::new();
        let mut folders = BTreeSet::new();
        let mut left = BTreeSet::new();
        for (at, step) in log.in_effect() {
            match step {
                UndoStep::Stashed { path } => {
                    if !is_real_dir(&dir.join(ITEMS_DIR_NAME).join(at.to_string())) {
                        files.insert(path);
                    }
                }
                UndoStep::Wrote { path, .. } => {
                    files.insert(path);
                }
                UndoStep::Moved { from, to } => {
                    files.remove(from);
                    files.insert(to);
                }
                UndoStep::RemovedDir { path } => {
                    folders.insert(path);
                }
            }
            left.insert(step.place_now());
        }
        if left.is_empty() {
            return None;
        }
        let is_partly_back = log.not_undone.is_none();
        let is_named = |path: &str| {
            let mut above = Path::new(path).ancestors().skip(1);
            above.any(|dir| {
                dir.to_str()
                    .is_some_and(|dir| left.contains(&dir.to_owned()))
            })
        };
        Some(Self {
            id: header.tag,
            at_unix_ms: header.at_unix_ms,
            after_turn: None,
            files: files.len(),
            folders: folders.difference(&files).count(),
            is_rewound: log.is_rewound,
            not_taken_back: if is_partly_back {
                let outermost = left.iter().filter(|path| !is_named(path));
                outermost.map(|path| (*path).clone()).collect()
            } else {
                Vec::new()
            },
            not_undone: log.not_undone.clone().unwrap_or_default(),
            later_lost: header.later_lost,
            other_folder: None,
            newer_in_other_folder: None,
        })
    }
}

pub(super) struct UndoStore {
    dir: PathBuf,
    root: PathBuf,
    header: UndoHeader,
    log: UndoLog,
}

/// The undos of the conversation whose directory is `dir`, the newest last.
pub(super) fn undos_in(dir: &Path) -> Vec<PathBuf> {
    let mut undos: Vec<(u64, PathBuf)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let number = entry.file_name().to_str()?.parse().ok()?;
            Some((number, entry.path()))
        })
        .collect();
    undos.sort();
    undos.into_iter().map(|(_, path)| path).collect()
}

/// Which conversation the undos in `dir` belong to.
pub(super) fn conversation_of(dir: &Path) -> Option<String> {
    let headers = undos_in(dir).into_iter().rev();
    let last = headers.filter_map(|undo| header_of(&undo)).next()?;
    Some(last.conversation_id)
}

pub(super) fn header_of(undo: &Path) -> Option<UndoHeader> {
    let log = File::open(undo.join(STEPS_FILE_NAME)).ok()?;
    let first = BufReader::new(log).lines().next()?.ok()?;
    match serde_json::from_str(&first).ok()? {
        Line::Undo(header) => Some(header),
        _ => None,
    }
}

fn lock(file: &File) -> Result<(), HarnessError> {
    match file.try_lock() {
        Err(TryLockError::WouldBlock) => Err(HarnessError::Restore(
            "另一次还原正在进行，请稍后再试".into(),
        )),
        // Not every file system has locks.
        Ok(()) | Err(TryLockError::Error(_)) => Ok(()),
    }
}

/// Puts an undo whose log is damaged aside, with everything that is in it. Returns where it is.
pub(super) fn retire(dir: &Path) -> PathBuf {
    let mut retired = dir.with_extension("damaged");
    // The numbers of retired undos are used again.
    for number in 2.. {
        match rename_to_free(dir, &retired) {
            Ok(()) => return retired,
            Err(_) if exists(&retired) => {
                retired = dir.with_extension(format!("damaged-{number}"));
            }
            Err(_) => break,
        }
    }
    dir.to_path_buf()
}

pub(super) enum Opened {
    Undo(Box<UndoStore>),
    /// Nothing was ever done in it.
    Empty,
    /// The log does not tell what the files in it are.
    Damaged,
}

impl UndoStore {
    /// Starts a new undo beside the earlier ones of the conversation, whose directory is `dir`.
    /// The clock may show an earlier time than `not_before_unix_ms`.
    pub(super) fn begin(
        dir: &Path,
        root: &Path,
        (conversation_id, turns): (&str, &[String]),
        not_before_unix_ms: u64,
        later_lost: &[String],
    ) -> Result<Self, HarnessError> {
        let last = undos_in(dir).pop();
        let last_at = last.as_deref().and_then(header_of);
        let last_at = last_at.map_or(0, |header| header.at_unix_ms);
        let number = last
            .and_then(|last| last.file_name()?.to_str()?.parse::<u64>().ok())
            .map_or(1, |number| number + 1);
        let dir = dir.join(number.to_string());
        fs::create_dir_all(dir.join(ITEMS_DIR_NAME))?;
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join(STEPS_FILE_NAME))?;
        lock(&file)?;
        let header = UndoHeader {
            root: Root::of(root),
            conversation_id: conversation_id.to_owned(),
            turn_id: turns.first().cloned().unwrap_or_default(),
            turns: turns.iter().cloned().collect(),
            at_unix_ms: now_unix_ms().max(not_before_unix_ms).max(last_at),
            tag: uuid::Uuid::new_v4().simple().to_string(),
            later_lost: later_lost.to_vec(),
        };
        let mut store = Self {
            dir,
            root: root.to_path_buf(),
            header: header.clone(),
            log: UndoLog::new(file),
        };
        let is_started = store.log.append(&[Line::Undo(header)]).and_then(|()| {
            // Up to the directory of all checkpoints, any of them may be new.
            for path in store.dir.join(STEPS_FILE_NAME).ancestors().take(5) {
                sync_parent(path)?;
            }
            Ok(())
        });
        match is_started {
            Ok(()) => Ok(store),
            Err(err) => {
                let _ = fs::remove_dir_all(&store.dir);
                Err(err)
            }
        }
    }

    pub(super) fn open(dir: &Path) -> Result<Opened, HarnessError> {
        let without_log = || {
            if has_items(dir) {
                Opened::Damaged
            } else {
                Opened::Empty
            }
        };
        let path = dir.join(STEPS_FILE_NAME);
        let mut file = match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(without_log()),
            Err(err) => return Err(err.into()),
        };
        lock(&file)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let Some((header, log)) = UndoLog::read(dir, file, &bytes) else {
            return Ok(without_log());
        };
        // Half a line announces something that was never done.
        if bytes.len() as u64 > log.len {
            log.file.set_len(log.len)?;
        }
        Ok(Opened::Undo(Box::new(Self {
            dir: dir.to_path_buf(),
            root: header.root.path.clone(),
            header,
            log,
        })))
    }

    pub(super) fn header(&self) -> &UndoHeader {
        &self.header
    }

    /// Every path that taking it back may change.
    pub(super) fn paths(&self) -> BTreeSet<String> {
        let paths = self.log.steps.values().flat_map(|step| match step {
            UndoStep::Moved { from, to } => vec![from.clone(), to.clone()],
            step => vec![step.path().clone()],
        });
        paths.collect()
    }

    pub(super) fn is_finished(&self) -> bool {
        self.log.is_finished
    }

    /// The folder that an unfinished undo waits for, and where to note that the user was told.
    pub(super) fn missing_root(&self) -> Option<(PathBuf, PathBuf)> {
        let root = &self.header.root.path;
        let told = self.dir.join(TOLD_FILE_NAME);
        (!self.log.is_finished && !is_real_dir(root) && !exists(&told))
            .then(|| (root.clone(), told))
    }

    pub(super) fn into_undone(mut self) -> Undone {
        let mut undone = Undone {
            is_complete: self
                .log
                .not_undone
                .as_ref()
                .is_some_and(|names| names.is_empty()),
            at_unix_ms: self.header.at_unix_ms,
            left: std::mem::take(&mut self.log.left),
            ..Undone::default()
        };
        for at in &self.log.cancelled {
            match self.log.steps.get(at) {
                Some(UndoStep::Moved { from, to }) => {
                    undone.left.remove(from);
                    undone.left.remove(to);
                }
                Some(step) => {
                    undone.left.remove(step.path());
                }
                None => {}
            }
        }
        for (_, step) in self.log.in_effect() {
            match step {
                UndoStep::Moved { from, to } => {
                    let moved = (to.clone(), from.clone());
                    *undone.moves.entry(moved).or_default() += 1;
                    undone.moved.push((from.clone(), to.clone()));
                    // Whatever is in this place now is new.
                    undone.paths.insert(from.clone());
                }
                step => {
                    undone.paths.insert(step.path().clone());
                }
            }
        }
        undone.paths.extend(undone.left.keys().cloned());
        let left = self.log.not_undone.iter().flatten();
        for name in left {
            undone.paths.retain(|path| !overlap(path, name));
        }
        undone.turns = std::mem::take(&mut self.header.turns);
        undone
    }

    /// Notes that messages were dropped, `is_dropped` tells of which turns.
    pub(super) fn mark_rewound(
        mut self,
        is_dropped: impl Fn(&str) -> bool,
    ) -> Result<(), HarnessError> {
        let was_dropped = self.header.turns.iter().any(|turn| is_dropped(turn));
        if was_dropped && self.log.is_finished && !self.log.is_rewound {
            self.log.append(&[Line::Rewound])?;
        }
        Ok(())
    }

    fn place(&self, rel: &str) -> Result<PathBuf, HarnessError> {
        place(&self.root, rel)
            .ok_or_else(|| HarnessError::Agent(format!("a link leads to `{rel}`")))
    }

    fn stored(&self, dir: &str, at: usize) -> PathBuf {
        self.dir.join(dir).join(at.to_string())
    }

    fn temporary(&self, path: &Path, at: usize) -> PathBuf {
        path.with_file_name(format!(".lilia-undo-{}-{at}", self.header.tag))
    }

    /// Moves `path` of the workspace to where step `at` keeps something.
    fn take(&self, path: PathBuf, dir: &str, at: usize) -> Transfer {
        let dst = self.stored(dir, at);
        Transfer {
            aside: self.temporary(&path, at),
            partial: dst.with_extension("part"),
            src: path,
            dst,
        }
    }

    /// The opposite of [`Self::take`].
    fn give(&self, path: PathBuf, dir: &str, at: usize) -> Transfer {
        let src = self.stored(dir, at);
        Transfer {
            aside: src.with_extension("back"),
            partial: self.temporary(&path, at).with_extension("part"),
            src,
            dst: path,
        }
    }

    /// Writes down what is going to be done, all of it at once because that takes the disk a while.
    /// None of the steps may depend on another.
    fn announce(&mut self, steps: Vec<UndoStep>) -> Result<Range<usize>, HarnessError> {
        let first = self.log.next;
        let steps: Vec<(usize, UndoStep)> = (first..).zip(steps).collect();
        if !steps.is_empty() {
            let line = |(at, step): &(usize, UndoStep)| Line::Step(*at, step.clone());
            self.log
                .append(&steps.iter().map(line).collect::<Vec<_>>())?;
            self.log.next += steps.len();
            self.log.steps.extend(steps);
        }
        Ok(first..self.log.next)
    }

    /// Moves `paths` into the store. Returns those that stay.
    fn stash(&mut self, paths: Vec<String>) -> Vec<String> {
        let steps = paths
            .iter()
            .map(|path| UndoStep::Stashed { path: path.clone() })
            .collect();
        let Ok(steps) = self.announce(steps) else {
            return paths;
        };
        let mut left = Vec::new();
        let mut failed = Vec::new();
        for (at, path) in steps.zip(paths) {
            let taking = self
                .place(&path)
                .map(|place| self.take(place, ITEMS_DIR_NAME, at));
            let is_moved = taking.as_ref().is_ok_and(|taking| taking.run().is_ok());
            faults::may_crash();
            if !is_moved {
                // Taking the undo back finds what could not even go back to its place.
                if !taking.is_ok_and(|taking| exists(&taking.aside)) {
                    failed.push(at);
                }
                left.push(path);
            }
        }
        let _ = self.log.cancel(failed);
        left
    }

    /// Brings back what was stashed from `dirs`.
    fn put_back(&mut self, dirs: &[&str]) {
        let is_back = |(at, step): (usize, &UndoStep)| {
            let UndoStep::Stashed { path } = step else {
                return None;
            };
            let place = dirs
                .iter()
                .any(|dir| is_in(path, dir))
                .then(|| self.place(path).ok())??;
            let given = self.give(place, ITEMS_DIR_NAME, at).run();
            given.is_ok().then_some(at)
        };
        let back: Vec<usize> = self.log.in_effect().rev().filter_map(is_back).collect();
        let _ = self.log.cancel(back);
    }

    /// Removes directories in which no files are.
    fn remove_dirs<'a>(&mut self, paths: impl Iterator<Item = &'a String>) {
        let mut found = BTreeSet::new();
        for path in paths {
            let dirs = self.place(path).ok().and_then(|path| empty_tree(&path));
            let names: Option<Vec<String>> = dirs
                .iter()
                .flatten()
                .map(|dir| slashed(dir.strip_prefix(&self.root).ok()?))
                .collect();
            found.extend(names.into_iter().flatten());
        }
        let steps = found
            .iter()
            .map(|path| UndoStep::RemovedDir { path: path.clone() })
            .collect();
        if self.announce(steps).is_err() {
            return;
        }
        // The innermost first.
        for path in found.iter().rev() {
            if let Ok(place) = self.place(path) {
                let _ = fs::remove_dir(place);
            }
            faults::may_crash();
        }
    }

    /// Moves within the workspace, never onto anything. Returns whether each happened.
    fn move_all(&mut self, moves: &[&(String, String)]) -> Vec<bool> {
        let steps = moves
            .iter()
            .map(|(from, to)| UndoStep::Moved {
                from: from.clone(),
                to: to.clone(),
            })
            .collect();
        let Ok(steps) = self.announce(steps) else {
            return vec![false; moves.len()];
        };
        let mut is_moved = Vec::new();
        let mut failed = Vec::new();
        for (at, (from, to)) in steps.zip(moves) {
            is_moved.push(move_within(&self.root, from, to).is_ok());
            faults::may_crash();
            if !is_moved[is_moved.len() - 1] {
                failed.push(at);
            }
        }
        let _ = self.log.cancel(failed);
        is_moved
    }

    /// Where the file is that was at `path` and moved away with its folder.
    fn moved_from(&self, path: &str) -> Option<String> {
        let mut now = path.to_owned();
        for (_, step) in self.log.in_effect() {
            if let UndoStep::Moved { from, to } = step
                && is_in(&now, from)
            {
                now = rebase(&now, from, to);
            }
        }
        (now != path && self.place(&now).is_ok_and(|place| exists(&place))).then_some(now)
    }

    /// Puts files in places from which everything else was stashed. Returns those that failed.
    /// `moved` tells where commands had moved them.
    fn write(
        &mut self,
        files: Vec<(&String, &Content)>,
        moved: &BTreeMap<String, String>,
    ) -> Vec<String> {
        let stashed = self.log.in_effect().filter_map(|(_, step)| match step {
            UndoStep::Stashed { path } => Some(path),
            _ => None,
        });
        let stashed: HashSet<&String> = stashed.collect();
        let steps = files
            .iter()
            .map(|(path, content)| UndoStep::Wrote {
                path: (*path).clone(),
                fingerprint: content.fingerprint(),
                instead_of: self.moved_from(path),
                moved_from: moved
                    .get(*path)
                    .filter(|place| stashed.contains(place))
                    .cloned(),
            })
            .collect();
        let Ok(steps) = self.announce(steps) else {
            return files.into_iter().map(|(path, _)| path.clone()).collect();
        };
        // A new file gets the permissions of the one that was there before.
        let old: HashMap<&String, usize> = self
            .log
            .in_effect()
            .filter_map(|(at, step)| match step {
                UndoStep::Stashed { path } => Some((path, at)),
                _ => None,
            })
            .collect();
        let mut left = Vec::new();
        let mut failed = Vec::new();
        for (at, (path, content)) in steps.zip(files) {
            let written = self.place(path).and_then(|place| {
                if let Some(parent) = place.parent() {
                    fs::create_dir_all(parent)?;
                }
                let partial = self.give(place.clone(), ITEMS_DIR_NAME, at).partial;
                let written = content.write(&partial).and_then(|()| {
                    faults::may_crash();
                    if let Some(old) = old.get(path) {
                        copy_permissions(&self.stored(ITEMS_DIR_NAME, *old), &partial);
                    }
                    rename_to_free(&partial, &place)
                });
                if written.is_err() {
                    let _ = fs::remove_file(&partial);
                }
                Ok(written?)
            });
            faults::may_crash();
            if written.is_err() {
                failed.push(at);
                left.push(path.clone());
            }
        }
        let _ = self.log.cancel(failed);
        left
    }

    /// Whether something that was in `rel` is in the store.
    fn has_stashed_in(&self, rel: &str) -> bool {
        self.log
            .in_effect()
            .any(|(_, step)| matches!(step, UndoStep::Stashed { path } if is_in(path, rel)))
    }

    /// Returns what was restored and what was removed.
    pub(super) fn carry_out(
        &mut self,
        plan: RestorePlan,
        not_undone: &mut BTreeSet<String>,
    ) -> (BTreeSet<String>, BTreeSet<String>) {
        let mut restored = BTreeSet::new();
        let mut left = Vec::new();
        let mut blocked: Vec<String> = Vec::new();
        not_undone.extend(self.stash(plan.clear.clone()));

        let mut moves = plan.moves.iter().peekable();
        while moves.peek().is_some() {
            let mut batch: Vec<&(String, String)> = Vec::new();
            while let Some((src, dst)) = moves.peek()
                && !batch.iter().any(|(from, to)| {
                    [from, to]
                        .iter()
                        .any(|path| overlap(path, src) || overlap(path, dst))
                })
            {
                batch.extend(moves.next());
            }
            batch.retain(|(src, dst)| {
                let is_there = self.place(src).is_ok_and(|src| exists(&src));
                if !is_there && self.has_stashed_in(src) {
                    return false;
                }
                let is_blocked = blocked
                    .iter()
                    .any(|path| overlap(path, src) || overlap(path, dst));
                if is_blocked {
                    not_undone.insert(src.clone());
                }
                !is_blocked
            });
            for ((src, dst), is_moved) in batch.iter().zip(self.move_all(&batch)) {
                if is_moved {
                    restored.insert(dst.clone());
                    left.push(src);
                } else {
                    not_undone.insert(src.clone());
                    self.put_back(&[src, dst]);
                    blocked.extend([src.clone(), dst.clone()]);
                }
            }
        }
        let is_blocked = |path: &str| blocked.iter().any(|dir| is_in(path, dir));

        let mut removals = Vec::new();
        for (path, _) in plan.files.iter().filter(|(_, target)| target.is_none()) {
            match self.place(path) {
                _ if is_blocked(path) => {}
                Ok(place) if !exists(&place) || is_real_dir(&place) => {}
                Ok(_) => removals.push(path.clone()),
                Err(_) if exists(&self.root.join(path)) => {
                    not_undone.insert(path.clone());
                }
                Err(_) => {}
            }
        }
        not_undone.extend(self.stash(removals));
        let dirs = || plan.dir_removals.iter().filter(|path| !is_blocked(path));
        self.remove_dirs(dirs());
        not_undone.extend(
            dirs()
                .filter(|path| self.place(path).is_ok_and(|place| exists(&place)))
                .cloned(),
        );

        let mut files: Vec<(&String, &Content)> = plan
            .files
            .iter()
            .filter_map(|(path, target)| Some((path, target.as_ref()?)))
            .filter(|(path, content)| {
                !is_blocked(path) && !self.place(path).is_ok_and(|place| content.is_at(&place))
            })
            .collect();
        let is_at = |store: &Self, path: &str, is_there: fn(&Path) -> bool| {
            store.place(path).is_ok_and(|place| is_there(&place))
        };
        self.remove_dirs(
            files
                .iter()
                .map(|(path, _)| *path)
                .filter(|path| is_at(self, path, is_real_dir))
                .collect::<Vec<_>>()
                .into_iter(),
        );
        let replaced = files
            .iter()
            .filter(|(path, _)| is_at(self, path, |place| exists(place) && !is_real_dir(place)))
            .map(|(path, _)| (*path).clone())
            .collect();
        self.stash(replaced);
        files.retain(|(path, _)| {
            let is_free = self.place(path).is_ok_and(|place| !exists(&place));
            if !is_free {
                not_undone.insert((*path).clone());
            }
            is_free
        });
        let written: BTreeSet<String> = files.iter().map(|(path, _)| (*path).clone()).collect();
        let failed = self.write(files, &plan.moved_by_commands);
        self.put_back(&failed.iter().map(String::as_str).collect::<Vec<_>>());
        restored.extend(written.into_iter().filter(|path| !failed.contains(path)));
        not_undone.extend(failed);

        restored.retain(|path| exists(&self.root.join(path)));
        let removed = self
            .log
            .in_effect()
            .filter_map(|(_, step)| match step {
                UndoStep::Stashed { path } | UndoStep::RemovedDir { path } => Some(path),
                _ => None,
            })
            .chain(left)
            .filter(|path| !exists(&self.root.join(path)))
            .cloned()
            .collect();
        (restored, removed)
    }

    /// An undo that did nothing leaves nothing behind.
    pub(super) fn finish(
        mut self,
        left: BTreeMap<String, EntryState>,
        not_undone: &BTreeSet<String>,
    ) -> Result<(), HarnessError> {
        if self.log.in_effect().next().is_some() || has_items(&self.dir) {
            let end = Line::End(Some(not_undone.iter().cloned().collect()));
            let came_back = Line::CameBack(self.came_back());
            if let Err(err) = self.log.append(&[Line::Left(left), came_back, end])
                && !(not_undone.is_empty() && self.mark_complete().is_ok())
            {
                let reason = super::reason_in_words(&err)
                    .map_or_else(String::new, |reason| format!("{reason}，"));
                return Err(HarnessError::Restore(format!(
                    "{reason}无法保存还原记录，还原没有完成。下次启动或还原时，文件会先回到还原之前的样子。"
                )));
            }
        } else {
            self.discard();
        }
        Ok(())
    }

    fn came_back(&self) -> BTreeSet<String> {
        let places = self.log.in_effect().filter_map(|(_, step)| match step {
            UndoStep::Moved { to, .. } => self.place(to).ok(),
            _ => None,
        });
        places
            .flat_map(|place| files_in(&place).unwrap_or_default())
            .filter_map(|file| slashed(file.strip_prefix(&self.root).ok()?))
            .take(MAX_FILES_CAME_BACK)
            .collect()
    }

    /// An empty file still fits on a full disk.
    fn mark_complete(&self) -> std::io::Result<()> {
        let mark = self.dir.join(COMPLETE_FILE_NAME);
        File::create(&mark)?;
        sync_parent(&mark).inspect_err(|_| {
            let _ = fs::remove_file(&mark);
        })
    }

    fn discard(self) {
        let dir = self.dir.clone();
        // It cannot be removed on every system while the log is open.
        drop(self);
        let _ = remove_tree(&dir);
    }

    /// Takes the undo back in `root`, where the workspace is now. What has changed since stays as
    /// it is and is named; the store keeps what then has no place.
    /// What `others` did since stays as well.
    pub(super) fn take_back(
        mut self,
        root: &Path,
        others: &OthersWork,
    ) -> Result<TakenBack, HarnessError> {
        self.root = root.to_path_buf();
        let is_finished = self.log.is_finished;
        // Then what is gone was removed by somebody. Later that makes room for the rest.
        let is_first = is_finished && self.log.not_undone.is_some();
        self.log.append(&[Line::TakingBack])?;
        let mark = self.dir.join(COMPLETE_FILE_NAME);
        if exists(&mark) {
            fs::remove_file(&mark)?;
            sync_parent(&mark)?;
        }

        let mut out = TakenBack {
            turn_id: self.header.turn_id.clone(),
            ..TakenBack::default()
        };
        let steps: Vec<(usize, UndoStep)> = self
            .log
            .in_effect()
            .rev()
            .map(|(at, step)| (at, step.clone()))
            .collect();
        let is_filled = |path: &String| {
            steps.iter().any(|(_, step)| match step {
                UndoStep::Stashed { path: stashed } => stashed == path,
                UndoStep::Moved { from, .. } => from == path,
                _ => false,
            })
        };
        // Somebody removed these since, under the names that they had before.
        let removed: BTreeSet<&String> = steps
            .iter()
            .filter_map(|(_, step)| match step {
                UndoStep::Wrote {
                    path, moved_from, ..
                } => moved_from
                    .as_ref()
                    .filter(|_| is_first && !exists(&root.join(path))),
                _ => None,
            })
            .collect();
        let mut left = BTreeSet::new();
        // The places where files were a moment ago.
        let mut done: Vec<(usize, &str, bool)> = Vec::new();
        let mut blocked: Vec<String> = Vec::new();
        if is_finished {
            let is_changed = |path: &&String| {
                self.log
                    .left
                    .get(*path)
                    .is_some_and(|left| *left != EntryState::Absent && !left.is_at(root, path))
            };
            let moved = || {
                steps.iter().filter_map(|(_, step)| match step {
                    UndoStep::Moved { from, to } => Some((from, to)),
                    _ => None,
                })
            };
            let is_in_the_way = |from: &&String| {
                is_changed(from) && (is_first || EntryState::at(root, from) != EntryState::Absent)
            };
            blocked.extend(moved().map(|(_, to)| to).filter(is_changed).cloned());
            blocked.extend(moved().map(|(from, _)| from).filter(is_in_the_way).cloned());
            // What was moved through several places stays as a whole.
            let mut known = 0;
            while known < blocked.len() {
                let place = blocked[known].clone();
                known += 1;
                for (from, to) in moved() {
                    let ends = [(from, to), (to, from)];
                    let reached = ends.into_iter().filter(|(end, _)| overlap(end, &place));
                    for (_, other) in reached {
                        if !blocked.contains(other) {
                            blocked.push(other.clone());
                        }
                    }
                }
            }
        }
        let is_missing = |path: &&String| is_first && !exists(&root.join(path));
        let missing: Vec<String> = self
            .log
            .came_back
            .iter()
            .filter(is_missing)
            .cloned()
            .collect();
        let mut moved_back: Vec<(&String, &String)> = Vec::new();
        let mut is_stopped = false;
        let mut not_in_effect = Vec::new();
        let mut maybe_cut_off = Vec::new();
        for (at, step) in &steps {
            let at = *at;
            let has_not_happened = match step {
                UndoStep::Moved { from, to } => {
                    self.place(from).is_ok_and(|path| exists(&path))
                        && self.place(to).is_ok_and(|path| {
                            // An empty folder makes room just before the move.
                            !exists(&path) || empty_tree(&path).is_some()
                        })
                }
                _ => false,
            };
            if has_not_happened {
                // Or it is taken back already.
                not_in_effect.push(at);
                continue;
            }
            if !matches!(step, UndoStep::Wrote { .. }) {
                // Once something comes back to the places of these, they do not tell that any more.
                let _ = self.log.cancel(std::mem::take(&mut not_in_effect));
            }
            if let Some(copy) = self.settle(at, step) {
                maybe_cut_off.push((step.path().clone(), copy));
            }
            let is_blocked =
                |path: &str| is_stopped || blocked.iter().any(|dir| overlap(path, dir));
            let mut stays = false;
            match step {
                UndoStep::Stashed { path } => {
                    if !exists(&self.stored(ITEMS_DIR_NAME, at)) {
                        continue;
                    }
                    let place = self.place(path).ok();
                    let place = place.filter(|_| !is_blocked(path) && !removed.contains(path));
                    if let Some(place) = &place {
                        remove_empty_tree(place);
                    }
                    stays = !place
                        .is_some_and(|place| self.give(place, ITEMS_DIR_NAME, at).run().is_ok());
                    if stays {
                        // What is there now is not what was moved to it before.
                        blocked.push(path.clone());
                    } else {
                        out.restored.insert(path.clone());
                        done.push((at, path, true));
                    }
                }
                UndoStep::Wrote {
                    path, fingerprint, ..
                } => match self.place(path) {
                    Ok(place) => {
                        match self.take_written(at, place, fingerprint, is_blocked(path)) {
                            Some(true) => {
                                out.removed.insert(path.clone());
                                done.push((at, path, false));
                            }
                            Some(false) if is_first && is_filled(path) => {
                                stays = true;
                                blocked.push(path.clone());
                            }
                            Some(false) => not_in_effect.push(at),
                            None => stays = true,
                        }
                    }
                    Err(_) => stays = exists(&self.root.join(path)),
                },
                UndoStep::Moved { from, to } => {
                    if !is_blocked(from)
                        && !is_blocked(to)
                        && !others.is_in(&self.root, to)
                        && move_within(&self.root, to, from).is_ok()
                    {
                        faults::may_crash();
                        out.restored.insert(from.clone());
                        out.removed.insert(to.clone());
                        moved_back.push((to, from));
                        // Afterwards the places alone do not always tell that.
                        is_stopped = self.log.cancel([at]).is_err();
                        continue;
                    }
                    stays = true;
                    // Everything else in both places stays as it was as well.
                    for index in (0..done.len()).rev() {
                        let (at, path, was_stashed) = done[index];
                        if !(is_in(path, from) || is_in(path, to)) {
                            continue;
                        }
                        let undone = self.place(path).is_ok_and(|place| {
                            let transfer = if was_stashed {
                                self.take(place, ITEMS_DIR_NAME, at)
                            } else {
                                self.give(place, WRITTEN_DIR_NAME, at)
                            };
                            transfer.run().is_ok()
                        });
                        if undone {
                            done.remove(index);
                            out.restored.remove(path);
                            out.removed.remove(path);
                            left.insert(at);
                        }
                    }
                    blocked.extend([from.clone(), to.clone()]);
                }
                UndoStep::RemovedDir { path } => {
                    if !is_blocked(path)
                        && let Ok(place) = self.place(path)
                        && !exists(&place)
                    {
                        stays = fs::create_dir_all(place).is_err();
                    }
                }
            }
            faults::may_crash();
            if stays {
                out.not_done.insert(step.place_now().clone());
                left.insert(at);
            }
        }
        out.restored.retain(|path| exists(&self.root.join(path)));
        out.removed.retain(|path| !exists(&self.root.join(path)));
        let missing = missing.into_iter().map(|path| {
            moved_back.iter().fold(path, |path, (from, to)| {
                if is_in(&path, from) {
                    rebase(&path, from, to)
                } else {
                    path
                }
            })
        });
        out.not_done
            .extend(missing.filter(|path| !exists(&root.join(path))));
        for (_, step) in &steps {
            // What was there before did not come back.
            if let UndoStep::Wrote {
                path,
                instead_of: Some(_),
                ..
            } = step
                && out.removed.contains(path)
            {
                out.not_done.insert(path.clone());
            }
        }

        // The log does not tell where these belong.
        let mut lost: Vec<PathBuf> = Vec::new();
        for entry in fs::read_dir(self.dir.join(ITEMS_DIR_NAME))? {
            let entry = entry?;
            if maybe_cut_off.iter().any(|(_, copy)| *copy == entry.path()) {
                continue;
            }
            let name = entry.file_name();
            let at = name.to_str().and_then(|name| name.parse().ok());
            if !at.is_some_and(|at| left.contains(&at)) {
                lost.push(Path::new(ITEMS_DIR_NAME).join(name));
            }
        }
        if self.log.has_unreadable_lines {
            lost.push(PathBuf::from(STEPS_FILE_NAME));
        }
        if left.is_empty() && lost.is_empty() && maybe_cut_off.is_empty() {
            self.discard();
            return Ok(out);
        }
        let done = steps.iter().map(|(at, _)| *at);
        let _ = self.log.cancel(done.filter(|at| !left.contains(at)));
        let _ = self.log.append(&[Line::End(None)]);
        let old_dir = self.dir.clone();
        let mut dir = old_dir.clone();
        drop(self);
        if left.is_empty() {
            // It must not be in the way of the undo before.
            dir = retire(&dir);
        }
        out.not_done
            .extend(lost.iter().map(|path| dir.join(path).display().to_string()));
        out.not_done
            .extend(maybe_cut_off.into_iter().map(|(path, copy)| {
                let copy = copy
                    .strip_prefix(&old_dir)
                    .map_or(copy.clone(), |rest| dir.join(rest));
                format!("{path}（可能不完整，保存在 {}）", copy.display())
            }));
        Ok(out)
    }

    /// Takes out what step `at` wrote. `None` if that stays because it is something else now,
    /// `Some(false)` if there is nothing.
    fn take_written(
        &self,
        at: usize,
        place: PathBuf,
        fingerprint: &str,
        is_blocked: bool,
    ) -> Option<bool> {
        let is_written = |path: &Path| fingerprint_at(path).as_deref() == Some(fingerprint);
        let taken = self.stored(WRITTEN_DIR_NAME, at);
        if !exists(&taken) {
            if !exists(&place) {
                return Some(false);
            }
            if is_blocked || !is_written(&place) {
                return None;
            }
            self.take(place.clone(), WRITTEN_DIR_NAME, at).run().ok()?;
        }
        if is_written(&taken) {
            return Some(true);
        }
        // Somebody changed it in the last moment.
        let _ = self.give(place, WRITTEN_DIR_NAME, at).run();
        None
    }

    /// Brings a copy between volumes that was interrupted to an end. Returns the only copy of
    /// something if it may be cut off.
    fn settle(&self, at: usize, step: &UndoStep) -> Option<PathBuf> {
        let dir = match step {
            UndoStep::Stashed { .. } => ITEMS_DIR_NAME,
            UndoStep::Wrote { .. } => WRITTEN_DIR_NAME,
            UndoStep::Moved { .. } | UndoStep::RemovedDir { .. } => return None,
        };
        let place = self.place(step.path()).ok()?;
        // Checkpoints have what was written.
        let is_original = matches!(step, UndoStep::Stashed { .. });
        let taking = self.take(place.clone(), dir, at);
        let giving = self.give(place, dir, at);
        let is_left = taking.settle(is_original);
        if giving.settle(is_original && !exists(&giving.src)) {
            return Some(giving.partial);
        }
        is_left.then_some(taking.partial)
    }
}

pub(super) fn has_items(dir: &Path) -> bool {
    match fs::read_dir(dir.join(ITEMS_DIR_NAME)) {
        Ok(mut items) => items.next().is_some(),
        Err(err) => err.kind() != ErrorKind::NotFound,
    }
}

fn move_within(root: &Path, from: &str, to: &str) -> Result<(), HarnessError> {
    let (Some(from), Some(to)) = (place(root, from), place(root, to)) else {
        return Err(HarnessError::Agent(format!(
            "a link leads to `{from}` or `{to}`"
        )));
    };
    if is_same_entry(&from, &to) {
        return Ok(fs::rename(&from, &to)?);
    }
    remove_empty_tree(&to);
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    Ok(rename_to_free(&from, &to)?)
}

fn copy_permissions(from: &Path, to: &Path) {
    if let (Ok(from), Ok(meta)) = (fs::symlink_metadata(from), fs::symlink_metadata(to))
        && from.is_file()
        && meta.is_file()
    {
        let _ = fs::set_permissions(to, from.permissions());
    }
}
