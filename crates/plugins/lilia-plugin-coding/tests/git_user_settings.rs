//! The user's own settings stay in force while the app looks at a repository. A file of its own,
//! since the settings come from the environment of the process.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use lilia_plugin_coding::git_diff;
use lilia_plugin_workspace::WorkspaceSandbox;

fn git(root: &Path, args: &[&str]) {
    let status = Command::new("git").args(args).current_dir(root).status();
    assert!(status.unwrap().success(), "git {args:?}");
}

#[test]
fn filters_of_the_user_and_of_git_lfs_apply() {
    let temp = tempfile::tempdir().unwrap();
    let bin = temp.path().join("bin");
    let root = temp.path().join("repo");
    std::fs::create_dir(&bin).unwrap();
    std::fs::create_dir(&root).unwrap();
    let lfs = bin.join("git-lfs");
    std::fs::write(&lfs, "#!/bin/sh\nsed s/^/lfs-/\n").unwrap();
    std::fs::set_permissions(&lfs, PermissionsExt::from_mode(0o755)).unwrap();
    let user = temp.path().join("gitconfig");
    std::fs::write(
        &user,
        "[user]\nname = t\nemail = t@example.com\n\
         [filter \"up\"]\nclean = tr a-z A-Z\nrequired = true\n\
         [filter \"lfs\"]\nclean = git-lfs clean -- %f\nrequired = true\n",
    )
    .unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths([bin].into_iter().chain(std::env::split_paths(&path)));
    // SAFETY: this is the only test of the process, and nothing else runs yet.
    unsafe {
        std::env::set_var("PATH", path.unwrap());
        std::env::set_var("GIT_CONFIG_GLOBAL", &user);
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    }

    git(&root, &["init", "-q"]);
    let names = ["up.txt", "lfs.txt", "local.txt"];
    for name in names {
        std::fs::write(root.join(name), "old\n").unwrap();
    }
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "files"]);
    std::fs::write(
        root.join(".gitattributes"),
        "up.txt filter=up\nlfs.txt filter=lfs\nlocal.txt filter=mine\n",
    )
    .unwrap();
    git(
        &root,
        &["config", "filter.mine.clean", "git-lfs clean -- %f"],
    );
    for name in names {
        std::fs::write(root.join(name), "new\n").unwrap();
    }

    let sandbox = WorkspaceSandbox::new(&root).unwrap();
    let added = || -> Vec<String> {
        let diff = git_diff(&sandbox).unwrap().raw_diff;
        let lines = diff.lines().filter(|line| line.starts_with('+'));
        let lines = lines.filter(|line| !line.starts_with("+++"));
        lines.map(str::to_owned).collect()
    };
    assert_eq!(added(), ["+lfs-new", "+lfs-new", "+NEW"]);

    // The repository replaces the user's filter: the user's stays.
    git(&root, &["config", "filter.up.clean", "rev"]);
    assert_eq!(added(), ["+lfs-new", "+lfs-new", "+NEW"]);

    // Git LFS would run this command.
    git(&root, &["config", "lfs.extension.x.clean", "rev"]);
    assert_eq!(added(), ["+new", "+new", "+NEW"]);
}
