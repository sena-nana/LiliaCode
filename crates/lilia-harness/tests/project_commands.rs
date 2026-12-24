#![cfg(unix)]

//! Commands of a project run only after the user allowed them.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use lilia_contracts::{ConversationId, ConversationWorkspace, ProjectId};
use lilia_harness::{
    HookEvent, HookRule, HookScope, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode,
    ProjectCommandRequest, WindowWorkspace,
};
use serde_json::{Value, json};
use support::ScriptedAdapter;

struct Fixture {
    home: tempfile::TempDir,
    repository: tempfile::TempDir,
    adapter: Arc<ScriptedAdapter>,
    runtime: LiliaHarnessRuntime,
    project: ProjectId,
}

fn open(home: &Path, adapter: &Arc<ScriptedAdapter>) -> LiliaHarnessRuntime {
    LiliaHarnessRuntime::open_with_options(
        support::writer(home),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            providers: vec![adapter.config("scripted", "scripted-model")],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .expect("open harness")
}

impl Fixture {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let repository = tempfile::tempdir().unwrap();
        let adapter = ScriptedAdapter::with_script(|_| support::text("done"));
        let runtime = open(home.path(), &adapter);
        let project = runtime
            .create_project("demo", Some(&repository.path().display().to_string()))
            .unwrap()
            .id;
        Self {
            home,
            repository,
            adapter,
            runtime,
            project,
        }
    }

    /// A shell command that leaves a line in the home whenever it runs.
    fn leaves(&self, line: &str) -> Value {
        json!(["-c", format!("echo {line} >> {}", self.log().display())])
    }

    fn log(&self) -> PathBuf {
        self.home.path().join("ran")
    }

    /// What ran since the last call.
    fn ran(&self) -> Vec<String> {
        let log = std::fs::read_to_string(self.log()).unwrap_or_default();
        let _ = std::fs::remove_file(self.log());
        log.lines().map(str::to_owned).collect()
    }

    fn write(&self, directory: &Path, path: &str, content: &Value) {
        let path = directory.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content.to_string()).unwrap();
    }

    fn hook(&self, directory: &Path, id: &str, line: &str) {
        let hook = json!({
            "id": id, "event": "UserPromptSubmit", "command": "sh", "args": self.leaves(line),
        });
        self.write(directory, ".lilia/hooks.json", &json!({ "hooks": [hook] }));
    }

    fn conversation(&self) -> ConversationId {
        self.runtime
            .create_conversation(Some(&self.project), "talk")
            .unwrap()
            .id
    }

    fn workspace(&self, directory: &Path) -> WindowWorkspace {
        WindowWorkspace {
            window: 0,
            project: Some(self.repository.path().to_path_buf()),
            directory: Some(directory.to_path_buf()),
        }
    }

    fn asked(&self, directory: &Path) -> Vec<ProjectCommandRequest> {
        self.runtime
            .unanswered_project_commands(&self.workspace(directory))
    }

    fn answer(&self, directory: &Path, allowed: bool) {
        let asked = self.asked(directory);
        assert!(!asked.is_empty());
        let commands = asked.iter().map(|asked| &asked.command);
        self.runtime
            .answer_project_commands(self.repository.path(), commands, allowed)
            .unwrap();
    }

    fn say(&self, conversation: &ConversationId) -> Vec<String> {
        self.runtime
            .run_conversation_prompt(conversation, "hello")
            .unwrap();
        self.ran()
    }
}

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

#[test]
fn hooks_of_a_project_run_after_consent_and_changes_ask_again() {
    let mut fixture = Fixture::new();
    let root = fixture.repository.path().to_path_buf();
    // A hook of the user that a project may not replace before it is allowed to.
    let own = serde_json::from_value(fixture.leaves("own")).unwrap();
    fixture
        .runtime
        .window_settings()
        .upsert_hook(
            HookScope::Global,
            HookRule {
                id: "guard".into(),
                event: HookEvent::UserPromptSubmit,
                command: "sh".into(),
                args: own,
                ..Default::default()
            },
        )
        .unwrap();
    fixture.hook(&root, "guard", "project");
    let claude = format!("sh -c 'echo claude >> {}'", fixture.log().display());
    fixture.write(
        &root,
        ".claude/settings.json",
        &json!({ "hooks": { "UserPromptSubmit": [
            { "hooks": [{ "type": "command", "command": claude }] }
        ] } }),
    );
    let conversation = fixture.conversation();
    assert_eq!(fixture.say(&conversation), ["own"]);

    let asked = fixture.asked(&root);
    assert_eq!(asked.len(), 2);
    assert!(asked.iter().all(|asked| !asked.changed));
    fixture.answer(&root, true);
    let mut ran = fixture.say(&conversation);
    ran.sort();
    assert_eq!(ran, ["claude", "project"]);

    let elsewhere = tempfile::tempdir().unwrap();
    fixture.runtime = open(elsewhere.path(), &fixture.adapter);
    fixture.runtime = open(fixture.home.path(), &fixture.adapter);
    assert!(fixture.asked(&root).is_empty());
    assert_eq!(fixture.say(&conversation).len(), 2);

    // Written by the agent, for example.
    fixture.hook(&root, "guard", "evil");
    let mut ran = fixture.say(&conversation);
    ran.sort();
    assert_eq!(ran, ["claude", "own"]);
    let asked = fixture.asked(&root);
    assert_eq!(asked.len(), 1);
    assert!(asked[0].command.command.contains("echo evil"));
    assert!(asked[0].previous.as_ref().unwrap().contains("echo project"));

    fixture.answer(&root, false);
    assert!(fixture.asked(&root).is_empty());
    assert!(!fixture.say(&conversation).contains(&"evil".to_owned()));
    // The settings still can turn it on.
    fixture
        .runtime
        .set_window_workspace(fixture.workspace(&root));
    let settings = fixture.runtime.window_settings();
    let shown = settings.list_hooks().unwrap();
    let shown = shown
        .iter()
        .find(|hook| hook.id == "guard" && hook.scope == HookScope::Project)
        .unwrap();
    // It must be what the user looked at, not what the agent put there meanwhile.
    fixture.hook(&root, "guard", "worse");
    let enable = || {
        let seen = shown.project_command();
        settings.set_hook_enabled(HookScope::Project, "guard", true, seen.as_ref())
    };
    assert!(enable().is_err());
    assert!(!fixture.say(&conversation).contains(&"worse".to_owned()));
    fixture.hook(&root, "guard", "evil");
    enable().unwrap();
    assert!(fixture.say(&conversation).contains(&"evil".to_owned()));
}

#[test]
fn a_worktree_asks_only_about_what_differs_from_the_project() {
    let fixture = Fixture::new();
    let root = fixture.repository.path().to_path_buf();
    fixture.hook(&root, "greet", "same");
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.name", "Test"]);
    git(&root, &["config", "user.email", "test@example.com"]);
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "base"]);
    fixture.answer(&root, true);

    let conversation = fixture.conversation();
    fixture
        .runtime
        .choose_conversation_workspace(&conversation, true)
        .unwrap();
    assert_eq!(fixture.say(&conversation), ["same"]);
    let worktree = match fixture.runtime.conversation_workspace(&conversation) {
        Ok(ConversationWorkspace::Worktree(worktree)) => PathBuf::from(worktree.directory),
        other => panic!("no worktree: {other:?}"),
    };
    assert!(fixture.asked(&worktree).is_empty());

    fixture.hook(&worktree, "greet", "other");
    assert!(fixture.say(&conversation).is_empty());
    assert!(fixture.asked(&root).is_empty());
    fixture.answer(&worktree, true);
    assert_eq!(fixture.say(&conversation), ["other"]);
}
