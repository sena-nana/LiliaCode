use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::TerminalError;

/// Resolves the isolation policy for the session issuing a command.
pub type CommandIsolationResolver = Arc<dyn Fn(Option<&str>) -> CommandIsolation + Send + Sync>;

/// OS-level isolation applied to commands started by the agent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandIsolation {
    #[default]
    Off,
    On(CommandIsolationSettings),
}

/// Access granted to isolated commands on top of the workspace root and the temp directory.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CommandIsolationSettings {
    pub network_allowed: bool,
    /// Paths writable in addition to the workspace root and temp directory. Missing paths are ignored.
    pub writable_paths: Vec<PathBuf>,
    /// Paths unreadable in addition to the built-in credential locations. Missing paths are ignored.
    pub hidden_paths: Vec<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationMechanism {
    Bubblewrap,
    SandboxExec,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationUnavailableReason {
    /// The platform has no supported mechanism.
    UnsupportedPlatform,
    /// The mechanism exists for this platform but is not installed.
    NotInstalled,
    /// The mechanism is installed but the system refuses to run it.
    NotPermitted,
}

/// Whether [`CommandIsolation::On`] can be honoured on this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationSupport {
    Available(IsolationMechanism),
    Unavailable(IsolationUnavailableReason),
}

impl IsolationSupport {
    pub fn is_available(self) -> bool {
        matches!(self, Self::Available(_))
    }
}

/// Reports whether command isolation works here. The first call probes the system; later calls
/// return the cached answer.
pub fn isolation_support() -> IsolationSupport {
    match platform_launcher() {
        Ok(launcher) => IsolationSupport::Available(launcher.mechanism),
        Err(reason) => IsolationSupport::Unavailable(reason),
    }
}

#[derive(Clone, Debug)]
struct Launcher {
    mechanism: IsolationMechanism,
    path: PathBuf,
}

#[cfg(target_os = "linux")]
fn platform_launcher() -> Result<Launcher, IsolationUnavailableReason> {
    static PROBE: OnceLock<Result<Launcher, IsolationUnavailableReason>> = OnceLock::new();
    PROBE
        .get_or_init(|| {
            let path = find_bwrap().ok_or(IsolationUnavailableReason::NotInstalled)?;
            let plan = IsolationPlan {
                rules: Vec::new(),
                network_allowed: false,
            };
            let argv = bwrap_arguments(
                &plan,
                Path::new("/"),
                path.as_os_str(),
                &["--version".into()],
            );
            probe(&path, argv)?;
            Ok(Launcher {
                mechanism: IsolationMechanism::Bubblewrap,
                path,
            })
        })
        .clone()
}

#[cfg(target_os = "linux")]
fn find_bwrap() -> Option<PathBuf> {
    let mut directories = vec![PathBuf::from("/usr/bin"), PathBuf::from("/usr/local/bin")];
    if let Some(path) = std::env::var_os("PATH") {
        directories.extend(std::env::split_paths(&path).filter(|dir| dir.is_absolute()));
    }
    directories
        .into_iter()
        .map(|dir| dir.join("bwrap"))
        .find(|candidate| candidate.is_file())
}

#[cfg(target_os = "macos")]
fn platform_launcher() -> Result<Launcher, IsolationUnavailableReason> {
    static PROBE: OnceLock<Result<Launcher, IsolationUnavailableReason>> = OnceLock::new();
    PROBE
        .get_or_init(|| {
            let path = PathBuf::from("/usr/bin/sandbox-exec");
            if !path.is_file() {
                return Err(IsolationUnavailableReason::NotInstalled);
            }
            let plan = IsolationPlan {
                rules: Vec::new(),
                network_allowed: false,
            };
            let argv = sandbox_exec_arguments(&plan, "/usr/bin/true".as_ref(), &[])
                .map_err(|_| IsolationUnavailableReason::NotPermitted)?;
            probe(&path, argv)?;
            Ok(Launcher {
                mechanism: IsolationMechanism::SandboxExec,
                path,
            })
        })
        .clone()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn platform_launcher() -> Result<Launcher, IsolationUnavailableReason> {
    Err(IsolationUnavailableReason::UnsupportedPlatform)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn probe(launcher: &Path, argv: Vec<OsString>) -> Result<(), IsolationUnavailableReason> {
    use std::process::Stdio;
    let status = Command::new(launcher)
        .args(argv)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match status {
        Ok(status) if status.success() => Ok(()),
        _ => Err(IsolationUnavailableReason::NotPermitted),
    }
}

/// Builds the command that runs `program` under isolation, or fails when this machine cannot
/// provide it.
pub(crate) fn isolated_command(
    workspace_root: &Path,
    cwd: &Path,
    program: &str,
    args: &[String],
    settings: &CommandIsolationSettings,
) -> Result<Command, TerminalError> {
    let launcher = platform_launcher().map_err(TerminalError::IsolationUnavailable)?;
    let plan = IsolationPlan::build(workspace_root, settings, &HostPaths::current())?;
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let argv = launcher_arguments(&plan, cwd, program.as_ref(), &args)?;
    let mut command = Command::new(launcher.path);
    command.args(argv);
    Ok(command)
}

#[cfg(target_os = "macos")]
fn launcher_arguments(
    plan: &IsolationPlan,
    _cwd: &Path,
    program: &std::ffi::OsStr,
    args: &[OsString],
) -> Result<Vec<OsString>, TerminalError> {
    sandbox_exec_arguments(plan, program, args)
}

#[cfg(not(target_os = "macos"))]
fn launcher_arguments(
    plan: &IsolationPlan,
    cwd: &Path,
    program: &std::ffi::OsStr,
    args: &[OsString],
) -> Result<Vec<OsString>, TerminalError> {
    Ok(bwrap_arguments(plan, cwd, program, args))
}

struct HostPaths {
    home: Option<PathBuf>,
    lilia_home: Option<PathBuf>,
    temp_dirs: Vec<PathBuf>,
}

impl HostPaths {
    fn current() -> Self {
        let absolute = |key: &str| {
            std::env::var_os(key)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        let home = absolute("HOME");
        let lilia_home =
            absolute("LILIA_HOME").or_else(|| home.as_ref().map(|dir| dir.join(".lilia")));
        Self {
            home,
            lilia_home,
            temp_dirs: vec![PathBuf::from("/tmp"), std::env::temp_dir()],
        }
    }

    fn hidden_candidates(&self) -> Vec<PathBuf> {
        const IN_HOME: &[&str] = &[
            ".ssh",
            ".aws",
            ".gnupg",
            ".azure",
            ".kube",
            ".netrc",
            ".git-credentials",
            ".docker",
            ".config/gh",
            ".config/gcloud",
            ".cargo/credentials",
            ".cargo/credentials.toml",
            ".local/share/keyrings",
            "Library/Keychains",
        ];
        const IN_LILIA_HOME: &[&str] = &["config", "db", "remote", "browser", "run"];
        // Sockets that would let a command start work outside the isolation.
        const SERVICES: &[&str] = &[
            "/run/user",
            "/run/dbus",
            "/run/docker.sock",
            "/run/podman",
            "/run/containerd",
            "/var/run/docker.sock",
        ];
        let mut candidates: Vec<PathBuf> = SERVICES.iter().map(PathBuf::from).collect();
        if let Some(home) = &self.home {
            candidates.extend(IN_HOME.iter().map(|name| home.join(name)));
        }
        if let Some(lilia_home) = &self.lilia_home {
            candidates.extend(IN_LILIA_HOME.iter().map(|name| lilia_home.join(name)));
        }
        for temp in &self.temp_dirs {
            let Ok(entries) = std::fs::read_dir(temp) else {
                continue;
            };
            candidates.extend(entries.flatten().filter_map(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                (name.starts_with("tmux-") || name.starts_with("ssh-") || name == ".X11-unix")
                    .then(|| entry.path())
            }));
        }
        candidates
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PathAccess {
    Writable,
    Hidden,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PathRule {
    path: PathBuf,
    access: PathAccess,
    is_dir: bool,
}

/// Filesystem rules ordered from shallow to deep, so that applying them in sequence makes the
/// most specific rule win. Everything not mentioned is readable but not writable.
#[derive(Clone, Debug, PartialEq, Eq)]
struct IsolationPlan {
    rules: Vec<PathRule>,
    network_allowed: bool,
}

impl IsolationPlan {
    fn build(
        workspace_root: &Path,
        settings: &CommandIsolationSettings,
        host: &HostPaths,
    ) -> Result<Self, TerminalError> {
        let mut writable = vec![workspace_root.canonicalize()?];
        writable.extend(linked_worktree_git_dir(&writable[0]));
        let mut extra: Vec<&PathBuf> = host
            .temp_dirs
            .iter()
            .chain(&settings.writable_paths)
            .collect();
        extra.sort_by_key(|path| path.components().count());
        for candidate in extra {
            // An isolated command could have replaced a path below a writable root with a symlink
            // pointing elsewhere, so nothing below one is ever resolved into a new root.
            let below_writable = candidate.ancestors().skip(1).any(|ancestor| {
                ancestor
                    .canonicalize()
                    .is_ok_and(|dir| writable.iter().any(|root| dir.starts_with(root)))
            });
            if !below_writable && let Ok(path) = candidate.canonicalize() {
                writable.push(path);
            }
        }
        if let Some(root) = writable.iter().find(|path| path.parent().is_none()) {
            return Err(TerminalError::InvalidInput(format!(
                "commands cannot be isolated while `{}` is writable",
                root.display()
            )));
        }

        let mut candidates: Vec<(PathBuf, PathAccess)> = writable
            .into_iter()
            .map(|path| (path, PathAccess::Writable))
            .collect();
        candidates.extend(
            host.hidden_candidates()
                .iter()
                .chain(&settings.hidden_paths)
                .filter_map(|path| path.canonicalize().ok())
                .map(|path| (path, PathAccess::Hidden)),
        );
        candidates.sort_by_key(|(path, access)| (path.components().count(), *access));

        let mut rules: Vec<PathRule> = Vec::new();
        for (path, access) in candidates {
            let inherited = rules
                .iter()
                .rev()
                .find(|rule| path.starts_with(&rule.path))
                .map(|rule| rule.access);
            if inherited != Some(access) {
                let is_dir = path.is_dir();
                rules.push(PathRule {
                    path,
                    access,
                    is_dir,
                });
            }
        }
        Ok(Self {
            rules,
            network_allowed: settings.network_allowed,
        })
    }
}

/// Returns the repository directory a linked Git worktree stores its index and refs in.
///
/// The `.git` file is workspace content and therefore untrusted: the link only counts when the
/// repository side points back at this worktree.
fn linked_worktree_git_dir(root: &Path) -> Option<PathBuf> {
    let link = root.join(".git");
    if !link.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let target = std::fs::read_to_string(&link).ok()?;
    let target = root.join(target.strip_prefix("gitdir:")?.trim());
    let git_dir = target.canonicalize().ok()?;
    let back_link = std::fs::read_to_string(git_dir.join("gitdir")).ok()?;
    if git_dir.join(back_link.trim()).canonicalize().ok()? != link {
        return None;
    }
    let worktrees = git_dir.parent()?;
    let common = worktrees.parent()?;
    (worktrees.file_name()? == "worktrees"
        && common.join("HEAD").is_file()
        && common.join("objects").is_dir())
    .then(|| common.to_path_buf())
}

#[cfg(any(not(target_os = "macos"), test))]
fn bwrap_arguments(
    plan: &IsolationPlan,
    cwd: &Path,
    program: &std::ffi::OsStr,
    args: &[OsString],
) -> Vec<OsString> {
    // The process group is left alone (no `--new-session`) so killing it reaches the PID
    // namespace's first process, which takes every process inside down with it.
    let mut argv: Vec<OsString> = [
        "--unshare-user",
        "--unshare-pid",
        "--unshare-ipc",
        "--cap-drop",
        "ALL",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    if !plan.network_allowed {
        argv.push("--unshare-net".into());
    }
    let mut mount = |flag: &str, operands: &[&Path]| {
        argv.push(flag.into());
        argv.extend(operands.iter().map(|path| path.as_os_str().to_owned()));
    };
    mount("--ro-bind", &[Path::new("/"), Path::new("/")]);
    mount("--dev", &[Path::new("/dev")]);
    mount("--proc", &[Path::new("/proc")]);
    for rule in &plan.rules {
        match (rule.access, rule.is_dir) {
            (PathAccess::Writable, _) => mount("--bind", &[&rule.path, &rule.path]),
            (PathAccess::Hidden, true) => mount("--tmpfs", &[&rule.path]),
            (PathAccess::Hidden, false) => {
                mount("--ro-bind", &[Path::new("/dev/null"), &rule.path])
            }
        }
    }
    for rule in &plan.rules {
        if rule.access == PathAccess::Hidden && rule.is_dir {
            mount("--remount-ro", &[&rule.path]);
        }
    }
    mount("--chdir", &[cwd]);
    argv.push("--".into());
    argv.push(program.to_owned());
    argv.extend(args.iter().cloned());
    argv
}

#[cfg(target_os = "macos")]
fn sandbox_exec_arguments(
    plan: &IsolationPlan,
    program: &std::ffi::OsStr,
    args: &[OsString],
) -> Result<Vec<OsString>, TerminalError> {
    let mut argv: Vec<OsString> =
        vec!["-p".into(), sandbox_exec_profile(plan)?.into(), "--".into()];
    argv.push(program.to_owned());
    argv.extend(args.iter().cloned());
    Ok(argv)
}

/// Later rules override earlier ones in this profile language.
#[cfg(any(target_os = "macos", test))]
fn sandbox_exec_profile(plan: &IsolationPlan) -> Result<String, TerminalError> {
    let mut profile = String::from(
        "(version 1)\n\
         (allow default)\n\
         (deny appleevent-send)\n\
         (deny lsopen)\n\
         (deny file-write*)\n\
         (allow file-write* (literal \"/dev/null\") (literal \"/dev/zero\") \
         (literal \"/dev/tty\") (literal \"/dev/ptmx\") (literal \"/dev/dtracehelper\") \
         (subpath \"/dev/fd\") (regex #\"^/dev/ttys[0-9]+$\"))\n",
    );
    if !plan.network_allowed {
        profile.push_str("(deny network*)\n");
    }
    for rule in &plan.rules {
        let path = sandbox_exec_string(&rule.path)?;
        profile.push_str(&match rule.access {
            PathAccess::Writable => {
                format!("(allow file-write* file-read-data (subpath {path}))\n")
            }
            PathAccess::Hidden => format!(
                "(deny file-write* file-read-data (subpath {path}))\n\
                 (deny network-outbound (subpath {path}))\n"
            ),
        });
    }
    Ok(profile)
}

#[cfg(any(target_os = "macos", test))]
fn sandbox_exec_string(path: &Path) -> Result<String, TerminalError> {
    let text = path.to_str().ok_or_else(|| {
        TerminalError::InvalidInput(format!(
            "commands cannot be isolated with the non-UTF-8 path `{}`",
            path.display()
        ))
    })?;
    Ok(format!(
        "\"{}\"",
        text.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(path: &str, access: PathAccess, is_dir: bool) -> PathRule {
        PathRule {
            path: PathBuf::from(path),
            access,
            is_dir,
        }
    }

    #[test]
    fn profile_quotes_paths_so_they_cannot_add_rules() {
        let plan = IsolationPlan {
            rules: vec![
                rule(r#"/w/a") (allow default) (""#, PathAccess::Writable, true),
                rule(r"/w/back\slash", PathAccess::Hidden, true),
            ],
            network_allowed: true,
        };
        let profile = sandbox_exec_profile(&plan).expect("profile");
        assert!(profile.contains(r#"(subpath "/w/a\") (allow default) (\""))"#));
        assert!(profile.contains(r#"(subpath "/w/back\\slash")"#));
        assert!(!profile.contains("(deny network*)"));
    }

    #[test]
    fn bwrap_treats_the_command_as_operands() {
        let plan = IsolationPlan {
            rules: vec![rule("/w dir", PathAccess::Writable, true)],
            network_allowed: false,
        };
        let argv = bwrap_arguments(
            &plan,
            Path::new("/w dir"),
            "--share-net".as_ref(),
            &["--bind".into(), "a b".into()],
        );
        let separator = argv.iter().position(|arg| arg == "--").expect("separator");
        assert_eq!(argv[separator + 1..], ["--share-net", "--bind", "a b"]);
        let options = &argv[..separator];
        assert!(options.contains(&"--unshare-net".into()));
        assert!(
            options
                .windows(3)
                .any(|args| args == ["--bind", "/w dir", "/w dir"])
        );
    }

    #[test]
    fn plan_lets_the_most_specific_path_win_and_hides_credentials() {
        let base = tempfile::tempdir().expect("tempdir");
        let home = base.path().canonicalize().expect("canonical");
        for dir in [".ssh", ".lilia/config", ".lilia/skills", ".cargo"] {
            std::fs::create_dir_all(home.join(dir)).expect("dir");
        }
        std::fs::write(home.join(".cargo/credentials.toml"), "").expect("file");
        let host = HostPaths {
            home: Some(home.clone()),
            lilia_home: Some(home.join(".lilia")),
            temp_dirs: Vec::new(),
        };
        let plan =
            IsolationPlan::build(&home, &CommandIsolationSettings::default(), &host).expect("plan");
        let access = |path: &str| {
            let path = home.join(path);
            plan.rules
                .iter()
                .rev()
                .find(|rule| path.starts_with(&rule.path))
                .map(|rule| rule.access)
        };
        assert_eq!(access("project"), Some(PathAccess::Writable));
        assert_eq!(access(".lilia/skills"), Some(PathAccess::Writable));
        for hidden in [".ssh/id", ".lilia/config/x", ".cargo/credentials.toml"] {
            assert_eq!(access(hidden), Some(PathAccess::Hidden), "{hidden}");
        }

        let root =
            IsolationPlan::build(Path::new("/"), &CommandIsolationSettings::default(), &host);
        assert!(root.is_err());
    }
}
