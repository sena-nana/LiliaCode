//! Looking at a repository runs none of the commands that its settings name.

use std::path::{Path, PathBuf};
use std::process::Command;

use lilia_plugin_coding::{
    CodingError, MergeRequest, ShownHunk, git_commit, git_diff, git_diff_since, git_diff_staged,
    git_diff_unstaged, git_ignored_paths, git_log, git_show_commit, git_stage_file, git_stage_hunk,
    git_stash_list, git_stash_show, git_status, git_status_detailed, git_uncommitted_paths,
    merge_execute, merge_preflight, session_worktree_base, worktree_unfinished,
};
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

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("ran")).unwrap();
        let fixture = Self { dir };
        fixture.init("repo");
        fixture
    }

    fn init(&self, name: &str) -> PathBuf {
        let root = self.dir.path().join(name);
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        for (key, value) in [
            ("user.name", "t"),
            ("user.email", "t@example.com"),
            ("commit.gpgSign", "false"),
            ("core.autocrlf", "false"),
        ] {
            git(&root, &["config", key, value]);
        }
        root
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("repo")
    }

    fn sandbox(&self) -> WorkspaceSandbox {
        WorkspaceSandbox::new(self.root()).unwrap()
    }

    /// A command that leaves a mark and then does `rest`.
    fn command(&self, name: &str, rest: &str) -> String {
        let mark = self.dir.path().join("ran").join(name);
        let mark = mark.display().to_string().replace('\\', "/");
        format!("echo ran >'{mark}'; {rest}")
    }

    /// The commands that ran since the last call.
    fn ran(&self) -> Vec<String> {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(self.dir.path().join("ran")).unwrap() {
            let entry = entry.unwrap();
            names.push(entry.file_name().into_string().unwrap());
            std::fs::remove_file(entry.path()).unwrap();
        }
        names.sort();
        names
    }

    fn commit(&self, files: &[(&str, &str)]) -> String {
        for (name, text) in files {
            std::fs::write(self.root().join(name), text).unwrap();
        }
        git(&self.root(), &["add", "."]);
        git(&self.root(), &["commit", "-qm", "files"]);
        git(&self.root(), &["rev-parse", "HEAD"])
    }
}

#[test]
fn looking_at_changes_runs_nothing_from_the_repository() {
    let fixture = Fixture::new();
    let root = fixture.root();
    let base = fixture.commit(&[("a.txt", "one\ntwo\n"), (".gitignore", "*.log\n")]);
    std::fs::write(root.join("a.txt"), "one\nstashed\n").unwrap();
    git(&root, &["stash", "-q"]);

    let inner = fixture.init("inner");
    std::fs::write(inner.join("i.txt"), "1\n").unwrap();
    git(&inner, &["add", "."]);
    git(&inner, &["commit", "-qm", "inner"]);
    let source = inner.display().to_string();
    let add = ["submodule", "--quiet", "add", source.as_str(), "module"];
    let allowed = ["-c", "protocol.file.allow=always"];
    git(&root, &[&allowed[..], &add[..]].concat());
    git(&root, &["commit", "-qm", "module"]);

    // One of each in a file that the settings include, or that belong to this worktree only.
    let extra = root.join(".git/extra");
    for (key, name, rest) in [
        ("filter.f.clean", "clean", "cat"),
        ("filter.f.smudge", "smudge", "cat"),
        ("filter.g.process", "process", "cat"),
        ("diff.d.textconv", "textconv", "cat"),
        ("diff.d.command", "command", "true"),
    ] {
        let extra = extra.display().to_string();
        git(
            &root,
            &[
                "config",
                "--file",
                &extra,
                key,
                &fixture.command(name, rest),
            ],
        );
    }
    git(&root, &["config", "filter.f.required", "true"]);
    git(&root, &["config", "include.path", "extra"]);
    git(
        &root,
        &[
            "config",
            "diff.external",
            &fixture.command("external", "true"),
        ],
    );
    git(&root, &["config", "diff.submodule", "diff"]);
    git(&root, &["config", "extensions.worktreeConfig", "true"]);
    let monitor = fixture.command("fsmonitor", "false");
    git(&root, &["config", "--worktree", "core.fsmonitor", &monitor]);
    std::fs::write(
        root.join(".git/info/attributes"),
        "a.txt filter=f diff=d\nb.txt filter=g\n",
    )
    .unwrap();
    let module = root.join("module");
    let filter = fixture.command("submodule", "cat");
    git(&module, &["config", "filter.m.clean", &filter]);
    let attributes = git(&module, &["rev-parse", "--git-path", "info/attributes"]);
    let attributes = module.join(attributes);
    std::fs::create_dir_all(attributes.parent().unwrap()).unwrap();
    std::fs::write(attributes, "* filter=m\n").unwrap();

    std::fs::write(root.join("a.txt"), "one\nthree\n").unwrap();
    std::fs::write(root.join("b.txt"), "new\n").unwrap();
    std::fs::write(module.join("i.txt"), "2\n").unwrap();

    // The same with plain git, to see that each command would run.
    let _ = Command::new("git")
        .args(["add", "--intent-to-add", "b.txt"])
        .current_dir(&root)
        .output();
    for args in [
        &["status"][..],
        &["diff"],
        &["diff", "--no-ext-diff"],
        &["-c", "diff.external=", "diff"],
    ] {
        let _ = Command::new("git").args(args).current_dir(&root).output();
    }
    let would_run = fixture.ran();
    for name in [
        "clean",
        "command",
        "external",
        "fsmonitor",
        "process",
        "submodule",
        "textconv",
    ] {
        assert!(
            would_run.contains(&name.to_owned()),
            "{name}: {would_run:?}"
        );
    }
    git(&root, &["-c", "core.fsmonitor=", "reset", "-q"]);
    fixture.ran();

    let sandbox = fixture.sandbox();
    let status = git_status(&sandbox).unwrap();
    assert_eq!(status.unstaged, ["a.txt"]);
    assert_eq!(status.untracked, ["b.txt"]);
    assert_eq!(git_status_detailed(&sandbox).unwrap().unstaged, ["a.txt"]);
    let paths = git_uncommitted_paths(&sandbox).unwrap();
    assert!(paths.tracked.iter().eq(["a.txt"]) && paths.untracked.iter().eq(["b.txt"]));
    for diff in [
        git_diff(&sandbox).unwrap(),
        git_diff_unstaged(&sandbox, 1 << 20).unwrap(),
    ] {
        assert!(
            diff.raw_diff.contains("\n-two\n+three\n"),
            "{}",
            diff.raw_diff
        );
        assert_eq!(diff.files.len(), 1);
    }
    assert!(git_diff_staged(&sandbox, 1 << 20).unwrap().files.is_empty());
    let since = git_diff_since(&sandbox, &base, 1 << 20).unwrap();
    assert!(since.raw_diff.contains("\n-two\n+three\n"));
    assert_eq!(git_stash_list(&sandbox).unwrap().len(), 1);
    let stashed = git_stash_show(&sandbox, None, 1 << 20).unwrap();
    assert!(stashed.raw_diff.contains("\n-two\n+stashed\n"));
    let (shown, _) = git_show_commit(&sandbox, &base, 1 << 20).unwrap();
    assert!(shown.contains("\n+one\n+two\n"));
    let ignored = git_ignored_paths(&sandbox, ["x.log", "a.txt"]).unwrap();
    assert!(ignored.iter().eq(["x.log"]));
    assert_eq!(session_worktree_base(&sandbox).unwrap().branch, "main");
    git(
        &root,
        &[
            "-c",
            "core.fsmonitor=",
            "update-index",
            "--assume-unchanged",
            "a.txt",
        ],
    );
    fixture.ran();
    let unfinished = worktree_unfinished(&sandbox, "main", "main").unwrap();
    assert_eq!(unfinished.uncommitted_files, ["b.txt"]);
    assert_eq!(unfinished.ignored_files, ["module/", "a.txt"]);
    assert_eq!(fixture.ran(), Vec::<String>::new());
}

#[cfg(unix)]
#[test]
fn looking_at_a_signed_commit_does_not_run_the_program_of_the_repository() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    let root = fixture.root();
    let commit = fixture.commit(&[("a.txt", "one\n")]);
    let raw = git(&root, &["cat-file", "commit", &commit]);
    let (head, message) = raw.split_once("\n\n").unwrap();
    let signed = fixture.dir.path().join("signed");
    let signature = "gpgsig -----BEGIN PGP SIGNATURE-----\n \n abc\n -----END PGP SIGNATURE-----";
    std::fs::write(&signed, format!("{head}\n{signature}\n\n{message}\n")).unwrap();
    let signed = signed.display().to_string();
    let signed = git(&root, &["hash-object", "-t", "commit", "-w", &signed]);
    git(&root, &["update-ref", "refs/heads/main", &signed]);

    let program = fixture.dir.path().join("gpg");
    let script = format!("#!/bin/sh\n{}\n", fixture.command("gpg", "exit 1"));
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, PermissionsExt::from_mode(0o755)).unwrap();
    git(
        &root,
        &["config", "gpg.program", &program.display().to_string()],
    );
    git(&root, &["config", "log.showSignature", "true"]);
    git(&root, &["config", "format.pretty", "%H %G?"]);
    git(&root, &["log"]);
    assert_eq!(fixture.ran(), ["gpg"]);

    let sandbox = fixture.sandbox();
    assert_eq!(git_log(&sandbox, 5, None).unwrap()[0].subject, "files");
    let (shown, _) = git_show_commit(&sandbox, "HEAD", 1 << 20).unwrap();
    assert!(shown.starts_with(&signed) && shown.contains("\n+one\n"));
    assert_eq!(fixture.ran(), Vec::<String>::new());
}

#[test]
fn a_missing_object_is_not_fetched_to_look_at_it() {
    let fixture = Fixture::new();
    let root = fixture.root();
    let first = fixture.commit(&[("a.txt", "one\n")]);
    fixture.commit(&[("a.txt", "two\n")]);
    git(&root, &["config", "uploadpack.allowFilter", "true"]);
    let url = format!("file://{}", root.display().to_string().replace('\\', "/"));
    git(
        fixture.dir.path(),
        &["clone", "-q", "--filter=blob:none", &url, "partial"],
    );
    let partial = fixture.dir.path().join("partial");
    git(&partial, &["config", "remote.origin.url", "ssh://host/x"]);
    git(&partial, &["config", "protocol.ssh.allow", "always"]);
    let ssh = fixture.command("ssh", "false");
    git(&partial, &["config", "core.sshCommand", &ssh]);
    let plain = Command::new("git")
        .args(["show", &first])
        .current_dir(&partial)
        .output()
        .unwrap();
    assert!(!plain.status.success());
    assert_eq!(fixture.ran(), ["ssh"]);

    let sandbox = WorkspaceSandbox::new(&partial).unwrap();
    assert!(git_show_commit(&sandbox, &first, 1 << 20).is_err());
    assert!(git_status(&sandbox).unwrap().unstaged.is_empty());
    assert_eq!(git_log(&sandbox, 5, None).unwrap().len(), 2);
    assert_eq!(fixture.ran(), Vec::<String>::new());
}

#[test]
fn only_the_merge_itself_runs_the_merge_driver_of_the_repository() {
    let fixture = Fixture::new();
    let root = fixture.root();
    fixture.commit(&[
        ("a.txt", "1\n2\n3\n4\n5\n"),
        ("b.txt", "1\n"),
        (".gitattributes", "*.txt merge=d\n"),
    ]);
    git(&root, &["switch", "-qc", "side"]);
    fixture.commit(&[("a.txt", "one\n2\n3\n4\n5\n"), ("b.txt", "side\n")]);
    git(&root, &["switch", "-q", "main"]);
    fixture.commit(&[("a.txt", "1\n2\n3\n4\nfive\n"), ("b.txt", "main\n")]);
    let driver = fixture.command("driver", "echo merged >%A");
    git(&root, &["config", "merge.d.driver", &driver]);

    let sandbox = fixture.sandbox();
    let report = merge_preflight(&sandbox, "main", "side").unwrap();
    assert_eq!(report.conflicts, ["b.txt"]);
    assert_eq!(fixture.ran(), Vec::<String>::new());

    let request = MergeRequest {
        base_branch: "main".into(),
        source_branch: "side".into(),
        expected_source: report.source_commit,
        expected_target: report.target_commit,
        message: None,
    };
    merge_execute(&sandbox, &request).unwrap();
    assert_eq!(fixture.ran(), ["driver"]);
    let merged = std::fs::read_to_string(root.join("b.txt")).unwrap();
    assert_eq!(merged, "merged\n");
}

#[test]
fn staging_and_committing_use_the_filters_and_hooks_of_the_repository() {
    let fixture = Fixture::new();
    let root = fixture.root();
    fixture.commit(&[
        ("a.txt", "PLAIN\n"),
        ("b.txt", "PLAIN\n"),
        (".gitattributes", "*.txt filter=f\n"),
    ]);
    let clean = fixture.command("clean", "tr a-z A-Z");
    git(&root, &["config", "filter.f.clean", &clean]);
    let hook = root.join(".git/hooks/pre-commit");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(
        &hook,
        format!("#!/bin/sh\n{}\n", fixture.command("hook", "true")),
    )
    .unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::write(root.join("a.txt"), "secret\n").unwrap();
    std::fs::write(root.join("b.txt"), "secret\n").unwrap();

    let sandbox = fixture.sandbox();
    let shown = git_diff_unstaged(&sandbox, 1 << 20).unwrap();
    assert_eq!(fixture.ran(), Vec::<String>::new());
    let hunk = &shown.files[1].hunks[0];
    let lines = hunk.lines.iter();
    let hunk = ShownHunk {
        header: hunk.header.clone(),
        lines: lines
            .map(|line| format!("{}{}", line.prefix(), line.as_str()))
            .collect(),
    };
    // What was shown is not what the filter lets into the index.
    let refused = git_stage_hunk(&sandbox, "b.txt", &hunk);
    assert!(
        matches!(refused, Err(CodingError::HunkChanged)),
        "{refused:?}"
    );
    assert_eq!(git(&root, &["show", ":b.txt"]), "PLAIN");

    git_stage_file(&sandbox, "a.txt").unwrap();
    git_commit(&sandbox, "filtered").unwrap();
    assert_eq!(git(&root, &["show", "HEAD:a.txt"]), "SECRET");
    assert_eq!(fixture.ran(), ["clean", "hook"]);
}

#[test]
fn a_filter_that_cannot_be_switched_off_stops_the_command() {
    let fixture = Fixture::new();
    let root = fixture.root();
    fixture.commit(&[("a.txt", "one\n"), ("b.txt", "one\n")]);
    let clean = fixture.command("clean", "cat");
    let config = root.join(".git/config");
    let with_filter = |name: &str| {
        let text = std::fs::read_to_string(&config).unwrap();
        let clean = clean.replace('\\', "/");
        std::fs::write(
            &config,
            format!("{text}[filter \"{name}\"]\nclean = \"{clean}\"\n"),
        )
        .unwrap();
        std::fs::write(
            root.join(".git/info/attributes"),
            format!("a.txt filter={name}\n"),
        )
        .unwrap();
    };
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    let sandbox = fixture.sandbox();

    with_filter("");
    assert_eq!(git_diff(&sandbox).unwrap().files.len(), 1);
    with_filter("x=y");
    assert!(matches!(
        git_diff(&sandbox),
        Err(CodingError::GitFailed { .. })
    ));
    assert_eq!(fixture.ran(), Vec::<String>::new());
}
