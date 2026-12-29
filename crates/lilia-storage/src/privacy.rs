//! Keeps other users of this computer out of a `LILIA_HOME`.

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::LiliaDataPaths;

const OTHERS: u32 = 0o007;
const GROUP: u32 = 0o070;
const GROUP_WRITES: u32 = 0o020;
const SET_GROUP: u32 = 0o2000;
const STICKY: u32 = 0o1000;

/// Everything LiliaCode keeps directly in its home. Files being replaced are named `.<name>.tmp` or
/// `<name>.tmp`.
const OWN_ENTRIES: &[&str] = &[
    ".claude",
    "agent",
    "agents",
    "appearance-settings.json",
    "appearance.theme",
    "artifacts",
    "browser-profile",
    "cache",
    "checkpoints",
    "command_isolation.json",
    "config",
    "db",
    "flow_settings.json",
    "main-window-state.json",
    "pending-prompts.json",
    "permission_rules.json",
    "plugins",
    "profiles",
    "providers.json",
    "remote",
    "rules.md",
    "run",
    "skills",
    "task_overrides.json",
    "view-state",
    "workspace",
    "workspace-layout.json",
    "worktrees",
];

/// Takes the access that comes with the usual defaults away. A home that was given to a group, or
/// closed to everyone else, on purpose stays open to that group. Some file systems and foreign
/// owners do not allow changes; the home is usable all the same.
pub(crate) fn protect(paths: &LiliaDataPaths) {
    let home = paths.home();
    let Some(mode) = mode_of(home) else {
        return;
    };
    let resolved = resolve(home);
    let usual = paths
        .user_home()
        .is_some_and(|user| resolved == resolve(&user.join(".lilia")));
    let user_home = paths
        .user_home()
        .is_some_and(|user| resolved == resolve(user));
    let closed_to_others = mode & OTHERS == 0;
    let given_to_group = !usual && mode & (GROUP_WRITES | SET_GROUP) != 0;
    let unwanted = if closed_to_others && mode & GROUP != 0 || given_to_group {
        OTHERS
    } else {
        GROUP | OTHERS
    };
    // Folders that serve more than LiliaCode keep their access.
    if mode & STICKY == 0 && !user_home && (usual || holds_nothing_else(home)) {
        withdraw(home, unwanted);
    }
    let lock = paths.writer_lock();
    if let Some(run) = lock.parent() {
        withdraw(run, unwanted);
    }
    withdraw(&lock, unwanted);
}

/// The folder itself, not a link to it.
fn resolve(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Whether a folder is empty except for what LiliaCode puts there. The lock is already in it.
fn holds_nothing_else(home: &Path) -> bool {
    let Ok(mut entries) = fs::read_dir(home) else {
        return false;
    };
    entries.all(|entry| {
        entry.is_ok_and(|entry| {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return false;
            };
            let own = |name: &str| OWN_ENTRIES.contains(&name);
            own(name)
                || name
                    .strip_suffix(".tmp")
                    .is_some_and(|name| own(name.strip_prefix('.').unwrap_or(name)))
                || is_left_by_system(name)
        })
    })
}

/// File systems and file managers put these into any folder.
fn is_left_by_system(name: &str) -> bool {
    [".DS_Store", ".directory", "lost+found"].contains(&name)
        || name.starts_with(".Trash-")
        || name.starts_with("._")
}

fn mode_of(path: &Path) -> Option<u32> {
    Some(fs::metadata(path).ok()?.permissions().mode() & 0o7777)
}

fn withdraw(path: &Path, access: u32) {
    if let Some(mode) = mode_of(path)
        && mode & access != 0
    {
        let _ = fs::set_permissions(path, Permissions::from_mode(mode & !access));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HomeWriter, WriterRole};

    fn start_in(paths: &LiliaDataPaths) -> (u32, u32) {
        let _writer = HomeWriter::acquire(paths, WriterRole::Desktop).unwrap();
        let run = mode_of(&paths.home().join("run")).unwrap();
        (mode_of(paths.home()).unwrap(), run & (GROUP | OTHERS))
    }

    fn folder(path: &Path, mode: u32) {
        fs::create_dir(path).unwrap();
        fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    }

    fn after_start(mode: u32) -> (u32, u32) {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        folder(&home, mode);
        start_in(&LiliaDataPaths::from_home(&home))
    }

    #[test]
    fn a_home_is_closed_to_others_but_stays_open_to_its_group() {
        assert_eq!(after_start(0o755), (0o700, 0));
        let (shared, run) = after_start(0o2775);
        assert_eq!((shared, run & OTHERS), (0o2770, 0));
        assert_ne!(run & GROUP, 0);
        assert_eq!(after_start(0o750).0, 0o750);
        assert_eq!(after_start(0o1777).0, 0o1777);
    }

    #[test]
    fn a_folder_that_holds_other_files_only_has_its_run_folder_closed() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("data");
        folder(&home, 0o755);
        fs::write(home.join("holiday.jpg"), "").unwrap();
        let paths = LiliaDataPaths::from_home(&home);
        assert_eq!(start_in(&paths), (0o755, 0));
        paths.ensure_layout().unwrap();
        assert_eq!(start_in(&paths), (0o755, 0));

        fs::remove_file(home.join("holiday.jpg")).unwrap();
        for name in [
            ".workspace-layout.json.tmp",
            "flow_settings.json.tmp",
            ".directory",
            ".Trash-1000",
            "._config",
        ] {
            fs::write(home.join(name), "").unwrap();
        }
        assert_eq!(start_in(&paths), (0o700, 0));
    }

    #[test]
    fn the_folder_of_the_user_is_recognised_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("user");
        folder(&user, 0o755);
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&user, &link).unwrap();
        let at = |home: &Path| LiliaDataPaths::resolve_with_env(home.to_str(), Some(user.clone()));
        assert_eq!(start_in(&at(&link)), (0o755, 0));

        folder(&user.join(".lilia"), 0o755);
        fs::write(user.join(".lilia/notes.txt"), "").unwrap();
        assert_eq!(start_in(&at(&link.join(".lilia"))), (0o700, 0));
    }
}
