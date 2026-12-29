//! Git calls that only read. A repository can name commands in its own settings, and whoever made
//! the repository wrote those; the user's own settings are trusted.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use crate::process_tree::ProcessTreeGuard;

/// Paths and patches are read back from the output, whatever the user configured for display.
pub const READABLE_OUTPUT: [&str; 6] = [
    "-c",
    "core.quotePath=false",
    "-c",
    "diff.mnemonicPrefix=false",
    "-c",
    "diff.noprefix=false",
];

/// Keep a patch free of what external programs make of it, and in the form that `git apply` reads.
pub const PLAIN_PATCH: [&str; 3] = ["--no-ext-diff", "--no-textconv", "--submodule=short"];

const SETTINGS_TIMEOUT: Duration = Duration::from_secs(30);

/// What Git does for a file without a merge driver, except that a file it cannot merge is a conflict.
const TEXT_MERGE: &str = "git merge-file -q --marker-size=%L %A %O %B || exit 1";

/// Prepares `git <args>` in `directory` so that it runs no command from the repository's settings
/// and contacts no remote. `args` starts with the subcommand and must not write.
///
/// Files under a filter that only the repository sets are compared as they are on disk.
pub fn read_only_git<I, S>(directory: &Path, args: I) -> io::Result<Command>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<OsString> = args
        .into_iter()
        .map(|arg| arg.as_ref().to_owned())
        .collect();
    let subcommand = args.first().and_then(|arg| arg.to_str()).unwrap_or("");
    let mut git = Command::new("git");
    git.current_dir(directory)
        .args(READABLE_OUTPUT)
        // Before Git 2.36 any other value names a command.
        .args(["-c", "core.fsmonitor="])
        .args(["-c", "log.showSignature=false"]);
    if subcommand != "rev-parse" {
        // `rev-parse --git-path hooks` has to name the real directory.
        git.args(["-c", "core.hooksPath=/dev/null"]);
    }
    if !ignores_file_contents(subcommand) {
        for (key, value) in overrides(&settings(directory)?) {
            if key.as_encoded_bytes().contains(&b'=') {
                // `-c` would set another key.
                return Err(io::Error::other(format!(
                    "the repository's Git setting `{}` cannot be switched off",
                    key.display()
                )));
            }
            let mut setting = key;
            setting.push("=");
            setting.push(value);
            git.arg("-c").arg(setting);
        }
    }

    let words = if subcommand == "stash" { 2 } else { 1 }.min(args.len());
    git.args(&args[..words]);
    let shows_patch = matches!(subcommand, "diff" | "show" | "log")
        || args.iter().take(2).eq(["stash", "show"].iter());
    if shows_patch {
        git.args(PLAIN_PATCH);
    }
    if shows_patch || subcommand == "status" {
        git.arg("--ignore-submodules=dirty");
    }
    git.args(&args[words..])
        .env("GIT_TERMINAL_PROMPT", "0")
        // Reads must not take `index.lock` from a write running next to them.
        .env("GIT_OPTIONAL_LOCKS", "0")
        // Wins over `protocol.*.allow`, which a repository can set. No protocol has an empty name.
        .env("GIT_ALLOW_PROTOCOL", ":")
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .stdin(Stdio::null());
    ProcessTreeGuard::configure_command(&mut git, true);
    Ok(git)
}

/// Whether the subcommand never filters, merges or shows a file, nor verifies a signature.
fn ignores_file_contents(subcommand: &str) -> bool {
    matches!(
        subcommand,
        "check-ignore"
            | "check-ref-format"
            | "config"
            | "diff-index"
            | "diff-tree"
            | "for-each-ref"
            | "ls-files"
            | "ls-tree"
            | "merge-base"
            | "remote"
            | "rev-list"
            | "rev-parse"
            | "show-ref"
            | "symbolic-ref"
            | "version"
            | "worktree"
    )
}

struct Setting {
    from_repository: bool,
    key: Vec<u8>,
    value: Vec<u8>,
}

fn settings(directory: &Path) -> io::Result<Vec<Setting>> {
    // An included file counts for the scope of the file that includes it.
    let scoped = list_settings(directory, &["--show-scope"])?;
    let (listed, has_scope) = match scoped {
        Some(listed) => (listed, true),
        // Git before 2.26 cannot tell whose a setting is.
        None => (
            list_settings(directory, &[])?
                .ok_or_else(|| io::Error::other("git config --list failed"))?,
            false,
        ),
    };
    let mut fields = listed.split(|byte| *byte == 0);
    let mut settings = Vec::new();
    loop {
        let from_repository = if has_scope {
            match fields.next() {
                None | Some(b"") => break,
                Some(scope) => !matches!(scope, b"system" | b"global" | b"command"),
            }
        } else {
            true
        };
        let Some(entry) = fields.next().filter(|entry| !entry.is_empty()) else {
            break;
        };
        let (key, value) = match entry.iter().position(|byte| *byte == b'\n') {
            Some(end) => (&entry[..end], &entry[end + 1..]),
            None => (entry, &b""[..]),
        };
        settings.push(Setting {
            from_repository,
            key: key.to_vec(),
            value: value.to_vec(),
        });
    }
    Ok(settings)
}

/// `None` if Git does not know an option.
fn list_settings(directory: &Path, options: &[&str]) -> io::Result<Option<Vec<u8>>> {
    let mut git = Command::new("git");
    git.current_dir(directory)
        .args(["config", "--list", "-z"])
        .args(options)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    ProcessTreeGuard::configure_command(&mut git, true);
    let mut child = git.spawn()?;
    let mut guard = ProcessTreeGuard::attach(&child);
    let (sender, received) = mpsc::channel();
    let pipes = (child.stdout.take(), child.stderr.take());
    std::thread::spawn(move || {
        let read = || -> io::Result<_> {
            let (mut listed, mut complaint) = (Vec::new(), Vec::new());
            if let (Some(mut stdout), Some(mut stderr)) = pipes {
                stdout.read_to_end(&mut listed)?;
                stderr.read_to_end(&mut complaint)?;
            }
            Ok((listed, complaint))
        };
        let _ = sender.send(read());
    });
    let Ok(read) = received.recv_timeout(SETTINGS_TIMEOUT) else {
        guard.terminate();
        child.wait()?;
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "git config --list timed out",
        ));
    };
    let (listed, complaint) = read?;
    let status = child.wait()?;
    match status.code() {
        Some(0) => Ok(Some(listed)),
        Some(129) => Ok(None),
        _ => Err(io::Error::other(
            String::from_utf8_lossy(&complaint).trim().to_owned(),
        )),
    }
}

/// The commands of one filter or merge driver: what the user set, and what the repository did.
#[derive(Default)]
struct Named {
    user: BTreeMap<Vec<u8>, Vec<u8>>,
    effective: BTreeMap<Vec<u8>, (bool, Vec<u8>)>,
}

fn overrides(settings: &[Setting]) -> Vec<(OsString, OsString)> {
    let mut groups: BTreeMap<(&[u8], &[u8]), Named> = BTreeMap::new();
    let mut extends_lfs = false;
    for setting in settings {
        let key = setting.key.as_slice();
        let Some(first) = key.iter().position(|byte| *byte == b'.') else {
            continue;
        };
        let last = key.iter().rposition(|byte| *byte == b'.').unwrap_or(first);
        let (section, variable) = (&key[..first], &key[last + 1..]);
        // Git LFS runs its extensions itself, also when the user set it up. A value of several
        // lines counts as one, and older versions ignore case.
        extends_lfs |= setting.from_repository
            && (key.to_ascii_lowercase().starts_with(b"lfs.extension.")
                || setting.value.contains(&b'\n'));
        let name = if first == last {
            &[][..]
        } else {
            &key[..last + 1]
        };
        match section {
            b"filter" | b"merge" | b"gpg" => {
                let group = groups.entry((section, name)).or_default();
                let value = setting.value.clone();
                if !setting.from_repository {
                    group.user.insert(variable.to_vec(), value.clone());
                }
                group
                    .effective
                    .insert(variable.to_vec(), (setting.from_repository, value));
            }
            _ => {}
        }
    }

    let mut overrides = Vec::new();
    for ((section, name), group) in groups {
        let mut set = |variable: &[u8], value: &[u8]| {
            let mut key = if name.is_empty() {
                [section, b"."].concat()
            } else {
                name.to_vec()
            };
            key.extend_from_slice(variable);
            overrides.push((os_string(&key), os_string(value)));
        };
        let mut switched_off = false;
        for (variable, (from_repository, value)) in &group.effective {
            let user = group.user.get(variable).map(Vec::as_slice);
            let default = match (section, variable.as_slice()) {
                (b"filter", b"clean" | b"smudge" | b"process") => {
                    let unsafe_lfs = extends_lfs && runs_lfs(value);
                    if !unsafe_lfs && (!from_repository || is_standard_lfs(variable, value)) {
                        continue;
                    }
                    let user = user.filter(|value| !(extends_lfs && runs_lfs(value)));
                    switched_off |= user.is_none();
                    set(variable, user.unwrap_or(b""));
                    continue;
                }
                // `true` keeps our version, a common setting that runs nothing.
                (b"merge", b"driver") if value != b"true" => TEXT_MERGE,
                (b"gpg", b"program") => match name {
                    b"gpg.x509." => "gpgsm",
                    b"gpg.ssh." => "ssh-keygen",
                    _ => "gpg",
                },
                _ => continue,
            };
            if *from_repository {
                set(variable, user.unwrap_or(default.as_bytes()));
            }
        }
        if switched_off {
            set(b"required", b"false");
        }
    }
    overrides
}

fn runs_lfs(command: &[u8]) -> bool {
    command.windows(3).any(|part| part == b"lfs")
}

/// What `git lfs install --local` writes, also with `--skip-smudge`.
fn is_standard_lfs(variable: &[u8], command: &[u8]) -> bool {
    match variable {
        b"clean" => command == b"git-lfs clean -- %f",
        b"smudge" => matches!(
            command,
            b"git-lfs smudge -- %f" | b"git-lfs smudge --skip -- %f"
        ),
        b"process" => matches!(
            command,
            b"git-lfs filter-process" | b"git-lfs filter-process --skip"
        ),
        _ => false,
    }
}

/// Settings are arbitrary bytes on Unix and UTF-8 on Windows.
fn os_string(bytes: &[u8]) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        OsStr::from_bytes(bytes).to_owned()
    }
    #[cfg(not(unix))]
    {
        OsString::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_and_values_of_several_lines_in_the_repository_switch_git_lfs_off() {
        let switches_off = |from_repository: bool, key: &str, value: &str| {
            let setting = |from_repository, key: &str, value: &str| Setting {
                from_repository,
                key: key.into(),
                value: value.into(),
            };
            let settings = [
                setting(false, "filter.lfs.process", "git-lfs filter-process"),
                setting(from_repository, key, value),
            ];
            let overrides = overrides(&settings);
            overrides.contains(&("filter.lfs.process".into(), "".into()))
        };
        assert!(switches_off(true, "lfs.extension.a.clean", "cat"));
        assert!(switches_off(true, "lfs.Extension.a.clean", "cat"));
        assert!(switches_off(true, "alias.a", "one\ntwo"));
        assert!(!switches_off(true, "alias.a", "one"));
        assert!(!switches_off(false, "alias.a", "one\ntwo"));
    }
}
