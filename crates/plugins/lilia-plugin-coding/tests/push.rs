use std::path::Path;
use std::process::Command;

use lilia_plugin_coding::{CodingError, git_push};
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

/// A repository on the branch `topic`, one commit ahead of the `main` that `remotes` have.
struct Project {
    root: tempfile::TempDir,
    remotes: Vec<(&'static str, tempfile::TempDir)>,
}

impl Project {
    fn new(remotes: &[&'static str]) -> Self {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        git(dir, &["init", "-q", "-b", "main"]);
        git(dir, &["config", "user.name", "t"]);
        git(dir, &["config", "user.email", "t@example.com"]);
        git(dir, &["commit", "-q", "--allow-empty", "-m", "base"]);
        let remotes = remotes
            .iter()
            .map(|name| {
                let remote = tempfile::tempdir().unwrap();
                git(remote.path(), &["init", "-q", "--bare"]);
                let address = remote.path().display().to_string();
                git(dir, &["remote", "add", name, &address]);
                git(dir, &["push", "-q", name, "main"]);
                (*name, remote)
            })
            .collect();
        git(dir, &["checkout", "-q", "-b", "topic"]);
        git(dir, &["commit", "-q", "--allow-empty", "-m", "work"]);
        Self { root, remotes }
    }

    fn git(&self, args: &[&str]) -> String {
        git(self.root.path(), args)
    }

    /// Pushes the current branch and returns where it went.
    fn publish(&self) -> Result<String, CodingError> {
        let sandbox = WorkspaceSandbox::new(self.root.path()).unwrap();
        let pushed = git_push(&sandbox, None, None, true)?;
        Ok(format!(
            "{}/{}",
            pushed.remote.unwrap(),
            pushed.branch.unwrap()
        ))
    }

    /// The remotes that have the work on `topic`. No other branch may have got it.
    fn published_to(&self) -> Vec<&str> {
        self.remotes
            .iter()
            .filter(|(name, remote)| {
                let branches = git(
                    remote.path(),
                    &["for-each-ref", "--format=%(refname) %(subject)"],
                );
                match branches.as_str() {
                    "refs/heads/main base" => false,
                    "refs/heads/main base\nrefs/heads/topic work" => true,
                    other => panic!("{name}: {other}"),
                }
            })
            .map(|(name, _)| *name)
            .collect()
    }

    fn upstream(&self) -> String {
        self.git(&["rev-parse", "--abbrev-ref", "topic@{u}"])
    }
}

#[test]
fn a_branch_is_published_where_git_is_set_up_to_push_it() {
    let push_remote = ["branch.topic.pushRemote", "fork"];
    let push_default = ["remote.pushDefault", "fork"];
    for (settings, remote) in [
        (vec![], "origin"),
        (vec![push_default], "fork"),
        (vec![push_remote, ["remote.pushDefault", "origin"]], "fork"),
        // Neither says that the work belongs on `main`.
        (
            vec![
                ["push.default", "upstream"],
                ["branch.topic.remote", "origin"],
                ["branch.topic.merge", "refs/heads/main"],
                ["remote.origin.push", "refs/heads/topic:refs/heads/main"],
            ],
            "origin",
        ),
        (
            vec![
                ["branch.topic.remote", "."],
                ["branch.topic.merge", "refs/heads/main"],
            ],
            "origin",
        ),
    ] {
        let project = Project::new(&["fork", "origin"]);
        for [key, value] in &settings {
            project.git(&["config", key, value]);
        }
        let target = format!("{remote}/topic");
        assert_eq!(project.publish().unwrap(), target, "{settings:?}");
        assert_eq!(project.published_to(), [remote], "{settings:?}");
        assert_eq!(project.upstream(), target, "{settings:?}");
    }
}

#[test]
fn a_branch_made_from_a_remote_one_gets_its_own() {
    let project = Project::new(&["fork", "origin"]);
    project.git(&["branch", "-q", "-u", "fork/main"]);
    assert_eq!(project.publish().unwrap(), "fork/topic");
    assert_eq!(project.published_to(), ["fork"]);
    assert_eq!(project.upstream(), "fork/topic");
}

#[test]
fn a_branch_that_follows_one_remote_and_is_pushed_to_another_keeps_following() {
    let project = Project::new(&["fork", "origin"]);
    project.git(&["branch", "-q", "-u", "origin/main"]);
    project.git(&["config", "remote.pushDefault", "fork"]);
    assert_eq!(project.publish().unwrap(), "fork/topic");
    assert_eq!(project.published_to(), ["fork"]);
    assert_eq!(project.upstream(), "origin/main");
}

#[test]
fn nothing_is_pushed_without_a_clear_branch_and_remote() {
    let project = Project::new(&["fork", "other"]);
    let error = project.publish().unwrap_err();
    assert!(matches!(error, CodingError::PushRemoteUnset), "{error}");
    project.git(&["config", "branch.topic.pushRemote", "other"]);
    project.git(&["checkout", "-q", "--detach"]);
    let error = project.publish().unwrap_err();
    assert!(matches!(error, CodingError::NotOnBranch), "{error}");
    assert!(project.published_to().is_empty());

    let error = Project::new(&[]).publish().unwrap_err();
    assert!(matches!(error, CodingError::NoRemote), "{error}");
}

#[test]
fn both_ways_to_push_say_when_the_remote_has_other_commits() {
    let project = Project::new(&["origin"]);
    project.publish().unwrap();
    project.git(&["commit", "-q", "--amend", "--allow-empty", "-m", "again"]);
    let error = project.publish().unwrap_err();
    assert!(matches!(error, CodingError::RemoteAhead), "{error}");
    let sandbox = WorkspaceSandbox::new(project.root.path()).unwrap();
    let error = git_push(&sandbox, None, None, false).unwrap_err();
    assert!(matches!(error, CodingError::RemoteAhead), "{error}");
    assert_eq!(project.published_to(), ["origin"]);
}
