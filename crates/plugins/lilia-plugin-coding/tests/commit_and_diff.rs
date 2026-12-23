use std::path::Path;
use std::process::Command;

use lilia_plugin_coding::{git_commit_paths, git_diff_since};
use lilia_plugin_workspace::WorkspaceSandbox;

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn repository(files: &[&str]) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    git(dir, &["init", "-q"]);
    git(dir, &["config", "user.name", "t"]);
    git(dir, &["config", "user.email", "t@example.com"]);
    for file in files {
        std::fs::write(dir.join(file), b"\0before").unwrap();
    }
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "base"]);
    root
}

#[cfg(unix)]
#[test]
fn committing_a_link_does_not_commit_its_target() {
    let root = repository(&["target"]);
    let dir = root.path();
    std::fs::write(dir.join("target"), "after").unwrap();
    std::os::unix::fs::symlink("target", dir.join("link")).unwrap();
    std::os::unix::fs::symlink("nowhere", dir.join("broken")).unwrap();

    let sandbox = WorkspaceSandbox::new(dir).unwrap();
    git_commit_paths(&sandbox, &["link".into(), "broken".into()], "links").unwrap();
    assert_eq!(
        git(dir, &["show", "--name-only", "--format=", "HEAD"]),
        "broken\nlink"
    );
    assert_eq!(git(dir, &["status", "--porcelain"]), "M target");
}

#[test]
fn files_without_text_lines_keep_what_happened_to_them() {
    let root = repository(&["changed.bin", "gone.bin"]);
    let dir = root.path();
    let base = git(dir, &["rev-parse", "HEAD"]);
    std::fs::write(dir.join("changed.bin"), b"\0after").unwrap();
    std::fs::remove_file(dir.join("gone.bin")).unwrap();
    std::fs::write(dir.join("new.bin"), b"\0new").unwrap();
    git(dir, &["add", "-A"]);

    let sandbox = WorkspaceSandbox::new(dir).unwrap();
    let files = git_diff_since(&sandbox, &base, 1 << 20).unwrap().files;
    let sides: Vec<_> = files
        .iter()
        .map(|file| {
            (
                file.path.as_str(),
                file.old_path.is_some(),
                file.new_path.is_some(),
            )
        })
        .collect();
    assert_eq!(
        sides,
        [
            ("changed.bin", true, true),
            ("gone.bin", true, false),
            ("new.bin", false, true),
        ]
    );
}
