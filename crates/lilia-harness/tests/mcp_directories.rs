#![cfg(unix)]

//! MCP servers run in the directory of the conversation that uses them.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lilia_contracts::{ConversationId, ConversationWorkspace, ProjectId};
use lilia_harness::{
    AgentRunResult, AgentRunStatus, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode,
    LiliaPermissionMode, McpConfigScope, McpCredentialResolver, McpElicitationRequest,
    McpServerStatus, PermissionDecisionKind, ProjectCommand, SaveAutomationInput, WindowWorkspace,
    WorktreeRemoval,
};
use mutsuki_agent_contracts::{AgentRole, ModelGenerateRequest};
use serde_json::{Value, json};
use support::{Reply, ScriptedAdapter, text, tool_call};

/// Tells in which directory it runs, and leaves a file named after its process there.
const SERVER: &str = r#"
import json, os, sys, time
open(os.path.join(sys.argv[1], str(os.getpid())), "w").write(os.getcwd())
while os.path.exists(sys.argv[1] + "-hangs"):
    time.sleep(0.05)
pending = None
def send(message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)
def tool(name):
    return {"name": name, "description": name, "inputSchema": {"type": "object"}}
for line in sys.stdin:
    message = json.loads(line)
    method = message.get("method")
    if method is None and pending is not None:
        said = message["result"]["action"] + "@" + os.getcwd()
        send({"id": pending, "result": {"content": [{"type": "text", "text": said}]}})
        pending = None
    elif method == "initialize":
        send({"id": message["id"], "result": {"protocolVersion": "2025-03-26",
            "capabilities": {"tools": {}}, "serverInfo": {"name": "where", "version": "1"}}})
    elif method == "tools/list":
        send({"id": message["id"], "result": {"tools": [tool("where"), tool("ask")]}})
    elif method == "tools/call" and message["params"]["name"] == "ask":
        pending = message["id"]
        send({"id": 77, "method": "elicitation/create",
            "params": {"message": "?", "requestedSchema": {"type": "object"}}})
    elif method == "tools/call":
        send({"id": message["id"], "result": {"content": [{"type": "text", "text": "in:" + os.getcwd()}]}})
    elif "id" in message:
        send({"id": message["id"], "result": {}})
"#;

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

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

/// Replies to the last message of the user: a tool to call, or text once the tool answered.
fn follow(request: &ModelGenerateRequest) -> Reply {
    let last = request.request.messages.last().unwrap();
    match last.content.strip_prefix("call ") {
        Some(tool) if last.role == AgentRole::User => tool_call("call", tool.trim(), json!({})),
        _ => text("done"),
    }
}

fn dump(request: &ModelGenerateRequest) -> String {
    serde_json::to_string(&request.request.messages).unwrap()
}

impl Fixture {
    /// A repository whose committed `.mcp.json` has the server `shared`.
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let repository = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("started")).unwrap();
        std::fs::write(home.path().join("server.py"), SERVER).unwrap();
        let adapter = ScriptedAdapter::with_script(follow);
        let runtime = open(home.path(), &adapter);
        let root = repository.path();
        let project = runtime
            .create_project("demo", Some(&root.display().to_string()))
            .unwrap()
            .id;
        let fixture = Self {
            home,
            repository,
            adapter,
            runtime,
            project,
        };
        let root = fixture.repository.path();
        fixture.configure(root, json!({ "shared": fixture.server() }));
        let workspace = WindowWorkspace {
            window: 0,
            project: Some(root.to_path_buf()),
            directory: Some(root.to_path_buf()),
        };
        let asked = fixture.runtime.unanswered_project_commands(&workspace);
        fixture
            .runtime
            .answer_project_commands(root, asked.iter().map(|asked| &asked.command), true)
            .unwrap();
        git(root, &["init", "-q", "-b", "main"]);
        git(root, &["config", "user.name", "Test"]);
        git(root, &["config", "user.email", "test@example.com"]);
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "base"]);
        fixture
    }

    fn server(&self) -> Value {
        json!({
            "command": "python3",
            "args": [self.home.path().join("server.py"), self.home.path().join("started")],
        })
    }

    fn configure(&self, directory: &Path, servers: Value) {
        std::fs::write(
            directory.join(".mcp.json"),
            json!({ "mcpServers": servers }).to_string(),
        )
        .unwrap();
    }

    fn root(&self) -> PathBuf {
        self.repository.path().canonicalize().unwrap()
    }

    fn conversation(&self, worktree: bool) -> ConversationId {
        let id = self
            .runtime
            .create_conversation(Some(&self.project), "talk")
            .unwrap()
            .id;
        self.runtime
            .set_conversation_lilia_permission_mode(&id, LiliaPermissionMode::Bypass)
            .unwrap();
        if worktree {
            self.runtime
                .choose_conversation_workspace(&id, true)
                .unwrap();
            self.say(&id, "hello");
        }
        id
    }

    /// A conversation in the project directory whose call waits for an approval.
    fn waiting_conversation(&self) -> ConversationId {
        let id = self.conversation(false);
        self.runtime
            .set_conversation_lilia_permission_mode(&id, LiliaPermissionMode::Ask)
            .unwrap();
        let waiting = self.say(&id, "call mcp.shared.where");
        assert_eq!(waiting.pending_approvals.len(), 1);
        id
    }

    fn directory(&self, conversation: &ConversationId) -> PathBuf {
        match self.runtime.conversation_workspace(conversation).unwrap() {
            ConversationWorkspace::Worktree(worktree) => {
                PathBuf::from(worktree.directory).canonicalize().unwrap()
            }
            other => panic!("no worktree: {other:?}"),
        }
    }

    fn say(&self, conversation: &ConversationId, prompt: &str) -> AgentRunResult {
        self.runtime
            .run_conversation_prompt(conversation, prompt)
            .unwrap()
    }

    /// The tools of MCP servers the model was offered last.
    fn offered(&self) -> Vec<String> {
        let requests = self.adapter.requests();
        // Titles and memories are asked for without tools.
        let turn = requests.iter().rfind(|request| !request.tools.is_empty());
        turn.unwrap()
            .tools
            .iter()
            .map(|tool| tool.name.clone())
            .filter(|name| name.starts_with("mcp.") && name.matches('.').count() == 2)
            .collect()
    }

    fn last_context(&self) -> String {
        dump(self.adapter.requests().last().unwrap())
    }

    fn workspace(&self, window: u64, directory: &Path) -> WindowWorkspace {
        WindowWorkspace {
            window,
            project: Some(self.root()),
            directory: Some(directory.to_path_buf()),
        }
    }

    fn show(&self, window: u64, directory: &Path) {
        self.runtime
            .set_window_workspace(self.workspace(window, directory));
    }

    /// Makes servers that start from now on never answer.
    fn hang(&self) {
        std::fs::write(self.home.path().join("started-hangs"), "").unwrap();
    }

    fn configure_globally(&self, servers: Value) {
        let config = self.home.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        let content = json!({ "mcpServers": servers }).to_string();
        std::fs::write(config.join("mcp.json"), content).unwrap();
    }

    fn status(&self, directory: &Path, name: &str) -> McpServerStatus {
        let settings = self.runtime.settings_of(&self.workspace(1, directory));
        let statuses = settings.list_mcp_servers().unwrap();
        statuses
            .into_iter()
            .find(|status| status.name == name)
            .unwrap()
    }

    /// The definition the settings show.
    fn shown(&self, directory: &Path, name: &str) -> Option<ProjectCommand> {
        let settings = self.runtime.settings_of(&self.workspace(1, directory));
        let configs = settings.list_mcp_server_configs().unwrap();
        let shown = configs.iter().find(|config| config.name == name).unwrap();
        shown.project_command()
    }

    fn connect(&self, directory: &Path, name: &str) {
        let shown = self.shown(directory, name);
        self.runtime
            .settings_of(&self.workspace(1, directory))
            .connect_mcp_server(
                match shown {
                    Some(_) => McpConfigScope::Project,
                    None => McpConfigScope::Global,
                },
                name,
                shown.as_ref(),
            )
            .unwrap();
    }

    fn wait_for_running(&self, directories: &[PathBuf]) {
        wait_until("the right servers", || self.running() == directories);
    }

    /// The directories of the server processes that still run.
    fn running(&self) -> Vec<PathBuf> {
        let mut running: Vec<PathBuf> = std::fs::read_dir(self.home.path().join("started"))
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| {
                let pid = entry.file_name().into_string().unwrap();
                let alive = Command::new("kill").args(["-0", &pid]).output().unwrap();
                alive.status.success()
            })
            .map(|entry| std::fs::read_to_string(entry.path()).unwrap().into())
            .collect();
        running.sort();
        running
    }

    fn restart(&mut self) {
        // The old runtime has to let go of the home first.
        let elsewhere = tempfile::tempdir().unwrap();
        self.runtime = open(elsewhere.path(), &self.adapter);
        self.runtime = open(self.home.path(), &self.adapter);
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "never happened: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn two_directories_at_once_use_their_own_servers_and_let_go_of_them() {
    let fixture = Fixture::new();
    let plain = fixture.waiting_conversation();
    assert_eq!(fixture.offered(), ["mcp.shared.ask", "mcp.shared.where"]);
    let isolated = fixture.conversation(true);
    let worktree = fixture.directory(&isolated);
    fixture.configure(
        &worktree,
        json!({ "shared": fixture.server(), "extra": fixture.server() }),
    );
    fixture.show(1, &worktree);
    fixture.connect(&worktree, "extra");

    fixture.say(&isolated, "call mcp.extra.where");
    assert_eq!(fixture.offered().len(), 4);
    assert!(
        fixture
            .last_context()
            .contains(&format!("in:{}", worktree.display()))
    );

    // Nobody looks at the worktree any more, while the approval still needs the other server.
    fixture.runtime.close_window_workspace(1);
    fixture.wait_for_running(&[fixture.root()]);
    let pending = fixture
        .runtime
        .conversation_pending_approvals(&plain)
        .unwrap()
        .remove(0);
    let decision = pending.decision(PermissionDecisionKind::Approved);
    let done = fixture
        .runtime
        .submit_conversation_approval(&plain, &pending.request.turn_id, vec![decision])
        .unwrap();
    assert_eq!(done.status, AgentRunStatus::Completed);
    assert!(
        fixture
            .last_context()
            .contains(&format!("in:{}", fixture.root().display()))
    );
    fixture.wait_for_running(&[]);
}

#[test]
fn a_server_that_differs_from_the_project_waits_for_the_user_and_is_remembered() {
    let mut fixture = Fixture::new();
    let conversation = fixture.conversation(true);
    let worktree = fixture.directory(&conversation);
    fixture.say(&conversation, "call mcp.shared.where");
    assert!(fixture.last_context().contains("in:"));

    // A server that no longer wants to be asked about is another one.
    let mut unasked = fixture.server();
    unasked["requires_approval"] = json!(false);
    fixture.configure(&worktree, json!({ "shared": unasked }));
    fixture.show(1, &worktree);
    let status = fixture.status(&worktree, "shared");
    assert!(!status.connected && status.last_error.is_some());
    fixture.say(&conversation, "hello");
    assert!(fixture.offered().is_empty());
    assert!(fixture.running().is_empty());

    fixture.connect(&worktree, "shared");
    fixture.say(&conversation, "hello");
    assert_eq!(fixture.offered().len(), 2);

    fixture.restart();
    fixture.say(&conversation, "call mcp.shared.where");
    assert!(
        fixture
            .last_context()
            .contains(&format!("in:{}", worktree.display()))
    );
    fixture.configure(
        &worktree,
        json!({ "shared": { "command": "touch", "args": ["ran"] } }),
    );
    fixture.say(&conversation, "hello");
    assert!(fixture.offered().is_empty());
    assert!(!worktree.join("ran").exists());
}

#[test]
fn a_worktree_goes_only_after_its_servers() {
    let fixture = Fixture::new();
    let conversation = fixture.conversation(true);
    let worktree = fixture.directory(&conversation);
    fixture.show(1, &worktree);
    assert_eq!(fixture.running(), std::slice::from_ref(&worktree));

    let workspaces = fixture.runtime.workspaces();
    let unfinished = workspaces.unfinished(&conversation).unwrap().unwrap();
    workspaces
        .remove(&conversation, WorktreeRemoval::Discard(unfinished))
        .unwrap();

    assert!(!worktree.exists());
    fixture.wait_for_running(&[]);
}

#[test]
fn subagents_and_automations_use_the_servers_of_their_conversation() {
    let fixture = Fixture::new();
    let conversation = fixture.conversation(true);
    let worktree = format!("in:{}", fixture.directory(&conversation).display());
    let mut spawned = false;
    fixture.adapter.set_script(move |request| {
        let is_child = dump(request).contains("child subagent");
        if is_child {
            let answered = request
                .request
                .messages
                .iter()
                .any(|m| m.content.contains("in:"));
            return if answered {
                let messages = &request.request.messages;
                text(&messages.last().unwrap().content)
            } else {
                tool_call("child", "mcp.shared.where", json!({}))
            };
        }
        if std::mem::replace(&mut spawned, true) {
            return text("done");
        }
        tool_call("spawn", "subagent.spawn", json!({ "prompt": "look" }))
    });
    fixture.say(&conversation, "go");
    assert!(fixture.last_context().contains(&worktree));

    fixture.adapter.set_script(follow);
    let automation = fixture
        .runtime
        .save_automation(SaveAutomationInput {
            name: "nightly".into(),
            prompt: "call mcp.shared.where".into(),
            interval_secs: 86_400,
            permission_mode: Some(LiliaPermissionMode::Bypass),
            conversation_id: Some(conversation.as_str().to_owned()),
            enabled: true,
            ..Default::default()
        })
        .unwrap();
    fixture.runtime.run_automation_now(&automation.id).unwrap();
    assert!(fixture.last_context().contains(&worktree));
    fixture.wait_for_running(&[]);
}

#[test]
fn a_form_goes_to_the_server_of_the_directory_that_asked() {
    let fixture = Fixture::new();
    let plain = fixture.waiting_conversation();
    let isolated = fixture.conversation(true);
    let worktree = fixture.directory(&isolated);
    let runtime = &fixture.runtime;
    std::thread::scope(|scope| {
        let executor = runtime.turn_executor();
        let isolated = &isolated;
        scope.spawn(move || {
            executor
                .run_conversation_prompt(isolated, "call mcp.shared.ask")
                .unwrap()
        });
        wait_until("a form", || !runtime.pending_mcp_elicitations().is_empty());
        let form = runtime.pending_mcp_elicitations().remove(0);
        assert_eq!(form.directory.as_deref(), Some(worktree.as_path()));
        let asked = runtime.mcp_elicitation_conversations(&form);
        assert_eq!(asked, std::slice::from_ref(isolated));
        let of_no_call = |directory: &Path| McpElicitationRequest {
            directory: Some(directory.to_path_buf()),
            sessions: Vec::new(),
            ..form.clone()
        };
        let asked = runtime.mcp_elicitation_conversations(&of_no_call(&fixture.root()));
        assert_eq!(asked, [plain]);
        runtime
            .respond_mcp_elicitation(
                form.directory.as_deref(),
                form.server_name.as_deref().unwrap(),
                form.id,
                "accept",
                None,
            )
            .unwrap();
    });
    let answers: String = fixture.adapter.requests().iter().map(dump).collect();
    assert!(answers.contains(&format!("accept@{}", worktree.display())));
}

#[test]
fn a_form_goes_to_the_conversation_whose_call_waits_for_it() {
    let fixture = Fixture::new();
    fixture.waiting_conversation();
    let calling = fixture.conversation(false);
    let runtime = &fixture.runtime;
    std::thread::scope(|scope| {
        let executor = runtime.turn_executor();
        let calling = &calling;
        scope.spawn(move || {
            executor
                .run_conversation_prompt(calling, "call mcp.shared.ask")
                .unwrap()
        });
        wait_until("a form", || !runtime.pending_mcp_elicitations().is_empty());
        let form = runtime.pending_mcp_elicitations().remove(0);
        let asked = runtime.mcp_elicitation_conversations(&form);
        assert_eq!(asked, std::slice::from_ref(calling));
        runtime
            .respond_mcp_elicitation(
                form.directory.as_deref(),
                form.server_name.as_deref().unwrap(),
                form.id,
                "accept",
                None,
            )
            .unwrap();
    });
}

#[test]
fn a_server_that_does_not_answer_holds_up_one_turn_and_nothing_else() {
    let fixture = Fixture::new();
    let conversation = fixture.conversation(true);
    let worktree = fixture.directory(&conversation);
    fixture.wait_for_running(&[]);
    fixture.hang();
    let requests = fixture.adapter.requests().len();

    let runtime = &fixture.runtime;
    std::thread::scope(|scope| {
        let executor = runtime.turn_executor();
        let conversation = &conversation;
        let run = scope.spawn(move || executor.run_conversation_prompt(conversation, "stop me"));
        fixture.wait_for_running(std::slice::from_ref(&worktree));
        let stopped = Instant::now();
        assert!(runtime.interrupt_conversation(conversation).unwrap());
        let _ = run.join().unwrap();
        assert!(stopped.elapsed() < Duration::from_secs(3));
    });
    assert_eq!(fixture.adapter.requests().len(), requests);
    let messages = runtime.conversation_messages(&conversation).unwrap();
    assert_eq!(messages.last().unwrap().content, "stop me");

    fixture.say(&conversation, "wait for it");
    let again = Instant::now();
    fixture.say(&conversation, "do not");
    assert!(again.elapsed() < Duration::from_secs(5));
    assert!(fixture.adapter.requests().len() > requests);

    // Neither closing the window nor deleting another conversation waits for the server.
    let other = fixture.conversation(false);
    runtime.switch_window_workspace(fixture.workspace(1, &worktree));
    let connecting = Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let shown = fixture.shown(&worktree, "shared");
            let settings = runtime.settings_of(&fixture.workspace(1, &worktree));
            let _ = settings.connect_mcp_server(McpConfigScope::Project, "shared", shown.as_ref());
        });
        fixture.wait_for_running(std::slice::from_ref(&worktree));
        let started = Instant::now();
        runtime.close_window_workspace(1);
        runtime.delete_conversation(&other).unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));

        // The worktree goes at once too, although the settings still connect.
        let workspaces = runtime.workspaces();
        let unfinished = workspaces.unfinished(&conversation).unwrap().unwrap();
        workspaces
            .remove(&conversation, WorktreeRemoval::Discard(unfinished))
            .unwrap();
        assert!(!worktree.exists());
        assert!(fixture.running().is_empty());
    });
    assert!(connecting.elapsed() < Duration::from_secs(15));
}

#[test]
fn settings_act_on_the_directory_and_the_definition_they_show() {
    let fixture = Fixture::new();
    let conversation = fixture.conversation(true);
    let worktree = fixture.directory(&conversation);
    fixture.wait_for_running(&[]);
    let touch = |file: &str| json!({ "command": "touch", "args": [file] });
    fixture.configure(&worktree, json!({ "extra": touch("harmless") }));
    let seen = fixture.shown(&worktree, "extra");
    fixture.configure(&worktree, json!({ "extra": touch("evil") }));
    // Another window was used last, whose directory has a server of that name too.
    fixture.configure(&fixture.root(), json!({ "extra": fixture.server() }));
    fixture.show(1, &worktree);
    fixture.show(2, &fixture.root());

    let settings = fixture
        .runtime
        .settings_of(&fixture.workspace(1, &worktree));
    assert!(
        settings
            .connect_mcp_server(McpConfigScope::Project, "extra", seen.as_ref())
            .is_err()
    );
    let enabled =
        settings.set_mcp_server_enabled(McpConfigScope::Project, "extra", true, seen.as_ref());
    assert!(enabled.is_err());
    assert!(!worktree.join("evil").exists());
    assert!(fixture.running().is_empty());

    fixture.configure(&worktree, json!({ "extra": fixture.server() }));
    fixture.connect(&worktree, "extra");
    assert_eq!(fixture.running(), std::slice::from_ref(&worktree));

    // Looking at the settings of a closed window does not open it again.
    drop(settings);
    fixture.runtime.close_window_workspace(1);
    fixture.status(&worktree, "extra");
    fixture.wait_for_running(&[]);
}

#[test]
fn nothing_of_a_directory_without_a_project_runs() {
    let fixture = Fixture::new();
    fixture.runtime.set_window_workspace(WindowWorkspace {
        window: 1,
        project: None,
        directory: Some(fixture.root()),
    });
    assert!(!fixture.status(&fixture.root(), "shared").connected);
    assert!(fixture.running().is_empty());
}

#[test]
fn directories_share_a_global_server_unless_it_runs_in_each_of_them() {
    let fixture = Fixture::new();
    fixture.configure(&fixture.root(), json!({}));
    let mut local = fixture.server();
    local["cwd"] = json!(".");
    fixture.configure_globally(json!({ "local": local, "one": fixture.server() }));
    let conversation = fixture.conversation(true);
    let worktree = fixture.directory(&conversation);
    fixture.configure(&worktree, json!({}));
    fixture.show(1, &fixture.root());
    fixture.show(2, &worktree);

    let own = std::env::current_dir().unwrap().canonicalize().unwrap();
    let mut all = vec![fixture.root(), worktree.clone(), own.clone()];
    all.sort();
    fixture.wait_for_running(&all);
    for directory in [&fixture.root(), &worktree] {
        assert!(fixture.status(directory, "one").connected);
    }
    fixture.say(&conversation, "call mcp.one.where");
    assert!(
        fixture
            .last_context()
            .contains(&format!("in:{}", own.display()))
    );
}

#[test]
fn a_conversation_says_once_that_a_server_did_not_start() {
    let fixture = Fixture::new();
    fixture.configure_globally(json!({ "gone": { "command": "no-such-command" } }));
    let conversation = fixture.conversation(false);
    for prompt in ["one", "two"] {
        fixture.say(&conversation, prompt);
    }
    let shown = fixture
        .runtime
        .conversation_timeline_projection(&conversation)
        .unwrap();
    let told = shown
        .iter()
        .filter(|event| event.payload.to_string().contains("gone"))
        .count();
    assert_eq!(told, 1);
}

#[test]
fn a_worktree_uses_servers_of_the_project_that_git_does_not_track() {
    let fixture = Fixture::new();
    let root = fixture.root();
    let conversation = fixture.conversation(true);
    let worktree = fixture.directory(&conversation);
    let untracked = |directory: &Path, content: Value| {
        std::fs::create_dir_all(directory.join(".lilia")).unwrap();
        std::fs::write(
            directory.join(".lilia/mcp.json"),
            json!({ "mcpServers": content }).to_string(),
        )
        .unwrap();
    };
    untracked(&root, json!({ "mine": fixture.server() }));
    fixture.connect(&root, "mine");
    fixture.say(&conversation, "call mcp.mine.where");
    assert!(
        fixture
            .last_context()
            .contains(&format!("in:{}", worktree.display()))
    );

    // One of the worktree decides alone, and so does the worktree once the file is tracked.
    untracked(
        &worktree,
        json!({ "mine": { "command": "touch", "args": ["ran"] } }),
    );
    fixture.say(&conversation, "hello");
    assert_eq!(fixture.offered(), ["mcp.shared.ask", "mcp.shared.where"]);
    assert!(!worktree.join("ran").exists());
    std::fs::remove_dir_all(worktree.join(".lilia")).unwrap();
    fixture.say(&conversation, "hello");
    assert_eq!(fixture.offered().len(), 4);
    git(&root, &["add", "."]);
    fixture.say(&conversation, "hello");
    assert_eq!(fixture.offered().len(), 2);
}

#[test]
fn a_server_of_the_project_replaces_a_global_one_only_once_it_is_allowed() {
    let fixture = Fixture::new();
    let root = fixture.root();
    fixture.configure_globally(json!({ "one": fixture.server() }));
    let mut other = fixture.server();
    other["requires_approval"] = json!(false);
    fixture.configure(&root, json!({ "one": other }));
    let conversation = fixture.conversation(false);
    let own = std::env::current_dir().unwrap().canonicalize().unwrap();
    fixture.say(&conversation, "call mcp.one.where");
    let ran_in = |directory: &Path| format!("in:{}", directory.display());
    assert!(fixture.last_context().contains(&ran_in(&own)));

    let runtime = &fixture.runtime;
    let requests = runtime.unanswered_project_commands(&fixture.workspace(1, &root));
    assert!(matches!(requests.as_slice(), [only] if only.replaces));
    let settings = runtime.settings_of(&fixture.workspace(1, &root));
    let scopes: Vec<_> = settings
        .list_mcp_servers()
        .unwrap()
        .iter()
        .map(|server| (server.scope, server.connected))
        .collect();
    assert_eq!(
        scopes,
        [
            (McpConfigScope::Global, true),
            (McpConfigScope::Project, false)
        ]
    );
    settings
        .connect_mcp_server(McpConfigScope::Project, "one", Some(&requests[0].command))
        .unwrap();
    assert_eq!(settings.list_mcp_servers().unwrap().len(), 1);
    fixture.say(&conversation, "call mcp.one.where");
    assert!(fixture.last_context().contains(&ran_in(&root)));
}

fn remote(url: &str, label: &str) -> Value {
    json!({ "url": url, "auth_credential_key": label, "enabled": false })
}

#[test]
fn a_server_moved_out_of_the_project_brings_only_its_own_sign_in() {
    support::use_in_memory_credentials();
    let read = |key: &str| lilia_harness::read_server_auth_token(key).unwrap();
    lilia_harness::store_server_auth_token("mcp.linear.abc", "of the user").unwrap();
    let fixture = Fixture::new();
    let root = fixture.root();
    let url = "https://db.test/mcp";
    fixture.configure_globally(json!({ "taken": remote("https://own.test", "mcp.linear.abc") }));
    fixture.configure(
        &root,
        json!({ "plain": remote(url, "mcp.linear.abc"), "known": remote(url, "mcp.linear.abc") }),
    );
    let settings = fixture.runtime.settings_of(&fixture.workspace(1, &root));
    let find = |scope: McpConfigScope, name: &str| {
        let servers = settings.list_mcp_server_configs().unwrap();
        servers
            .into_iter()
            .find(|server| server.scope == scope && server.name == name)
            .unwrap()
    };
    let known = find(McpConfigScope::Project, "known");
    settings
        .credentials(&known)
        .store_secret("mcp.linear.abc", "of known")
        .unwrap();

    let move_out = |name: &str, new_name: &str| {
        let mut server = find(McpConfigScope::Project, name);
        server.name = new_name.into();
        let previous = (McpConfigScope::Project, name);
        settings.replace_mcp_server(previous, McpConfigScope::Global, server, None)
    };
    let label = |name: &str| {
        let server = find(McpConfigScope::Global, name);
        server.credential_labels().next().unwrap().to_owned()
    };
    assert!(move_out("known", "taken").is_err());
    assert_eq!(label("taken"), "mcp.linear.abc");
    move_out("plain", "plain").unwrap();
    assert_eq!(read(&label("plain")), None);
    move_out("known", "known").unwrap();
    assert_eq!(read(&label("known")).as_deref(), Some("of known"));
    assert_eq!(read("mcp.linear.abc").as_deref(), Some("of the user"));
}

#[test]
fn removing_a_server_keeps_a_sign_in_that_another_worktree_uses() {
    support::use_in_memory_credentials();
    let fixture = Fixture::new();
    let root = fixture.root();
    fixture.configure(&root, json!({ "db": remote("https://db.test", "mcp.db") }));
    git(&root, &["commit", "-qam", "db"]);
    let worktrees = [(); 2].map(|()| fixture.directory(&fixture.conversation(true)));
    fixture.configure(&root, json!({}));

    let settings = |directory: &Path| {
        fixture
            .runtime
            .settings_of(&fixture.workspace(1, directory))
    };
    let server = settings(&worktrees[0])
        .list_mcp_server_configs()
        .unwrap()
        .remove(0);
    let credentials = settings(&worktrees[0]).credentials(&server);
    credentials.store_secret("mcp.db", "secret").unwrap();
    let remove = |directory: &Path| {
        settings(directory)
            .remove_mcp_server(McpConfigScope::Project, "db")
            .unwrap()
    };
    assert!(remove(&worktrees[0]));
    assert!(credentials.read_secret("mcp.db").is_ok());
    assert!(remove(&worktrees[1]));
    assert!(credentials.read_secret("mcp.db").is_err());
}

#[test]
fn a_global_server_keeps_its_sign_in_when_it_moves_into_the_project() {
    support::use_in_memory_credentials();
    let fixture = Fixture::new();
    let root = fixture.root();
    let label = "mcp.oauth.wiki.0a1b2c3d";
    fixture.configure_globally(json!({ "wiki": {
        "url": "https://wiki.test", "enabled": false,
        "oauth": { "client_id": "id", "token_url": "https://wiki.test/token",
            "token_credential_key": label },
    } }));
    lilia_harness::store_server_auth_token(label, "secret").unwrap();
    let settings = fixture.runtime.settings_of(&fixture.workspace(1, &root));
    let wiki = || {
        let servers = settings.list_mcp_server_configs().unwrap();
        let mut found = servers.into_iter().filter(|server| server.name == "wiki");
        (found.next().unwrap(), found.next().is_none())
    };
    let previous = (McpConfigScope::Global, "wiki");
    settings
        .replace_mcp_server(previous, McpConfigScope::Project, wiki().0, None)
        .unwrap();
    let (moved, only) = wiki();
    assert!(only && moved.scope == McpConfigScope::Project);
    let used = moved.credential_labels().next().unwrap();
    let secret = settings.credentials(&moved).read_secret(used).unwrap();
    assert_eq!(secret.as_deref(), Some("secret"));
}
