use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use lilia_contracts::ConversationId;
use lilia_harness::{
    HookEvent, HookHandler, HookRule, HookScope, LiliaMode, PermissionDecisionKind,
    SubagentApprovalBroker, SubagentApprovalQueue,
};
use nana_ui::NanaTextShaper;
use nana_ui::runtime::host::RuntimeDocument;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui::runtime::{ActionId, DocumentId, LayoutViewport};
use nana_ui_platform::WindowId;

use crate::actions::action_id_for_mode;
use crate::app::LiliaDesktopApp;
use crate::messages::{
    ConversationMsg, DesktopMessage, SettingsMsg, ShellMsg, SubagentApprovalChoice,
};
use crate::store::{
    ConversationAttention, ConversationStoreStoreFields, McpElicitationRow,
    SessionStoreStoreFields, SettingsStoreStoreFields, ShellStoreStoreFields, SubagentApprovalRow,
    WorkbenchStore, WorkbenchStoreStoreFields, conversation_attention, effective_mode,
    has_blocking_interaction_untracked,
};
use crate::target_ids::CENTER_MCP_ELICITATION_ACCEPT_PREFIX;

struct Bench {
    _home: tempfile::TempDir,
    app: LiliaDesktopApp,
    document: RuntimeDocument,
}

impl Bench {
    fn open(id: u64) -> Self {
        let home = tempfile::tempdir().expect("home");
        let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
        let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
        let doc_id = DocumentId::new(id).expect("doc id");
        let mut document = RuntimeDocument::new(doc_id);
        app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
            .expect("mount");
        Self {
            _home: home,
            app,
            document,
        }
    }

    fn store(&self) -> Store<WorkbenchStore> {
        self.app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
    }

    fn send(&mut self, message: impl Into<DesktopMessage>) {
        self.app
            .process_desktop_message(
                WindowId::PRIMARY,
                self.document.context_mut(),
                None,
                message.into(),
            )
            .expect("dispatch");
        self.document
            .flush(
                LayoutViewport::new(1280.0, 800.0),
                &mut NanaTextShaper::default(),
            )
            .expect("layout");
    }

    fn new_conversation(&mut self, title: &str) -> String {
        let project = self.store().shell().active_project_id().get_untracked();
        self.app
            .new_conversation_in_project(WindowId::PRIMARY, self.document.context_mut(), &project)
            .expect("new task");
        let id = self
            .store()
            .shell()
            .active_conversation_id()
            .get_untracked();
        self.app
            .harness()
            .rename_conversation(&ConversationId::new(&id).expect("id"), title)
            .expect("rename");
        id
    }

    /// Whether the open conversation shows the form with this key.
    fn is_asked_for(&self, form: &str) -> bool {
        let target = format!("{CENTER_MCP_ELICITATION_ACCEPT_PREFIX}{form}");
        self.app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .targets
            .mounted_node_id(self.document.context().world(), &target)
            .is_some()
    }

    fn switch_mode(&mut self, mode: LiliaMode) {
        self.app
            .dispatch_window_action(
                WindowId::PRIMARY,
                self.document.context_mut(),
                &ActionId::new(action_id_for_mode(mode)),
            )
            .expect("switch mode");
    }
}

#[test]
fn mode_belongs_to_the_session_and_carries_into_new_ones() {
    let mut bench = Bench::open(1801);
    let first = bench.new_conversation("first");
    let second = bench.new_conversation("second");
    bench.switch_mode(LiliaMode::Code);
    assert!(effective_mode(bench.store()).is_builtin(LiliaMode::Code));

    bench
        .app
        .select_conversation(WindowId::PRIMARY, bench.document.context_mut(), &first)
        .expect("select first");
    assert!(effective_mode(bench.store()).is_builtin(LiliaMode::Standard));

    bench
        .app
        .select_conversation(WindowId::PRIMARY, bench.document.context_mut(), &second)
        .expect("select second");
    bench.new_conversation("third");
    assert!(effective_mode(bench.store()).is_builtin(LiliaMode::Code));
}

#[test]
fn cost_limit_is_saved_for_the_open_session_only() {
    let mut bench = Bench::open(1802);
    let limited = bench.new_conversation("limited");
    bench.send(ConversationMsg::SetSessionCostLimit(Some(500)));
    bench.new_conversation("free");
    assert_eq!(
        bench
            .store()
            .conversation()
            .session()
            .cost_limit_cents()
            .get_untracked(),
        None
    );
    assert_eq!(
        bench
            .app
            .harness()
            .conversation_cost_limit_usd(&ConversationId::new(&limited).expect("id")),
        Some(5.0)
    );
}

#[test]
fn deciding_a_subagent_approval_releases_the_waiting_subagent() {
    let mut bench = Bench::open(1803);
    let conversation_id = bench.new_conversation("parent");
    let queue = bench.app.subagent_approval_queue();
    let request = super::sample_permission_request();
    let waiting = {
        let queue = queue.clone();
        std::thread::spawn(move || {
            queue.request_approval(
                "sess-1",
                "child",
                &request,
                &serde_json::json!({ "path": "README.md" }),
                &|| false,
            )
        })
    };
    let id = wait_for_request(&queue);
    let row = SubagentApprovalRow {
        id,
        conversation_id: conversation_id.clone(),
        tool: "workspace.write_file".into(),
        detail: "{}".into(),
    };
    bench.send(ConversationMsg::SubagentApprovalsSynced(vec![row.clone()]));
    assert!(has_blocking_interaction_untracked(bench.store()));
    assert_eq!(
        conversation_attention(
            bench.store(),
            &conversation_id,
            lilia_harness::ConversationRunState::Running
        ),
        ConversationAttention::NeedsYou
    );

    bench.send(ConversationMsg::DecideSubagentApproval {
        id,
        choice: SubagentApprovalChoice::AllowForSession,
    });
    assert_eq!(
        waiting.join().expect("subagent"),
        Some(PermissionDecisionKind::Approved)
    );
    assert!(!has_blocking_interaction_untracked(bench.store()));
    assert!(
        bench
            .app
            .harness()
            .session_allowed_tools(&ConversationId::new(&conversation_id).expect("id"))
            .contains(&"workspace.write_file".to_owned())
    );

    // A request of another session does not hold up the open one.
    bench.send(ConversationMsg::SubagentApprovalsSynced(vec![
        SubagentApprovalRow {
            conversation_id: "someone-else".into(),
            ..row
        },
    ]));
    assert!(!has_blocking_interaction_untracked(bench.store()));
}

#[test]
fn a_form_of_an_mcp_server_is_shown_in_the_conversation_that_called_it_only() {
    let mut bench = Bench::open(1807);
    let first = bench.new_conversation("first");
    let second = bench.new_conversation("second");
    let quiet = bench.new_conversation("quiet");
    let form = |conversation: &String| McpElicitationRow {
        directory: None,
        key: conversation.clone(),
        server_name: "demo".into(),
        request_id_json: "1".into(),
        message: "?".into(),
        schema_preview: String::new(),
        fields: Vec::new(),
        conversations: vec![conversation.clone()],
        received_at_ms: 0,
    };
    let forms = vec![form(&first), form(&second)];
    bench.send(SettingsMsg::McpElicitationsSynced(forms));
    assert!(!has_blocking_interaction_untracked(bench.store()));

    for (shown, other) in [(&first, &second), (&second, &first)] {
        bench.send(ShellMsg::SelectConversation(shown.clone()));
        assert!(has_blocking_interaction_untracked(bench.store()));
        assert!(bench.is_asked_for(shown), "{shown} of {first}, {second}");
        assert!(!bench.is_asked_for(other));
    }
    bench.send(ShellMsg::SelectConversation(quiet));
    assert!(!bench.is_asked_for(&first) && !bench.is_asked_for(&second));
}

fn wait_for_request(queue: &SubagentApprovalQueue) -> u64 {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(pending) = queue.pending().first() {
            return pending.id;
        }
        assert!(Instant::now() < deadline, "no request arrived");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn command_isolation_settings_are_saved_and_bad_paths_refused() {
    let mut bench = Bench::open(1804);
    bench.send(SettingsMsg::ToggleCommandIsolation(true));
    bench.send(SettingsMsg::ToggleCommandIsolationNetwork(true));
    bench
        .store()
        .settings()
        .draft_isolation_writable_paths()
        .set("/srv/cache\n\n".into());
    bench.send(SettingsMsg::SaveCommandIsolationPaths);
    let saved = bench.app.harness().command_isolation();
    assert!(saved.enabled && saved.network_allowed);
    assert_eq!(
        saved.writable_paths,
        [std::path::PathBuf::from("/srv/cache")]
    );

    bench
        .store()
        .settings()
        .draft_isolation_writable_paths()
        .set("relative/dir".into());
    let _ = bench.app.process_desktop_message(
        WindowId::PRIMARY,
        bench.document.context_mut(),
        None,
        SettingsMsg::SaveCommandIsolationPaths.into(),
    );
    assert_eq!(bench.app.harness().command_isolation(), saved);
}

#[test]
fn editing_an_http_hook_keeps_its_headers() {
    let mut bench = Bench::open(1805);
    let headers = BTreeMap::from([("X-Team".to_owned(), "core".to_owned())]);
    bench
        .app
        .harness()
        .window_settings()
        .upsert_hook(
            HookScope::Global,
            HookRule {
                id: "notify".into(),
                event: HookEvent::PostToolUse,
                handler: HookHandler::Http {
                    url: "https://hooks.example.com/a".into(),
                    headers: headers.clone(),
                    allowed_env_vars: Vec::new(),
                },
                timeout_ms: 5_000,
                enabled: true,
                ..Default::default()
            },
        )
        .expect("hook");
    bench.send(SettingsMsg::RefreshRuntime);
    bench.send(SettingsMsg::EditHookRule {
        id: "notify".into(),
        scope: "global".into(),
    });
    bench
        .store()
        .settings()
        .draft_hook_url()
        .set("https://hooks.example.com/b".into());
    bench.send(SettingsMsg::SaveHookRule);

    let rule = bench
        .app
        .harness()
        .window_settings()
        .list_hooks()
        .expect("hooks")
        .into_iter()
        .find(|rule| rule.id == "notify")
        .expect("rule");
    assert_eq!(
        rule.handler,
        HookHandler::Http {
            url: "https://hooks.example.com/b".into(),
            headers,
            allowed_env_vars: Vec::new(),
        }
    );
}

#[test]
fn the_pending_list_only_reads_conversations_that_wait_for_the_user() {
    let home = tempfile::tempdir().expect("home");
    let ask = |runtime: &lilia_harness::LiliaHarnessRuntime, conversation_id: &ConversationId| {
        let session = runtime
            .ensure_conversation_session(conversation_id)
            .expect("session");
        let mut request = super::sample_permission_request();
        request.session_id = session.session_id.clone();
        let turn_id = request.turn_id.clone();
        let event = |offset: u64, event: serde_json::Value| {
            serde_json::from_value(serde_json::json!({
                "session_id": session.session_id,
                "sequence": session.next_event_sequence + offset,
                "event": event,
            }))
            .expect("event")
        };
        runtime
            .engine()
            .append_session_history(
                &session.session_id,
                Vec::new(),
                vec![
                    event(
                        1,
                        serde_json::json!({ "type": "approval_request", "request": request }),
                    ),
                    event(
                        2,
                        serde_json::json!({
                            "type": "turn_state",
                            "turn_id": turn_id,
                            "status": "waiting_approval",
                        }),
                    ),
                ],
                false,
            )
            .expect("append");
    };
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let waiting = runtime
        .create_conversation(None, "Waiting")
        .expect("task")
        .id;
    let quiet = runtime.create_conversation(None, "Quiet").expect("task").id;
    ask(&runtime, &waiting);
    drop(runtime);

    let runtime = super::reopen_runtime(home.path(), LiliaMode::Standard);
    // Behind the index's back: the list would show this conversation if it read its log.
    ask(&runtime, &quiet);
    let rows = crate::app::workbench::collect_global_pending_interactions(
        &runtime,
        &runtime.list_projects().expect("projects"),
        &runtime.list_conversations().expect("tasks"),
    );

    let listed: Vec<&str> = rows
        .iter()
        .map(|row| row.conversation_id.as_str())
        .collect();
    assert_eq!(listed, [waiting.as_str()]);
}
