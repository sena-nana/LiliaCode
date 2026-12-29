#![cfg(unix)]

//! Commands of a project run only after the user allowed them.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lilia_contracts::{ConversationId, ConversationWorkspace, ProjectId};
use lilia_harness::{
    HookEvent, HookRule, HookScope, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode,
    LiliaPermissionMode, LspServerConfig, ProjectCommandRequest, WindowWorkspace, WorkspaceRef,
};
use mutsuki_agent_contracts::{AgentRole, ModelGenerateRequest};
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
        LiliaMode::Code,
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

fn commit(root: &Path) {
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.name", "Test"]);
    git(root, &["config", "user.email", "test@example.com"]);
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "base"]);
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
    commit(&root);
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

/// What the tools of the current turn answered.
fn told(request: &ModelGenerateRequest) -> String {
    let messages = request.request.messages.iter().rev();
    messages
        .take_while(|message| message.role != AgentRole::User)
        .map(|message| format!("{}\n", message.content))
        .collect()
}

/// Sets up a language server that leaves a line in the home when it starts and when it ends.
fn language_server(fixture: &Fixture) {
    let program = fixture.home.path().join("language-server");
    let source = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../plugins/lilia-plugin-coding/tests/fixtures/lsp_server.rs"
    );
    let compiler = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let compiled = Command::new(compiler)
        .arg(source)
        .arg("-o")
        .arg(&program)
        .status();
    assert!(compiled.unwrap().success());
    let server = LspServerConfig {
        language_id: "rust".into(),
        command: program.display().to_string(),
        args: vec![fixture.log().display().to_string()],
        extensions: vec!["rs".into()],
        enabled: true,
        timeout_ms: 20_000,
        initialization_options: None,
    };
    let config = json!({ "servers": [server] });
    fixture.write(fixture.home.path(), "config/lsp.json", &config);
}

#[test]
fn language_servers_run_for_a_project_and_its_worktrees_only_while_the_user_allows_it() {
    let mut fixture = Fixture::new();
    language_server(&fixture);
    let root = fixture.repository.path().canonicalize().unwrap();
    std::fs::write(root.join("a.rs"), "fn helper() {}\n").unwrap();
    commit(&root);
    let elsewhere = tempfile::tempdir().unwrap();
    fixture.runtime = open(elsewhere.path(), &fixture.adapter);
    fixture.runtime = open(fixture.home.path(), &fixture.adapter);

    let conversation = |worktree: bool| {
        let id = fixture.conversation();
        let runtime = &fixture.runtime;
        runtime
            .set_conversation_lilia_permission_mode(&id, LiliaPermissionMode::Bypass)
            .unwrap();
        runtime
            .choose_conversation_workspace(&id, worktree)
            .unwrap();
        id
    };
    let (plain, isolated) = (conversation(false), conversation(true));
    // Looks up a definition in the conversation, or in a subagent with a worktree of its own.
    let look_up = |conversation: &ConversationId, delegate: bool| {
        let mut calls = vec![
            (
                "coding.lsp_definition",
                json!({ "path": "a.rs", "line": 0, "character": 3 }),
            ),
            ("coding.lsp_diagnostics", json!({})),
            (
                "workspace.write_file",
                json!({ "path": "a.rs", "content": "fn helper() {}\n\n" }),
            ),
        ]
        .into_iter();
        let mut spawned = !delegate;
        fixture.adapter.set_script(move |request| {
            let is_child = request
                .request
                .messages
                .iter()
                .any(|message| message.content.contains("child subagent"));
            if !spawned {
                spawned = true;
                let input = json!({ "prompt": "look it up", "isolate_worktree": true });
                return support::tool_call("spawn", "subagent.spawn", input);
            }
            match calls.next().filter(|_| is_child == delegate) {
                Some((name, input)) => support::tool_call(name, name, input),
                None => support::text("done"),
            }
        });
        let before = fixture.adapter.requests().len();
        fixture
            .runtime
            .run_conversation_prompt(conversation, "go")
            .unwrap();
        let requests = fixture.adapter.requests();
        requests[before..].iter().map(told).collect::<String>()
    };
    let everywhere = || {
        [
            look_up(&plain, false),
            look_up(&isolated, false),
            look_up(&plain, true),
        ]
    };
    let save = || {
        let saved = fixture
            .runtime
            .notify_project_file_saved(&fixture.project, "a.rs");
        saved.is_ok()
    };

    for answer in [None, Some(false)] {
        if let Some(answer) = answer {
            fixture.runtime.set_code_hints(&root, answer).unwrap();
        }
        assert_eq!(fixture.runtime.code_hints(&root), answer);
        for told in everywhere() {
            assert!(told.contains("coding.code_hints_off"), "{told}");
        }
        assert!(!save());
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }

    fixture.runtime.set_code_hints(&root, true).unwrap();
    for told in everywhere() {
        assert!(!told.contains("coding.code_hints_off"), "{told}");
    }
    assert!(save());
    let started = fixture.ran();
    let started: Vec<&str> = started
        .iter()
        .filter_map(|line| line.strip_prefix("started "))
        .collect();
    assert_eq!(started.len(), 3, "{started:?}");
    assert_eq!(started[0], root.display().to_string());

    // Another project has not been answered for, nor has the next one in its directory.
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("a.rs"), "").unwrap();
    let path = directory.path().display().to_string();
    let runtime = &fixture.runtime;
    let create = || runtime.create_project("other", Some(&path)).unwrap().id;
    let other = create();
    assert!(runtime.notify_project_file_saved(&other, "a.rs").is_err());
    assert!(fixture.ran().is_empty());
    runtime.set_code_hints(directory.path(), true).unwrap();
    let beside = create();
    runtime.delete_project(&other).unwrap();
    assert_eq!(runtime.code_hints(directory.path()), Some(true));
    runtime.delete_project(&beside).unwrap();
    create();
    assert_eq!(runtime.code_hints(directory.path()), None);
    assert_eq!(runtime.code_hints(&root), Some(true));

    fixture.runtime.set_code_hints(&root, false).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let log = || std::fs::read_to_string(fixture.log()).unwrap_or_default();
    while log().lines().count() < started.len() {
        assert!(Instant::now() < deadline, "still running: {}", log());
        std::thread::sleep(Duration::from_millis(20));
    }
    let ended = fixture.ran();
    for directory in started {
        assert!(ended.contains(&format!("ended {directory}")), "{ended:?}");
    }
    assert!(!save());
    assert!(fixture.ran().is_empty());
}

#[test]
fn a_language_server_of_a_removed_project_stops_where_another_project_goes_on() {
    let mut fixture = Fixture::new();
    language_server(&fixture);
    let root = fixture.repository.path().canonicalize().unwrap();
    std::fs::write(root.join("a.rs"), "fn helper() {}\n").unwrap();
    commit(&root);
    let elsewhere = tempfile::tempdir().unwrap();
    fixture.runtime = open(elsewhere.path(), &fixture.adapter);
    fixture.runtime = open(fixture.home.path(), &fixture.adapter);
    let runtime = &fixture.runtime;
    runtime.set_code_hints(&root, true).unwrap();

    let path = root.display().to_string();
    let twin = runtime.create_project("twin", Some(&path)).unwrap().id;
    let talk = runtime.create_conversation(Some(&twin), "talk").unwrap().id;
    runtime.choose_conversation_workspace(&talk, true).unwrap();
    runtime.run_conversation_prompt(&talk, "hello").unwrap();
    let worktree = match runtime.conversation_workspace(&talk) {
        Ok(ConversationWorkspace::Worktree(worktree)) => PathBuf::from(worktree.directory),
        other => panic!("no worktree: {other:?}"),
    };
    let worktree = worktree.canonicalize().unwrap().display().to_string();
    let talk = WorkspaceRef::Conversation(talk);
    runtime.notify_project_file_saved(&talk, "a.rs").unwrap();
    runtime
        .notify_project_file_saved(&fixture.project, "a.rs")
        .unwrap();
    assert_eq!(
        fixture.ran(),
        [format!("started {worktree}"), format!("started {path}")]
    );
    runtime.delete_project(&twin).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let log = || std::fs::read_to_string(fixture.log()).unwrap_or_default();
    while !log().ends_with('\n') {
        assert!(Instant::now() < deadline, "still running");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(fixture.ran(), [format!("ended {worktree}")]);
    assert_eq!(runtime.code_hints(&root), Some(true));
}
