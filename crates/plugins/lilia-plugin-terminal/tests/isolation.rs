#![cfg(any(target_os = "linux", target_os = "macos"))]

mod support;

use std::net::TcpListener;
use std::path::Path;
use std::sync::Arc;

use lilia_plugin_terminal::{
    CommandIsolation, CommandIsolationSettings, TerminalPluginConfig, isolation_support,
};
use serde_json::{Value, json};
use support::{approved, run, unapproved};
use tempfile::{TempDir, tempdir_in};

/// Outside the temp directory, which isolated commands may write to.
fn untemp_dir() -> TempDir {
    tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir")
}

fn sh(config: &TerminalPluginConfig, script: &str) -> Value {
    run(
        config,
        &approved(
            "session-a",
            "terminal.exec",
            json!({ "program": "sh", "args": ["-c", script] }),
        ),
    )
    .expect("exec")
}

fn isolated(root: &Path, settings: CommandIsolationSettings) -> TerminalPluginConfig {
    TerminalPluginConfig::new(root).with_isolation(CommandIsolation::On(settings))
}

macro_rules! require_isolation {
    () => {
        if !isolation_support().is_available() {
            eprintln!("skipped: {:?}", isolation_support());
            return;
        }
    };
}

#[test]
fn unsupported_isolation_refuses_to_run_the_command() {
    if isolation_support().is_available() {
        return;
    }
    let root = untemp_dir();
    let config = isolated(root.path(), CommandIsolationSettings::default());
    for tool in ["terminal.exec", "terminal.start"] {
        let input = json!({ "program": "touch", "args": ["ran"] });
        let error = run(&config, &approved("session-a", tool, input)).expect_err(tool);
        assert_eq!(error.code, "terminal.isolation_unavailable");
    }
    assert!(!root.path().join("ran").exists());
}

#[test]
fn writes_are_confined_to_the_workspace_temp_and_granted_paths() {
    require_isolation!();
    let base = untemp_dir();
    let path = |name: &str| base.path().join(name);
    for name in ["work space/.git", "work space/sub", "granted", "outside"] {
        std::fs::create_dir_all(path(name)).unwrap();
    }
    std::os::unix::fs::symlink(path("granted"), path("granted-link")).unwrap();
    std::os::unix::fs::symlink(path("outside"), path("work space/escape")).unwrap();
    let config = isolated(
        &path("work space"),
        CommandIsolationSettings {
            writable_paths: vec![path("granted-link"), path("work space/escape")],
            ..Default::default()
        },
    );
    let result = sh(
        &config,
        "echo in > file && echo git > .git/HEAD && echo ok > ../granted/file \
         && t=$(mktemp) && rm \"$t\" && echo allowed; \
         echo bad > ../outside/file; echo bad > escape/file; exit 7",
    );
    assert_eq!(result["stdout"], "allowed\n", "{result}");
    assert_eq!(result["exit_code"], 7);
    assert!(path("granted/file").exists() && path("work space/.git/HEAD").exists());
    assert!(!path("outside/file").exists());

    let cwd = run(
        &config,
        &approved(
            "session-a",
            "terminal.exec",
            json!({ "program": "pwd", "cwd": "sub" }),
        ),
    )
    .expect("pwd");
    let expected = path("work space/sub").canonicalize().unwrap();
    assert_eq!(cwd["stdout"], format!("{}\n", expected.display()));
}

#[test]
fn hidden_paths_are_unreadable_even_next_to_a_visible_workspace() {
    require_isolation!();
    let base = untemp_dir();
    let home = base.path().join("home");
    let workspace = home.join("worktrees/one");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(home.join("key"), "TOPSECRET").unwrap();
    std::fs::write(base.path().join("token"), "TOPSECRET").unwrap();
    std::fs::write(workspace.join("readme"), "visible").unwrap();
    let _service = std::os::unix::net::UnixListener::bind(base.path().join("socket")).unwrap();
    let config = isolated(
        &workspace,
        CommandIsolationSettings {
            hidden_paths: vec![home, base.path().join("token"), base.path().join("socket")],
            ..Default::default()
        },
    );
    let result = sh(
        &config,
        "cat readme; cat ../../key; cat ../../../token; echo x > ../../new; \
         test -S ../../../socket && echo service",
    );
    assert_eq!(result["stdout"], "visible", "{result}");
}

#[test]
fn linked_worktrees_can_commit_but_forged_links_grant_nothing() {
    require_isolation!();
    let git = |dir: &Path, args: &[&str]| {
        std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .output()
            .is_ok_and(|output| output.status.success())
    };
    let base = untemp_dir();
    let repo = base.path().join("repo");
    let tree = base.path().join("tree");
    std::fs::create_dir(&repo).unwrap();
    if !git(&repo, &["init"]) {
        return;
    }
    assert!(git(&repo, &["commit", "--allow-empty", "-m", "root"]));
    assert!(git(&repo, &["worktree", "add", tree.to_str().unwrap()]));

    let commit = "git -c user.name=t -c user.email=t@example.invalid -c commit.gpgsign=false commit -q --allow-empty -m x";
    let isolated_in = |root: &Path| isolated(root, CommandIsolationSettings::default());
    let result = sh(&isolated_in(&tree), commit);
    assert_eq!(result["exit_code"], 0, "{result}");

    let forged = base.path().join("forged");
    std::fs::create_dir(&forged).unwrap();
    std::fs::copy(tree.join(".git"), forged.join(".git")).unwrap();
    let result = sh(&isolated_in(&forged), commit);
    assert_ne!(result["exit_code"], 0, "{result}");
}

#[test]
fn network_is_reachable_only_when_allowed() {
    require_isolation!();
    if !Path::new("/bin/bash").exists() {
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let root = untemp_dir();
    let connect = |network_allowed| {
        let config = isolated(
            root.path(),
            CommandIsolationSettings {
                network_allowed,
                ..Default::default()
            },
        );
        run(
            &config,
            &approved(
                "session-a",
                "terminal.exec",
                json!({
                    "program": "/bin/bash",
                    "args": ["-c", format!("exec 3<>/dev/tcp/127.0.0.1/{port}")]
                }),
            ),
        )
        .expect("connect")["exit_code"]
            .as_i64()
    };
    assert_eq!(connect(true), Some(0));
    assert_ne!(connect(false), Some(0));
}

#[test]
fn started_shell_is_isolated_per_session_and_stops_with_everything_inside() {
    require_isolation!();
    let base = untemp_dir();
    let workspace = base.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let config =
        TerminalPluginConfig::new(&workspace).with_isolation_resolver(Arc::new(|session| {
            match session {
                Some("open") => CommandIsolation::Off,
                _ => CommandIsolation::On(CommandIsolationSettings::default()),
            }
        }));
    let start = |session| {
        run(
            &config,
            &approved(
                session,
                "terminal.start",
                json!({ "program": "sh", "wait_ms": 0 }),
            ),
        )
        .expect("start")["process_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let write = |session, id: &str, text: &str| {
        run(
            &config,
            &approved(
                session,
                "terminal.write",
                json!({ "process_id": id, "text": text }),
            ),
        )
        .expect("write");
    };
    let read = |session, id: &str| {
        run(
            &config,
            &unapproved(
                session,
                "terminal.read",
                json!({ "process_id": id, "wait_ms": 5_000 }),
            ),
        )
        .expect("read")["output"]
            .as_str()
            .unwrap()
            .to_owned()
    };

    let open = start("open");
    write("open", &open, "touch ../open && echo done\n");
    assert_eq!(read("open", &open), "done\n");
    assert!(base.path().join("open").exists());

    let closed = start("closed");
    write(
        "closed",
        &closed,
        "touch ../closed 2>/dev/null || echo refused\n",
    );
    assert_eq!(read("closed", &closed), "refused\n");
    assert!(!base.path().join("closed").exists());

    // Detached descendants keep appending; the file stops growing only if they died too.
    let beat = workspace.join("beat");
    write(
        "closed",
        &closed,
        "(while :; do echo x >> beat; sleep 0.05; done) >/dev/null 2>&1 & echo looping\n",
    );
    assert_eq!(read("closed", &closed), "looping\n");
    std::thread::sleep(std::time::Duration::from_millis(200));
    run(
        &config,
        &unapproved("closed", "terminal.stop", json!({ "process_id": closed })),
    )
    .expect("stop");
    let size = std::fs::metadata(&beat).unwrap().len();
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(std::fs::metadata(&beat).unwrap().len(), size);
}
