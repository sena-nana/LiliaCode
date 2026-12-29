use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::{MAX_CHECKPOINT_FILE_BYTES, sha256_hex};

pub(super) fn is_in_any(path: &str, dirs: &HashSet<&Path>) -> bool {
    Path::new(path).ancestors().any(|path| dirs.contains(path))
}

/// A name to show for any path. Parts that are not text are written like `\xff`.
pub(super) fn shown(path: &Path) -> String {
    let name = slashed(path).unwrap_or_else(|| {
        let parts: Vec<String> = path.components().map(shown_part).collect();
        parts.join("/")
    });
    if name.starts_with('\\') {
        // It is not an absolute path.
        format!("./{name}")
    } else {
        name
    }
}

fn shown_part(part: Component<'_>) -> String {
    let mut out = String::new();
    for chunk in part.as_os_str().as_encoded_bytes().utf8_chunks() {
        out.push_str(chunk.valid());
        for byte in chunk.invalid() {
            out.push_str(&format!("\\x{byte:02x}"));
        }
    }
    out
}

/// `None` for a name that is not text.
pub(super) fn slashed(path: &Path) -> Option<String> {
    let parts: Option<Vec<&str>> = path
        .components()
        .map(|part| part.as_os_str().to_str())
        .collect();
    Some(parts?.join("/"))
}

pub(super) fn is_in(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir)
        .is_some_and(|rest| dir.is_empty() || rest.is_empty() || rest.starts_with('/'))
}

pub(super) fn overlap(a: impl AsRef<Path>, b: impl AsRef<Path>) -> bool {
    let (a, b) = (a.as_ref(), b.as_ref());
    a.starts_with(b) || b.starts_with(a)
}

/// `path`, which is in `old`, as it is called when `old` is called `new`.
pub(super) fn rebase(path: &str, old: &str, new: &str) -> String {
    format!("{new}{}", &path[old.len()..])
}

/// What `path` is called when `old` is called `new`.
pub(super) fn renamed(path: &str, old: &str, new: &str) -> String {
    if is_in(path, old) {
        rebase(path, old, new)
    } else {
        path.to_owned()
    }
}

/// The place of `rel` in the workspace, unless a link leads there.
pub(super) fn place(root: &Path, rel: &str) -> Option<PathBuf> {
    let mut path = root.to_path_buf();
    let mut parts = Path::new(rel).components().peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(part) = part else {
            return None;
        };
        path.push(part);
        if parts.peek().is_some()
            && fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink())
        {
            return None;
        }
    }
    Some(path)
}

pub(super) fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

pub(super) fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// Whether both are names of one entry, as `a` and `A` or two spellings of `é` are on some systems.
#[cfg(unix)]
pub(super) fn is_same_entry(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let id = |meta: &fs::Metadata| (meta.dev(), meta.ino());
    let (Ok(a_meta), Ok(b_meta)) = (fs::symlink_metadata(a), fs::symlink_metadata(b)) else {
        return false;
    };
    let dir_id = |path: &Path| Some(id(&fs::metadata(path.parent()?).ok()?));
    if id(&a_meta) != id(&b_meta) || dir_id(a).is_none() || dir_id(a) != dir_id(b) {
        return false;
    }
    let (Some(a_name), Some(b_name)) = (a.file_name(), b.file_name()) else {
        return false;
    };
    // Hard links are entries of their own.
    a_name == b_name
        || a_meta.nlink() == 1
        || a.parent()
            .is_some_and(|dir| !lists_both(dir, a_name, b_name))
}

/// Whether both are names of one entry, as `a` and `A` are on some systems.
#[cfg(not(unix))]
pub(super) fn is_same_entry(a: &Path, b: &Path) -> bool {
    let (Some(a_name), Some(b_name)) = (a.file_name(), b.file_name()) else {
        return false;
    };
    let lower = |name: &OsStr| name.to_string_lossy().to_lowercase();
    if lower(a_name) != lower(b_name) || !exists(a) || !exists(b) {
        return false;
    }
    let dir = |path: &Path| path.parent().and_then(|dir| fs::canonicalize(dir).ok());
    let (Some(a_dir), Some(b_dir)) = (dir(a), dir(b)) else {
        return false;
    };
    a_dir == b_dir && (a_name == b_name || !lists_both(&a_dir, a_name, b_name))
}

/// `true` if `dir` cannot be read.
fn lists_both(dir: &Path, a: &OsStr, b: &OsStr) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return true;
    };
    let names: HashSet<OsString> = entries.flatten().map(|entry| entry.file_name()).collect();
    names.contains(a) && names.contains(b)
}

/// Everything at or in `path` that is not a directory.
pub(super) fn files_in(path: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut stack = vec![path.to_path_buf()];
    while let Some(path) = stack.pop() {
        if fs::symlink_metadata(&path)?.is_dir() {
            for entry in fs::read_dir(&path)? {
                stack.push(entry?.path());
            }
        } else {
            files.push(path);
        }
    }
    Ok(files)
}

/// The directories in and at `dir`, the outer ones first, if there is nothing else in it.
pub(super) fn empty_tree(dir: &Path) -> Option<Vec<PathBuf>> {
    let mut dirs = vec![dir.to_path_buf()];
    let mut next = 0;
    while next < dirs.len() {
        if !is_real_dir(&dirs[next]) {
            return None;
        }
        for entry in fs::read_dir(&dirs[next]).ok()? {
            dirs.push(entry.ok()?.path());
        }
        next += 1;
    }
    Some(dirs)
}

pub(super) fn remove_empty_tree(dir: &Path) -> bool {
    empty_tree(dir).is_some_and(|dirs| dirs.iter().rev().all(|dir| fs::remove_dir(dir).is_ok()))
}

/// Moves `src` to `dst` unless something is there.
pub(super) fn rename_to_free(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        use rustix::io::Errno;
        match renameat_with(CWD, src, CWD, dst, RenameFlags::NOREPLACE) {
            // Not every file system knows it.
            Err(Errno::INVAL | Errno::NOSYS | Errno::NOTSUP) => {}
            result => return Ok(result?),
        }
    }
    #[cfg(windows)]
    return move_file(src, dst);
    #[cfg(not(windows))]
    {
        if exists(dst) {
            return Err(ErrorKind::AlreadyExists.into());
        }
        fs::rename(src, dst)
    }
}

/// `std::fs::rename` replaces files.
#[cfg(windows)]
pub(super) fn move_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
    }
    let wide =
        |path: &Path| -> Vec<u16> { path.as_os_str().encode_wide().chain(Some(0)).collect() };
    let (from, to) = (wide(src), wide(dst));
    // Otherwise the new name could be lost in a power failure.
    const MOVEFILE_WRITE_THROUGH: u32 = 8;
    // SAFETY: both are strings that end with a zero and live until the call returns.
    match unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } {
        0 => Err(std::io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Moves something, also to another volume. It is whole in one of the places at any time, and
/// under a name from which [`Self::settle`] finds it after a crash.
pub(super) struct Transfer {
    pub(super) src: PathBuf,
    pub(super) dst: PathBuf,
    /// Next to `src`, where nobody changes it while it is copied.
    pub(super) aside: PathBuf,
    /// Next to `dst`, until the copy is complete.
    pub(super) partial: PathBuf,
}

impl Transfer {
    pub(super) fn run(&self) -> std::io::Result<()> {
        if let Some(parent) = self.dst.parent() {
            fs::create_dir_all(parent)?;
        }
        let renamed = match faults::is_other_volume() {
            true => Err(ErrorKind::CrossesDevices.into()),
            false => rename_to_free(&self.src, &self.dst),
        };
        match renamed {
            Err(err) if err.kind() == ErrorKind::CrossesDevices => {}
            result => return result,
        }
        if exists(&self.dst) {
            return Err(ErrorKind::AlreadyExists.into());
        }
        rename_to_free(&self.src, &self.aside)?;
        faults::may_crash();
        if let Err(err) = self.copy() {
            let _ = remove_tree(&self.partial);
            rename_to_free(&self.aside, &self.src)?;
            return Err(err);
        }
        let _ = remove_tree(&self.aside);
        Ok(())
    }

    fn copy(&self) -> std::io::Result<()> {
        sync_parent(&self.aside)?;
        copy_tree(&self.aside, &self.partial)?;
        faults::may_crash();
        sync_parent(&self.partial)?;
        rename_to_free(&self.partial, &self.dst)?;
        faults::may_crash();
        sync_parent(&self.dst)
    }

    /// Brings one that was interrupted to its end or back to its beginning. `is_only_copy` tells
    /// that nothing else has what is in `partial` when the original is gone. Returns whether that
    /// is left: somebody may have removed `aside`, so nothing tells whether it is whole.
    pub(super) fn settle(&self, is_only_copy: bool) -> bool {
        if !exists(&self.aside) {
            let is_left = is_only_copy
                && exists(&self.partial)
                && !is_part_of(&self.partial, &self.dst)
                && !is_part_of(&self.partial, &self.src);
            if !is_left {
                let _ = remove_tree(&self.partial);
            }
            return is_left;
        }
        let is_complete = !exists(&self.partial) && is_part_of(&self.aside, &self.dst);
        let _ = remove_tree(&self.partial);
        let is_back = || rename_to_free(&self.aside, &self.src).is_ok();
        if is_complete || !is_back() && self.copy().is_ok() {
            let _ = remove_tree(&self.aside);
        }
        false
    }
}

/// Makes sure that a new name in the directory of `path` outlasts a power failure.
pub(super) fn sync_parent(path: &Path) -> std::io::Result<()> {
    path.parent().map_or(Ok(()), sync_dir)
}

fn sync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    match File::open(dir)?.sync_all() {
        // Not every file system can do that for directories.
        Err(err) if matches!(err.kind(), ErrorKind::InvalidInput | ErrorKind::Unsupported) => {}
        result => result?,
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// Whether `whole` has everything that `part` has.
pub(super) fn is_part_of(part: &Path, whole: &Path) -> bool {
    let (Ok(a), Ok(b)) = (fs::symlink_metadata(part), fs::symlink_metadata(whole)) else {
        return false;
    };
    if a.is_dir() && b.is_dir() {
        return fs::read_dir(part).is_ok_and(|mut entries| {
            entries.all(|entry| {
                entry.is_ok_and(|entry| is_part_of(&entry.path(), &whole.join(entry.file_name())))
            })
        });
    }
    if a.is_file() && b.is_file() {
        return a.len() == b.len() && have_same_content(part, whole).unwrap_or(false);
    }
    a.is_symlink() && b.is_symlink() && fs::read_link(part).ok() == fs::read_link(whole).ok()
}

/// Only for what is in the store, or a copy of that.
pub(super) fn remove_tree(path: &Path) -> std::io::Result<()> {
    if !is_real_dir(path) {
        return fs::remove_file(path);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::symlink_metadata(path)?.permissions().mode();
        fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o700))?;
    }
    for entry in fs::read_dir(path)? {
        remove_tree(&entry?.path())?;
    }
    fs::remove_dir(path)
}

/// Copies and compares.
pub(super) fn copy_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.is_dir() {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_tree(&entry.path(), &dst.join(entry.file_name()))?;
        }
        sync_dir(dst)?;
        fs::set_permissions(dst, meta.permissions())
    } else if meta.is_file() {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut copy = File::create_new(dst)?;
        std::io::copy(&mut File::open(src)?, &mut copy)?;
        if let Ok(modified) = meta.modified() {
            let _ = copy.set_modified(modified);
        }
        copy.sync_all()?;
        fs::set_permissions(dst, meta.permissions())?;
        if have_same_content(src, dst)? {
            Ok(())
        } else {
            Err(std::io::Error::other("the copy differs"))
        }
    } else if meta.file_type().is_symlink() {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        make_link(&fs::read_link(src)?, dst)
    } else {
        Err(ErrorKind::Unsupported.into())
    }
}

fn have_same_content(a: &Path, b: &Path) -> std::io::Result<bool> {
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    let (mut from_a, mut from_b) = (vec![0; 1 << 16], vec![0; 1 << 16]);
    loop {
        let len = a.read(&mut from_a)?;
        if len == 0 {
            return Ok(b.read(&mut from_b)? == 0);
        }
        if let Err(err) = b.read_exact(&mut from_b[..len]) {
            return match err.kind() {
                ErrorKind::UnexpectedEof => Ok(false),
                _ => Err(err),
            };
        }
        if from_a[..len] != from_b[..len] {
            return Ok(false);
        }
    }
}

pub(super) fn make_link(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    {
        let leads_to = link.parent().unwrap_or(link).join(target);
        if leads_to.is_dir() {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        }
    }
}

/// What a file or link holds.
pub(super) enum Content {
    /// With its hash.
    File(Vec<u8>, String),
    /// Too large to be read; the copy in the checkpoint.
    Kept(PathBuf),
    Link(String),
    /// Nobody has it. This tells whether it is still there.
    Lost(String),
}

impl Content {
    pub(super) fn is_at(&self, path: &Path) -> bool {
        match self {
            Self::File(bytes, _) => {
                fs::symlink_metadata(path)
                    .is_ok_and(|meta| meta.is_file() && meta.len() == bytes.len() as u64)
                    && fs::read(path).is_ok_and(|now| now == *bytes)
            }
            Self::Kept(_) | Self::Link(_) => fingerprint_at(path) == Some(self.fingerprint()),
            Self::Lost(state) => {
                fs::symlink_metadata(path).is_ok_and(|meta| file_state(&meta) == *state)
            }
        }
    }

    pub(super) fn fingerprint(&self) -> String {
        match self {
            Self::File(_, sha256) => sha256.clone(),
            Self::Kept(copy) => fingerprint_at(copy).unwrap_or_default(),
            Self::Link(target) => link_fingerprint(target),
            Self::Lost(state) => state.clone(),
        }
    }

    /// Makes `path`, where nothing is.
    pub(super) fn write(&self, path: &Path) -> std::io::Result<()> {
        match self {
            Self::File(bytes, _) => {
                let mut file = File::create_new(path)?;
                file.write_all(bytes)?;
                file.sync_all()
            }
            Self::Kept(copy) => copy_tree(copy, path),
            Self::Link(target) => make_link(Path::new(target), path),
            Self::Lost(_) => Err(ErrorKind::NotFound.into()),
        }
    }
}

/// Like [`Content::fingerprint`]; `None` if `path` is something else.
pub(super) fn fingerprint_at(path: &Path) -> Option<String> {
    read_fingerprint(path, &fs::symlink_metadata(path).ok()?)
}

fn read_fingerprint(path: &Path, meta: &fs::Metadata) -> Option<String> {
    if meta.is_file() {
        return if meta.len() <= MAX_CHECKPOINT_FILE_BYTES {
            fs::read(path).ok().map(|bytes| sha256_hex(&bytes))
        } else {
            Some(file_state(meta))
        };
    }
    let target = fs::read_link(path).ok()?;
    Some(link_fingerprint(target.to_str()?))
}

/// What a file or link holds now.
#[derive(Clone)]
pub(super) struct Now {
    pub(super) len: u64,
    /// See [`fingerprint_at`].
    pub(super) content: String,
    /// See [`file_state`]. Checkpoints name files by it whose content they did not read.
    pub(super) state: String,
}

impl Now {
    pub(super) fn is_in(&self, fingerprints: &HashSet<String>) -> bool {
        fingerprints.contains(&self.content) || fingerprints.contains(&self.state)
    }

    pub(super) fn has(&self, fingerprint: &str) -> bool {
        self.content == fingerprint || self.state == fingerprint
    }
}

/// Looks at each file once, and reads it only for its content. Compares two files only once.
#[derive(Default)]
pub(super) struct Contents {
    seen: RefCell<HashMap<PathBuf, Option<Seen>>>,
    compared: RefCell<HashMap<[PathBuf; 2], bool>>,
}

struct Seen {
    meta: fs::Metadata,
    now: OnceCell<Option<Now>>,
}

impl Contents {
    pub(super) fn at(&self, path: &Path) -> Option<Now> {
        self.see(path, |seen| {
            let read = || {
                Some(Now {
                    len: seen.meta.len(),
                    content: read_fingerprint(path, &seen.meta)?,
                    state: file_state(&seen.meta),
                })
            };
            seen.now.get_or_init(read).clone()
        })?
    }

    pub(super) fn len(&self, path: &Path) -> Option<u64> {
        self.see(path, |seen| seen.meta.len())
    }

    /// Whether both files are known to hold the same bytes.
    pub(super) fn are_equal(&self, a: &Path, b: &Path) -> bool {
        let mut pair = [a.to_path_buf(), b.to_path_buf()];
        pair.sort();
        let mut compared = self.compared.borrow_mut();
        *compared
            .entry(pair)
            .or_insert_with(|| have_same_content(a, b).unwrap_or(false))
    }

    fn see<T>(&self, path: &Path, look: impl FnOnce(&Seen) -> T) -> Option<T> {
        if let Some(seen) = self.seen.borrow().get(path) {
            return seen.as_ref().map(look);
        }
        let seen = fs::symlink_metadata(path).ok().map(|meta| Seen {
            meta,
            now: OnceCell::new(),
        });
        let out = seen.as_ref().map(look);
        self.seen.borrow_mut().insert(path.to_path_buf(), seen);
        out
    }
}

/// Not the same after a file was changed.
pub(super) fn file_state(meta: &fs::Metadata) -> String {
    state_of(meta.len(), meta.modified().ok())
}

pub(super) fn state_of(len: u64, modified: Option<SystemTime>) -> String {
    let modified = modified.unwrap_or(UNIX_EPOCH);
    let modified = modified.duration_since(UNIX_EPOCH).unwrap_or_default();
    format!("{len} bytes of {}", modified.as_nanos())
}

pub(super) fn link_fingerprint(target: &str) -> String {
    format!("link to {target}")
}

/// The directory that recorded paths are relative to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Root {
    pub(super) path: PathBuf,
    /// Birth time and number, by which it is found again after it was renamed.
    #[serde(default)]
    id: Option<(u64, u64)>,
}

impl Root {
    pub(super) fn of(path: &Path) -> Self {
        let id = fs::metadata(path).ok().and_then(|meta| {
            #[cfg(unix)]
            let number = std::os::unix::fs::MetadataExt::ino(&meta);
            #[cfg(not(unix))]
            let number = 0;
            let created = meta.created().ok()?.duration_since(UNIX_EPOCH).ok()?;
            Some((created.as_nanos() as u64, number))
        });
        Self {
            path: path.to_path_buf(),
            id,
        }
    }

    pub(super) fn is(&self, path: &Path) -> bool {
        self.path == path || self.id.is_some() && self.id == Self::of(path).id
    }
}

/// Where tests interrupt an undo.
#[cfg(not(test))]
pub(super) mod faults {
    pub(in super::super) fn may_crash() {}

    pub(in super::super) fn is_other_volume() -> bool {
        false
    }

    pub(in super::super) fn full_disk_after(_len: usize) -> Option<usize> {
        None
    }
}

#[cfg(test)]
pub(super) mod faults {
    use std::cell::Cell;

    thread_local! {
        /// How many more times [`may_crash`] returns.
        pub(in super::super) static CRASH_IN: Cell<Option<u32>> = const { Cell::new(None) };
        pub(in super::super) static IS_OTHER_VOLUME: Cell<bool> = const { Cell::new(false) };
        /// How many more bytes the log of an undo can take.
        pub(in super::super) static FREE_SPACE: Cell<Option<usize>> = const { Cell::new(None) };
    }

    pub(in super::super) fn may_crash() {
        if let Some(left) = CRASH_IN.get() {
            CRASH_IN.set(left.checked_sub(1));
            assert!(left > 0, "crash");
        }
    }

    pub(in super::super) fn is_other_volume() -> bool {
        IS_OTHER_VOLUME.get()
    }

    /// How much of a write still fits, if not all of it.
    pub(in super::super) fn full_disk_after(len: usize) -> Option<usize> {
        let free = FREE_SPACE.get()?;
        FREE_SPACE.set(Some(free.saturating_sub(len)));
        (len > free).then_some(free)
    }
}
