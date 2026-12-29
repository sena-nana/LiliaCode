use lilia_harness::{AgentMessage, ConversationId, LiliaMode, LiliaTrajectoryView};
use nana_ui::NanaTextShaper;
use nana_ui::runtime::host::RuntimeDocument;
use nana_ui::runtime::view::{StoreList, StorePath};
use nana_ui::runtime::{ActionId, DocumentId, KeyContext, LayoutViewport};
use nana_ui::theme::ThemeAppearance;
use nana_ui_platform::WindowId;

use crate::actions::{ACTION_MODE_CODE, ACTION_NEW_CONVERSATION, build_action_registry};
use crate::app::LiliaDesktopApp;
use crate::store::{
    BrowserStoreStoreFields, ComposerStoreStoreFields, ConversationOverlaysStoreStoreFields,
    ConversationStoreStoreFields, FilesStoreStoreFields, GitStoreStoreFields,
    InteractionsStoreStoreFields, LiveStreamStoreStoreFields, SettingsStoreStoreFields,
    ShellStoreStoreFields, SubagentsStoreStoreFields, TerminalStoreStoreFields,
    TimelineStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
};
use crate::view::mount_workbench_view;

use super::{populated_sample_store, reopen_runtime, run_git};

#[test]
fn reactive_workbench_mounts_and_updates_store_cleanly() {
    let doc_id = DocumentId::new(1001).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let (_mounted, store) = mount_workbench_view(
        document.context_mut(),
        doc_id,
        WorkbenchStore::initial(LiliaMode::Standard),
    )
    .expect("mount reactive workbench");

    let viewport = LayoutViewport::new(1280.0, 720.0);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    assert_eq!(
        store
            .conversation()
            .composer()
            .active_mode()
            .get_untracked(),
        "standard"
    );
    assert_eq!(store.shell().projects().len(), 0);
    assert_eq!(store.shell().conversations().len(), 0);
    assert_eq!(store.conversation().timeline().timeline_entries().len(), 0);
    assert_eq!(store.conversation().interactions().approvals().len(), 0);
    assert_eq!(store.tools().subagents().trajectory().len(), 0);
    assert_eq!(
        store
            .conversation()
            .interactions()
            .pending_approval_count()
            .get_untracked(),
        0
    );
    assert!(!store.settings().provider_ready().get_untracked());
    assert_eq!(store.settings().cache_hit_label().get_untracked(), "--");

    let registry = build_action_registry();
    let ctx = KeyContext::new(["workbench"]);
    assert!(registry.is_available(&ActionId::new(ACTION_MODE_CODE), &ctx));
    assert!(registry.is_available(&ActionId::new(ACTION_NEW_CONVERSATION), &ctx));

    store
        .conversation()
        .composer()
        .active_mode()
        .set(String::from("code"));
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");
    assert_eq!(
        store
            .conversation()
            .composer()
            .active_mode()
            .get_untracked(),
        "code"
    );
}

#[test]
fn desktop_app_persists_projects_conversations_and_syncs_trajectory_across_reopen() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1002).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 720.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.set_viewport_size(1440.0, 900.0);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(session.store.shell().projects().len(), 1);
        assert_eq!(
            session.store.shell().projects().get_untracked()[0].id,
            lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID
        );
        assert_eq!(session.store.shell().conversations().len(), 0);
    }

    app.dispatch_window_action(
        WindowId::PRIMARY,
        document.context_mut(),
        &ActionId::new(ACTION_NEW_CONVERSATION),
    )
    .expect("new task action");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(session.store.shell().projects().len(), 1);
        assert_eq!(session.store.shell().conversations().len(), 1);
        assert_eq!(
            session.store.shell().active_project_id().get_untracked(),
            lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID
        );
    }

    let explicit_dir = home.path().join("explicit-project");
    std::fs::create_dir_all(&explicit_dir).expect("create explicit project dir");
    app.open_project_folder(
        WindowId::PRIMARY,
        document.context_mut(),
        explicit_dir.to_str().expect("utf8 path"),
    )
    .expect("open explicit project");
    let explicit_project_id = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session.store.shell().active_project_id().get_untracked()
    };
    app.new_conversation_in_project(
        WindowId::PRIMARY,
        document.context_mut(),
        &explicit_project_id,
    )
    .expect("new task in project");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let (created_project_id, created_conversation_id) = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(session.store.shell().projects().len(), 2);
        assert_eq!(session.store.shell().conversations().len(), 2);
        let project_id = session.store.shell().active_project_id().get_untracked();
        let conversation_id = session
            .store
            .shell()
            .active_conversation_id()
            .get_untracked();
        assert!(!project_id.is_empty());
        assert!(!conversation_id.is_empty());
        assert_eq!(
            session
                .store
                .conversation()
                .interactions()
                .pending_approval_count()
                .get_untracked(),
            0
        );
        (project_id, conversation_id)
    };

    app.dispatch_window_action(
        WindowId::PRIMARY,
        document.context_mut(),
        &ActionId::new(ACTION_MODE_CODE),
    )
    .expect("switch mode action");
    document.flush(viewport, &mut shaper).expect("layout flush");
    assert!(
        crate::store::effective_mode(
            app.window_session(WindowId::PRIMARY)
                .expect("session")
                .store
        )
        .is_builtin(LiliaMode::Code)
    );

    drop(app);

    let reopened_runtime = reopen_runtime(home.path(), LiliaMode::Standard);
    let mut reopened_app = LiliaDesktopApp::from_harness(reopened_runtime).expect("recreate");
    let doc2_id = DocumentId::new(1003).expect("valid document id");
    let mut document2 = super::open_document(doc2_id);
    reopened_app
        .mount_window(WindowId::PRIMARY, document2.context_mut(), doc2_id)
        .expect("mount reopened window");
    document2.context_mut().flush_reactive().expect("flush");
    document2
        .flush(viewport, &mut shaper)
        .expect("layout flush");

    let reopened_session = reopened_app
        .window_session(WindowId::PRIMARY)
        .expect("reopened session");
    assert_eq!(reopened_session.store.shell().projects().len(), 2);
    assert_eq!(reopened_session.store.shell().conversations().len(), 2);
    assert_eq!(
        reopened_session
            .store
            .shell()
            .active_project_id()
            .get_untracked(),
        created_project_id
    );
    assert_eq!(
        reopened_session
            .store
            .shell()
            .active_conversation_id()
            .get_untracked(),
        created_conversation_id
    );

    let second_project = reopened_app
        .harness()
        .create_project("Secondary", None)
        .expect("create secondary project");
    let second_conversation = reopened_app
        .harness()
        .create_conversation(Some(&second_project.id), "Secondary task")
        .expect("create secondary task");
    let _ = reopened_app
        .harness()
        .ensure_conversation_session(&second_conversation.id)
        .expect("bind secondary task session");

    reopened_app
        .select_conversation(
            WindowId::PRIMARY,
            document2.context_mut(),
            second_conversation.id.as_str(),
        )
        .expect("select second task");
    document2
        .flush(viewport, &mut shaper)
        .expect("layout flush");

    {
        let session = reopened_app
            .window_session(WindowId::PRIMARY)
            .expect("session");
        assert_eq!(
            session.store.shell().active_project_id().get_untracked(),
            second_project.id.as_str()
        );
        assert_eq!(
            session
                .store
                .shell()
                .active_conversation_id()
                .get_untracked(),
            second_conversation.id.as_str()
        );
        assert_eq!(
            session
                .store
                .conversation()
                .interactions()
                .pending_approval_count()
                .get_untracked(),
            0
        );
        assert_eq!(session.store.tools().subagents().trajectory().len(), 0);
    }

    let empty_project = reopened_app
        .harness()
        .create_project("Empty Project", None)
        .expect("create empty project");
    reopened_app
        .select_project(
            WindowId::PRIMARY,
            document2.context_mut(),
            empty_project.id.as_str(),
        )
        .expect("select empty project");
    document2
        .flush(viewport, &mut shaper)
        .expect("layout flush");

    {
        let session = reopened_app
            .window_session(WindowId::PRIMARY)
            .expect("session");
        assert_eq!(
            session.store.shell().active_project_id().get_untracked(),
            empty_project.id.as_str()
        );
        assert_eq!(
            session
                .store
                .shell()
                .active_conversation_id()
                .get_untracked(),
            ""
        );
        assert_eq!(session.store.tools().subagents().trajectory().len(), 0);
    }
}

#[test]
fn prompt_submission_with_missing_provider_fails_cleanly_without_corrupting_timeline() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1004).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.dispatch_window_action(
        WindowId::PRIMARY,
        document.context_mut(),
        &ActionId::new(ACTION_NEW_CONVERSATION),
    )
    .expect("create task");

    let conversation_id = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(!session.store.settings().provider_ready().get_untracked());
        session
            .store
            .conversation()
            .composer()
            .draft_prompt()
            .set(String::from("Inspect workspace"));
        session
            .store
            .shell()
            .active_conversation_id()
            .get_untracked()
    };

    let err = app
        .submit_prompt(WindowId::PRIMARY, document.context_mut())
        .expect_err("missing provider must fail cleanly");
    assert!(err.to_string().contains("尚未配置模型服务"));

    app.record_error_status(WindowId::PRIMARY, document.context_mut(), &err);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let session = app.window_session(WindowId::PRIMARY).expect("session");
    assert_eq!(
        session
            .store
            .conversation()
            .timeline()
            .timeline_entries()
            .len(),
        0
    );
    assert_eq!(
        session
            .store
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked(),
        "Inspect workspace"
    );
    assert!(
        session
            .store
            .shell()
            .toast_message()
            .get_untracked()
            .contains("尚未配置模型服务")
    );

    let parsed_conversation = ConversationId::new(&conversation_id).expect("task id");
    assert!(
        app.harness()
            .conversation_messages(&parsed_conversation)
            .expect("task messages")
            .is_empty()
    );
}

#[test]
fn approval_card_and_cache_telemetry_project_cleanly_into_store() {
    let initial = populated_sample_store();
    let doc_id = DocumentId::new(1005).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let (_mounted, store) =
        mount_workbench_view(document.context_mut(), doc_id, initial).expect("mount view");

    document.context_mut().flush_reactive().expect("flush");
    document
        .flush(LayoutViewport::new(1280.0, 800.0), &mut shaper)
        .expect("layout flush");

    assert!(store.settings().provider_ready().get_untracked());
    assert_eq!(store.conversation().timeline().timeline_entries().len(), 2);
    let entries = store
        .conversation()
        .timeline()
        .timeline_entries()
        .get_untracked();
    assert_eq!(entries[0].role, crate::timeline::TimelineRole::User);
    assert_eq!(entries[1].role, crate::timeline::TimelineRole::Reply);

    assert_eq!(store.conversation().interactions().approvals().len(), 1);
    assert_eq!(
        store
            .conversation()
            .interactions()
            .pending_approval_count()
            .get_untracked(),
        1
    );
    let approval = store
        .conversation()
        .interactions()
        .approvals()
        .get_untracked()
        .pop()
        .expect("approval");
    assert_eq!(approval.session_id, "sess-1");
    assert_eq!(approval.turn_id, "turn-1");
    assert_eq!(approval.action_id, "act-1");
    assert_eq!(approval.tool, "workspace.write_file");
    assert_eq!(approval.summary, "Write README.md");
    assert_eq!(approval.version, 2);

    assert_eq!(store.settings().total_tokens().get_untracked(), 300);
    assert_eq!(store.settings().cache_read_tokens().get_untracked(), 200);
    assert_eq!(store.settings().cache_creation_tokens().get_untracked(), 40);
    assert_eq!(store.settings().cache_hit_label().get_untracked(), "80.0%");
}

#[test]
fn desktop_tabs_refresh_diff_against_real_git_repo() {
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    run_git(workspace.path(), &["init"]);
    run_git(workspace.path(), &["config", "user.name", "Lilia Test"]);
    run_git(
        workspace.path(),
        &["config", "user.email", "lilia@example.com"],
    );
    std::fs::write(
        workspace.path().join("lib.rs"),
        "pub fn alpha() -> i32 { 1 }\n",
    )
    .expect("write lib.rs");
    run_git(workspace.path(), &["add", "."]);
    run_git(workspace.path(), &["commit", "-m", "initial"]);

    std::fs::write(
        workspace.path().join("lib.rs"),
        "pub fn alpha() -> i32 { 2 }\n",
    )
    .expect("modify lib.rs");
    std::fs::write(workspace.path().join("extra.txt"), "untracked\n").expect("write extra");

    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let project = runtime
        .create_project(
            "GitWorkspace",
            Some(&workspace.path().display().to_string()),
        )
        .expect("create project");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1020).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.set_viewport_size(1440.0, 900.0);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.shell().active_tab().get_untracked(),
            crate::store::WorkbenchTab::Conversation
        );
        assert_eq!(
            session.store.shell().active_project_id().get_untracked(),
            project.id.as_str()
        );
        assert!(session.store.tools().git().git_is_repo().get_untracked());
        assert_eq!(session.store.tools().git().diff_files().len(), 1);
        assert_eq!(
            session.store.tools().git().diff_files().get_untracked()[0].path,
            "lib.rs"
        );
    }

    app.select_tab(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Diff,
    )
    .expect("select diff tab");
    document.flush(viewport, &mut shaper).expect("layout flush");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .active_tab()
            .get_untracked(),
        crate::store::WorkbenchTab::Diff
    );

    std::fs::write(
        workspace.path().join("lib.rs"),
        "pub fn alpha() -> i32 { 3 }\npub fn beta() -> i32 { 4 }\n",
    )
    .expect("update lib.rs again");
    app.refresh_diff(WindowId::PRIMARY, document.context_mut())
        .expect("refresh diff");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let session = app.window_session(WindowId::PRIMARY).expect("session");
    let files = session.store.tools().git().diff_files().get_untracked();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "lib.rs");
    assert!(
        files[0]
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter())
            .any(|line| line.kind == "added" && line.text.contains("beta"))
    );
    assert!(
        session
            .store
            .tools()
            .git()
            .git_entries()
            .get_untracked()
            .iter()
            .any(|entry| entry.bucket == "Untracked" && entry.path == "extra.txt")
    );

    // Verify action-driven tab navigation as well.
    app.dispatch_window_action(
        WindowId::PRIMARY,
        document.context_mut(),
        &ActionId::new(crate::actions::ACTION_TAB_TERMINAL),
    )
    .expect("action tab terminal");
    document.flush(viewport, &mut shaper).expect("layout flush");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .active_tab()
            .get_untracked(),
        crate::store::WorkbenchTab::Terminal
    );
}

#[test]
fn desktop_save_provider_profile_writes_non_secret_providers_json() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1021).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.select_tab(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Settings,
    )
    .expect("select settings tab");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .settings()
            .draft_provider_id()
            .set(String::from("openai-main"));
        session
            .store
            .settings()
            .draft_protocol_family()
            .set(String::from("openai.chat-completions"));
        session
            .store
            .settings()
            .draft_endpoint()
            .set(String::from("https://api.openai.com/v1"));
        session
            .store
            .settings()
            .draft_provider_model_rows()
            .set(enabled_model_rows(&["gpt-4o-mini"]));
        session
            .store
            .settings()
            .draft_provider_is_default()
            .set(true);
    }

    app.save_provider_profile(WindowId::PRIMARY, document.context_mut())
        .expect("save provider profile");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let session = app.window_session(WindowId::PRIMARY).expect("session");
    let providers = session.store.settings().providers().get_untracked();
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0].id, "openai-main");
    assert_eq!(providers[0].protocol_family, "openai.chat-completions");
    assert_eq!(providers[0].endpoint, "https://api.openai.com/v1");
    assert_eq!(providers[0].model, "gpt-4o-mini");
    assert!(providers[0].is_default);
    assert_eq!(
        session
            .store
            .settings()
            .editing_provider_id()
            .get_untracked(),
        "openai-main"
    );
    assert!(
        session
            .store
            .settings()
            .provider_draft_open()
            .get_untracked()
    );

    let raw_json =
        std::fs::read_to_string(home.path().join("providers.json")).expect("read providers.json");
    assert!(raw_json.contains("openai-main"));
    assert!(!raw_json.contains("api_key"));
    assert!(!raw_json.contains("sk-"));

    // Reject empty/invalid endpoint on save.
    session
        .store
        .settings()
        .draft_provider_id()
        .set(String::from("bad-provider"));
    session
        .store
        .settings()
        .draft_protocol_family()
        .set(String::from("openai.chat-completions"));
    session
        .store
        .settings()
        .draft_endpoint()
        .set(String::from("not-a-url"));
    session
        .store
        .settings()
        .draft_provider_model_rows()
        .set(enabled_model_rows(&["gpt-4o-mini"]));
    let err = app
        .save_provider_profile(WindowId::PRIMARY, document.context_mut())
        .expect_err("must reject invalid endpoint");
    assert!(err.to_string().contains("http"));
}

#[test]
fn desktop_syncs_subagents_terminal_records_and_domain_summary() {
    use lilia_contracts::{
        Actor, AgentSessionRef, ArtifactId, AssetContent, AssetUsage, AssetVersion,
        DesignPrinciple, MilestoneId, ProductArtifact, ProductEntity, ProductMilestone,
        ProductRevision, ProductWorkflow, ProjectAsset, ProjectAssetId, WorkflowId,
    };
    use lilia_harness::AgentRole;
    use lilia_storage::ProductRepository as _;

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let insert = |entity: ProductEntity| {
        // Nothing in the program creates these yet.
        runtime
            .product_store()
            .db()
            .lock()
            .execute(
                "INSERT INTO product_entities(kind, id, payload_json, revision)
                 VALUES (?1, ?2, ?3, 1)",
                rusqlite::params![
                    entity.kind().as_str(),
                    entity.id(),
                    serde_json::to_string(&entity).expect("payload")
                ],
            )
            .expect("store entity");
    };
    let project = runtime.create_project("DomainRepo", None).expect("project");
    let conversation = runtime
        .create_conversation(Some(&project.id), "Inspect domain and subagents")
        .expect("task");

    let milestone = ProductMilestone::new(
        MilestoneId::new("ms-desktop-1").expect("ms id"),
        project.id.clone(),
        "M3 Desktop Panels",
    )
    .expect("milestone");
    insert(ProductEntity::Milestone(milestone));

    let mut workflow = ProductWorkflow::new(
        WorkflowId::new("wf-desktop-1").expect("wf id"),
        "Verify Diff",
    )
    .expect("workflow");
    workflow.publish();
    runtime
        .product_store()
        .create_workflow(workflow)
        .expect("store workflow");

    let asset = ProjectAsset {
        id: ProjectAssetId::new("asset-desktop-1").unwrap(),
        project_id: project.id,
        usage: AssetUsage::Always,
        sort_order: 0,
        current: AssetVersion {
            number: 1,
            content: AssetContent::DesignPrinciple(DesignPrinciple {
                title: "Style Standard".into(),
                text: "One way in".into(),
                ..Default::default()
            }),
            author: Actor::User,
            created_at: 1,
            restored_from: None,
        },
        revision: ProductRevision::INITIAL,
    };
    runtime
        .product_store()
        .transact(|tx| tx.insert_asset(&asset))
        .unwrap();

    let mut memory = ProductArtifact::new(
        ArtifactId::new("mem-desktop-1").expect("artifact id"),
        conversation.id,
        AgentSessionRef::new("sess-desktop-1").expect("session ref"),
        "memory:nanaui-borders",
        "text/plain",
    )
    .expect("artifact");
    memory.provenance = Some(String::from("memory"));
    insert(ProductEntity::Artifact(memory));

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1022).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.select_tab(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Subagents,
    )
    .expect("select subagents tab");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let _session = app.window_session(WindowId::PRIMARY).expect("session");

    // Verify TerminalRecordRow projection helpers cleanly.
    let term_msg = AgentMessage {
        role: AgentRole::Tool,
        content: serde_json::json!({
            "exit_code": 0,
            "timed_out": false,
            "stdout": "cargo test ok\n",
            "stderr": "",
            "truncated": false,
            "duration_ms": 42
        })
        .to_string(),
        name: Some(String::from("terminal.exec")),
        metadata: Some(serde_json::json!({ "call_id": "call-term-9" })),
        parts: Vec::new(),
    };
    let terminal_rows = crate::store::terminal_rows_from_conversation(&[term_msg], None);
    assert_eq!(terminal_rows.len(), 1);
    assert_eq!(terminal_rows[0].call_summary, "terminal.exec (call-term-9)");
    assert_eq!(terminal_rows[0].exit_label, "exit 0");
    assert!(!terminal_rows[0].is_error);
    assert_eq!(terminal_rows[0].stdout, "cargo test ok\n");
    assert_eq!(terminal_rows[0].duration_label, "42 ms");
}

#[test]
fn desktop_plugins_tab_scaffolds_validates_reloads_and_refreshes_runtime() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Creator).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1040).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.set_viewport_size(1440.0, 900.0);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    app.window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .settings()
        .advanced_subtab()
        .set(String::from("extensions"));
    app.select_settings_section(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::SettingsSection::Advanced,
    )
    .expect("switch to settings advanced extensions section");
    app.refresh_runtime(WindowId::PRIMARY, document.context_mut())
        .expect("refresh runtime");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.shell().active_tab().get_untracked(),
            crate::store::WorkbenchTab::Settings
        );
        assert_eq!(
            session
                .store
                .settings()
                .active_settings_section()
                .get_untracked(),
            crate::store::SettingsSection::Advanced
        );
        assert_eq!(
            session
                .store
                .settings()
                .runtime_active_mode()
                .get_untracked(),
            "creator"
        );
        assert!(
            session
                .store
                .settings()
                .runtime_tools()
                .get_untracked()
                .iter()
                .any(|tool| tool.name == "creator.inspect_runtime")
        );
        assert!(
            session
                .store
                .settings()
                .runtime_context_providers()
                .get_untracked()
                .iter()
                .any(|provider| provider.id == "lilia.context.plugins")
        );
        assert_eq!(session.store.settings().user_plugins().len(), 0);

        session
            .store
            .settings()
            .draft_plugin_id()
            .set(String::from("demo-helper"));
        session
            .store
            .settings()
            .draft_plugin_name()
            .set(String::from("Demo Helper"));
        session
            .store
            .settings()
            .draft_plugin_description()
            .set(String::from("Rust-only workspace helper plugin"));
    }

    app.scaffold_plugin(WindowId::PRIMARY, document.context_mut())
        .expect("scaffold plugin");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let plugin_dir = home.path().join("plugins").join("demo-helper");
    assert!(plugin_dir.join("manifest.json").is_file());
    assert!(plugin_dir.join("Cargo.toml").is_file());
    assert!(plugin_dir.join("src").join("lib.rs").is_file());

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.settings().draft_plugin_id().get_untracked(),
            ""
        );
        assert_eq!(
            session.store.settings().draft_plugin_name().get_untracked(),
            ""
        );
        assert_eq!(
            session
                .store
                .settings()
                .draft_plugin_description()
                .get_untracked(),
            ""
        );
        let plugins = session.store.settings().user_plugins().get_untracked();
        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0].plugin_id, "demo-helper");
        assert!(plugins[0].valid);
        assert!(plugins[0].errors_summary.is_empty());
    }

    app.validate_plugin(WindowId::PRIMARY, document.context_mut(), "demo-helper")
        .expect("validate scaffolded plugin");
    document.flush(viewport, &mut shaper).expect("layout flush");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .toast_message()
            .get_untracked()
            .contains("扩展 `demo-helper` 校验通过")
    );

    let shown = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session.store.settings().user_plugins().get_untracked()
    };
    assert_eq!(shown[0].consent, lilia_harness::PluginConsent::Missing);
    let seen = shown[0].start.clone().expect("the start command");
    app.allow_plugin(WindowId::PRIMARY, document.context_mut(), seen)
        .expect("allow the plugin");
    document.flush(viewport, &mut shaper).expect("layout flush");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let scopes = session.store.settings().runtime_scopes().get_untracked();
        assert!(scopes.iter().any(|scope| {
            scope.plugin_id == "demo-helper" && scope.generation == 1 && scope.state == "Active"
        }));
    }

    app.reload_plugin(WindowId::PRIMARY, document.context_mut(), "demo-helper")
        .expect("second reload");
    document.flush(viewport, &mut shaper).expect("layout flush");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let scopes = session.store.settings().runtime_scopes().get_untracked();
        let demo_scopes: Vec<_> = scopes
            .iter()
            .filter(|scope| scope.plugin_id == "demo-helper")
            .collect();
        assert_eq!(demo_scopes.len(), 1);
        assert_eq!(demo_scopes[0].generation, 2);
        assert_eq!(demo_scopes[0].state, "Active");
        assert!(
            session
                .store
                .shell()
                .toast_message()
                .get_untracked()
                .contains("已重载扩展 `demo-helper`")
        );
    }

    // Introduce an invalid plugin with forbidden JS asset and confirm zero leaked scope.
    let bad_dir = home.path().join("plugins").join("bad-web-plugin");
    std::fs::create_dir_all(bad_dir.join("src")).expect("create bad dir");
    std::fs::write(
        bad_dir.join("manifest.json"),
        serde_json::json!({
            "plugin_id": "bad-web-plugin",
            "name": "Bad Web",
            "version": "0.1.0",
            "description": "Forbidden JS test",
            "protocol_id": "lilia.user.bad/execute@1",
            "tools": [],
            "context_providers": []
        })
        .to_string(),
    )
    .expect("write manifest");
    std::fs::write(
        bad_dir.join("Cargo.toml"),
        "[package]\nname = \"bad-web-plugin\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write Cargo.toml");
    std::fs::write(bad_dir.join("src").join("lib.rs"), "").expect("write lib.rs");
    std::fs::write(bad_dir.join("index.js"), "console.log('invalid');").expect("write js");

    app.refresh_runtime(WindowId::PRIMARY, document.context_mut())
        .expect("refresh runtime with invalid plugin");
    document.flush(viewport, &mut shaper).expect("layout flush");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let plugins = session.store.settings().user_plugins().get_untracked();
        let bad = plugins
            .iter()
            .find(|p| p.plugin_id == "bad-web-plugin")
            .expect("bad plugin listed");
        assert!(!bad.valid);
        assert!(!bad.errors_summary.is_empty());
    }

    app.validate_plugin(WindowId::PRIMARY, document.context_mut(), "bad-web-plugin")
        .expect("validate returns invalid report");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .toast_message()
            .get_untracked()
            .contains("校验未通过")
    );

    assert!(
        app.reload_plugin(WindowId::PRIMARY, document.context_mut(), "bad-web-plugin")
            .is_err()
    );
    assert!(
        !app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .settings()
            .runtime_scopes()
            .get_untracked()
            .iter()
            .any(|scope| scope.plugin_id == "bad-web-plugin")
    );
}

#[test]
fn desktop_browser_and_remote_controls_sync_and_persist_across_reopen() {
    use lilia_harness::{
        AndroidEndpoint, BrowserControl, BrowserHostRequest, BrowserHostRequestKind, BrowserPage,
        BrowserScope, BrowserState, PROTOCOL_VERSION, PairDeviceInput, ProjectId,
    };

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1060).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.set_viewport_size(1440.0, 900.0);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    app.dispatch_window_action(
        WindowId::PRIMARY,
        document.context_mut(),
        &ActionId::new(crate::actions::ACTION_TAB_BROWSER),
    )
    .expect("switch to browser tab");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.shell().active_tab().get_untracked(),
            crate::store::WorkbenchTab::Browser
        );
        assert_eq!(
            session
                .store
                .tools()
                .browser()
                .browser_available()
                .get_untracked(),
            app.harness().browser_available()
        );
        assert!(session.store.tools().browser().browser_tabs().is_empty());
        assert!(
            session
                .store
                .tools()
                .browser()
                .browser_host_requests()
                .is_empty()
        );
    }

    // Verify BrowserSessionManager fails loudly when unavailable and URL redaction + WebSurfaceRequest helper work.
    let sample_scope = BrowserScope {
        project_id: ProjectId::new("proj-1").expect("proj id"),
        conversation_id: ConversationId::new("task-1").expect("task id"),
        tab_id: String::from("tab-main"),
    };
    let unavailable_mgr =
        lilia_harness::BrowserSessionManager::unavailable_in_dir(home.path().join("unavail"));
    let open_err = unavailable_mgr
        .open_scope(&sample_scope)
        .expect_err("unavailable browser backend must fail loudly");
    assert_eq!(open_err.code(), "agent.provider_unavailable");

    let sample_row = crate::store::BrowserTabRow::from_state(&BrowserState {
        scope: sample_scope.clone(),
        lifecycle: 1,
        page_version: 2,
        control: BrowserControl::Agent,
        page: BrowserPage {
            url: String::from("https://user:secret@example.test/app?token=abc#frag"),
            title: String::from("Example App"),
            targets: Vec::new(),
            screenshot_artifact: None,
            screenshot_bytes: None,
        },
    });
    assert_eq!(sample_row.safe_url, "https://example.test/app");
    let snap_path = home.path().join("browser-sample.png");
    let png_bytes = super::write_sample_png(&snap_path, 2, 2, &[255u8; 16]);
    let decoded =
        crate::app::decode_browser_png_bytes(&png_bytes).expect("decode valid browser png");
    assert_eq!(decoded.0, 2);
    assert_eq!(decoded.1, 2);
    assert_eq!(decoded.2.len(), 16);
    assert!(crate::app::decode_browser_png_bytes(b"not-a-png").is_err());

    let host_row = crate::store::BrowserHostRequestRow::from_request(&BrowserHostRequest {
        id: 42,
        scope: sample_scope,
        lifecycle: 1,
        page_version: 2,
        kind: BrowserHostRequestKind::NewWindow {
            url: String::from("https://alice:pw@popup.test/login?code=secret"),
        },
    });
    assert!(!host_row.detail.contains("secret"));
    assert!(!host_row.detail.contains("pw"));
    assert!(host_row.detail.contains("https://popup.test/login"));

    // Switch to Settings and drive Remote Control controls.
    app.select_tab(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Settings,
    )
    .expect("select settings tab");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(!session.store.shell().remote_host_enabled().get_untracked());
        assert_eq!(
            session.store.shell().remote_state_label().get_untracked(),
            "disabled"
        );
        assert!(
            session
                .store
                .shell()
                .remote_pairing_uri()
                .get_untracked()
                .is_empty()
        );
    }

    // Toggle host enabled.
    app.remote_toggle_host(WindowId::PRIMARY, document.context_mut())
        .expect("enable remote host");
    document.flush(viewport, &mut shaper).expect("layout flush");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.shell().remote_host_enabled().get_untracked());
        assert_eq!(
            session.store.shell().remote_state_label().get_untracked(),
            "ready"
        );
    }

    // Start pairing and assert lilia-remote://pair?v=1&... URI.
    app.remote_start_pairing(WindowId::PRIMARY, document.context_mut())
        .expect("start remote pairing");
    document.flush(viewport, &mut shaper).expect("layout flush");
    let pairing_uri = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.shell().remote_state_label().get_untracked(),
            "pairing"
        );
        let uri = session.store.shell().remote_pairing_uri().get_untracked();
        assert!(
            uri.starts_with("lilia-remote://pair?v=1&"),
            "unexpected pairing uri: {uri}"
        );
        uri
    };

    // Complete pairing via runtime using the active ticket and challenge.
    let active_pairing = app
        .harness()
        .remote_status()
        .expect("remote status")
        .active_pairing
        .expect("active pairing ticket");
    assert_eq!(active_pairing.pairing_uri, pairing_uri);
    app.harness()
        .remote_pair_device(PairDeviceInput {
            ticket_id: active_pairing.ticket_id,
            challenge: active_pairing.challenge,
            device_name: String::from("Pixel 9 Pro"),
            protocol_version: PROTOCOL_VERSION,
            android_endpoint: AndroidEndpoint {
                endpoint_id: String::from("android-pixel-9"),
                relay_url: None,
                direct_addresses: Vec::new(),
            },
        })
        .expect("pair device");

    // Cancel active pairing and verify paired device synced.
    app.remote_cancel_pairing(WindowId::PRIMARY, document.context_mut())
        .expect("cancel pairing");
    document.flush(viewport, &mut shaper).expect("layout flush");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            session
                .store
                .shell()
                .remote_pairing_uri()
                .get_untracked()
                .is_empty()
        );
        let devices = session.store.shell().remote_devices().get_untracked();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].device_id, "android-pixel-9");
        assert_eq!(devices[0].device_name, "Pixel 9 Pro");
    }

    // Reopen $LILIA_HOME cleanly and verify persistence, then revoke via desktop UI.
    drop(app);
    let reopened_runtime = reopen_runtime(home.path(), LiliaMode::Standard);
    let mut reopened_app = LiliaDesktopApp::from_harness(reopened_runtime).expect("recreate");
    let doc2_id = DocumentId::new(1061).expect("doc2 id");
    let mut document2 = super::open_document(doc2_id);
    reopened_app
        .mount_window(WindowId::PRIMARY, document2.context_mut(), doc2_id)
        .expect("mount reopened");
    document2.context_mut().flush_reactive().expect("flush");
    document2
        .flush(viewport, &mut shaper)
        .expect("layout flush");

    {
        let session = reopened_app
            .window_session(WindowId::PRIMARY)
            .expect("reopened session");
        assert!(session.store.shell().remote_host_enabled().get_untracked());
        assert_eq!(
            session.store.shell().remote_state_label().get_untracked(),
            "ready"
        );
        assert!(
            session
                .store
                .shell()
                .remote_pairing_uri()
                .get_untracked()
                .is_empty()
        );
        assert_eq!(session.store.shell().remote_devices().len(), 1);
        assert_eq!(
            session.store.shell().remote_devices().get_untracked()[0].device_id,
            "android-pixel-9"
        );
    }

    reopened_app
        .remote_revoke_device(
            WindowId::PRIMARY,
            document2.context_mut(),
            "android-pixel-9",
        )
        .expect("revoke device from desktop UI");
    document2
        .flush(viewport, &mut shaper)
        .expect("layout flush");
    assert!(
        reopened_app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .remote_devices()
            .is_empty()
    );
}

#[test]
fn target_ids_match_functional_paths() {
    use crate::store::WorkbenchTab;
    use crate::target_ids;

    for tab in WorkbenchTab::ALL {
        let id = target_ids::tab_target_id(tab);
        assert!(id.starts_with("lilia.workbench.tab."));
        assert_eq!(target_ids::tab_for_target_id(id), Some(tab));
    }
    for mode in LiliaMode::ALL {
        let id = target_ids::mode_target_id(mode);
        assert!(id.starts_with("lilia.workbench.mode."));
        assert_eq!(target_ids::mode_for_target_id(id), Some(mode));
    }
    assert_eq!(
        target_ids::theme_target_id(ThemeAppearance::Light),
        "lilia.workbench.theme.light"
    );
    assert_eq!(
        target_ids::theme_target_id(ThemeAppearance::Dark),
        "lilia.workbench.theme.dark"
    );
    assert_eq!(
        target_ids::theme_for_target_id("lilia.workbench.theme.light"),
        Some(ThemeAppearance::Light)
    );
    assert_eq!(target_ids::project_target_id("p1"), "lilia.project.p1");
    assert_eq!(target_ids::conversation_target_id("t1"), "lilia.task.t1");
    assert_eq!(
        target_ids::remote_revoke_target_id("dev-1"),
        "lilia.settings.remote.revoke.dev-1"
    );
    assert_eq!(
        target_ids::browser_takeover_target_id("tab-1"),
        "lilia.browser.takeover.tab-1"
    );
    assert_eq!(
        target_ids::browser_resume_target_id("tab-1"),
        "lilia.browser.resume.tab-1"
    );
    assert_eq!(
        target_ids::browser_close_target_id("tab-1"),
        "lilia.browser.close.tab-1"
    );
    assert_eq!(
        target_ids::approval_approve_target_id("act-1"),
        "lilia.approval.approve.act-1"
    );
    assert_eq!(
        target_ids::approval_deny_target_id("act-1"),
        "lilia.approval.deny.act-1"
    );
}

#[test]
fn inspector_toggle_resize_and_theme_persist_cleanly() {
    let home = tempfile::tempdir().expect("temp home");
    std::fs::write(home.path().join("appearance.theme"), "light").expect("seed theme");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    assert_eq!(app.appearance(), ThemeAppearance::Light);

    let doc_id = DocumentId::new(1100).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.set_viewport_size(1440.0, 900.0);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(session.store.shell().theme_name().get_untracked(), "light");
        assert!(!session.store.shell().inspector_visible().get_untracked());
        assert_eq!(
            session.store.shell().inspector_width_px().get_untracked(),
            460
        );
    }

    app.toggle_inspector(WindowId::PRIMARY, document.context_mut())
        .expect("show inspector");
    document.flush(viewport, &mut shaper).expect("layout flush");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .inspector_visible()
            .get_untracked()
    );

    app.toggle_inspector(WindowId::PRIMARY, document.context_mut())
        .expect("hide inspector");
    document.flush(viewport, &mut shaper).expect("layout flush");
    assert!(
        !app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .inspector_visible()
            .get_untracked()
    );

    app.toggle_inspector(WindowId::PRIMARY, document.context_mut())
        .expect("show inspector");
    app.resize_inspector(WindowId::PRIMARY, document.context_mut(), 120.0)
        .expect("clamp min width");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .inspector_width_px()
            .get_untracked(),
        crate::view::INSPECTOR_MIN_WIDTH_PX as u32
    );
    app.resize_inspector(WindowId::PRIMARY, document.context_mut(), 640.0)
        .expect("allow width within expanded range");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .inspector_width_px()
            .get_untracked(),
        640
    );
    app.resize_inspector(WindowId::PRIMARY, document.context_mut(), 900.0)
        .expect("clamp max width");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .inspector_width_px()
            .get_untracked(),
        crate::view::INSPECTOR_MAX_WIDTH_PX as u32
    );
    app.resize_inspector(WindowId::PRIMARY, document.context_mut(), 368.0)
        .expect("set width");
    document.flush(viewport, &mut shaper).expect("layout flush");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .inspector_width_px()
            .get_untracked(),
        368
    );
    assert!(
        app.resize_inspector(WindowId::PRIMARY, document.context_mut(), f32::NAN)
            .is_err()
    );

    app.set_theme(
        WindowId::PRIMARY,
        document.context_mut(),
        ThemeAppearance::Dark,
    )
    .expect("switch theme");
    document.flush(viewport, &mut shaper).expect("layout flush");
    assert_eq!(app.appearance(), ThemeAppearance::Dark);
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .theme_name()
            .get_untracked(),
        "dark"
    );
    assert_eq!(
        document.context().world().installed_theme().appearance(),
        ThemeAppearance::Dark
    );
    assert_eq!(
        std::fs::read_to_string(home.path().join("appearance.theme")).expect("read theme"),
        "dark"
    );
}

#[cfg(debug_assertions)]
#[test]
fn agent_debug_v2_handles_commands_and_rejects_missing_targets() {
    use std::sync::mpsc;

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1101).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.set_viewport_size(1440.0, 900.0);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let observed = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({ "command": "observe" }),
    );
    assert_eq!(observed["ok"], true);
    assert_eq!(observed["protocol"], "lilia-agent-debug-v2");
    assert_eq!(observed["observation"]["activeMode"], "standard");
    assert_eq!(observed["observation"]["activeTab"], "conversation");
    assert_eq!(observed["observation"]["theme"], "dark");
    assert_eq!(observed["observation"]["inspectorVisible"], false);
    assert_eq!(observed["observation"]["inspectorWidthPx"], 460);

    let snapshot = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({ "command": "ui-snapshot" }),
    );
    assert_eq!(snapshot["ok"], true);
    let target_ids: Vec<&str> = snapshot["snapshot"]["targets"]
        .as_array()
        .expect("targets array")
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert!(target_ids.contains(&crate::target_ids::TAB_DIFF));
    assert!(target_ids.contains(&crate::target_ids::TAB_FILES));
    assert!(target_ids.contains(&crate::target_ids::TAB_TERMINAL));
    assert!(target_ids.contains(&crate::target_ids::TITLEBAR_MORE_PANELS));
    assert!(target_ids.contains(&crate::target_ids::TAB_SETTINGS));
    assert!(target_ids.contains(&crate::target_ids::STATUS_PROJECT_PICKER));
    assert!(target_ids.contains(&crate::target_ids::COMPOSER_MODE_MENU));
    assert!(target_ids.contains(&crate::target_ids::COMPOSER_INPUT));
    assert!(!target_ids.contains(&"lilia.workbench.open-project"));
    assert!(!target_ids.contains(&crate::target_ids::INSPECTOR));
    assert!(!target_ids.contains(&crate::target_ids::SETTINGS_PROVIDER_SAVE));

    let input_res = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-input",
            "targetId": crate::target_ids::COMPOSER_INPUT,
            "text": "Hello v2",
        }),
    );
    assert_eq!(input_res["ok"], true);
    assert_eq!(input_res["observation"]["draftLength"], 8);

    let new_conversation_res = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::NEW_CONVERSATION,
        }),
    );
    assert_eq!(new_conversation_res["ok"], true);
    assert_eq!(new_conversation_res["observation"]["projectCount"], 1);
    assert_eq!(new_conversation_res["observation"]["taskCount"], 1);

    let toggle_res = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::TAB_DIFF,
        }),
    );
    assert_eq!(toggle_res["ok"], true);
    assert_eq!(toggle_res["observation"]["inspectorVisible"], true);
    document.flush(viewport, &mut shaper).expect("layout flush");

    let while_open = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({ "command": "ui-snapshot" }),
    );
    let while_open_ids: Vec<&str> = while_open["snapshot"]["targets"]
        .as_array()
        .expect("targets")
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert!(while_open_ids.contains(&crate::target_ids::INSPECTOR));
    assert!(while_open_ids.contains(&crate::target_ids::INSPECTOR_CLOSE));

    let toggle_close_res = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::INSPECTOR_CLOSE,
        }),
    );
    assert_eq!(toggle_close_res["ok"], true);
    assert_eq!(toggle_close_res["observation"]["inspectorVisible"], false);
    document.flush(viewport, &mut shaper).expect("layout flush");

    let after_toggle = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({ "command": "ui-snapshot" }),
    );
    let after_toggle_ids: Vec<&str> = after_toggle["snapshot"]["targets"]
        .as_array()
        .expect("targets")
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert!(!after_toggle_ids.contains(&crate::target_ids::INSPECTOR));

    let files_res = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::TAB_FILES,
        }),
    );
    assert_eq!(files_res["ok"], true);
    assert_eq!(files_res["observation"]["activeTab"], "files");
    document.flush(viewport, &mut shaper).expect("layout flush");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(crate::store::is_dock_pane_open_untracked(
            session.store,
            crate::store::WorkbenchTab::Files
        ));
        let inspector_region = document
            .context()
            .read(session.shell, |s| {
                s.model
                    .layout()
                    .region(&nana_ui::RegionId::Inspector)
                    .is_some()
            })
            .expect("read shell");
        assert!(
            !inspector_region,
            "workspace must have no fixed RegionId::Inspector right rail"
        );
    }
    app.handle_shell_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        crate::messages::ShellMsg::ViewportResized {
            width: 820.0,
            height: 700.0,
        },
    )
    .expect("resize narrow");
    document
        .flush(
            nana_ui::runtime::LayoutViewport::new(820.0, 700.0),
            &mut shaper,
        )
        .expect("narrow flush");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            crate::store::is_dock_pane_open_untracked(
                session.store,
                crate::store::WorkbenchTab::Files
            ),
            "Dock pane must stay mounted inside Dock across narrow viewport resizes"
        );
    }
    app.handle_shell_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        crate::messages::ShellMsg::ViewportResized {
            width: viewport.width,
            height: viewport.height,
        },
    )
    .expect("restore wide");
    document.flush(viewport, &mut shaper).expect("wide flush");
    let files_snapshot = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({ "command": "ui-snapshot" }),
    );
    let files_target_ids: Vec<&str> = files_snapshot["snapshot"]["targets"]
        .as_array()
        .expect("targets")
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert!(files_target_ids.contains(&crate::target_ids::FILES_REFRESH));

    let proj_dir = tempfile::tempdir().expect("temp proj");
    std::fs::write(proj_dir.path().join("README.md"), "# Agent Debug Proj\n").expect("write");
    let picker_res = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::STATUS_PROJECT_PICKER,
        }),
    );
    assert_eq!(picker_res["ok"], true);
    let open_proj_res = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::STATUS_PROJECT_OPEN,
            "path": proj_dir.path().display().to_string(),
        }),
    );
    assert_eq!(open_proj_res["ok"], true);
    assert_eq!(open_proj_res["observation"]["projectCount"], 2);

    let settings_res = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::TAB_SETTINGS,
        }),
    );
    assert_eq!(settings_res["ok"], true);
    assert_eq!(settings_res["observation"]["activeTab"], "settings");
    document.flush(viewport, &mut shaper).expect("layout flush");
    let settings_snapshot = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({ "command": "ui-snapshot" }),
    );
    let settings_target_ids: Vec<&str> = settings_snapshot["snapshot"]["targets"]
        .as_array()
        .expect("targets")
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert!(settings_target_ids.contains(&crate::target_ids::SETTINGS_BACK));
    assert!(settings_target_ids.contains(&"lilia.settings.section.remote"));

    let theme_res = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "set-theme",
            "theme": "light",
        }),
    );
    assert_eq!(theme_res["ok"], true);
    assert_eq!(theme_res["observation"]["theme"], "light");

    let missing_click = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": "lilia.missing.target",
        }),
    );
    assert_eq!(missing_click["ok"], false);
    assert!(
        missing_click["error"]
            .as_str()
            .is_some_and(|msg| msg.contains("not visible or does not exist"))
    );

    let missing_input = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-input",
            "targetId": "lilia.missing.target",
            "text": "nope",
        }),
    );
    assert_eq!(missing_input["ok"], false);

    // Verify frame-measured resize-panel-frame completes via complete_pending_frame_probes.
    let (tx, rx) = mpsc::channel();
    let _update = crate::agent_debug::handle_debug_envelope(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        crate::agent_debug::DebugRequestEnvelope {
            request: lilia_contracts::AgentDebugRequest::ResizePanelFrame {
                extent: String::from("368"),
            },
            responder: tx,
        },
    );
    app.complete_pending_frame_probes(WindowId::PRIMARY);
    let resize_reply = rx.recv().expect("frame reply");
    assert!(resize_reply.ok);
    assert!(resize_reply.duration_ms.is_some_and(|ms| ms >= 0.0));
    assert_eq!(
        resize_reply
            .observation
            .as_ref()
            .map(|o| o.inspector_width_px),
        Some(368)
    );
}

#[test]
fn performance_fixture_v2_seeds_and_loads_persisted_events() {
    use lilia_contracts::{
        AgentSessionBinding, AgentSessionRef, BindingId, ProductConversation, ProductRevision,
        Project, ProjectId,
    };
    use lilia_storage::ProductRepository as _;

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");

    let project_id = ProjectId::new("v2-perf-project").expect("proj id");
    runtime
        .product_store()
        .create_project(Project::new(project_id.clone(), "Perf").expect("project"))
        .expect("create project");
    let conversation_id = ConversationId::new("v2-perf-task").expect("task id");
    runtime
        .product_store()
        .create_conversation(
            ProductConversation::new(conversation_id.clone(), project_id, "Perf Task")
                .expect("task"),
        )
        .expect("create task");
    let profile_id = runtime.active_profile().profile_id.clone();
    runtime
        .product_store()
        .record_binding(AgentSessionBinding {
            binding_id: BindingId::new("v2-perf-binding").expect("binding id"),
            conversation_id: conversation_id.clone(),
            agent_session: AgentSessionRef::new("v2-perf-session").expect("session ref"),
            profile_id: Some(profile_id.clone()),
            revision: ProductRevision::INITIAL,
        })
        .expect("record binding");

    runtime
        .engine()
        .session_store()
        .create(
            serde_json::from_value(serde_json::json!({
                "session_id": "v2-perf-session",
                "profile_id": profile_id,
                "title": "Perf Task",
            }))
            .expect("create req"),
        )
        .expect("create session");

    let event_count = 40_usize;
    let envelopes: Vec<serde_json::Value> = (1..=event_count)
        .map(|seq| {
            serde_json::json!({
                "session_id": "v2-perf-session",
                "sequence": seq as u64,
                "meta": {
                    "event_id": format!("evt-{seq}"),
                    "turn_id": "turn-1",
                    "timestamp_unix_ms": 1_700_000_000_000_u64 + seq as u64,
                    "summary": format!("Event #{seq}"),
                    "visibility": "default",
                },
                "event": {
                    "type": "user_message",
                    "turn_id": "turn-1",
                    "content": format!("Prompt #{seq}"),
                }
            })
        })
        .collect();

    runtime
        .engine()
        .session_store()
        .append(
            serde_json::from_value(serde_json::json!({
                "session_id": "v2-perf-session",
                "messages": [],
                "events": envelopes,
                "advance_turn": false,
            }))
            .expect("append req"),
        )
        .expect("append events");

    drop(runtime);

    let reopened = reopen_runtime(home.path(), LiliaMode::Standard);
    let trajectory = reopened
        .conversation_trajectory(&conversation_id)
        .expect("trajectory");
    assert_eq!(trajectory.total_events, event_count);

    let mut app = LiliaDesktopApp::from_harness(reopened).expect("app");
    let doc_id = DocumentId::new(1102).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    let session = app.window_session(WindowId::PRIMARY).expect("session");
    assert_eq!(
        session
            .store
            .conversation()
            .timeline()
            .timeline_event_count()
            .get_untracked(),
        event_count
    );
}

#[test]
fn a_conversation_without_a_known_price_does_not_look_free() {
    use crate::app::workbench::telemetry_conversation_metrics;

    let mut view = LiliaTrajectoryView::empty("sess-1");
    let shown = |view: &LiliaTrajectoryView| {
        let settings = crate::store::settings::TelemetrySnapshot::from_view(Some(view));
        let (.., status_bar) = telemetry_conversation_metrics(Some(view));
        (status_bar, settings.estimated_cost_label)
    };
    assert_eq!(shown(&view), ("没有价格".to_owned(), "--".to_owned()));
    view.estimated_cost_usd = Some(0.5);
    assert_eq!(shown(&view), ("$0.50".to_owned(), "$0.50".to_owned()));
}

#[test]
fn timeline_projection_classifies_folds_and_toggles_expansion() {
    use std::collections::HashSet;

    use crate::timeline::{StepKind, TimelineRole, TimelineTone, timeline_entries_from_harness};

    let view: LiliaTrajectoryView = serde_json::from_value(serde_json::json!({
        "session_id": "sess-proj",
        "total_events": 8,
        "last_sequence": 8,
        "groups": [
            {
                "source_kind": "user",
                "items": [{ "sequence": 1, "event_id": "e1", "summary": "请检查 Cargo.toml 并修复编译" }]
            },
            {
                "source_kind": "reasoning",
                "items": [{ "sequence": 2, "event_id": "e2", "summary": "先读取配置文件再搜索符号" }]
            },
            {
                "source_kind": "tool",
                "items": [
                    { "sequence": 3, "event_id": "e3", "call_id": "c1", "summary": "workspace.read_file (c1)" },
                    { "sequence": 4, "event_id": "e4", "call_id": "c1", "summary": "Read Cargo.toml" },
                    { "sequence": 5, "event_id": "e5", "call_id": "c2", "summary": "grep_search (c2)" },
                    { "sequence": 6, "event_id": "e6", "call_id": "c2", "summary": "Found 3 matches in src/lib.rs" }
                ]
            },
            {
                "source_kind": "assistant",
                "items": [{ "sequence": 7, "event_id": "e7", "summary": "已完成检查。" }]
            },
            {
                "source_kind": "error",
                "items": [{ "sequence": 8, "event_id": "e8", "summary": "command failed with exit code 1" }]
            }
        ]
    }))
    .expect("valid trajectory view");

    let messages = vec![
        AgentMessage::user("请检查 Cargo.toml 并修复编译"),
        AgentMessage::assistant("已完成检查。"),
        AgentMessage::assistant("补充一条仅在 messages 中的后续回复。"),
    ];

    let collapsed = timeline_entries_from_harness(&messages, Some(&view), &HashSet::new());
    assert_eq!(collapsed.len(), 6);
    assert_eq!(collapsed[0].role(), TimelineRole::User);
    assert!(collapsed[0].key_node);

    assert_eq!(collapsed[1].role(), TimelineRole::Step(StepKind::Thinking));
    assert!(!collapsed[1].key_node);
    assert!(
        collapsed[1].markdown.contains("先读取配置文件再搜索符号")
            || collapsed[1].detail.contains("先读取配置文件再搜索符号")
    );

    assert_eq!(collapsed[2].role(), TimelineRole::Group);
    assert_eq!(collapsed[2].title, "已完成 2 个步骤");
    assert!(!collapsed[2].key_node);
    assert!(collapsed[2].can_expand);
    assert!(!collapsed[2].expanded);
    assert!(collapsed[2].markdown.contains("读取"));
    assert!(collapsed[2].markdown.contains("搜索"));

    assert_eq!(collapsed[3].role(), TimelineRole::Reply);
    assert_eq!(collapsed[3].markdown, "已完成检查。");
    assert!(collapsed[3].key_node);

    assert_eq!(collapsed[4].role(), TimelineRole::Step(StepKind::Error));
    assert_eq!(collapsed[4].tone(), TimelineTone::Failed);
    assert!(!collapsed[4].key_node);

    assert_eq!(collapsed[5].role(), TimelineRole::Reply);
    assert_eq!(
        collapsed[5].markdown,
        "补充一条仅在 messages 中的后续回复。"
    );

    let mut expanded_ids = HashSet::new();
    expanded_ids.insert(collapsed[2].id.clone());
    let expanded = timeline_entries_from_harness(&messages, Some(&view), &expanded_ids);
    assert!(expanded[2].expanded);

    // Fallback when trajectory is absent or empty.
    let fallback = timeline_entries_from_harness(&messages[..2], None, &HashSet::new());
    assert_eq!(fallback.len(), 2);
    assert_eq!(fallback[0].role(), TimelineRole::User);
    assert_eq!(fallback[1].role(), TimelineRole::Reply);
}

#[test]
fn desktop_app_handles_timeline_expand_quote_and_copy_messages() {
    use lilia_contracts::{
        AgentSessionBinding, AgentSessionRef, BindingId, ProductConversation, ProductRevision,
        Project, ProjectId,
    };
    use lilia_storage::ProductRepository as _;

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");

    let project_id = ProjectId::new("proj-tl").expect("proj id");
    runtime
        .product_store()
        .create_project(Project::new(project_id.clone(), "Timeline Proj").expect("project"))
        .expect("create project");
    let conversation_id = ConversationId::new("task-tl").expect("task id");
    runtime
        .product_store()
        .create_conversation(
            ProductConversation::new(conversation_id.clone(), project_id, "Timeline Task")
                .expect("task"),
        )
        .expect("create task");
    let profile_id = runtime.active_profile().profile_id.clone();
    runtime
        .product_store()
        .record_binding(AgentSessionBinding {
            binding_id: BindingId::new("bind-tl").expect("binding id"),
            conversation_id: conversation_id.clone(),
            agent_session: AgentSessionRef::new("sess-tl").expect("session ref"),
            profile_id: Some(profile_id.clone()),
            revision: ProductRevision::INITIAL,
        })
        .expect("record binding");

    runtime
        .engine()
        .session_store()
        .create(
            serde_json::from_value(serde_json::json!({
                "session_id": "sess-tl",
                "profile_id": profile_id,
                "title": "Timeline Task",
            }))
            .expect("create req"),
        )
        .expect("create session");

    runtime
        .engine()
        .session_store()
        .append(
            serde_json::from_value(serde_json::json!({
                "session_id": "sess-tl",
                "messages": [
                    { "role": "user", "content": "查看构建配置" },
                    { "role": "assistant", "content": "已查看 Cargo.toml，配置正常。" }
                ],
                "events": [
                    {
                        "session_id": "sess-tl",
                        "sequence": 1,
                        "meta": { "event_id": "ev-1", "turn_id": "t1", "timestamp_unix_ms": 1000, "summary": "user", "visibility": "default" },
                        "event": { "type": "user_message", "turn_id": "t1", "content": "查看构建配置" }
                    },
                    {
                        "session_id": "sess-tl",
                        "sequence": 2,
                        "meta": { "event_id": "ev-2", "turn_id": "t1", "timestamp_unix_ms": 1001, "summary": "read", "visibility": "default" },
                        "event": { "type": "tool_call", "turn_id": "t1", "call_id": "c1", "name": "read_file", "input": {} }
                    },
                    {
                        "session_id": "sess-tl",
                        "sequence": 3,
                        "meta": { "event_id": "ev-3", "turn_id": "t1", "timestamp_unix_ms": 1002, "summary": "grep", "visibility": "default" },
                        "event": { "type": "tool_call", "turn_id": "t1", "call_id": "c2", "name": "grep_search", "input": {} }
                    },
                    {
                        "session_id": "sess-tl",
                        "sequence": 4,
                        "meta": { "event_id": "ev-4", "turn_id": "t1", "timestamp_unix_ms": 1003, "summary": "final", "visibility": "default" },
                        "event": { "type": "final_response", "turn_id": "t1", "summary": "已查看 Cargo.toml，配置正常。" }
                    }
                ],
                "advance_turn": false,
            }))
            .expect("append req"),
        )
        .expect("append");

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(1120).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    let (group_id, reply_id) = {
        let entries = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .conversation()
            .timeline()
            .timeline_entries()
            .get_untracked();
        assert_eq!(entries.len(), 3);
        assert!(!entries[1].expanded);
        assert_eq!(entries[1].title, "已完成 2 个步骤");
        (entries[1].id.clone(), entries[2].id.clone())
    };

    app.timeline_toggle_expand(WindowId::PRIMARY, document.context_mut(), &group_id)
        .expect("toggle expand");
    {
        let entries = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .conversation()
            .timeline()
            .timeline_entries()
            .get_untracked();
        assert!(entries[1].expanded);
    }

    app.timeline_quote(WindowId::PRIMARY, document.context_mut(), &reply_id)
        .expect("quote");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session
                .store
                .conversation()
                .composer()
                .draft_prompt()
                .get_untracked(),
            "> 已查看 Cargo.toml，配置正常。\n\n"
        );
    }

    app.timeline_copy(WindowId::PRIMARY, document.context_mut(), &reply_id)
        .expect("copy");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.shell().toast_message().get_untracked(),
            "已复制到剪贴板"
        );
    }
}

#[test]
fn activity_panel_drill_down_back_and_width_behavior() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1140).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.set_viewport_size(1440.0, 900.0);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(!session.store.shell().inspector_visible().get_untracked());
        assert_eq!(
            session.store.shell().inspector_width_px().get_untracked(),
            460
        );
        assert!(
            session
                .store
                .shell()
                .activity_focus_id()
                .get_untracked()
                .is_empty()
        );
    }

    app.open_activity_detail(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Diff,
        Some(String::from("src/main.rs")),
    )
    .expect("open diff detail");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.shell().inspector_visible().get_untracked());
        assert_eq!(
            session.store.shell().active_tab().get_untracked(),
            crate::store::WorkbenchTab::Diff
        );
        assert_eq!(
            session.store.shell().activity_focus_id().get_untracked(),
            "src/main.rs"
        );
    }

    app.close_right_panel(WindowId::PRIMARY, document.context_mut())
        .expect("close right panel");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(!session.store.shell().inspector_visible().get_untracked());
        assert_eq!(
            session.store.shell().active_tab().get_untracked(),
            crate::store::WorkbenchTab::Conversation
        );
    }

    app.resize_inspector(WindowId::PRIMARY, document.context_mut(), 460.0)
        .expect("manual resize");
    app.open_activity_detail(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Terminal,
        None,
    )
    .expect("open terminal detail");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            session
                .store
                .shell()
                .inspector_user_resized()
                .get_untracked()
        );
        assert_eq!(
            session.store.shell().inspector_width_px().get_untracked(),
            460
        );
    }
}

#[test]
fn right_workbench_supports_single_panel_toggle_switch_and_close() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1140).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.set_viewport_size(1440.0, 900.0);
    document
        .flush(viewport, &mut shaper)
        .expect("initial flush");

    app.toggle_right_panel(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Diff,
    )
    .expect("toggle diff open");
    document.flush(viewport, &mut shaper).expect("flush diff");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.shell().inspector_visible().get_untracked());
        assert_eq!(
            session.store.shell().active_right_panel().get_untracked(),
            crate::store::WorkbenchTab::Diff
        );
        assert!(crate::store::is_dock_pane_open_untracked(
            session.store,
            crate::store::WorkbenchTab::Diff
        ));
    }

    app.toggle_right_panel(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Terminal,
    )
    .expect("dock terminal alongside diff");
    document
        .flush(viewport, &mut shaper)
        .expect("flush switched panel");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.shell().inspector_visible().get_untracked());
        assert!(crate::store::is_dock_pane_open_untracked(
            session.store,
            crate::store::WorkbenchTab::Diff
        ));
        assert!(crate::store::is_dock_pane_open_untracked(
            session.store,
            crate::store::WorkbenchTab::Terminal
        ));
    }

    app.toggle_right_panel(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Terminal,
    )
    .expect("toggle terminal closed");
    document
        .flush(viewport, &mut shaper)
        .expect("flush closed terminal");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.shell().inspector_visible().get_untracked());
        assert!(!crate::store::is_dock_pane_open_untracked(
            session.store,
            crate::store::WorkbenchTab::Terminal
        ));
        assert!(crate::store::is_dock_pane_open_untracked(
            session.store,
            crate::store::WorkbenchTab::Diff
        ));
    }

    app.toggle_right_panel(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Diff,
    )
    .expect("toggle diff closed");
    document
        .flush(viewport, &mut shaper)
        .expect("flush closed panel");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(!session.store.shell().inspector_visible().get_untracked());
        assert_eq!(
            session.store.shell().active_tab().get_untracked(),
            crate::store::WorkbenchTab::Conversation
        );
    }
}

#[cfg(debug_assertions)]
#[test]
fn blocking_interaction_disables_composer_send_until_resolved() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1143).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .conversation()
            .composer()
            .draft_prompt()
            .set(String::from("执行任务"));
        session
            .store
            .conversation()
            .interactions()
            .approvals()
            .set(vec![crate::store::ApprovalRow {
                session_id: String::from("s1"),
                turn_id: String::from("t1"),
                action_id: String::from("act-1"),
                tool: String::from("terminal.exec"),
                summary: String::from("cargo test"),
                input: None,
                version: 1,
                task: None,
            }]);
    }
    document.flush(viewport, &mut shaper).expect("flush");

    let snap_blocked = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({ "command": "ui-snapshot" }),
    );
    let send_blocked = snap_blocked["snapshot"]["targets"]
        .as_array()
        .expect("targets")
        .iter()
        .find(|t| t["id"] == crate::target_ids::COMPOSER_SEND)
        .expect("send target");
    assert_eq!(send_blocked["enabled"], false);

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .conversation()
            .interactions()
            .approvals()
            .set(Vec::new());
    }
    document.flush(viewport, &mut shaper).expect("flush clear");

    let snap_ready = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({ "command": "ui-snapshot" }),
    );
    let send_ready = snap_ready["snapshot"]["targets"]
        .as_array()
        .expect("targets")
        .iter()
        .find(|t| t["id"] == crate::target_ids::COMPOSER_SEND)
        .expect("send target");
    assert_eq!(send_ready["enabled"], true);
}

#[test]
fn timeline_inspect_routes_artifact_steps_to_activity_detail() {
    use crate::timeline::{StepKind, TimelineEntryRow, TimelineTone};

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1141).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .conversation()
            .timeline()
            .timeline_entries()
            .set(vec![
                TimelineEntryRow::step(
                    "step-edit",
                    StepKind::Edit,
                    TimelineTone::Settled,
                    "编辑",
                    "apps/desktop/src/view.rs",
                    "",
                    false,
                ),
                TimelineEntryRow::step(
                    "step-run",
                    StepKind::Run,
                    TimelineTone::Settled,
                    "运行",
                    "cargo check",
                    "",
                    false,
                ),
                TimelineEntryRow::step(
                    "step-agent",
                    StepKind::Agent,
                    TimelineTone::Running,
                    "子代理",
                    "sub-research-1",
                    "",
                    false,
                ),
                TimelineEntryRow::step(
                    "step-web",
                    StepKind::Web,
                    TimelineTone::Settled,
                    "浏览器",
                    "https://example.com",
                    "",
                    false,
                ),
            ]);
        session
            .store
            .tools()
            .terminal()
            .terminal_records()
            .set(vec![crate::store::TerminalRecordRow {
                id: String::from("term-msg-1"),
                call_summary: String::from("cargo check"),
                exit_label: String::from("exit 0"),
                is_error: false,
                stdout: String::from("ok"),
                stderr: String::new(),
                duration_label: String::from("120 ms"),
            }]);
    }

    for (step_id, expected_tab) in [
        ("step-edit", crate::store::WorkbenchTab::Diff),
        ("step-run", crate::store::WorkbenchTab::Terminal),
        ("step-agent", crate::store::WorkbenchTab::Subagents),
        ("step-web", crate::store::WorkbenchTab::Browser),
    ] {
        app.timeline_inspect(WindowId::PRIMARY, document.context_mut(), step_id)
            .expect("inspect timeline step");
        document.flush(viewport, &mut shaper).expect("layout flush");
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.shell().inspector_visible().get_untracked());
        assert_eq!(
            session.store.shell().active_tab().get_untracked(),
            expected_tab
        );
    }
}

#[cfg(debug_assertions)]
#[test]
fn settings_extensions_renders_as_full_center_page_hiding_inspector() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1142).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");

    app.toggle_inspector(WindowId::PRIMARY, document.context_mut())
        .expect("open inspector first");
    app.select_settings_section(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::SettingsSection::Advanced,
    )
    .expect("select settings advanced section");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let snapshot = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({ "command": "ui-snapshot" }),
    );
    let target_ids: Vec<&str> = snapshot["snapshot"]["targets"]
        .as_array()
        .expect("targets")
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert!(!target_ids.contains(&crate::target_ids::INSPECTOR));
    assert!(target_ids.contains(&crate::target_ids::PLUGINS_REFRESH));
}

#[test]
fn whole_app_project_tree_folder_open_and_conversation_creation() {
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp cargo workspace");
    run_git(workspace.path(), &["init"]);
    run_git(workspace.path(), &["config", "user.name", "Lilia Test"]);
    run_git(
        workspace.path(),
        &["config", "user.email", "lilia@example.com"],
    );
    std::fs::write(
        workspace.path().join("Cargo.toml"),
        "[package]\nname = \"demo-proj\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write Cargo.toml");
    std::fs::create_dir_all(workspace.path().join("src")).expect("create src");
    std::fs::write(
        workspace.path().join("src").join("main.rs"),
        "fn main() {\n    println!(\"hello lilia\");\n}\n",
    )
    .expect("write main.rs");
    run_git(workspace.path(), &["add", "."]);
    run_git(workspace.path(), &["commit", "-m", "init cargo project"]);

    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1160).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.set_viewport_size(1440.0, 900.0);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let workspace_str = workspace.path().to_string_lossy().into_owned();
    app.open_project_folder(WindowId::PRIMARY, document.context_mut(), &workspace_str)
        .expect("open project folder");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let project_id = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(session.store.shell().projects().len(), 2);
        let pid = session.store.shell().active_project_id().get_untracked();
        assert!(!pid.is_empty());
        assert!(session.store.tools().git().git_is_repo().get_untracked());
        assert!(session.store.shell().toast_visible().get_untracked());
        assert_eq!(
            session.store.shell().toast_tone().get_untracked(),
            "success"
        );
        let file_paths: Vec<String> = session
            .store
            .tools()
            .files()
            .workspace_files()
            .get_untracked()
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        assert!(file_paths.contains(&String::from("Cargo.toml")));
        assert!(file_paths.contains(&String::from("src/main.rs")));
        pid
    };

    // Re-opening the same folder reuses the existing project instead of duplicating it.
    app.open_project_folder(WindowId::PRIMARY, document.context_mut(), &workspace_str)
        .expect("reopen same folder");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .projects()
            .len(),
        2
    );

    app.new_conversation_in_project(WindowId::PRIMARY, document.context_mut(), &project_id)
        .expect("create first task in project");
    let first_conversation_id = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .shell()
        .active_conversation_id()
        .get_untracked();
    assert!(!first_conversation_id.is_empty());

    // A session nobody has written in is reused instead of leaving another empty one behind.
    app.new_conversation_in_project(WindowId::PRIMARY, document.context_mut(), &project_id)
        .expect("new conversation while the current one is blank");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session
                .store
                .shell()
                .active_conversation_id()
                .get_untracked(),
            first_conversation_id
        );
        assert_eq!(session.store.shell().conversations().len(), 1);
        session
            .store
            .conversation()
            .composer()
            .draft_prompt()
            .set(String::from("还没发送的草稿"));
    }

    app.new_conversation_in_project(WindowId::PRIMARY, document.context_mut(), &project_id)
        .expect("create second task in project");
    document.flush(viewport, &mut shaper).expect("layout flush");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let conversations = session.store.shell().conversations().get_untracked();
        assert_eq!(conversations.len(), 2);
        assert!(conversations.iter().all(|t| t.project_id == project_id));
        let active_conversation = session
            .store
            .shell()
            .active_conversation_id()
            .get_untracked();
        assert_ne!(active_conversation, first_conversation_id);
    }

    // Verify sidebar search filters cleanly across matching and non-matching queries.
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .shell()
            .sidebar_search()
            .set(String::from("新会话"));
    }
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .shell()
            .sidebar_search()
            .set(String::from("unmatched-filter-xyz"));
    }
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .sidebar_search()
            .get_untracked(),
        "unmatched-filter-xyz"
    );
}

#[test]
fn whole_app_settings_sections_and_provider_presets() {
    use crate::store::{SettingsSection, WorkbenchTab};
    use crate::view::compute_breadcrumb_items;

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1161).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.set_viewport_size(1440.0, 900.0);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    for (section, expected_label) in [
        (SettingsSection::Appearance, "外观与通用"),
        (SettingsSection::Providers, "模型服务"),
        (SettingsSection::Permissions, "权限与安全"),
        (SettingsSection::Capabilities, "能力与扩展"),
        (SettingsSection::Memory, "记忆"),
        (SettingsSection::Remote, "远程控制"),
        (SettingsSection::Advanced, "高级与开发者"),
    ] {
        app.select_settings_section(WindowId::PRIMARY, document.context_mut(), section)
            .expect("select settings section");
        document.flush(viewport, &mut shaper).expect("layout flush");
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.shell().active_tab().get_untracked(),
            WorkbenchTab::Settings
        );
        assert_eq!(
            session
                .store
                .settings()
                .active_settings_section()
                .get_untracked(),
            section
        );
        let labels: Vec<String> = compute_breadcrumb_items(session.store)
            .into_iter()
            .map(|item| item.label.to_string())
            .collect();
        assert_eq!(
            labels,
            vec![String::from("设置"), String::from(expected_label)]
        );
    }

    app.select_settings_section(
        WindowId::PRIMARY,
        document.context_mut(),
        SettingsSection::Providers,
    )
    .expect("back to providers section");

    for (preset, id, protocol, endpoint, model) in [
        (
            "openai",
            "openai-main",
            "openai.chat-completions",
            "https://api.openai.com/v1",
            "gpt-4o-mini",
        ),
        (
            "anthropic",
            "anthropic-main",
            "anthropic.messages",
            "https://api.anthropic.com",
            "claude-sonnet-4-20250514",
        ),
        (
            "deepseek",
            "deepseek-main",
            "openai.chat-completions",
            "https://api.deepseek.com/v1",
            "deepseek-chat",
        ),
        (
            "opencode-go",
            "opencode-go-main",
            "openai.chat-completions",
            "https://opencode.ai/inference/go/openai/v1",
            "deepseek-v4.1-flash",
        ),
        (
            "custom",
            "custom-provider",
            "openai.chat-completions",
            "",
            "",
        ),
    ] {
        app.apply_provider_preset(WindowId::PRIMARY, document.context_mut(), preset)
            .expect("apply provider preset");
        document.flush(viewport, &mut shaper).expect("layout flush");
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.settings().draft_provider_id().get_untracked(),
            id
        );
        assert_eq!(
            session
                .store
                .settings()
                .draft_protocol_family()
                .get_untracked(),
            protocol
        );
        assert_eq!(
            session.store.settings().draft_endpoint().get_untracked(),
            endpoint
        );
        assert_eq!(
            session
                .store
                .settings()
                .draft_provider_model_rows()
                .get_untracked()
                .into_iter()
                .filter(|row| row.enabled)
                .map(|row| row.id)
                .collect::<Vec<_>>()
                .first()
                .map(String::as_str)
                .unwrap_or_default(),
            model
        );
    }
}

#[test]
fn whole_app_workspace_files_explorer_and_diff_split_toggle() {
    use crate::store::WorkbenchTab;

    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    std::fs::write(
        workspace.path().join("Cargo.toml"),
        "[package]\nname = \"fs-test\"\n",
    )
    .expect("write Cargo.toml");
    std::fs::create_dir_all(workspace.path().join("src")).expect("create src");
    std::fs::write(
        workspace.path().join("src").join("lib.rs"),
        "pub fn answer() -> u32 {\n    42\n}\n",
    )
    .expect("write src/lib.rs");
    std::fs::create_dir_all(workspace.path().join("target").join("debug")).expect("create target");
    std::fs::write(
        workspace
            .path()
            .join("target")
            .join("debug")
            .join("ignored.bin"),
        b"\x00\x01\x02",
    )
    .expect("write target file");
    std::fs::create_dir_all(workspace.path().join(".git")).expect("create .git");
    std::fs::write(
        workspace.path().join(".git").join("HEAD"),
        "ref: refs/heads/main\n",
    )
    .expect("write .git/HEAD");

    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1162).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.set_viewport_size(1440.0, 900.0);
    app.open_project_folder(
        WindowId::PRIMARY,
        document.context_mut(),
        &workspace.path().to_string_lossy(),
    )
    .expect("open project");

    std::fs::write(workspace.path().join("README.md"), "# Workspace Files\n")
        .expect("write README.md");
    app.refresh_workspace_files(WindowId::PRIMARY, document.context_mut())
        .expect("refresh workspace files");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let paths: Vec<String> = session
            .store
            .tools()
            .files()
            .workspace_files()
            .get_untracked()
            .into_iter()
            .map(|row| row.path)
            .collect();
        assert!(paths.contains(&String::from("Cargo.toml")));
        assert!(paths.contains(&String::from("README.md")));
        assert!(paths.contains(&String::from("src")));
        assert!(paths.contains(&String::from("src/lib.rs")));
        assert!(
            !paths.iter().any(|p| p == "target"
                || p.starts_with("target/")
                || p == ".git"
                || p.starts_with(".git/")),
            "skipped directories must not appear in workspace_files: {paths:?}"
        );
    }

    app.open_activity_detail(
        WindowId::PRIMARY,
        document.context_mut(),
        WorkbenchTab::Files,
        None,
    )
    .expect("open files tab");
    document.flush(viewport, &mut shaper).expect("layout flush");

    app.select_workspace_file(WindowId::PRIMARY, document.context_mut(), "src/lib.rs")
        .expect("select src/lib.rs");
    document.flush(viewport, &mut shaper).expect("layout flush");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.shell().active_tab().get_untracked(),
            WorkbenchTab::Files
        );
        assert!(session.store.shell().inspector_visible().get_untracked());
        assert!(crate::store::is_dock_pane_open_untracked(
            session.store,
            WorkbenchTab::Files
        ));
        assert_eq!(
            session
                .store
                .tools()
                .files()
                .selected_file_path()
                .get_untracked(),
            "src/lib.rs"
        );
        assert!(
            session
                .store
                .tools()
                .files()
                .selected_file_content()
                .get_untracked()
                .contains("pub fn answer() -> u32")
        );
        assert!(
            !session
                .store
                .tools()
                .files()
                .selected_file_truncated()
                .get_untracked()
        );
    }

    assert!(
        app.select_workspace_file(WindowId::PRIMARY, document.context_mut(), "../escape.txt")
            .is_err(),
        "parent directory traversal must be rejected"
    );

    app.open_activity_detail(
        WindowId::PRIMARY,
        document.context_mut(),
        WorkbenchTab::Diff,
        None,
    )
    .expect("open diff tab");
    assert!(
        !app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .diff_split_layout()
            .get_untracked()
    );
    app.toggle_diff_layout(WindowId::PRIMARY, document.context_mut())
        .expect("enable split diff");
    document.flush(viewport, &mut shaper).expect("layout flush");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .diff_split_layout()
            .get_untracked()
    );
    app.toggle_diff_layout(WindowId::PRIMARY, document.context_mut())
        .expect("return to unified diff");
    document.flush(viewport, &mut shaper).expect("layout flush");
    assert!(
        !app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .diff_split_layout()
            .get_untracked()
    );
}

#[test]
fn whole_app_toast_notification_and_dismiss() {
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1163).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.set_viewport_size(1440.0, 900.0);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    assert!(
        !app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .toast_visible()
            .get_untracked()
    );

    app.open_project_folder(
        WindowId::PRIMARY,
        document.context_mut(),
        &workspace.path().to_string_lossy(),
    )
    .expect("open project triggers toast");
    document.flush(viewport, &mut shaper).expect("layout flush");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.shell().toast_visible().get_untracked());
        assert_eq!(
            session.store.shell().toast_tone().get_untracked(),
            "success"
        );
        assert!(
            session
                .store
                .shell()
                .toast_message()
                .get_untracked()
                .contains("已打开项目")
        );
    }

    app.dismiss_toast(WindowId::PRIMARY, document.context_mut())
        .expect("dismiss toast");
    document.flush(viewport, &mut shaper).expect("layout flush");
    assert!(
        !app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .toast_visible()
            .get_untracked()
    );

    app.apply_provider_preset(WindowId::PRIMARY, document.context_mut(), "openai")
        .expect("apply preset");
    app.save_provider_profile(WindowId::PRIMARY, document.context_mut())
        .expect("save provider triggers toast");
    document.flush(viewport, &mut shaper).expect("layout flush");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.shell().toast_visible().get_untracked());
        assert_eq!(
            session.store.shell().toast_tone().get_untracked(),
            "success"
        );
        assert!(
            session
                .store
                .shell()
                .toast_message()
                .get_untracked()
                .contains("openai-main")
        );
    }

    app.dismiss_toast(WindowId::PRIMARY, document.context_mut())
        .expect("dismiss second toast");
    document.flush(viewport, &mut shaper).expect("layout flush");
    assert!(
        !app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .toast_visible()
            .get_untracked()
    );
}

#[test]
fn desktop_provider_editor_enables_fetched_models_as_multi_select() {
    use crate::messages::SettingsMsg;

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1211).expect("valid doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    app.apply_provider_preset(WindowId::PRIMARY, document.context_mut(), "custom")
        .expect("custom preset");
    {
        let settings = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .settings();
        settings
            .draft_provider_id()
            .set(String::from("local-multi"));
        settings
            .draft_endpoint()
            .set(String::from("http://127.0.0.1:1/v1"));
    }

    let fetched = vec![
        String::from("model-a"),
        String::from("model-b"),
        String::from("model-c"),
    ];
    let discovered: Vec<lilia_harness::DiscoveredProviderModel> = fetched
        .iter()
        .cloned()
        .map(|id| lilia_harness::DiscoveredProviderModel {
            id,
            limits: Default::default(),
        })
        .collect();
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        SettingsMsg::ProviderModelsLoaded {
            result: Ok(discovered),
        }
        .into(),
    )
    .expect("models loaded");
    {
        let settings = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .settings();
        assert_eq!(
            settings
                .draft_provider_model_rows()
                .get_untracked()
                .into_iter()
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            fetched
        );
        assert_eq!(
            settings
                .draft_provider_model_rows()
                .get_untracked()
                .into_iter()
                .filter(|row| row.enabled)
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            fetched
        );
    }

    for msg in [
        SettingsMsg::ToggleDraftProviderModel(String::from("model-a")),
        SettingsMsg::ToggleDraftProviderModel(String::from("model-c")),
        SettingsMsg::ToggleDraftProviderModel(String::from("model-a")),
        SettingsMsg::AddDraftProviderModel(String::from("model-manual")),
    ] {
        app.process_desktop_message(WindowId::PRIMARY, document.context_mut(), None, msg.into())
            .expect("edit enabled models");
    }
    {
        let settings = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .settings();
        assert_eq!(
            settings
                .draft_provider_model_rows()
                .get_untracked()
                .into_iter()
                .filter(|row| row.enabled)
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            vec!["model-a", "model-b", "model-manual"]
        );
        assert_eq!(
            settings.draft_provider_model_rows().get_untracked().len(),
            4
        );
    }

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        SettingsMsg::ToggleDraftProviderModel(String::from("model-a")).into(),
    )
    .expect("disable model-a");
    app.save_provider_profile(WindowId::PRIMARY, document.context_mut())
        .expect("save provider");

    let saved = app
        .harness_read()
        .list_provider_profiles()
        .expect("list profiles")
        .into_iter()
        .find(|p| p.id == "local-multi")
        .expect("saved provider");
    assert_eq!(saved.model, "model-b");
    assert_eq!(saved.models, vec!["model-b", "model-manual"]);

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        SettingsMsg::EditProviderProfile(String::from("local-multi")).into(),
    )
    .expect("edit provider");
    for model in ["model-b", "model-manual"] {
        app.process_desktop_message(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            SettingsMsg::ToggleDraftProviderModel(String::from(model)).into(),
        )
        .expect("disable model");
    }
    let err = app
        .save_provider_profile(WindowId::PRIMARY, document.context_mut())
        .expect_err("saving without enabled models must fail");
    assert!(err.to_string().contains("至少启用一个模型"));
}

#[test]
fn desktop_ollama_preset_secret_save_clears_draft_and_manages_projects() {
    super::use_in_memory_credentials();
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1210).expect("valid doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    // 1. Ollama preset + keyless local provider registration
    app.apply_provider_preset(WindowId::PRIMARY, document.context_mut(), "ollama")
        .expect("ollama preset");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.settings().draft_provider_id().get_untracked(),
            "ollama-local"
        );
        assert_eq!(
            session.store.settings().draft_endpoint().get_untracked(),
            "http://127.0.0.1:11434/v1"
        );
        assert_eq!(
            session
                .store
                .settings()
                .draft_provider_model_rows()
                .get_untracked()
                .into_iter()
                .filter(|row| row.enabled)
                .map(|row| row.id)
                .collect::<Vec<_>>()
                .first()
                .map(String::as_str),
            Some("qwen2.5-coder:7b")
        );
    }
    app.save_provider_profile(WindowId::PRIMARY, document.context_mut())
        .expect("save ollama");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.settings().provider_ready().get_untracked());
        assert_eq!(session.store.settings().providers().len(), 1);
        assert!(session.store.settings().providers().get_untracked()[0].is_local_keyless);
    }

    // 2. Saving a keyed provider stores secret in Keychain, never leaks to providers.json,
    //    and immediately clears `draft_api_key`.
    let unique_id = format!("test-cloud-{}", std::process::id());
    let secret_sample = "sk-never-write-this-to-disk-998877";
    app.apply_provider_preset(WindowId::PRIMARY, document.context_mut(), "custom")
        .expect("custom preset");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .settings()
            .draft_provider_id()
            .set(unique_id.clone());
        session
            .store
            .settings()
            .draft_protocol_family()
            .set(String::from("openai.chat-completions"));
        session
            .store
            .settings()
            .draft_endpoint()
            .set(String::from("https://api.openai.com/v1"));
        session
            .store
            .settings()
            .draft_provider_model_rows()
            .set(enabled_model_rows(&["gpt-4o-mini"]));
        session
            .store
            .settings()
            .draft_api_key()
            .set(String::from(secret_sample));
        session
            .store
            .settings()
            .draft_provider_is_default()
            .set(true);
    }
    app.save_provider_profile(WindowId::PRIMARY, document.context_mut())
        .expect("save keyed provider");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            session
                .store
                .settings()
                .draft_api_key()
                .get_untracked()
                .is_empty(),
            "draft_api_key must be cleared immediately after saving"
        );
        assert_eq!(session.store.settings().providers().len(), 2);
    }
    let providers_json =
        std::fs::read_to_string(home.path().join("providers.json")).expect("providers.json");
    assert!(!providers_json.contains(secret_sample));

    app.delete_provider_profile(WindowId::PRIMARY, document.context_mut(), &unique_id)
        .expect("delete keyed provider");

    // 3. Project & Conversation rename and delete
    let explicit_ws = home.path().join("project-rename-ws");
    std::fs::create_dir_all(&explicit_ws).expect("create project dir");
    app.open_project_folder(
        WindowId::PRIMARY,
        document.context_mut(),
        explicit_ws.to_str().expect("utf8 path"),
    )
    .expect("open explicit project");
    app.dispatch_window_action(
        WindowId::PRIMARY,
        document.context_mut(),
        &ActionId::new(ACTION_NEW_CONVERSATION),
    )
    .expect("new task");
    let (project_id, conversation_id) = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        (
            session.store.shell().active_project_id().get_untracked(),
            session
                .store
                .shell()
                .active_conversation_id()
                .get_untracked(),
        )
    };
    app.start_rename_project(WindowId::PRIMARY, document.context_mut(), &project_id)
        .expect("start rename project");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .shell()
            .rename_draft()
            .set(String::from("Renamed Desktop Project"));
    }
    app.commit_rename(WindowId::PRIMARY, document.context_mut())
        .expect("commit project rename");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            session
                .store
                .shell()
                .projects()
                .get_untracked()
                .iter()
                .any(
                    |project| project.id == project_id && project.name == "Renamed Desktop Project"
                )
        );
    }

    app.start_rename_conversation(WindowId::PRIMARY, document.context_mut(), &conversation_id)
        .expect("start rename task");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .shell()
            .rename_draft()
            .set(String::from("Renamed Desktop Task"));
    }
    app.commit_rename(WindowId::PRIMARY, document.context_mut())
        .expect("commit task rename");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let conversations = session.store.shell().conversations().get_untracked();
        let renamed = conversations
            .iter()
            .find(|conversation| conversation.id == conversation_id);
        assert_eq!(
            renamed.map(|conversation| conversation.title.as_str()),
            Some("Renamed Desktop Task")
        );
    }

    app.delete_conversation(WindowId::PRIMARY, document.context_mut(), &conversation_id)
        .expect("delete task");
    app.delete_project(WindowId::PRIMARY, document.context_mut(), &project_id)
        .expect("delete project");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(session.store.shell().conversations().len(), 0);
        assert_eq!(session.store.shell().projects().len(), 1);
        assert_eq!(
            session.store.shell().projects().get_untracked()[0].id,
            lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID
        );
    }
}

fn collect_subtree_ids(
    world: &nana_ui::runtime::UiWorld,
    roots: &[nana_ui::runtime::StableNodeId],
) -> Vec<nana_ui::runtime::StableNodeId> {
    let mut stack: Vec<_> = roots.iter().rev().copied().collect();
    let mut out = Vec::new();
    while let Some(id) = stack.pop() {
        out.push(id);
        if let Some(node) = world.node(id) {
            stack.extend(node.children.into_iter().rev());
        }
    }
    out
}

fn find_entities<C: nana_ui::runtime::View>(
    cx: &nana_ui::runtime::AppContext,
    roots: &[nana_ui::runtime::StableNodeId],
) -> Vec<(nana_ui::runtime::StableNodeId, nana_ui::runtime::Entity<C>)> {
    collect_subtree_ids(cx.world(), roots)
        .into_iter()
        .filter_map(|id| cx.view_entity::<C>(id).map(|entity| (id, entity)))
        .collect()
}

#[test]
fn stage1_diff_long_content_scrolls_inside_diff_view_without_nested_scroll() {
    use nana_ui::runtime::{DiffView, ScrollView};

    let doc_id = DocumentId::new(1081).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    let mut initial = populated_sample_store();
    initial.tools.changes.view = crate::store::ChangeView::Repository;
    initial.shell.active_tab = crate::store::WorkbenchTab::Diff;
    initial.shell.inspector_visible = true;
    initial.shell.inspector_width_px = 640;
    initial.shell.active_right_panel = crate::store::WorkbenchTab::Diff;
    initial.tools.git.git_is_repo = true;
    initial.tools.git.git_branch = String::from("main");
    initial
        .tools
        .git
        .git_entries
        .push(crate::store::GitStatusEntryRow {
            id: String::from("unstaged:src/long.rs"),
            bucket: String::from("Unstaged"),
            path: String::from("src/long.rs"),
        });
    let lines: Vec<crate::store::DiffLineRow> = (1..=120)
        .map(|idx| crate::store::DiffLineRow {
            id: format!("line-{idx}"),
            kind: if idx % 2 == 0 {
                String::from("added")
            } else {
                String::from("removed")
            },
            prefix: String::from(if idx % 2 == 0 { "+" } else { "-" }),
            text: format!("let value_{idx} = compute_step({idx});"),
        })
        .collect();
    initial
        .tools
        .git
        .diff_files
        .push(crate::store::DiffFileRow {
            path: String::from("src/long.rs"),
            is_binary: false,
            hunk_count: 1,
            hunks: vec![crate::store::DiffHunkRow {
                id: String::from("src/long.rs:0"),
                header: String::from("@@ -1,60 +1,60 @@"),
                lines,
            }],
        });

    let (mounted, _store) =
        mount_workbench_view(document.context_mut(), doc_id, initial).expect("mount");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    let diff_views = find_entities::<DiffView>(document.context(), mounted.roots());
    assert_eq!(diff_views.len(), 1, "expected exactly one DiffView");
    let diff_id = diff_views[0].0;
    let diff_box = document
        .context()
        .world()
        .layout_box(diff_id)
        .expect("DiffView layout box");
    assert!(
        diff_box.height > 100.0 && diff_box.height <= 800.0,
        "DiffView height ({}) should fill bounded pane instead of guessed pixel height",
        diff_box.height
    );

    // Ensure DiffView is NOT wrapped inside an outer "文件变更详情" ScrollView.
    let scroll_labels: Vec<String> =
        find_entities::<ScrollView>(document.context(), mounted.roots())
            .into_iter()
            .filter_map(|(_, e)| {
                document
                    .context()
                    .read(e, |sv| sv.label.as_deref().unwrap_or("").to_owned())
                    .ok()
            })
            .collect();
    assert!(
        !scroll_labels.iter().any(|l| l == "文件变更详情"),
        "outer detail ScrollView must be removed, found: {scroll_labels:?}"
    );

    // DiffView's own internal ScrollView child must scroll the 120-line diff.
    let inner_scroll_id = find_entities::<ScrollView>(document.context(), &[diff_id])
        .into_iter()
        .map(|(id, _)| id)
        .next()
        .expect("DiffView internal ScrollView");
    let metrics = document
        .context()
        .world()
        .scroll_metrics(inner_scroll_id)
        .expect("DiffView internal ScrollView metrics");
    assert!(
        metrics.content_height > metrics.viewport_height,
        "long diff must overflow and scroll inside DiffView (content={} <= viewport={})",
        metrics.content_height,
        metrics.viewport_height
    );
}

#[test]
fn stage1_files_readonly_truncated_textarea_and_lsp_diagnostics() {
    use nana_ui::runtime::{TextArea, TextDiagnosticSeverity};

    let sample_code = "fn main() {\r\n    let 变量 = 1;\r\n}\r\n";
    let normalized = sample_code.replace("\r\n", "\n");
    let spans = crate::panels::files_view::map_lsp_diagnostics_for_file(
        "src/main.rs",
        &normalized,
        &[
            crate::store::LspDiagnosticRow {
                path: String::from("./src/main.rs"),
                line: 2,
                character: 9,
                end_line: 0,
                end_character: 0,
                severity: String::from("错误"),
                message: String::from("未使用的变量"),
            },
            crate::store::LspDiagnosticRow {
                path: String::from("src/other.rs"),
                line: 1,
                character: 1,
                end_line: 0,
                end_character: 0,
                severity: String::from("警告"),
                message: String::from("other file"),
            },
        ],
    );
    assert_eq!(spans.len(), 1);
    let expected_offset = normalized.find("变量").expect("variable byte offset");
    assert_eq!(spans[0].offset, expected_offset);
    assert_eq!(spans[0].length, "变量".len());
    assert_eq!(spans[0].severity, TextDiagnosticSeverity::Error);
    assert_eq!(spans[0].message, "未使用的变量");

    let doc_id = DocumentId::new(1082).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    let mut initial = populated_sample_store();
    initial.shell.active_tab = crate::store::WorkbenchTab::Files;
    initial.shell.inspector_visible = true;
    initial.shell.inspector_width_px = 640;
    initial.shell.active_right_panel = crate::store::WorkbenchTab::Files;
    initial.tools.files.workspace_files = vec![crate::store::WorkspaceFileEntryRow {
        path: String::from("src/main.rs"),
        name: String::from("main.rs"),
        parent_path: String::new(),
        is_dir: false,
        depth: 0,
    }];
    initial.tools.files.selected_file_path = String::from("src/main.rs");
    initial.tools.files.selected_file_language = String::from("rust");
    initial.tools.files.selected_file_readonly = true;
    initial.tools.files.selected_file_truncated = true;
    initial.tools.files.selected_file_content = normalized.clone();
    initial.tools.files.lsp_diagnostics = vec![crate::store::LspDiagnosticRow {
        path: String::from("src/main.rs"),
        line: 2,
        character: 9,
        end_line: 0,
        end_character: 0,
        severity: String::from("错误"),
        message: String::from("未使用的变量"),
    }];

    let (mounted, store) =
        mount_workbench_view(document.context_mut(), doc_id, initial).expect("mount");
    for _ in 0..3 {
        document.context_mut().flush_reactive().expect("flush");
        document.flush(viewport, &mut shaper).expect("layout");
    }
    document
        .context_mut()
        .flush_reactive()
        .expect("flush virtual");

    let areas: Vec<_> = find_entities::<TextArea>(document.context(), mounted.roots())
        .into_iter()
        .filter(|(_, e)| {
            document
                .context()
                .read(*e, |ta| ta.label.as_deref() == Some("文件内容只读预览"))
                .unwrap_or(false)
        })
        .collect();
    assert_eq!(
        areas.len(),
        1,
        "readonly/truncated file must render via TextArea"
    );
    let (ta_id, ta_entity) = areas[0];
    let (read_only, line_numbers, has_code_editing, has_highlight, diags) = document
        .context()
        .read(ta_entity, |ta| {
            (
                ta.read_only,
                ta.line_numbers,
                ta.code_editing.is_some(),
                ta.highlight.is_some(),
                ta.diagnostics.clone(),
            )
        })
        .expect("read TextArea");
    assert!(read_only);
    assert!(line_numbers);
    assert!(has_code_editing);
    assert!(has_highlight);
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].offset, expected_offset);
    assert_eq!(diags[0].length, "变量".len());
    assert_eq!(diags[0].message, "未使用的变量");

    // Reactive diagnostic update mutates the same TextArea in place.
    store
        .tools()
        .files()
        .lsp_diagnostics()
        .push(crate::store::LspDiagnosticRow {
            path: String::from("src/main.rs"),
            line: 1,
            character: 4,
            end_line: 0,
            end_character: 0,
            severity: String::from("警告"),
            message: String::from("示例警告"),
        });
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    let areas_after: Vec<_> = find_entities::<TextArea>(document.context(), mounted.roots())
        .into_iter()
        .filter(|(_, e)| {
            document
                .context()
                .read(*e, |ta| ta.label.as_deref() == Some("文件内容只读预览"))
                .unwrap_or(false)
        })
        .collect();
    assert_eq!(areas_after[0].0, ta_id);
    let updated_diags = document
        .context()
        .read(ta_entity, |ta| ta.diagnostics.clone())
        .expect("read updated diags");
    assert_eq!(updated_diags.len(), 2);
    assert_eq!(updated_diags[1].severity, TextDiagnosticSeverity::Warning);
}

#[test]
fn stage1_ask_user_option_toggle_preserves_text_input_focus_and_value() {
    use nana_ui::runtime::{Chip, TextInput};

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1083).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");

    let store = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store;
    store
        .conversation()
        .interactions()
        .pending_ask_users()
        .set(vec![crate::store::AskUserCardRow {
            session_id: String::from("sess-ask"),
            turn_id: String::from("turn-ask"),
            version: 1,
            interaction_id: String::from("ask-1"),
            prompt: String::from("请选择部署策略"),
            questions: vec![crate::store::AskUserQuestionRow {
                id: String::from("q1"),
                question: String::from("目标环境"),
                options: vec![
                    crate::store::AskUserOptionRow {
                        label: String::from("Staging"),
                        description: String::new(),
                        value: String::from("staging"),
                    },
                    crate::store::AskUserOptionRow {
                        label: String::from("Production"),
                        description: String::new(),
                        value: String::from("prod"),
                    },
                ],
                multi_select: false,
                allow_free_text: true,
            }],
        }]);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    let roots = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .mounted
        .roots()
        .to_vec();
    let (input_id, input_entity) = find_entities::<TextInput>(document.context(), &roots)
        .into_iter()
        .find(|(_, e)| {
            document
                .context()
                .read(*e, |ti| ti.label.as_deref() == Some("补充说明或自定义回答"))
                .unwrap_or(false)
        })
        .expect("AskUser free text input");

    document
        .context_mut()
        .focus_node(doc_id, input_id)
        .expect("focus ask user TextInput");
    document
        .context_mut()
        .update_component(input_entity, |ti, _| {
            ti.state.replace_value(String::from("保留的自定义说明"));
        })
        .expect("set TextInput value");
    assert_eq!(document.context().world().focused(doc_id), Some(input_id));

    app.toggle_ask_user_option(
        WindowId::PRIMARY,
        document.context_mut(),
        "ask-1",
        "q1",
        "staging",
        false,
    )
    .expect("select staging");
    document.flush(viewport, &mut shaper).expect("layout");

    assert_eq!(
        document.context().world().focused(doc_id),
        Some(input_id),
        "selecting AskUser option must not steal focus from TextInput"
    );
    let value_after = document
        .context()
        .read(input_entity, |ti| ti.state.value.clone())
        .expect("read TextInput");
    assert_eq!(value_after, "保留的自定义说明");

    let staging_selected = find_entities::<Chip>(document.context(), &roots)
        .into_iter()
        .find_map(|(_, e)| {
            document
                .context()
                .read(e, |c| (c.label.as_ref() == "Staging").then_some(c.selected))
                .ok()
                .flatten()
        })
        .expect("Staging chip");
    assert!(staging_selected);

    app.toggle_ask_user_option(
        WindowId::PRIMARY,
        document.context_mut(),
        "ask-1",
        "q1",
        "prod",
        false,
    )
    .expect("switch to prod");
    document.flush(viewport, &mut shaper).expect("layout");
    assert_eq!(document.context().world().focused(doc_id), Some(input_id));
    let prod_selected = find_entities::<Chip>(document.context(), &roots)
        .into_iter()
        .find_map(|(_, e)| {
            document
                .context()
                .read(e, |c| {
                    (c.label.as_ref() == "Production").then_some(c.selected)
                })
                .ok()
                .flatten()
        })
        .expect("Production chip");
    assert!(prod_selected);
}

#[test]
fn stage1_streaming_autocomplete_timeline_and_sidebar_preserve_stable_nodes() {
    use nana_ui::runtime::{NativeMarkdown, SidebarRow, TextArea};

    let doc_id = DocumentId::new(1084).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    let mut initial = populated_sample_store();
    initial.shell.projects = vec![crate::store::ProjectRow {
        id: String::from("proj-1"),
        name: String::from("Alpha Project"),
        workspace_path: String::from("G:\\Alpha"),
    }];
    initial.shell.conversations = vec![crate::store::ConversationRow {
        id: String::from("task-1"),
        project_id: String::from("proj-1"),
        title: String::from("Initial Task"),
        run_state: lilia_harness::ConversationRunState::Idle,
        updated_at_ms: 0,
        labels: Vec::new(),
        forked_from: None,
        of_workflow_run: false,
    }];
    initial.shell.active_project_id = String::from("proj-1");
    initial.shell.active_conversation_id = String::from("task-1");
    initial.conversation.live.generating_conversation_ids = vec![String::from("task-1")];
    initial.conversation.live.live_streams.insert(
        String::from("task-1"),
        crate::store::LiveConversationStreamState {
            conversation_id: String::from("task-1"),
            reply_text: String::from("Streaming chunk 1"),
            ..crate::store::LiveConversationStreamState::empty("task-1")
        },
    );
    initial.conversation.composer.draft_prompt = String::from("/");
    initial.conversation.timeline.timeline_entries = vec![crate::timeline::TimelineEntryRow::step(
        "step-1",
        crate::timeline::StepKind::Run,
        crate::timeline::TimelineTone::Settled,
        "运行",
        "cargo check",
        "Detailed command output",
        false,
    )];

    let (mounted, store) =
        mount_workbench_view(document.context_mut(), doc_id, initial).expect("mount");
    for _ in 0..3 {
        document.context_mut().flush_reactive().expect("flush");
        document.flush(viewport, &mut shaper).expect("layout");
    }
    document
        .context_mut()
        .flush_reactive()
        .expect("flush virtual");

    // 1. Streaming NativeMarkdown updates in place without rebuilding node.
    let stream_md_before = find_entities::<NativeMarkdown>(document.context(), mounted.roots())
        .into_iter()
        .find(|(_, e)| {
            document
                .context()
                .read(*e, |md| md.plain_text().contains("Streaming chunk 1"))
                .unwrap_or(false)
        })
        .expect("streaming NativeMarkdown");
    {
        let mut streams = store.conversation().live().live_streams().get_untracked();
        if let Some(entry) = streams.get_mut("task-1") {
            entry.reply_text = String::from("Streaming chunk 1\n\nStreaming chunk 2");
        }
        store.conversation().live().live_streams().set(streams);
    }
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");
    let stream_md_after = find_entities::<NativeMarkdown>(document.context(), mounted.roots())
        .into_iter()
        .find(|(id, _)| *id == stream_md_before.0)
        .expect("streaming NativeMarkdown must keep same StableNodeId");
    let updated_plain = document
        .context()
        .read(stream_md_after.1, |md| md.plain_text())
        .expect("read updated markdown");
    assert!(updated_plain.contains("Streaming chunk 2"));

    // 2. Composer TextArea::completions updates in place without rebuilding the TextArea node.
    let composer_before = find_entities::<TextArea>(document.context(), mounted.roots())
        .into_iter()
        .find(|(_, e)| {
            document
                .context()
                .read(*e, |ta| !ta.completions.is_empty())
                .unwrap_or(false)
        })
        .expect("composer TextArea with completions");
    let slash_labels: Vec<String> = document
        .context()
        .read(composer_before.1, |ta| {
            ta.completions.iter().map(|c| c.label.clone()).collect()
        })
        .expect("read slash completions");
    assert!(slash_labels.iter().any(|l| l == "/plan"));

    store
        .conversation()
        .composer()
        .draft_prompt()
        .set(String::from("/m"));
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");
    let composer_after = find_entities::<TextArea>(document.context(), mounted.roots())
        .into_iter()
        .find(|(id, _)| *id == composer_before.0)
        .expect("composer TextArea must keep StableNodeId when completions update");
    let filtered_labels: Vec<String> = document
        .context()
        .read(composer_after.1, |ta| {
            ta.completions.iter().map(|c| c.label.clone()).collect()
        })
        .expect("read filtered completions");
    assert!(!filtered_labels.is_empty());
    assert!(filtered_labels.len() <= slash_labels.len());
    assert!(filtered_labels.iter().any(|l| l.starts_with("/m")));
    assert!(
        filtered_labels
            .iter()
            .all(|l| l.to_ascii_lowercase().contains('m'))
    );

    // 3. Timeline row text/disclosure updates in place without rebuilding row controls.
    document
        .context_mut()
        .flush_reactive()
        .expect("materialize virtual timeline rows");
    let step_text_before =
        find_entities::<nana_ui::runtime::Text>(document.context(), mounted.roots())
            .into_iter()
            .find(|(_, e)| {
                document
                    .context()
                    .read(*e, |t| t.value == "运行")
                    .unwrap_or(false)
            })
            .expect("timeline step title")
            .0;
    let mut next_timeline = store
        .conversation()
        .timeline()
        .timeline_entries()
        .get_untracked();
    next_timeline[0].expanded = true;
    store
        .conversation()
        .timeline()
        .timeline_entries()
        .set(next_timeline);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");
    document
        .context_mut()
        .flush_reactive()
        .expect("flush virtual timeline rows after expand");
    let step_text_after =
        find_entities::<nana_ui::runtime::Text>(document.context(), mounted.roots())
            .into_iter()
            .find(|(id, _)| *id == step_text_before);
    assert!(
        step_text_after.is_some(),
        "timeline row title must keep StableNodeId when expanded toggles"
    );

    // 4. Sidebar project and conversation rename update SidebarRow labels in place without subtree rebuild.
    let proj_row_before = find_entities::<SidebarRow>(document.context(), mounted.roots())
        .into_iter()
        .find(|(_, e)| {
            document
                .context()
                .read(*e, |r| r.label.as_ref() == "Alpha Project")
                .unwrap_or(false)
        })
        .expect("Alpha Project SidebarRow");
    let conversation_row_before = find_entities::<SidebarRow>(document.context(), mounted.roots())
        .into_iter()
        .find(|(_, e)| {
            document
                .context()
                .read(*e, |r| r.label.as_ref() == "Initial Task")
                .unwrap_or(false)
        })
        .expect("Initial Task SidebarRow");

    store.shell().projects().set(vec![crate::store::ProjectRow {
        id: String::from("proj-1"),
        name: String::from("Beta Project"),
        workspace_path: String::from("G:\\Alpha"),
    }]);
    store
        .shell()
        .conversations()
        .set(vec![crate::store::ConversationRow {
            id: String::from("task-1"),
            project_id: String::from("proj-1"),
            title: String::from("Renamed Task"),
            run_state: lilia_harness::ConversationRunState::Idle,
            updated_at_ms: 0,
            labels: Vec::new(),
            forked_from: None,
            of_workflow_run: false,
        }]);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    assert_eq!(
        document
            .context()
            .read(proj_row_before.1, |r| r.label.to_string())
            .expect("renamed project SidebarRow"),
        "Beta Project"
    );
    assert_eq!(
        document
            .context()
            .read(conversation_row_before.1, |r| r.label.to_string())
            .expect("renamed task SidebarRow"),
        "Renamed Task"
    );
}

#[test]
fn stage1_terminal_switches_ansi_palette_with_theme_automatically() {
    use nana_ui::runtime::TerminalView;
    use nana_ui::theme::builtin_theme_arc;

    let doc_id = DocumentId::new(1085).expect("valid document id");
    let mut document = super::open_document(doc_id);
    document
        .context_mut()
        .set_theme_tokens(builtin_theme_arc(ThemeAppearance::Dark))
        .expect("install dark theme");
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    let mut initial = populated_sample_store();
    initial.shell.active_tab = crate::store::WorkbenchTab::Terminal;
    initial.shell.inspector_visible = true;
    initial.shell.inspector_width_px = 640;
    initial.shell.active_right_panel = crate::store::WorkbenchTab::Terminal;
    initial.tools.terminal.terminal_subtab = String::from("interactive");
    initial.tools.terminal.pty_tabs = vec![crate::store::PtyTabRow {
        session_id: String::from("pty-theme"),
        title: String::from("pwsh"),
        cwd: String::from("G:\\LiliaCode"),
        shell: String::from("pwsh.exe"),
        alive: true,
        exit_code: None,
    }];
    initial.tools.terminal.active_pty_id = String::from("pty-theme");
    initial.tools.terminal.pty_screen = super::sample_grid_snapshot(
        80,
        24,
        &[(
            0,
            0,
            "hello",
            lilia_contracts::TerminalCellColor::Indexed(7),
        )],
    );

    let (mounted, _store) =
        mount_workbench_view(document.context_mut(), doc_id, initial).expect("mount");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    let tv_entity = find_entities::<TerminalView>(document.context(), mounted.roots())
        .into_iter()
        .next()
        .expect("TerminalView")
        .1;
    let dark_fg = document
        .context()
        .read(tv_entity, |tv| tv.screen.cells[0].foreground)
        .expect("dark fg");
    assert_eq!(
        dark_fg,
        Some(crate::panels::terminal_view::ansi_basic_color(
            7, false, false
        ))
    );

    document
        .context_mut()
        .set_theme_tokens(builtin_theme_arc(ThemeAppearance::Light))
        .expect("switch to light theme");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    let light_fg = document
        .context()
        .read(tv_entity, |tv| tv.screen.cells[0].foreground)
        .expect("light fg");
    assert_eq!(
        light_fg,
        Some(crate::panels::terminal_view::ansi_basic_color(
            7, false, true
        ))
    );
}

#[test]
fn stage2_flat_composer_textarea_has_no_border_and_uses_auto_grow() {
    use nana_ui::runtime::{TextArea, TextChanged, TextSelection};

    let doc_id = DocumentId::new(1086).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    let handles = crate::view::mount_workbench_view_with_handles(
        document.context_mut(),
        doc_id,
        populated_sample_store(),
    )
    .expect("mount");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    let composer_id = handles
        .targets
        .node_id(crate::target_ids::COMPOSER_INPUT)
        .expect("COMPOSER_INPUT target");
    let composer_entity = document
        .context()
        .view_entity::<TextArea>(composer_id)
        .expect("composer TextArea entity");

    document
        .context()
        .read(composer_entity, |ta| {
            assert!(ta.bare, "composer TextArea must enable bare(true)");
            assert_eq!(ta.auto_grow, Some((1, 6)));
        })
        .expect("read composer TextArea");
    let projected = document
        .context()
        .world()
        .node_style(composer_id)
        .expect("projected composer TextArea style");
    assert!(projected.border_role().is_none());
    assert!(projected.interaction.hovered.border.is_none());
    assert!(projected.interaction.focused.border.is_none());
    assert!(projected.interaction.disabled.border.is_none());
    assert_eq!(projected.layout.border_width, Some(0.0));
    assert!(projected.layout.theme.border_width.is_none());

    let single_box = document
        .context()
        .world()
        .layout_box(composer_id)
        .expect("composer layout box");
    assert!(single_box.height > 0.0);

    document
        .context_mut()
        .update_component(composer_entity, |_, cx| {
            cx.emit(TextChanged {
                value: "line 1\nline 2\nline 3\nline 4\nline 5".into(),
                selection: TextSelection::caret(0),
            })
        })
        .expect("emit multi-line text");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    let multi_box = document
        .context()
        .world()
        .layout_box(composer_id)
        .expect("composer multi-line box");
    assert!(
        multi_box.height > single_box.height,
        "auto_grow should grow composer TextArea height ({} > {})",
        multi_box.height,
        single_box.height
    );
}

#[test]
fn stage2_sidebar_parent_project_stays_idle_when_conversation_selected() {
    use nana_ui::runtime::{SidebarRow, SidebarRowState};

    let doc_id = DocumentId::new(1087).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    let mut initial = populated_sample_store();
    initial.shell.projects = vec![
        crate::store::ProjectRow {
            id: String::from("proj-1"),
            name: String::from("Alpha Project"),
            workspace_path: String::from("G:\\Alpha"),
        },
        crate::store::ProjectRow {
            id: String::from("proj-2"),
            name: String::from("Beta Project"),
            workspace_path: String::from("G:\\Beta"),
        },
    ];
    initial.shell.conversations = vec![crate::store::ConversationRow {
        id: String::from("task-1"),
        project_id: String::from("proj-1"),
        title: String::from("Active Task"),
        run_state: lilia_harness::ConversationRunState::Idle,
        updated_at_ms: 0,
        labels: Vec::new(),
        forked_from: None,
        of_workflow_run: false,
    }];
    initial.shell.active_project_id = String::from("proj-1");
    initial.shell.active_conversation_id = String::from("task-1");

    let (mounted, store) =
        mount_workbench_view(document.context_mut(), doc_id, initial).expect("mount");
    for _ in 0..3 {
        document.context_mut().flush_reactive().expect("flush");
        document.flush(viewport, &mut shaper).expect("layout");
    }
    document
        .context_mut()
        .flush_reactive()
        .expect("flush virtual");

    let read_state = |doc: &RuntimeDocument, label: &str| -> SidebarRowState {
        find_entities::<SidebarRow>(doc.context(), mounted.roots())
            .into_iter()
            .find_map(|(_, e)| {
                doc.context()
                    .read(e, |r| (r.label.as_ref() == label).then_some(r.state))
                    .ok()
                    .flatten()
            })
            .unwrap_or_else(|| panic!("SidebarRow `{label}` must exist"))
    };

    assert_eq!(
        read_state(&document, "Alpha Project"),
        SidebarRowState::Idle
    );
    assert_eq!(read_state(&document, "Beta Project"), SidebarRowState::Idle);
    assert_eq!(
        read_state(&document, "Active Task"),
        SidebarRowState::Active
    );

    store.shell().active_conversation_id().set(String::new());
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");
    assert_eq!(
        read_state(&document, "Alpha Project"),
        SidebarRowState::Active
    );
}

#[test]
fn stage2_settings_controls_select_unit_textarea_switch_a11y_and_footers() {
    use nana_ui::runtime::{NumberInput, Select, SelectChanged, Switch, TextArea};

    let doc_id = DocumentId::new(1088).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    let mut initial = populated_sample_store();
    initial.shell.active_tab = crate::store::WorkbenchTab::Settings;
    initial.settings.active_settings_section = crate::store::SettingsSection::Capabilities;
    initial.settings.capabilities_subtab = String::from("web_search");
    initial
        .settings
        .mcp_servers
        .push(crate::store::McpServerRow {
            shown: None,
            name: String::from("filesystem"),
            scope: String::from("global"),
            transport: String::from("stdio"),
            command: String::from("npx"),
            args_text: String::from("server-filesystem ."),
            url: String::new(),
            target_summary: String::from("npx server-filesystem ."),
            enabled: true,
            requires_approval: false,
            has_auth_token: false,
            connected: true,
            allowed: true,
            sign_in_readable: false,
            tool_names: vec![String::from("read_file")],
            last_error: String::new(),
        });
    initial.settings.hook_rules.push(crate::store::HookRuleRow {
        shown: None,
        id: String::from("guard-push"),
        scope: String::from("project"),
        event: String::from("PreToolUse"),
        matcher: String::from("terminal.*"),
        command: String::from("python"),
        args_text: String::from("guard.py"),
        allowed: true,
        enabled: true,
    });

    let (mounted, store) =
        mount_workbench_view(document.context_mut(), doc_id, initial).expect("mount");
    for _ in 0..3 {
        document.context_mut().flush_reactive().expect("flush");
        document.flush(viewport, &mut shaper).expect("layout");
    }
    document
        .context_mut()
        .flush_reactive()
        .expect("flush virtual");

    // 1. WebSearch uses Select with 7 real backend options (no broken "serper") and SelectChanged updates state
    let select_entity = find_entities::<Select>(document.context(), mounted.roots())
        .into_iter()
        .next()
        .expect("WebSearch Select")
        .1;
    document
        .context()
        .read(select_entity, |sel| {
            assert_eq!(sel.options.len(), 7);
            assert!(sel.options.iter().all(|opt| opt.value.as_ref() != "serper"));
            assert_eq!(sel.label.as_deref(), Some("搜索提供方"));
        })
        .expect("read Select");
    document
        .context_mut()
        .update_component(select_entity, |_, cx| {
            cx.emit(SelectChanged {
                value: std::sync::Arc::from("tavily"),
            })
        })
        .expect("emit SelectChanged");
    let dispatched_tavily = document
        .context_mut()
        .take_program_messages()
        .into_iter()
        .any(|msg| {
            matches!(
                msg.downcast::<crate::view::DesktopMessage>().as_deref(),
                Ok(crate::view::DesktopMessage::Settings(
                    crate::messages::SettingsMsg::SelectWebSearchProvider(provider)
                )) if provider == "tavily"
            )
        });
    assert!(
        dispatched_tavily,
        "SelectChanged must dispatch SelectWebSearchProvider"
    );
    store
        .settings()
        .web_search_provider()
        .set(String::from("tavily"));
    document.context_mut().flush_reactive().expect("flush");
    assert_eq!(
        document
            .context()
            .read(select_entity, |sel| sel.value.as_deref().map(str::to_owned))
            .expect("read updated Select"),
        Some(String::from("tavily"))
    );

    let web_search_count_input = find_entities::<NumberInput>(document.context(), mounted.roots())
        .into_iter()
        .next()
        .expect("WebSearch max results NumberInput")
        .1;
    document
        .context()
        .read(web_search_count_input, |num| {
            assert_eq!(num.label.as_deref(), Some("默认返回条数"));
            assert_eq!(num.value(), 5.0);
        })
        .expect("read WebSearch NumberInput");

    // 2. MCP & Hooks cards render enable/disable toggle buttons, and MCP form mounts Switch
    for (section, cap_sub, adv_sub) in [
        (
            crate::store::SettingsSection::Capabilities,
            Some("mcp"),
            None,
        ),
        (crate::store::SettingsSection::Advanced, None, Some("hooks")),
    ] {
        if let Some(sub) = cap_sub {
            store.settings().capabilities_subtab().set(sub.to_owned());
        }
        if let Some(sub) = adv_sub {
            store.settings().advanced_subtab().set(sub.to_owned());
        }
        store.settings().active_settings_section().set(section);
        document.context_mut().flush_reactive().expect("flush");
        document.flush(viewport, &mut shaper).expect("layout");
        let button_labels: Vec<String> =
            find_entities::<nana_ui::runtime::Button>(document.context(), mounted.roots())
                .into_iter()
                .filter_map(|(_, e)| document.context().read(e, |b| b.label.to_string()).ok())
                .collect();
        assert!(
            button_labels.iter().any(|l| l == "停用" || l == "启用"),
            "{section:?} row must render toggle button, got {button_labels:?}"
        );
        if section == crate::store::SettingsSection::Capabilities {
            store
                .settings()
                .active_editor()
                .set(crate::store::SettingsEditor::Mcp);
            document.context_mut().flush_reactive().expect("flush");
            document.flush(viewport, &mut shaper).expect("layout");
            assert!(
                !find_entities::<Switch>(document.context(), mounted.roots()).is_empty(),
                "MCP form must mount Switch for requires_approval"
            );
            let settings = store.settings();
            settings.draft_mcp_transport().set(String::from("http"));
            let warns = |url: &str, token: &str| {
                settings.draft_mcp_url().set(url.to_owned());
                settings.draft_mcp_auth_token().set(token.to_owned());
                crate::store::draft_mcp_sign_in_readable(store)
            };
            assert!(warns("http://192.168.1.20/mcp", "token"));
            assert!(!warns("http://192.168.1.20/mcp", ""));
            assert!(!warns("http://localhost:9000/mcp", "token"));
            assert!(!warns("https://mcp.example.com/", "token"));
            store
                .settings()
                .active_editor()
                .set(crate::store::SettingsEditor::None);
        }
    }

    // 4. Profiles & Skills use TextArea for multiline instructions/body
    for (section, cap_sub, adv_sub, editor) in [
        (
            crate::store::SettingsSection::Advanced,
            None,
            Some("profiles"),
            crate::store::SettingsEditor::Profile,
        ),
        (
            crate::store::SettingsSection::Capabilities,
            Some("skills"),
            None,
            crate::store::SettingsEditor::Skill,
        ),
    ] {
        if let Some(sub) = cap_sub {
            store.settings().capabilities_subtab().set(sub.to_owned());
        }
        if let Some(sub) = adv_sub {
            store.settings().advanced_subtab().set(sub.to_owned());
        }
        store.settings().active_settings_section().set(section);
        store.settings().active_editor().set(editor);
        document.context_mut().flush_reactive().expect("flush");
        document.flush(viewport, &mut shaper).expect("layout");
        let areas = find_entities::<TextArea>(document.context(), mounted.roots());
        assert!(
            !areas.is_empty(),
            "{section:?} multiline field must use TextArea"
        );
        store
            .settings()
            .active_editor()
            .set(crate::store::SettingsEditor::None);
    }
}

#[test]
fn stage2_interaction_cards_dedup_header_and_confirm_dialog_targets_bind_buttons() {
    use nana_ui::runtime::{Button, InteractionRequestCard, Text};

    let doc_id = DocumentId::new(1089).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    let mut initial = populated_sample_store();
    initial
        .conversation
        .interactions
        .pending_plan_reviews
        .push(crate::store::PlanReviewCardRow {
            session_id: String::from("sess-1"),
            turn_id: String::from("turn-1"),
            version: 1,
            interaction_id: String::from("plan-1"),
            title: String::from("Refactor Stage 2"),
            summary: String::from("Review changes"),
            steps: Vec::new(),
            risks: Vec::new(),
            plan_markdown: String::new(),
        });
    initial
        .conversation
        .interactions
        .pending_ask_users
        .push(crate::store::AskUserCardRow {
            session_id: String::from("sess-1"),
            turn_id: String::from("turn-1"),
            version: 1,
            interaction_id: String::from("ask-1"),
            prompt: String::from("Unique Ask Header"),
            questions: vec![crate::store::AskUserQuestionRow {
                id: String::from("q1"),
                question: String::from("Pick mode"),
                options: Vec::new(),
                multi_select: false,
                allow_free_text: true,
            }],
        });
    initial.shell.confirm_open = true;
    initial.shell.confirm_title = String::from("确认删除");
    initial.shell.confirm_message = String::from("此操作不可撤销");
    initial.shell.confirm_action_label = String::from("确认删除");
    initial.shell.confirm_danger = true;

    let handles =
        crate::view::mount_workbench_view_with_handles(document.context_mut(), doc_id, initial)
            .expect("mount");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    // ConfirmDialog target IDs bind to actual Button nodes inside ConfirmDialog
    let confirm_btn_id = handles
        .targets
        .node_id(crate::target_ids::CONFIRM_DIALOG_CONFIRM)
        .expect("CONFIRM_DIALOG_CONFIRM bound");
    let cancel_btn_id = handles
        .targets
        .node_id(crate::target_ids::CONFIRM_DIALOG_CANCEL)
        .expect("CONFIRM_DIALOG_CANCEL bound");
    assert_ne!(confirm_btn_id, handles.confirm_dialog.stable_id());
    assert!(
        document
            .context()
            .view_entity::<Button>(confirm_btn_id)
            .is_some()
    );
    assert!(
        document
            .context()
            .view_entity::<Button>(cancel_btn_id)
            .is_some()
    );

    // InteractionRequestCard prompts do not duplicate card header titles
    let cards =
        find_entities::<InteractionRequestCard>(document.context(), handles.mounted.roots());
    assert_eq!(cards.len(), 3);
    for (_, card) in cards {
        let (title, prompt_id) = document
            .context()
            .read(card, |c| (c.title.to_string(), c.prompt))
            .expect("read InteractionRequestCard");
        if let Some(pid) = prompt_id {
            let prompt_texts: Vec<String> = find_entities::<Text>(document.context(), &[pid])
                .into_iter()
                .filter_map(|(_, te)| document.context().read(te, |t| t.value.clone()).ok())
                .collect();
            assert!(
                !prompt_texts.iter().any(|txt| txt == &title),
                "prompt slot for `{title}` must not repeat title: {prompt_texts:?}"
            );
            assert!(
                !prompt_texts.iter().any(|txt| txt.starts_with("操作:")),
                "approval prompt must not repeat `操作:`: {prompt_texts:?}"
            );
        }
    }
}

#[test]
fn stage3_command_palette_shortcuts_filter_execute_escape_and_confirm_coordination() {
    use std::borrow::Cow;

    use nana_ui::runtime::{ActionPickerNavigation, CommandPaletteEvent};
    use nana_ui_platform::{InputModifiers, KeyInput, KeyState, LogicalKey, PhysicalKey};

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1901).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.dispatch_window_action(
        WindowId::PRIMARY,
        document.context_mut(),
        &ActionId::new(ACTION_NEW_CONVERSATION),
    )
    .expect("create initial project/task");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    let (composer_id, overlay_id, palette_entity, confirm_entity) = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let composer_id = session
            .targets
            .node_id(crate::target_ids::COMPOSER_INPUT)
            .expect("composer input target");
        let overlay_id = document
            .context()
            .read(session.shell, |s| s.overlay)
            .expect("read shell")
            .expect("overlay host");
        (
            composer_id,
            overlay_id,
            session.command_palette,
            session.confirm_dialog,
        )
    };
    document
        .context_mut()
        .focus_node(doc_id, composer_id)
        .expect("focus composer");

    let make_key = |logical: &'static str, ctrl: bool, shift: bool| KeyInput {
        logical: LogicalKey(Cow::Borrowed(logical)),
        physical: PhysicalKey(Cow::Borrowed(logical)),
        state: KeyState::Pressed,
        repeat: false,
        modifiers: InputModifiers {
            control: ctrl,
            shift,
            ..InputModifiers::default()
        },
    };

    // Ctrl+K opens CommandPalette on DesktopShell::overlay and moves focus inside it
    assert!(
        app.handle_key_shortcut(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            &make_key("k", true, false),
            false,
        )
        .expect("ctrl+k opens palette")
    );
    document.flush(viewport, &mut shaper).expect("layout");
    assert!(
        app.is_command_palette_active(WindowId::PRIMARY, document.context())
            .expect("palette active check")
    );
    assert_eq!(
        document
            .context()
            .world()
            .overlay_host(overlay_id)
            .and_then(|s| s.active),
        Some(palette_entity.stable_id())
    );
    assert_eq!(
        document.context().world().focused(doc_id),
        Some(palette_entity.stable_id())
    );
    let initial_has_shortcut = document
        .context()
        .read(palette_entity, |p| {
            p.items.iter().any(|item| {
                item.action.as_str() == ACTION_NEW_CONVERSATION && item.shortcut.is_some()
            })
        })
        .expect("read palette items");
    assert!(
        initial_has_shortcut,
        "keymap shortcut must project to palette item"
    );

    // Search query filters via ActionRegistry (including keyword matching)
    app.search_command_palette(WindowId::PRIMARY, document.context_mut(), "code")
        .expect("search command palette");
    let selected_event = document
        .context_mut()
        .update_component(palette_entity, |palette, _| {
            assert!(
                palette
                    .visible_items()
                    .iter()
                    .any(|item| item.action.as_str() == ACTION_MODE_CODE),
                "filtered palette items should include mode.code"
            );
            let idx = palette
                .visible_items()
                .iter()
                .position(|item| item.action.as_str() == ACTION_MODE_CODE)
                .expect("mode.code present");
            for _ in 0..idx {
                palette.navigate(ActionPickerNavigation::Next);
            }
            palette.confirm()
        })
        .expect("navigate and confirm")
        .expect("palette selection event");
    let CommandPaletteEvent::Select(chosen_action) = selected_event else {
        panic!("expected Select event");
    };
    app.select_command_palette_action(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        &chosen_action,
    )
    .expect("execute palette action");
    document.flush(viewport, &mut shaper).expect("layout");

    assert!(
        !app.is_command_palette_active(WindowId::PRIMARY, document.context())
            .expect("palette closed after execution")
    );
    assert!(
        crate::store::effective_mode(
            app.window_session(WindowId::PRIMARY)
                .expect("session")
                .store
        )
        .is_builtin(LiliaMode::Code)
    );
    assert_eq!(
        document.context().world().focused(doc_id),
        Some(composer_id),
        "focus must restore to composer after palette execution"
    );

    // Ctrl+Shift+P opens CommandPalette and Escape closes it + restores focus
    assert!(
        app.handle_key_shortcut(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            &make_key("P", true, true),
            false,
        )
        .expect("ctrl+shift+p opens palette")
    );
    document.flush(viewport, &mut shaper).expect("layout");
    assert!(
        app.is_command_palette_active(WindowId::PRIMARY, document.context())
            .expect("palette opened")
    );
    assert!(
        app.handle_key_shortcut(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            &make_key("Escape", false, false),
            false,
        )
        .expect("escape closes palette")
    );
    document.flush(viewport, &mut shaper).expect("layout");
    assert!(
        !app.is_command_palette_active(WindowId::PRIMARY, document.context())
            .expect("palette dismissed by Escape")
    );
    assert_eq!(
        document.context().world().focused(doc_id),
        Some(composer_id)
    );

    // Coordination with ConfirmDialog on the shared OverlayHost:
    // 1) ConfirmDialog open blocks Ctrl+K without clobbering confirm_open
    let project_id = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .shell()
        .active_project_id()
        .get_untracked();
    app.request_confirm(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::view::PendingConfirmAction::DeleteProject(project_id.clone()),
    )
    .expect("open confirm dialog");
    document.flush(viewport, &mut shaper).expect("layout");
    assert_eq!(
        document
            .context()
            .world()
            .overlay_host(overlay_id)
            .and_then(|s| s.active),
        Some(confirm_entity.stable_id())
    );
    assert!(
        !app.handle_key_shortcut(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            &make_key("k", true, false),
            false,
        )
        .expect("ctrl+k blocked while ConfirmDialog is open")
    );
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.shell().confirm_open().get_untracked());
        assert!(!session.store.shell().command_palette_open().get_untracked());
    }
    assert_eq!(
        document
            .context()
            .world()
            .overlay_host(overlay_id)
            .and_then(|s| s.active),
        Some(confirm_entity.stable_id())
    );

    // 2) Cancel ConfirmDialog, open CommandPalette, then RequestConfirm cleanly replaces it
    app.cancel_pending_action(WindowId::PRIMARY, document.context_mut())
        .expect("cancel confirm");
    document.flush(viewport, &mut shaper).expect("layout");
    assert!(
        app.handle_key_shortcut(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            &make_key("k", true, false),
            false,
        )
        .expect("ctrl+k opens palette after confirm dismissed")
    );
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .command_palette_open()
            .get_untracked()
    );
    app.request_confirm(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::view::PendingConfirmAction::DeleteProject(project_id),
    )
    .expect("request confirm while palette open");
    document.flush(viewport, &mut shaper).expect("layout");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.shell().confirm_open().get_untracked());
        assert!(!session.store.shell().command_palette_open().get_untracked());
    }
    assert_eq!(
        document
            .context()
            .world()
            .overlay_host(overlay_id)
            .and_then(|s| s.active),
        Some(confirm_entity.stable_id())
    );
}

#[test]
fn stage3_browser_cleanup_and_localized_copy() {
    use lilia_harness::{BrowserHostRequest, BrowserHostRequestKind, BrowserScope, ProjectId};
    use nana_ui::runtime::{EmptyState, TextInput};

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let project = runtime
        .create_project("Unbound", None)
        .expect("create unbound project");
    let project_row = crate::store::ProjectRow::from_project(&project);
    assert_eq!(project_row.workspace_path, "未绑定工作区");

    let scope = BrowserScope {
        project_id: ProjectId::new("proj-unbound").expect("pid"),
        conversation_id: ConversationId::new("task-1").expect("tid"),
        tab_id: String::from("tab-1"),
    };
    let download_row = crate::store::BrowserHostRequestRow::from_request(&BrowserHostRequest {
        id: 1,
        scope: scope.clone(),
        kind: BrowserHostRequestKind::Download {
            suggested_filename: String::from("report.pdf"),
        },
        lifecycle: 1,
        page_version: 1,
    });
    assert_eq!(download_row.kind_label, "下载");
    assert_eq!(download_row.detail, "文件: report.pdf");

    let upload_row = crate::store::BrowserHostRequestRow::from_request(&BrowserHostRequest {
        id: 2,
        scope: scope.clone(),
        kind: BrowserHostRequestKind::Upload { multiple: true },
        lifecycle: 1,
        page_version: 1,
    });
    assert_eq!(upload_row.kind_label, "上传");
    assert_eq!(upload_row.detail, "请求选择多个文件");

    let window_row = crate::store::BrowserHostRequestRow::from_request(&BrowserHostRequest {
        id: 3,
        scope,
        kind: BrowserHostRequestKind::NewWindow {
            url: String::from("https://example.org/docs?token=secret"),
        },
        lifecycle: 1,
        page_version: 1,
    });
    assert_eq!(window_row.kind_label, "新窗口");
    assert!(window_row.detail.starts_with("目标地址: "));

    // Browser view mounts cleanly with pending host request (no dead EmptyState for requests)
    let doc_id = DocumentId::new(1902).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    let mut initial = populated_sample_store();
    initial.shell.active_tab = crate::store::WorkbenchTab::Browser;
    initial.shell.inspector_visible = true;
    initial.shell.active_right_panel = crate::store::WorkbenchTab::Browser;
    initial.tools.browser.browser_available = true;
    initial.tools.browser.active_browser_tab_key = String::from("proj-demo:task-demo:tab-1");
    initial.tools.browser.browser_tabs = vec![crate::store::BrowserTabRow {
        key: String::from("proj-demo:task-demo:tab-1"),
        project_id: String::from("proj-demo"),
        conversation_id: String::from("task-demo"),
        tab_id: String::from("tab-1"),
        control_label: String::from("Agent"),
        is_human_control: false,
        title: String::from("示例页面"),
        safe_url: String::from("https://example.org"),
        lifecycle: 1,
        page_version: 1,
        target_count: 1,
        targets: Vec::new(),
        screenshot_artifact: String::new(),
    }];
    initial.tools.browser.browser_host_requests = vec![download_row];

    let (mounted, store) =
        mount_workbench_view(document.context_mut(), doc_id, initial).expect("mount");
    for _ in 0..3 {
        document.context_mut().flush_reactive().expect("flush");
        document.flush(viewport, &mut shaper).expect("layout");
    }
    document
        .context_mut()
        .flush_reactive()
        .expect("flush virtual");

    let empty_titles: Vec<String> =
        find_entities::<EmptyState>(document.context(), mounted.roots())
            .into_iter()
            .filter_map(|(_, e)| document.context().read(e, |s| s.title.to_string()).ok())
            .collect();
    assert!(
        !empty_titles.iter().any(|t| t == "暂无待处理网页请求"),
        "non-empty host requests must not mount dead EmptyState: {empty_titles:?}"
    );
    let input_labels: Vec<String> = find_entities::<TextInput>(document.context(), mounted.roots())
        .into_iter()
        .filter_map(|(_, e)| {
            document
                .context()
                .read(e, |ti| ti.label.as_deref().unwrap_or_default().to_owned())
                .ok()
        })
        .collect();
    assert!(!input_labels.iter().any(|l| l == "点击目标"));
    assert!(!input_labels.iter().any(|l| l == "输入目标"));
    assert!(!input_labels.iter().any(|l| l.contains("选择器")));

    // Settings -> Hooks displays readable Chinese event labels while preserving stored enum key
    store
        .shell()
        .active_tab()
        .set(crate::store::WorkbenchTab::Settings);
    store
        .settings()
        .advanced_subtab()
        .set(String::from("hooks"));
    store
        .settings()
        .active_settings_section()
        .set(crate::store::SettingsSection::Advanced);
    store
        .settings()
        .active_editor()
        .set(crate::store::SettingsEditor::Hook);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");
    let hook_option_labels: Vec<String> =
        find_entities::<nana_ui::runtime::Select>(document.context(), mounted.roots())
            .into_iter()
            .flat_map(|(_, e)| {
                document
                    .context()
                    .read(e, |sel| {
                        sel.options
                            .iter()
                            .map(|opt| opt.label.to_string())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            })
            .collect();
    assert!(hook_option_labels.iter().any(|l| l == "工具调用前"));
    assert!(hook_option_labels.iter().any(|l| l == "会话开始时"));
    assert_eq!(
        store.settings().draft_hook_event().get_untracked(),
        "PreToolUse"
    );
}

#[test]
fn stage_a_textarea_completions_and_accepted_event() {
    use nana_ui::runtime::{
        AccessibilityAction, AccessibilityActionRequest, Entity, TextArea, TextSelection,
    };

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1501).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session.store.tools().files().workspace_files().set(vec![
            crate::store::WorkspaceFileEntryRow {
                path: String::from("src/lib.rs"),
                name: String::from("lib.rs"),
                parent_path: String::from("src"),
                is_dir: false,
                depth: 1,
            },
            crate::store::WorkspaceFileEntryRow {
                path: String::from("README.md"),
                name: String::from("README.md"),
                parent_path: String::new(),
                is_dir: false,
                depth: 0,
            },
        ]);
    }
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    let composer_node = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .targets
        .mounted_node_id(
            document.context().world(),
            crate::target_ids::COMPOSER_INPUT,
        )
        .expect("composer input mounted");
    let composer_entity = Entity::<TextArea>::from_stable_id(composer_node);

    // 1) `@lib` mention completion populates TextArea::completions and inserts `@src/lib.rs `
    assert!(
        document
            .context_mut()
            .apply_accessibility_action(
                doc_id,
                AccessibilityActionRequest {
                    target: composer_node,
                    action: AccessibilityAction::Focus,
                },
            )
            .expect("focus composer")
    );
    assert!(
        document
            .context_mut()
            .apply_accessibility_action(
                doc_id,
                AccessibilityActionRequest {
                    target: composer_node,
                    action: AccessibilityAction::SetValue(String::from("@lib")),
                },
            )
            .expect("set @lib")
    );
    let _ = document
        .context_mut()
        .apply_accessibility_action(
            doc_id,
            AccessibilityActionRequest {
                target: composer_node,
                action: AccessibilityAction::SetSelection(TextSelection::caret("@lib".len())),
            },
        )
        .expect("caret to end of @lib");
    document.context_mut().flush_reactive().expect("flush");
    let mention_labels: Vec<String> = document
        .context()
        .read(composer_entity, |ta| {
            ta.completions.iter().map(|c| c.label.clone()).collect()
        })
        .expect("read mention completions");
    assert!(mention_labels.iter().any(|l| l == "lib.rs"));
    assert!(
        nana_ui::runtime::CodeEditor::accept_completion(document.context_mut(), doc_id, Some(0))
            .expect("accept @lib")
    );
    document.context_mut().flush_reactive().expect("flush");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked(),
        "@src/lib.rs "
    );

    // 2) `/pl` slash completion emits TextCompletionAccepted -> ExecuteSlashCommand("/plan")
    assert!(
        document
            .context_mut()
            .apply_accessibility_action(
                doc_id,
                AccessibilityActionRequest {
                    target: composer_node,
                    action: AccessibilityAction::SetValue(String::from("/pl")),
                },
            )
            .expect("set /pl")
    );
    let _ = document
        .context_mut()
        .apply_accessibility_action(
            doc_id,
            AccessibilityActionRequest {
                target: composer_node,
                action: AccessibilityAction::SetSelection(TextSelection::caret("/pl".len())),
            },
        )
        .expect("caret to end of /pl");
    document.context_mut().flush_reactive().expect("flush");
    let slash_labels: Vec<String> = document
        .context()
        .read(composer_entity, |ta| {
            ta.completions.iter().map(|c| c.label.clone()).collect()
        })
        .expect("read slash completions");
    assert!(slash_labels.iter().any(|l| l == "/plan"));
    assert!(
        nana_ui::runtime::CodeEditor::accept_completion(document.context_mut(), doc_id, Some(0))
            .expect("accept /plan")
    );
    let queued = document.context_mut().take_program_messages();
    let mut saw_plan = false;
    for boxed in queued {
        if let Ok(msg) = boxed.downcast::<crate::view::DesktopMessage>()
            && let crate::view::DesktopMessage::Conversation(
                crate::messages::ConversationMsg::ExecuteSlashCommand(cmd),
            ) = *msg
        {
            assert_eq!(cmd, "/plan");
            app.execute_slash_command(WindowId::PRIMARY, document.context_mut(), None, &cmd)
                .expect("execute /plan");
            saw_plan = true;
        }
    }
    assert!(
        saw_plan,
        "TextCompletionAccepted must emit ExecuteSlashCommand"
    );
    let session = app.window_session(WindowId::PRIMARY).expect("session");
    assert!(
        session
            .store
            .conversation()
            .composer()
            .plan_mode_enabled()
            .get_untracked()
    );
    assert!(
        session
            .store
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked()
            .is_empty()
    );
}

#[test]
fn stage_a_diff_view_hunk_only_unified_and_split() {
    use nana_ui::runtime::{DiffLayout, DiffReviewActions, DiffView, Entity};

    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp git workspace");
    let run_git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(workspace.path())
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init"]);
    run_git(&["config", "user.email", "test@example.com"]);
    run_git(&["config", "user.name", "Test User"]);
    std::fs::create_dir_all(workspace.path().join("src")).expect("create src");
    std::fs::write(workspace.path().join("src/lib.rs"), "let base = 1;\n").expect("write base");
    run_git(&["add", "src/lib.rs"]);
    run_git(&["commit", "-m", "init"]);
    std::fs::write(workspace.path().join("src/lib.rs"), "let staged = 2;\n").expect("write staged");
    run_git(&["add", "src/lib.rs"]);
    std::fs::write(workspace.path().join("src/lib.rs"), "let unstaged = 3;\n")
        .expect("write unstaged");

    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1502).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.open_project_folder(
        WindowId::PRIMARY,
        document.context_mut(),
        &workspace.path().to_string_lossy(),
    )
    .expect("open project");
    app.open_activity_detail(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Diff,
        Some(String::from("src/lib.rs")),
    )
    .expect("open diff detail");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    let diff_node = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .targets
        .mounted_node_id(document.context().world(), crate::target_ids::DIFF_VIEW)
        .expect("DIFF_VIEW must be mounted");
    let (actions, allow_accept, accept_label, reject_label, layout) = document
        .context()
        .read(Entity::<DiffView>::from_stable_id(diff_node), |dv| {
            (
                dv.review_actions,
                dv.allow_accept,
                dv.accept_label.as_deref().unwrap_or_default().to_string(),
                dv.reject_label.as_deref().unwrap_or_default().to_string(),
                dv.layout,
            )
        })
        .expect("read unstaged unified DiffView");
    assert_eq!(actions, DiffReviewActions::HunkOnly);
    assert!(allow_accept);
    assert_eq!(accept_label, "暂存块");
    assert_eq!(reject_label, "还原块");
    assert_eq!(layout, DiffLayout::Unified);

    // Toggle to Split layout
    app.toggle_diff_layout(WindowId::PRIMARY, document.context_mut())
        .expect("toggle split layout");
    document.flush(viewport, &mut shaper).expect("layout");
    let diff_node_split = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .targets
        .mounted_node_id(document.context().world(), crate::target_ids::DIFF_VIEW)
        .expect("DIFF_VIEW mounted in split");
    let split_layout = document
        .context()
        .read(Entity::<DiffView>::from_stable_id(diff_node_split), |dv| {
            dv.layout
        })
        .expect("read split DiffView");
    assert_eq!(split_layout, DiffLayout::Split);

    // Switch to Staged diff view -> HunkOnly with allow_accept(false) and "取消暂存块"
    app.set_diff_view_staged(WindowId::PRIMARY, document.context_mut(), true)
        .expect("switch to staged diff");
    document.flush(viewport, &mut shaper).expect("layout");
    let diff_node_staged = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .targets
        .mounted_node_id(document.context().world(), crate::target_ids::DIFF_VIEW)
        .expect("DIFF_VIEW mounted in staged");
    let (staged_actions, staged_allow_accept, staged_reject, staged_layout) = document
        .context()
        .read(Entity::<DiffView>::from_stable_id(diff_node_staged), |dv| {
            (
                dv.review_actions,
                dv.allow_accept,
                dv.reject_label.as_deref().unwrap_or_default().to_string(),
                dv.layout,
            )
        })
        .expect("read staged DiffView");
    assert_eq!(staged_actions, DiffReviewActions::HunkOnly);
    assert!(!staged_allow_accept);
    assert_eq!(staged_reject, "取消暂存块");
    assert_eq!(staged_layout, DiffLayout::Split);
}

#[test]
fn stage_a_settings_page_and_appearance_section_persistence() {
    use nana_ui::runtime::{AppearanceSection, Entity, SettingsPage, SettingsSidebar};
    use nana_ui::settings::AppearanceEvent;

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1503).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.select_tab(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Settings,
    )
    .expect("open settings");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let world = document.context().world();
        assert!(
            !find_entities::<SettingsPage>(document.context(), session.mounted.roots()).is_empty()
        );
        assert!(
            !find_entities::<SettingsSidebar>(document.context(), session.mounted.roots())
                .is_empty()
        );
        assert!(
            !find_entities::<AppearanceSection>(document.context(), session.mounted.roots())
                .is_empty()
        );
        for target in [
            crate::target_ids::SETTINGS_BACK,
            crate::target_ids::SETTINGS_APPEARANCE_SECTION,
            crate::target_ids::SETTINGS_APPEARANCE_THEME,
            crate::target_ids::SETTINGS_LAYOUT_SIDEBAR,
            crate::target_ids::SETTINGS_LAYOUT_INSPECTOR,
        ] {
            assert!(
                session.targets.mounted_node_id(world, target).is_some(),
                "expected `{target}` mounted in Settings Appearance view"
            );
        }
        let sec_id = session
            .targets
            .mounted_node_id(world, crate::target_ids::SETTINGS_APPEARANCE_SECTION)
            .expect("appearance section id");
        let sec_box = world
            .layout_box(sec_id)
            .expect("appearance section layout box");
        assert!(
            sec_box.x > 350.0,
            "expected centered settings content column (x > 350), got {sec_box:?}"
        );
        assert!(
            document
                .context()
                .read(Entity::<AppearanceSection>::from_stable_id(sec_id), |s| {
                    s.appearance.workspace_corners_enabled()
                })
                .expect("read appearance section")
        );
    }

    // Persist AppearanceEvent & WorkspaceLayoutPrefs across restart
    app.apply_appearance_event_action(
        WindowId::PRIMARY,
        document.context_mut(),
        AppearanceEvent::WorkspaceCorners(false),
    )
    .expect("disable workspace corners");
    document
        .context_mut()
        .flush_reactive()
        .expect("flush after appearance event");
    document
        .flush(viewport, &mut shaper)
        .expect("relayout after appearance event");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let world = document.context().world();
        let sec_id = session
            .targets
            .mounted_node_id(world, crate::target_ids::SETTINGS_APPEARANCE_SECTION)
            .expect("appearance section id after update");
        let sec_box = world
            .layout_box(sec_id)
            .expect("appearance section layout box after update");
        assert!(
            sec_box.x > 350.0,
            "expected centered settings content column to stay centered after update, got {sec_box:?}"
        );
    }
    app.toggle_sidebar(WindowId::PRIMARY, document.context_mut())
        .expect("hide sidebar");
    assert!(home.path().join("appearance-settings.json").exists());
    assert!(home.path().join("workspace-layout.json").exists());

    drop(app);
    let reopened = reopen_runtime(home.path(), LiliaMode::Standard);
    let mut app2 = LiliaDesktopApp::from_harness(reopened).expect("create second app");
    let doc_id2 = DocumentId::new(1504).expect("valid doc id 2");
    let mut document2 = super::open_document(doc_id2);
    app2.mount_window(WindowId::PRIMARY, document2.context_mut(), doc_id2)
        .expect("mount second window");
    let session2 = app2.window_session(WindowId::PRIMARY).expect("session2");
    assert!(
        !session2
            .store
            .shell()
            .appearance_settings()
            .get_untracked()
            .workspace_corners_enabled()
    );
    assert!(!session2.store.shell().sidebar_visible().get_untracked());
}

#[test]
fn stage_a_files_find_replace_bar_search_and_replace() {
    use nana_ui::runtime::{Entity, FindReplaceBar, FindReplaceEvent, TextArea};

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1505).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.select_tab(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Files,
    )
    .expect("open files pane");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .shell()
            .active_project_id()
            .set(String::from("proj-demo"));
        let lib_row = crate::store::WorkspaceFileEntryRow {
            path: String::from("src/lib.rs"),
            name: String::from("lib.rs"),
            parent_path: String::from("src"),
            is_dir: false,
            depth: 1,
        };
        let mut tree = crate::store::WorkspaceTreeSnapshot {
            project_id: String::from("proj-demo"),
            ..Default::default()
        };
        tree.dir_children.insert(
            String::new(),
            std::sync::Arc::from(vec![crate::store::WorkspaceFileEntryRow {
                path: String::from("src"),
                name: String::from("src"),
                parent_path: String::new(),
                is_dir: true,
                depth: 0,
            }]),
        );
        tree.dir_children.insert(
            String::from("src"),
            std::sync::Arc::from(vec![lib_row.clone()]),
        );
        session
            .store
            .tools()
            .files()
            .workspace_tree()
            .set(std::sync::Arc::new(tree));
        session
            .store
            .tools()
            .files()
            .workspace_files()
            .set(vec![lib_row]);
        session
            .store
            .tools()
            .files()
            .selected_file_path()
            .set(String::from("src/lib.rs"));
        session
            .store
            .tools()
            .files()
            .selected_file_content()
            .set(String::from(
                "fn alpha() {}\nfn beta() {}\nfn alpha_two() {}\n",
            ));
        session
            .store
            .tools()
            .files()
            .selected_file_readonly()
            .set(false);
        session
            .store
            .tools()
            .files()
            .selected_file_truncated()
            .set(false);
    }
    document.context_mut().flush_reactive().expect("flush");
    app.sync_runtime_dock(WindowId::PRIMARY, document.context_mut())
        .expect("sync runtime dock");
    document.flush(viewport, &mut shaper).expect("layout");

    let (find_bar_id, editor_id) = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let world = document.context().world();
        (
            session
                .targets
                .mounted_node_id(world, crate::target_ids::FILES_FIND_REPLACE)
                .expect("FILES_FIND_REPLACE mounted"),
            session
                .targets
                .mounted_node_id(world, crate::target_ids::FILES_EDITOR)
                .expect("FILES_EDITOR mounted"),
        )
    };
    let find_bar = Entity::<FindReplaceBar>::from_stable_id(find_bar_id);
    let editor = Entity::<TextArea>::from_stable_id(editor_id);

    document
        .context_mut()
        .update_component(find_bar, |_, cx| {
            cx.emit(FindReplaceEvent::Expanded(true));
            cx.emit(FindReplaceEvent::QueryChanged(String::from("alpha")));
            cx.emit(FindReplaceEvent::ReplacementChanged(String::from("gamma")));
        })
        .expect("emit find query");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    let (feedback, highlight_count) = (
        document
            .context()
            .read(find_bar, |bar| bar.feedback.to_string())
            .expect("read find feedback"),
        document
            .context()
            .read(editor, |ta| ta.match_spans.len())
            .expect("read editor highlights"),
    );
    assert_eq!(feedback, "第 1 / 2 处");
    assert_eq!(highlight_count, 2);

    document
        .context_mut()
        .update_component(find_bar, |_, cx| {
            cx.emit(FindReplaceEvent::ReplaceAll);
        })
        .expect("emit replace all");
    for boxed in document.context_mut().take_program_messages() {
        if let Ok(msg) = boxed.downcast::<crate::view::DesktopMessage>() {
            let _ = app
                .process_desktop_message(WindowId::PRIMARY, document.context_mut(), None, *msg)
                .expect("process mark dirty");
        }
    }
    document.context_mut().flush_reactive().expect("flush");
    let session = app.window_session(WindowId::PRIMARY).expect("session");
    assert_eq!(
        session
            .store
            .tools()
            .files()
            .selected_file_content()
            .get_untracked(),
        "fn gamma() {}\nfn beta() {}\nfn gamma_two() {}\n"
    );
    assert!(
        session
            .store
            .tools()
            .files()
            .selected_file_dirty()
            .get_untracked()
    );
}

#[test]
fn stage_a_agent_debug_mounted_targets_and_ui_input_generalization() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1506).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    // 1) Closed menus must NOT fabricate visible menu items in ui-snapshot; opening menu reveals them.
    let snap_closed = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({ "command": "ui-snapshot" }),
    );
    let ids_closed: Vec<&str> = snap_closed["snapshot"]["targets"]
        .as_array()
        .expect("targets")
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect();
    assert!(!ids_closed.contains(&crate::target_ids::MODE_CODE));
    assert!(!ids_closed.contains(&crate::target_ids::COMPOSER_ATTACH_FILES));
    assert!(ids_closed.contains(&crate::target_ids::TAB_FILES));

    let open_mode = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::COMPOSER_MODE_MENU,
        }),
    );
    assert_eq!(open_mode["ok"], true);
    document.flush(viewport, &mut shaper).expect("layout");

    let click_code = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::MODE_CODE,
        }),
    );
    assert_eq!(click_code["ok"], true);
    assert_eq!(click_code["observation"]["activeMode"], "code");
    document.flush(viewport, &mut shaper).expect("layout");

    // 2) ui-input works on non-composer bound inputs (after expanding SIDEBAR_SEARCH) and rejects non-inputs.
    let toggle_search = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::SIDEBAR_SEARCH_TOGGLE,
        }),
    );
    assert_eq!(toggle_search["ok"], true);
    document.flush(viewport, &mut shaper).expect("layout");
    let search_res = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-input",
            "targetId": crate::target_ids::SIDEBAR_SEARCH,
            "text": "my-project",
        }),
    );
    assert_eq!(search_res["ok"], true);
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .sidebar_search()
            .get_untracked(),
        "my-project"
    );
    let bad_input = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-input",
            "targetId": crate::target_ids::NEW_CONVERSATION,
            "text": "invalid",
        }),
    );
    assert_eq!(bad_input["ok"], false);
    assert!(
        bad_input["error"]
            .as_str()
            .is_some_and(|e| e.contains("does not accept text input"))
    );

    // 3) COMPOSER_STOP mounts and dispatches StopGeneration via ui-click when active conversation is generating.
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .shell()
            .active_conversation_id()
            .set(String::from("task-1"));
        session
            .store
            .conversation()
            .live()
            .generating_conversation_ids()
            .set(vec![String::from("task-1")]);
    }
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");
    let stop_res = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::COMPOSER_STOP,
        }),
    );
    assert_eq!(stop_res["ok"], true);
}

#[test]
fn b3_terminal_grid_snapshot_delta_and_wakeup_preserve_modes_and_sgr() {
    use lilia_contracts::{
        TerminalCellColor, TerminalGridCursor, TerminalGridDelta, TerminalGridPosition,
        TerminalGridRowDelta, TerminalGridSnapshot,
    };

    let mut snap = TerminalGridSnapshot::blank(20, 4);
    snap.application_cursor = true;
    snap.bracketed_paste = true;
    let delta = TerminalGridDelta {
        columns: 20,
        rows: 4,
        revision: 1,
        full_reset: false,
        changed_rows: vec![TerminalGridRowDelta {
            row: 1,
            cells: (0..20)
                .map(|c| lilia_contracts::TerminalGridCell {
                    text: if c == 0 {
                        String::from("A")
                    } else {
                        String::from(" ")
                    },
                    width: 1,
                    foreground: if c == 0 {
                        TerminalCellColor::Rgb([10, 200, 30])
                    } else {
                        TerminalCellColor::Default
                    },
                    ..Default::default()
                })
                .collect(),
        }],
        cursor: Some(TerminalGridCursor {
            position: TerminalGridPosition { row: 1, column: 1 },
            shape: lilia_contracts::TerminalCursorShape::Bar,
            visible: true,
        }),
        application_cursor: true,
        bracketed_paste: true,
        alternate_screen: true,
    };
    crate::store::apply_grid_delta_to_snapshot(&mut snap, delta);
    assert_eq!(snap.revision, 1);
    assert!(snap.alternate_screen);
    assert_eq!(
        crate::store::terminal_snapshot_plain_text(&snap).trim(),
        "A"
    );

    let ui_screen = crate::panels::terminal_view::grid_snapshot_to_terminal_screen(
        &snap,
        ThemeAppearance::Dark,
    );
    assert!(ui_screen.application_cursor);
    assert!(ui_screen.bracketed_paste);
    assert_eq!(ui_screen.cells[20].text.as_ref(), "A");
    assert_eq!(
        ui_screen.cells[20].foreground,
        Some([10.0 / 255.0, 200.0 / 255.0, 30.0 / 255.0, 1.0])
    );
}

#[test]
fn b3_browser_host_texture_lru_and_image_viewer_preview_open_close() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(1901).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    let snap_path = home.path().join("preview.png");
    let png_bytes = super::write_sample_png(&snap_path, 4, 4, &[128u8; 64]);

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .tools()
            .browser()
            .browser_tabs()
            .set(vec![crate::store::BrowserTabRow {
                key: String::from("tab-1"),
                project_id: String::from("p1"),
                conversation_id: String::from("t1"),
                tab_id: String::from("tab-1"),
                safe_url: String::from("https://example.test"),
                title: String::from("Preview"),
                control_label: String::from("Agent"),
                is_human_control: false,
                lifecycle: 1,
                page_version: 1,
                target_count: 0,
                targets: Vec::new(),
                screenshot_artifact: snap_path.to_string_lossy().into_owned(),
            }]);
        session
            .store
            .tools()
            .browser()
            .active_browser_tab_key()
            .set(String::from("tab-1"));
    }

    // Deliver decoded RGBA8 bytes through TerminalBrowserMsg and verify ImageViewer zoom open/close.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        crate::messages::TerminalBrowserMsg::BrowserSnapshotDecoded {
            tab_key: String::from("tab-1"),
            artifact_path: snap_path.to_string_lossy().into_owned(),
            page_version: 1,
            modified_nanos: 1,
            len: png_bytes.len() as u64,
            slot: String::from("lilia.browser.preview.tab-1"),
            width: 4,
            height: 4,
            rgba: vec![128u8; 64],
        }
        .into(),
    )
    .expect("apply decoded browser snapshot");

    let session = app.window_session(WindowId::PRIMARY).expect("session");
    assert_eq!(
        session
            .store
            .tools()
            .browser()
            .browser_viewport_slot()
            .get_untracked(),
        "lilia.browser.preview.tab-1"
    );
    assert_eq!(
        session
            .store
            .tools()
            .browser()
            .browser_viewport_size()
            .get_untracked(),
        Some([4, 4])
    );

    app.open_browser_image_preview(WindowId::PRIMARY, document.context_mut())
        .expect("open browser image preview");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tools()
            .browser()
            .browser_image_preview_open()
            .get_untracked()
    );

    app.close_browser_image_preview(WindowId::PRIMARY, document.context_mut())
        .expect("close browser image preview");
    assert!(
        !app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tools()
            .browser()
            .browser_image_preview_open()
            .get_untracked()
    );
}

#[test]
fn b3_contracts_timeline_attachments_agent_debug_and_automation_wakeup() {
    use lilia_contracts::{
        AGENT_DEBUG_PROTOCOL_V2, AgentDebugRequest, AgentSessionRef, ChatAttachmentKind,
        ConversationId, ProjectionEventId, TimelineProjectionEvent,
    };

    // 1) Timeline projection + ChatAttachment roundtrip
    let events = vec![
        TimelineProjectionEvent {
            id: ProjectionEventId::from_session_sequence("sess-1", 1),
            conversation_id: ConversationId::new("task-1").expect("task"),
            agent_session: AgentSessionRef::new("sess-1").expect("session"),
            sequence: 1,
            turn_id: Some(String::from("turn-1")),
            kind: String::from("user_message"),
            status: String::from("settled"),
            title: String::from("我"),
            summary: None,
            payload: serde_json::json!({ "role": "user", "markdown": "hello" }),
            projected: true,
        },
        TimelineProjectionEvent {
            id: ProjectionEventId::from_session_sequence("sess-1", 2),
            conversation_id: ConversationId::new("task-1").expect("task"),
            agent_session: AgentSessionRef::new("sess-1").expect("session"),
            sequence: 2,
            turn_id: Some(String::from("turn-1")),
            kind: String::from("assistant_message"),
            status: String::from("settled"),
            title: String::from("Lilia"),
            summary: None,
            payload: serde_json::json!({ "role": "reply", "markdown": "world" }),
            projected: true,
        },
    ];
    let entries = crate::timeline::timeline_entries_from_projection_events(
        &events,
        &std::collections::HashSet::new(),
    );
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].role, crate::timeline::TimelineRole::User);
    assert_eq!(entries[1].role, crate::timeline::TimelineRole::Reply);

    let temp = tempfile::tempdir().expect("temp dir");
    let png_path = temp.path().join("clip.png");
    super::write_sample_png(&png_path, 2, 2, &[200u8; 16]);
    let added = crate::composer::add_files(temp.path(), None, &[png_path]);
    let row = &added.attachments[0];
    let chat_att = row.to_chat_attachment();
    assert_eq!(chat_att.kind, ChatAttachmentKind::File);
    assert_eq!(chat_att.mime.as_deref(), Some("image/png"));

    // 2) AgentDebug typed lilia-contracts roundtrip
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(1902).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    let resp = crate::agent_debug::handle_typed_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &AgentDebugRequest::Observe,
    );
    assert!(resp.ok);
    assert_eq!(resp.protocol.as_deref(), Some(AGENT_DEBUG_PROTOCOL_V2));
    assert!(resp.observation.is_some());

    // 3) The next wakeup is when an enabled automation is due.
    let harness = app.harness_arc();
    let save = |name: &str, enabled| {
        let input = lilia_harness::SaveAutomationInput {
            name: name.into(),
            prompt: "check".into(),
            cron_expr: Some("0 0 1 1 *".into()),
            enabled,
            ..Default::default()
        };
        let harness = harness.read().expect("harness");
        harness.save_automation(input).expect("automation");
    };
    save("disabled", false);
    app.refresh_automation_scheduler();
    assert_eq!(app.automation_tick_deadline(), None);
    save("enabled", true);
    app.refresh_automation_scheduler();
    let due = app.automation_tick_deadline();
    assert!(due.is_some_and(|due| due > std::time::Instant::now()));
}

#[test]
fn ctrl_v_plain_text_does_not_intercept_or_show_empty_clipboard_toast() {
    use nana_ui_platform::{InputModifiers, KeyInput, KeyState, LogicalKey, PhysicalKey};
    use std::borrow::Cow;

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1901).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    // Put plain text in clipboard — Ctrl+V MUST return Ok(false) silently without toast.
    crate::clipboard::write_text("hello plain text paste").expect("write plain text");
    let ctrl_v = KeyInput {
        physical: PhysicalKey(Cow::Borrowed("KeyV")),
        logical: LogicalKey(Cow::Borrowed("v")),
        modifiers: InputModifiers {
            control: true,
            ..InputModifiers::default()
        },
        state: KeyState::Pressed,
        repeat: false,
    };
    let intercepted = app
        .handle_key_shortcut(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            &ctrl_v,
            false,
        )
        .expect("handle ctrl+v");
    assert!(!intercepted, "plain-text Ctrl+V must not be intercepted");
    let session = app.window_session(WindowId::PRIMARY).expect("session");
    assert!(
        !session.store.shell().toast_visible().get_untracked(),
        "plain-text Ctrl+V must not show empty-clipboard toast"
    );
    assert!(
        session
            .store
            .conversation()
            .composer()
            .composer_attachments()
            .is_empty()
    );
}

#[test]
fn per_conversation_draft_isolation_and_cancel_edit_restore_draft() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let project = runtime.create_project("DraftProj", None).expect("project");
    let conversation_a = runtime
        .create_conversation(Some(&project.id), "Task A")
        .expect("task a");
    let conversation_b = runtime
        .create_conversation(Some(&project.id), "Task B")
        .expect("task b");
    let _ = runtime
        .ensure_conversation_session(&conversation_a.id)
        .expect("sess a");
    let _ = runtime
        .ensure_conversation_session(&conversation_b.id)
        .expect("sess b");

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(1902).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    app.select_conversation(
        WindowId::PRIMARY,
        document.context_mut(),
        conversation_a.id.as_str(),
    )
    .expect("select A");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .conversation()
            .composer()
            .draft_prompt()
            .set(String::from("Draft for Task A"));
        session
            .store
            .conversation()
            .composer()
            .composer_attachments()
            .set(vec![crate::store::ComposerAttachmentRow {
                id: String::from("att-a"),
                filename: String::from("notes.txt"),
                mime_type: String::from("text/plain"),
                stored_path: String::from("notes.txt"),
                size_bytes: 128,
                is_image: false,
                width: None,
                height: None,
            }]);
    }

    // Switching to Conversation B clears draft/attachments for B (no leakage from A).
    app.select_conversation(
        WindowId::PRIMARY,
        document.context_mut(),
        conversation_b.id.as_str(),
    )
    .expect("select B");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session
                .store
                .conversation()
                .composer()
                .draft_prompt()
                .get_untracked(),
            ""
        );
        assert!(
            session
                .store
                .conversation()
                .composer()
                .composer_attachments()
                .is_empty()
        );
        session
            .store
            .conversation()
            .composer()
            .draft_prompt()
            .set(String::from("Draft for Task B"));
    }

    // Switching back to Conversation A restores Conversation A's draft and attachment.
    app.select_conversation(
        WindowId::PRIMARY,
        document.context_mut(),
        conversation_a.id.as_str(),
    )
    .expect("select A again");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session
                .store
                .conversation()
                .composer()
                .draft_prompt()
                .get_untracked(),
            "Draft for Task A"
        );
        assert_eq!(
            session
                .store
                .conversation()
                .composer()
                .composer_attachments()
                .len(),
            1
        );

        // Start editing a user turn, then cancel — pre-edit draft & attachment must restore!
        let mut user_row = crate::timeline::TimelineEntryRow::user("u-0", "Old user prompt");
        user_row.user_turn_index = Some(0);
        session
            .store
            .conversation()
            .timeline()
            .timeline_entries()
            .set(vec![user_row]);
    }

    app.timeline_start_edit(WindowId::PRIMARY, document.context_mut(), "u-0")
        .expect("start edit");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session
                .store
                .conversation()
                .composer()
                .draft_prompt()
                .get_untracked(),
            "Old user prompt"
        );
        assert_eq!(
            session
                .store
                .conversation()
                .composer()
                .editing_user_turn_index()
                .get_untracked(),
            Some(0)
        );
    }

    app.cancel_edit_user_message(WindowId::PRIMARY, document.context_mut())
        .expect("cancel edit");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session
                .store
                .conversation()
                .composer()
                .editing_user_turn_index()
                .get_untracked(),
            None
        );
        assert_eq!(
            session
                .store
                .conversation()
                .composer()
                .draft_prompt()
                .get_untracked(),
            "Draft for Task A"
        );
        assert_eq!(
            session
                .store
                .conversation()
                .composer()
                .composer_attachments()
                .len(),
            1
        );
    }
}

#[test]
fn escape_and_stop_generation_do_not_cancel_background_conversation() {
    use nana_ui_platform::{InputModifiers, KeyInput, KeyState, LogicalKey, PhysicalKey};
    use std::borrow::Cow;

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let project = runtime
        .create_project("MultiTaskProj", None)
        .expect("project");
    let conversation_a = runtime
        .create_conversation(Some(&project.id), "Running A")
        .expect("a");
    let conversation_b = runtime
        .create_conversation(Some(&project.id), "Viewing B")
        .expect("b");
    let _ = runtime
        .ensure_conversation_session(&conversation_a.id)
        .expect("sess a");
    let _ = runtime
        .ensure_conversation_session(&conversation_b.id)
        .expect("sess b");

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(1903).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    app.select_conversation(
        WindowId::PRIMARY,
        document.context_mut(),
        conversation_b.id.as_str(),
    )
    .expect("select B");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let conversation_a_id = conversation_a.id.as_str().to_owned();
        session
            .store
            .conversation()
            .live()
            .generating_conversation_ids()
            .set(vec![conversation_a_id.clone()]);
        let mut streams = std::collections::BTreeMap::new();
        let mut state = crate::store::LiveConversationStreamState::empty(conversation_a_id.clone());
        state.status_label = String::from("正在生成...");
        streams.insert(conversation_a_id, state);
        session
            .store
            .conversation()
            .live()
            .live_streams()
            .set(streams);
    }

    let esc = KeyInput {
        physical: PhysicalKey(Cow::Borrowed("Escape")),
        logical: LogicalKey(Cow::Borrowed("Escape")),
        modifiers: InputModifiers::default(),
        state: KeyState::Pressed,
        repeat: false,
    };
    let handled = app
        .handle_key_shortcut(WindowId::PRIMARY, document.context_mut(), None, &esc, false)
        .expect("escape");
    assert!(!handled, "Escape on Task B must not stop background Task A");
    app.stop_generation(WindowId::PRIMARY, document.context_mut())
        .expect("stop while viewing B");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session
                .store
                .conversation()
                .live()
                .live_streams()
                .get_untracked()
                .get(conversation_a.id.as_str())
                .map(|s| s.status_label.as_str()),
            Some("正在生成...")
        );
    }

    // Switching to Conversation A allows stopping Conversation A cleanly.
    app.select_conversation(
        WindowId::PRIMARY,
        document.context_mut(),
        conversation_a.id.as_str(),
    )
    .expect("select A");
    app.stop_generation(WindowId::PRIMARY, document.context_mut())
        .expect("stop on A");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session
                .store
                .conversation()
                .live()
                .live_streams()
                .get_untracked()
                .get(conversation_a.id.as_str())
                .map(|s| s.status_label.as_str()),
            Some("正在停止...")
        );
    }
}

#[test]
fn folded_step_group_preserves_child_bodies_and_inspect_actions_when_expanded() {
    use crate::timeline::{StepKind, TimelineRole, timeline_entries_from_projection_events};
    use lilia_contracts::{
        AgentSessionRef, ConversationId, ProjectionEventId, TimelineProjectionEvent,
    };
    use std::collections::HashSet;

    let conversation_id = ConversationId::new("t-fold").expect("task id");
    let session_ref = AgentSessionRef::new("s-fold").expect("sess ref");
    let make_step = |seq: u64, step_kind: &str, title: &str, detail: &str, markdown: &str| {
        TimelineProjectionEvent {
            id: ProjectionEventId::from_session_sequence("s-fold", seq),
            conversation_id: conversation_id.clone(),
            agent_session: session_ref.clone(),
            sequence: seq,
            turn_id: None,
            kind: String::from("tool_call"),
            status: String::from("completed"),
            title: title.to_owned(),
            summary: Some(detail.to_owned()),
            projected: true,
            payload: serde_json::json!({
                "role": "step",
                "stepKind": step_kind,
                "tone": "settled",
                "detail": detail,
                "markdown": markdown,
                "canExpand": true,
                "canCopy": true,
            }),
        }
    };

    let events = vec![
        make_step(1, "thinking", "思考", "分析配置", "完整的推理过程内容"),
        make_step(
            2,
            "run",
            "运行",
            "cargo test",
            "```text\ntest result: ok\n```",
        ),
        make_step(3, "edit", "修改", "src/main.rs", "diff body here"),
    ];

    let collapsed = timeline_entries_from_projection_events(&events, &HashSet::new());
    assert_eq!(collapsed.len(), 2);
    assert_eq!(collapsed[0].role(), TimelineRole::Step(StepKind::Thinking));
    assert_eq!(collapsed[1].role(), TimelineRole::Group);
    assert!(!collapsed[1].expanded);
    assert!(collapsed[1].copy_text().contains("test result: ok"));

    let mut expanded_ids = HashSet::new();
    expanded_ids.insert(collapsed[1].id.clone());
    let expanded = timeline_entries_from_projection_events(&events, &expanded_ids);
    assert_eq!(
        expanded.len(),
        4,
        "standalone thinking + expanded group header + 2 child steps"
    );
    assert_eq!(expanded[0].markdown, "完整的推理过程内容");
    assert_eq!(expanded[1].role(), TimelineRole::Group);
    assert!(expanded[1].expanded);
    assert_eq!(expanded[2].markdown, "```text\ntest result: ok\n```");
    assert_eq!(
        expanded[2].inspect_target_tab(),
        Some(crate::store::WorkbenchTab::Terminal)
    );
    assert_eq!(expanded[3].markdown, "diff body here");
    assert_eq!(
        expanded[3].inspect_target_tab(),
        Some(crate::store::WorkbenchTab::Diff)
    );

    let err_row = crate::timeline::TimelineEntryRow::step(
        "err-1",
        StepKind::Error,
        crate::timeline::TimelineTone::Failed,
        "执行失败",
        "429",
        "Rate limit exceeded",
        true,
    );
    assert!(err_row.can_retry);
    assert!(err_row.can_retry_error());
}

#[test]
fn cli_launch_request_project_and_new_conversation_binds_and_workspace_state_persists() {
    let home = tempfile::tempdir().expect("temp home");
    let proj_dir = tempfile::tempdir().expect("temp project");
    std::fs::write(proj_dir.path().join("README.md"), "# Hello\n").expect("write readme");

    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(1904).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    app.apply_launch_request(
        WindowId::PRIMARY,
        document.context_mut(),
        lilia_platform::launcher::LaunchRequest {
            project_path: Some(proj_dir.path().to_path_buf()),
            new_conversation_title: Some(String::from("CLI Chained Task")),
            mode: Some(String::from("code")),
            prompt: None,
            import_legacy_path: None,
        },
    )
    .expect("apply launch request");

    let (opened_project_id, created_conversation_id) = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let pid = session.store.shell().active_project_id().get_untracked();
        let tid = session
            .store
            .shell()
            .active_conversation_id()
            .get_untracked();
        assert!(!pid.is_empty());
        assert!(!tid.is_empty());
        let conversation = session
            .store
            .shell()
            .conversations()
            .get_untracked()
            .into_iter()
            .find(|t| t.id == tid)
            .expect("created task");
        assert_eq!(conversation.title, "CLI Chained Task");
        assert_eq!(
            conversation.project_id, pid,
            "--new-task must bind to the opened CLI project"
        );
        assert_eq!(
            session
                .store
                .conversation()
                .composer()
                .active_mode()
                .get_untracked(),
            "code"
        );
        (pid, tid)
    };

    // Also test permission mode switching, single-select AskUser deselect, and full workspace persistence.
    app.set_conversation_permission_mode(WindowId::PRIMARY, document.context_mut(), "full")
        .expect("set permission mode full");
    {
        let parsed = ConversationId::new(&created_conversation_id).expect("tid");
        assert_eq!(
            app.harness().conversation_permission_mode(&parsed),
            lilia_harness::AgentPermissionMode::Full
        );
    }

    app.toggle_ask_user_option(
        WindowId::PRIMARY,
        document.context_mut(),
        "int-deselect",
        "q1",
        "opt_a",
        false,
    )
    .expect("select opt_a");
    app.toggle_ask_user_option(
        WindowId::PRIMARY,
        document.context_mut(),
        "int-deselect",
        "q1",
        "opt_a",
        false,
    )
    .expect("deselect opt_a");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            session
                .store
                .conversation()
                .interactions()
                .ask_user_selected()
                .get_untracked()
                .is_empty()
        );
    }

    app.select_tab(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Files,
    )
    .expect("open files panel");
    app.resize_inspector(WindowId::PRIMARY, document.context_mut(), 540.0)
        .expect("resize inspector");
    drop(app);

    let runtime2 = reopen_runtime(home.path(), LiliaMode::Standard);
    let mut app2 = LiliaDesktopApp::from_harness(runtime2).expect("app2");
    let doc_id2 = DocumentId::new(1905).expect("doc id 2");
    let mut document2 = super::open_document(doc_id2);
    app2.mount_window(WindowId::PRIMARY, document2.context_mut(), doc_id2)
        .expect("mount 2");
    let session2 = app2.window_session(WindowId::PRIMARY).expect("session2");
    assert_eq!(
        session2.store.shell().active_project_id().get_untracked(),
        opened_project_id
    );
    assert_eq!(
        session2
            .store
            .shell()
            .active_conversation_id()
            .get_untracked(),
        created_conversation_id
    );
    assert_eq!(
        session2.store.shell().active_right_panel().get_untracked(),
        crate::store::WorkbenchTab::Files
    );
    assert_eq!(
        session2.store.shell().inspector_width_px().get_untracked(),
        540
    );
    assert_eq!(
        session2
            .store
            .conversation()
            .composer()
            .active_mode()
            .get_untracked(),
        "code"
    );
    assert_eq!(
        session2
            .store
            .conversation()
            .composer()
            .permission_mode()
            .get_untracked(),
        "full"
    );
}

#[test]
fn markdown_link_lightbox_and_stale_conversation_selection_guard() {
    use crate::messages::{
        ConversationMsg, ConversationSelectionPayload, DesktopMessage, ShellMsg,
    };

    let home = tempfile::tempdir().expect("temp home");
    let proj_dir = tempfile::tempdir().expect("temp project");
    std::fs::write(proj_dir.path().join("lib.rs"), "pub fn demo() {}\n").expect("write lib.rs");

    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let project = runtime
        .create_project("LinkProj", Some(&proj_dir.path().display().to_string()))
        .expect("project");
    let conversation_a = runtime
        .create_conversation(Some(&project.id), "Task A")
        .expect("a");
    let conversation_b = runtime
        .create_conversation(Some(&project.id), "Task B")
        .expect("b");
    let _ = runtime
        .ensure_conversation_session(&conversation_a.id)
        .expect("sess a");
    let _ = runtime
        .ensure_conversation_session(&conversation_b.id)
        .expect("sess b");

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(1906).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    // 1) Local workspace link with `#L1` opens the file in Files panel.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::ActivateMarkdownLink(String::from(
            "lib.rs#L1",
        ))),
    )
    .expect("activate markdown link");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.shell().active_right_panel().get_untracked(),
            crate::store::WorkbenchTab::Files
        );
        assert!(session.store.shell().inspector_visible().get_untracked());
        assert_eq!(
            session
                .store
                .tools()
                .files()
                .selected_file_path()
                .get_untracked(),
            "lib.rs"
        );
    }

    // 2) Mermaid diagram lightbox opens and closes cleanly.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::OpenMarkdownDiagram {
            source: String::from("graph TD; A-->B;"),
        }),
    )
    .expect("open diagram lightbox");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            session
                .store
                .conversation()
                .overlays()
                .markdown_lightbox_open()
                .get_untracked()
        );
        assert_eq!(
            session
                .store
                .conversation()
                .overlays()
                .markdown_lightbox_mermaid()
                .get_untracked(),
            "graph TD; A-->B;"
        );
    }
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::CloseMarkdownLightbox),
    )
    .expect("close diagram lightbox");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            !session
                .store
                .conversation()
                .overlays()
                .markdown_lightbox_open()
                .get_untracked()
        );
        assert!(
            session
                .store
                .conversation()
                .overlays()
                .markdown_lightbox_mermaid()
                .get_untracked()
                .is_empty()
        );
    }

    // 3) Stale ConversationSelectionLoaded (request_seq == 0) cannot overwrite active selection Conversation B.
    app.select_conversation(
        WindowId::PRIMARY,
        document.context_mut(),
        conversation_b.id.as_str(),
    )
    .expect("select B");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::ConversationSelectionLoaded(Box::new(
            ConversationSelectionPayload {
                request_seq: 0,
                projects: Vec::new(),
                conversations: Vec::new(),
                project_id: project.id.as_str().to_owned(),
                conversation_id: conversation_a.id.as_str().to_owned(),
                modes: None,
                conversation_provider_override: None,
                conversation_model_override: None,
                messages: Vec::new(),
                trajectory: None,
                last_copied_turn: None,
                subagents: Vec::new(),
                interactions: Vec::new(),
                checkpoints: Vec::new(),
            },
        ))),
    )
    .expect("ignore stale selection");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session
                .store
                .shell()
                .active_conversation_id()
                .get_untracked(),
            conversation_b.id.as_str(),
            "stale TaskSelectionLoaded must not overwrite newer active task"
        );
    }
}

#[test]
fn a_selection_that_loads_is_only_replaced_by_a_later_one_of_its_own_window() {
    use crate::messages::{ConversationSelectionPayload, DesktopMessage, ShellMsg};

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let [first, second, third] = ["一", "二", "三"].map(|title| {
        let conversation = runtime.create_conversation(None, title);
        conversation.expect("conversation").id.as_str().to_owned()
    });
    let projects = runtime.list_projects().expect("projects");
    let conversations = runtime.list_conversations().expect("conversations");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let windows = [WindowId::PRIMARY, WindowId(2)];
    let mut documents = windows.map(|window| {
        let id = DocumentId::new(9_500 + window.0).expect("doc id");
        let mut document = super::open_document(id);
        app.mount_window(window, document.context_mut(), id)
            .expect("mount");
        document
    });
    let store = app.window_session(windows[0]).expect("session").store;
    let active = move || store.shell().active_conversation_id().get_untracked();
    let loaded = |request_seq, conversation: &str| {
        let row = conversations
            .iter()
            .find(|row| row.id.as_str() == conversation);
        ShellMsg::ConversationSelectionLoaded(Box::new(ConversationSelectionPayload {
            request_seq,
            projects: projects.clone(),
            conversations: conversations.clone(),
            project_id: row.expect("row").project_id.as_str().to_owned(),
            conversation_id: conversation.to_owned(),
            modes: None,
            conversation_provider_override: None,
            conversation_model_override: None,
            messages: Vec::new(),
            trajectory: None,
            last_copied_turn: None,
            subagents: Vec::new(),
            interactions: Vec::new(),
            checkpoints: Vec::new(),
        }))
    };

    let request = app.begin_conversation_selection(store);
    app.select_conversation(windows[1], documents[1].context_mut(), &second)
        .expect("select in the other window");
    let cx = documents[0].context_mut();
    let message = DesktopMessage::from(loaded(request, &first));
    app.process_desktop_message(windows[0], cx, None, message)
        .expect("loaded");
    assert_eq!(active(), first);

    let request = app.begin_conversation_selection(store);
    app.select_conversation(windows[0], cx, &third)
        .expect("select again");
    let message = DesktopMessage::from(loaded(request, &first));
    app.process_desktop_message(windows[0], cx, None, message)
        .expect("stale");
    assert_eq!(active(), third);
}

#[test]
fn a_conversation_may_do_no_more_than_its_window_shows() {
    use lilia_harness::LiliaPermissionMode::{Ask, Bypass, ReadOnly};

    use crate::messages::{ConversationSelectionPayload, DesktopMessage, ShellMsg};

    let (home, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    runtime
        .set_global_lilia_permission_mode(Ask)
        .expect("global mode");
    let [open, read_only, empty] = ["open", "read_only", "empty"].map(|name| {
        let directory = root.path().join(name);
        std::fs::create_dir(&directory).expect("directory");
        let project = runtime.create_project(name, directory.to_str());
        project.expect("project").id
    });
    let first = runtime.create_conversation(Some(&open), "一");
    let first = first.expect("conversation").id;
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let windows = [WindowId::PRIMARY, WindowId(2)];
    let mut documents = windows.map(|window| {
        let id = DocumentId::new(9_600 + window.0).expect("doc id");
        let mut document = super::open_document(id);
        app.mount_window(window, document.context_mut(), id)
            .expect("mount");
        document
    });
    let [one, other] = documents.each_mut().map(|document| document.context_mut());
    let store = app.window_session(windows[0]).expect("session").store;
    let shown = move || {
        let mode = store.conversation().composer().permission_mode();
        mode.get_untracked()
    };
    let active = move || store.shell().active_conversation_id().get_untracked();
    let harness = app.harness_arc();
    let mode_of = |id: &str| {
        let id = ConversationId::new(id).expect("id");
        harness
            .read()
            .unwrap()
            .conversation_lilia_permission_mode(&id)
    };

    for message in [
        ShellMsg::OpenWorkspaceSettings(read_only.as_str().to_owned()),
        ShellMsg::SetWorkspaceSettingsPermissionMode("read_only".into()),
        ShellMsg::SaveWorkspaceSettings,
    ] {
        app.process_desktop_message(windows[1], other, None, DesktopMessage::from(message))
            .expect("project defaults");
    }
    app.select_conversation(windows[0], one, first.as_str())
        .expect("select");
    app.select_project(windows[1], other, read_only.as_str())
        .expect("select the project");
    app.set_conversation_permission_mode(windows[1], other, "bypass")
        .expect("raise");
    assert_eq!(shown(), "ask");
    assert_eq!(mode_of(first.as_str()), Ask);

    let request_seq = app.begin_conversation_selection(store);
    let loaded = ShellMsg::ConversationSelectionLoaded(Box::new(ConversationSelectionPayload {
        request_seq,
        projects: harness.read().unwrap().list_projects().expect("projects"),
        conversations: harness.read().unwrap().list_conversations().expect("rows"),
        project_id: open.as_str().to_owned(),
        conversation_id: first.as_str().to_owned(),
        modes: None,
        conversation_provider_override: None,
        conversation_model_override: None,
        messages: Vec::new(),
        trajectory: None,
        last_copied_turn: None,
        subagents: Vec::new(),
        interactions: Vec::new(),
        checkpoints: Vec::new(),
    }));
    app.set_conversation_permission_mode(windows[0], one, "bypass")
        .expect("raise");
    app.process_desktop_message(windows[0], one, None, DesktopMessage::from(loaded))
        .expect("loaded");
    assert_eq!(shown(), "bypass");

    // The page shows what its project lets a conversation do.
    app.select_project(windows[0], one, read_only.as_str())
        .expect("select the project");
    assert_eq!((active().as_str(), shown().as_str()), ("", "read_only"));
    app.toggle_plan_mode(windows[0], one).expect("begin");
    assert_eq!(mode_of(&active()), ReadOnly);
    assert_eq!(shown(), "read_only");

    // Another window raises the mode after the page was shown.
    app.set_conversation_permission_mode(windows[1], other, "ask")
        .expect("lower");
    app.select_project(windows[0], one, empty.as_str())
        .expect("select the project");
    assert_eq!((active().as_str(), shown().as_str()), ("", "ask"));
    app.set_conversation_permission_mode(windows[1], other, "bypass")
        .expect("raise");
    app.toggle_plan_mode(windows[0], one).expect("begin");
    assert_eq!(mode_of(&active()), Ask);
    assert_eq!(shown(), "ask");
    assert_eq!(mode_of(first.as_str()), Bypass);
}

#[test]
fn both_windows_of_a_conversation_show_its_modes() {
    use lilia_harness::LiliaPermissionMode::{Ask, Bypass};

    use crate::messages::{DesktopMessage, ShellMsg};

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    runtime
        .set_global_lilia_permission_mode(Ask)
        .expect("global mode");
    let project = runtime.create_project("open", None).expect("project").id;
    let [blank, worked_on] = [lilia_harness::DEFAULT_CONVERSATION_TITLE, "另一个"].map(|title| {
        let conversation = runtime.create_conversation(Some(&project), title);
        conversation.expect("conversation").id.as_str().to_owned()
    });
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let windows = [WindowId::PRIMARY, WindowId(2)];
    let mut documents = windows.map(|window| {
        let id = DocumentId::new(9_700 + window.0).expect("doc id");
        let mut document = super::open_document(id);
        app.mount_window(window, document.context_mut(), id)
            .expect("mount");
        document
    });
    let [one, other] = documents.each_mut().map(|document| document.context_mut());
    let stores = windows.map(|window| app.window_session(window).expect("session").store);
    let shown = move || {
        stores.map(|store| {
            let composer = store.conversation().composer().get_untracked();
            let active = store.shell().active_conversation_id().get_untracked();
            (active, composer.permission_mode, composer.plan_mode_enabled)
        })
    };
    let both = |mode: &str, plan| [(); 2].map(|()| (blank.clone(), mode.to_owned(), plan));
    let harness = app.harness_arc();
    let id = ConversationId::new(&blank).expect("id");
    let mode = || {
        let harness = harness.read().unwrap();
        harness.conversation_lilia_permission_mode(&id)
    };

    app.select_conversation(windows[1], other, &blank)
        .expect("select");
    app.select_conversation(windows[0], one, &worked_on)
        .expect("select");
    app.set_conversation_permission_mode(windows[0], one, "bypass")
        .expect("raise");
    assert_eq!(shown()[1], (blank.clone(), "ask".into(), false));
    let new = ShellMsg::NewConversationInProject(project.as_str().to_owned());
    app.process_desktop_message(windows[0], one, None, DesktopMessage::from(new))
        .expect("take the blank one");
    assert_eq!(mode(), Bypass);
    assert_eq!(shown(), both("bypass", false));

    app.toggle_plan_mode(windows[0], one).expect("plan");
    assert_eq!(shown(), both("bypass", true));
    app.toggle_plan_mode(windows[0], one).expect("leave");
    assert_eq!(shown(), both("bypass", false));
    app.toggle_plan_mode(windows[1], other).expect("plan");
    app.set_conversation_permission_mode(windows[0], one, "ask")
        .expect("lower");
    assert_eq!(mode(), Ask);
    assert_eq!(shown(), both("ask", false));
}

#[test]
fn p2_follow_up_message_queue_enqueue_edit_cancel_and_auto_dispatch() {
    use crate::messages::{ConversationMsg, DesktopMessage};
    use crate::store::ComposerAttachmentRow;

    // Spin up a tiny loopback OpenAI-compatible mock server so auto-dispatch runs a real turn.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback mock");
    let addr = listener.local_addr().expect("local addr");
    let server_handle = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            use std::io::{Read, Write};
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut header_end = None;
            let mut content_length = 0usize;
            while raw.len() < 1024 * 1024 {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        raw.extend_from_slice(&chunk[..n]);
                        if header_end.is_none()
                            && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            let end = pos + 4;
                            header_end = Some(end);
                            let headers = String::from_utf8_lossy(&raw[..pos]);
                            for line in headers.lines() {
                                if let Some((name, value)) = line.split_once(':')
                                    && name.trim().eq_ignore_ascii_case("content-length")
                                    && let Ok(len) = value.trim().parse::<usize>()
                                {
                                    content_length = len;
                                }
                            }
                        }
                        if let Some(end) = header_end
                            && raw.len() >= end + content_length
                        {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let body = serde_json::json!({
                "id": "chatcmpl-p2-queue",
                "object": "chat.completion",
                "model": "mock-model",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": "Queued reply done." },
                    "finish_reason": "stop"
                }],
                "usage": { "prompt_tokens": 5, "completion_tokens": 4, "total_tokens": 9 }
            })
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Write);
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(200)));
            let mut drain = [0u8; 256];
            while matches!(stream.read(&mut drain), Ok(n) if n > 0) {}
        }
    });

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let profile = lilia_harness::LiliaProviderProfile {
        id: String::from("mock-openai"),
        label: String::from("Mock OpenAI"),
        protocol_family: String::from("openai.chat-completions"),
        endpoint: format!("http://{addr}/v1"),
        model: String::from("mock-model"),
        credential_key: String::new(),
        is_default: true,
        models: Vec::new(),
        proxy_url: None,
        custom_headers: std::collections::BTreeMap::new(),
        context_window_override: None,
        model_limits: Default::default(),
        ..Default::default()
    };
    runtime
        .save_provider_profile_with_secret(profile, None)
        .expect("register local keyless provider");
    let project = runtime.create_project("QueueProj", None).expect("project");
    let conversation_a = runtime
        .create_conversation(Some(&project.id), "Task A")
        .expect("task a");
    let conversation_b = runtime
        .create_conversation(Some(&project.id), "Task B")
        .expect("task b");

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(2101).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    app.select_conversation(
        WindowId::PRIMARY,
        document.context_mut(),
        conversation_a.id.as_str(),
    )
    .expect("select task A");

    // Simulate active conversation A currently generating.
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .conversation()
            .live()
            .generating_conversation_ids()
            .set(vec![conversation_a.id.as_str().to_owned()]);
        session
            .store
            .conversation()
            .composer()
            .draft_prompt()
            .set(String::from("Follow-up one"));
        session
            .store
            .conversation()
            .composer()
            .composer_attachments()
            .set(vec![ComposerAttachmentRow {
                id: String::from("att-1"),
                filename: String::from("spec.md"),
                mime_type: String::from("text/markdown"),
                stored_path: String::from("/nonexistent/spec.md"),
                size_bytes: 12,
                is_image: false,
                width: None,
                height: None,
            }]);
    }

    // 1) Submitting while active conversation is generating enqueues instead of rejecting.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::SubmitPrompt),
    )
    .expect("enqueue first follow-up");

    let first_queue_id = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            session
                .store
                .conversation()
                .composer()
                .draft_prompt()
                .get_untracked()
                .is_empty()
        );
        assert!(
            session
                .store
                .conversation()
                .composer()
                .composer_attachments()
                .get_untracked()
                .is_empty()
        );
        let queued = session
            .store
            .conversation()
            .composer()
            .queued_prompts()
            .get_untracked();
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].prompt, "Follow-up one");
        assert_eq!(queued[0].attachments.len(), 1);
        queued[0].id.clone()
    };

    // Enqueue a second item.
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .conversation()
            .composer()
            .draft_prompt()
            .set(String::from("Follow-up two"));
    }
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::SubmitPrompt),
    )
    .expect("enqueue second follow-up");
    let second_queue_id = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let queued = session
            .store
            .conversation()
            .composer()
            .queued_prompts()
            .get_untracked();
        assert_eq!(queued.len(), 2);
        queued[1].id.clone()
    };

    // Per-conversation isolation: switching to Conversation B shows an empty queue, returning to Conversation A restores it.
    app.select_conversation(
        WindowId::PRIMARY,
        document.context_mut(),
        conversation_b.id.as_str(),
    )
    .expect("select task B");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            session
                .store
                .conversation()
                .composer()
                .queued_prompts()
                .get_untracked()
                .is_empty()
        );
    }
    app.select_conversation(
        WindowId::PRIMARY,
        document.context_mut(),
        conversation_a.id.as_str(),
    )
    .expect("select task A again");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session
                .store
                .conversation()
                .composer()
                .queued_prompts()
                .get_untracked()
                .len(),
            2
        );
    }

    // 2) Edit pulls item back to composer (prompt + attachments) and removes it from queue.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::EditQueuedPrompt(first_queue_id)),
    )
    .expect("edit queued prompt");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session
                .store
                .conversation()
                .composer()
                .draft_prompt()
                .get_untracked(),
            "Follow-up one"
        );
        assert_eq!(
            session
                .store
                .conversation()
                .composer()
                .composer_attachments()
                .get_untracked()
                .len(),
            1
        );
        let queued = session
            .store
            .conversation()
            .composer()
            .queued_prompts()
            .get_untracked();
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].id, second_queue_id);
        // Clear composer draft & attachments so next test focuses on queue item #2.
        session
            .store
            .conversation()
            .composer()
            .draft_prompt()
            .set(String::new());
        session
            .store
            .conversation()
            .composer()
            .composer_attachments()
            .set(Vec::new());
    }

    // 3) Cancelled or Errored TurnFinished must NOT auto-dispatch queued items!
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::TurnFinished {
            conversation_id: conversation_a.id.as_str().to_owned(),
            status_note: Some(String::from("已停止生成")),
            error: None,
            cancelled: true,
            completed_cleanly: false,
        }),
    )
    .expect("cancelled turn finished");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session
                .store
                .conversation()
                .composer()
                .queued_prompts()
                .get_untracked()
                .len(),
            1,
            "cancelled turn must leave queued prompt intact"
        );
    }

    // Add a third item and cancel it explicitly.
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .conversation()
            .live()
            .generating_conversation_ids()
            .set(vec![conversation_a.id.as_str().to_owned()]);
        session
            .store
            .conversation()
            .composer()
            .draft_prompt()
            .set(String::from("Cancel me"));
    }
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::SubmitPrompt),
    )
    .expect("enqueue third");
    let third_id = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let queued = session
            .store
            .conversation()
            .composer()
            .queued_prompts()
            .get_untracked();
        assert_eq!(queued.len(), 2);
        queued[1].id.clone()
    };
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::CancelQueuedPrompt(third_id)),
    )
    .expect("cancel third");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session
                .store
                .conversation()
                .composer()
                .queued_prompts()
                .get_untracked()
                .len(),
            1
        );
    }

    // 4) Clean Completed TurnFinished pops and auto-dispatches the queued prompt!
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::TurnFinished {
            conversation_id: conversation_a.id.as_str().to_owned(),
            status_note: Some(String::from("本轮回复已完成")),
            error: None,
            cancelled: false,
            completed_cleanly: true,
        }),
    )
    .expect("clean turn finished triggers auto-dispatch");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            session
                .store
                .conversation()
                .composer()
                .queued_prompts()
                .get_untracked()
                .is_empty(),
            "clean TurnFinished must pop the queued prompt"
        );
    }
    let messages = app
        .harness()
        .conversation_messages(&conversation_a.id)
        .expect("load task messages");
    assert!(
        messages.iter().any(|m| m.content.contains("Follow-up two")),
        "queued prompt must be submitted into task messages"
    );
    assert!(
        messages
            .iter()
            .any(|m| m.content.contains("Queued reply done.")),
        "auto-dispatched turn must receive provider response"
    );
    let _ = server_handle.join();
}

#[test]
fn p2_code_checkpoint_timeline_match_confirm_and_restore() {
    use crate::messages::{ConversationMsg, DesktopMessage};
    use crate::timeline::{TimelineEntryRow, attach_checkpoints_to_timeline};

    // 1) Timeline checkpoint matching binds turn_id + file_count only onto matching user turns.
    let mut user_row = TimelineEntryRow::user("u-1", "Modify main.rs");
    user_row.turn_id = Some(String::from("turn-42"));
    let mut reply_row = TimelineEntryRow::reply("r-1", "Updated main.rs");
    reply_row.turn_id = Some(String::from("turn-42"));
    let mut entries = vec![user_row, reply_row];
    attach_checkpoints_to_timeline(&mut entries, &[(String::from("turn-42"), 2)]);
    assert_eq!(entries[0].checkpoint_turn_id.as_deref(), Some("turn-42"));
    assert_eq!(entries[0].checkpoint_file_count, 2);
    assert!(entries[0].can_restore_checkpoint());
    assert!(!entries[1].can_restore_checkpoint());

    // 2) End-to-end confirm dialog & real workspace checkpoint restore via LiliaDesktopApp.
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let project = runtime
        .create_project(
            "CheckpointProj",
            Some(&workspace.path().display().to_string()),
        )
        .expect("project");
    let conversation = runtime
        .create_conversation(Some(&project.id), "Checkpoint Task")
        .expect("task");
    let session_info = runtime
        .ensure_conversation_session(&conversation.id)
        .expect("ensure session");
    let sandbox = lilia_harness::WorkspaceSandbox::new(workspace.path()).expect("sandbox");
    let cp_store = lilia_harness::WorkspaceCheckpointStore::from_lilia_home(home.path());

    // Seed original file, record pre-turn checkpoint, then mutate & create a new file.
    sandbox
        .write_atomic("src/app.rs", b"fn original() {}\n")
        .expect("seed app.rs");
    let owner = lilia_harness::CallOwner {
        conversation: conversation.id.to_string(),
        turn: Some((session_info.session_id.clone(), String::from("turn-42"))),
    };
    for (path, content) in [
        ("src/app.rs", "fn mutated() {}\n"),
        ("src/extra.rs", "pub const EXTRA: i32 = 1;\n"),
    ] {
        let input = serde_json::json!({ "path": path });
        let tool = ("workspace.write_file", &input);
        cp_store.watch_tool(&sandbox, &owner, tool, || {
            let written = sandbox.write_atomic(path, content.as_bytes());
            (written.expect("write"), true)
        });
    }

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(2102).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    app.select_conversation(
        WindowId::PRIMARY,
        document.context_mut(),
        conversation.id.as_str(),
    )
    .expect("select task");

    // Request restore opens CheckpointRestoreDialog listing affected files and diff preview.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::RequestRestoreCodeCheckpoint(String::from(
            "turn-42",
        ))),
    )
    .expect("request checkpoint restore");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let conv = session.store.conversation();
        assert!(conv.overlays().checkpoint_restore_open().get_untracked());
        assert_eq!(
            conv.overlays().checkpoint_restore_turn_id().get_untracked(),
            "turn-42"
        );
        let preview = conv.overlays().checkpoint_restore_preview().get_untracked();
        let changes = [
            ("src/app.rs", lilia_harness::RestoreChangeKind::PutBack),
            ("src/extra.rs", lilia_harness::RestoreChangeKind::Remove),
        ];
        let changes = changes.map(|(path, kind)| lilia_harness::RestoreChange {
            path: path.into(),
            kind,
        });
        assert_eq!(preview.changes, changes);
        assert_eq!(preview.not_restorable, [""; 0]);
    }

    // Confirm executes restore_conversation_checkpoint, restores disk state, shows success toast, refreshes files.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::ConfirmRestoreCodeCheckpoint {
            turn_id: String::from("turn-42"),
            rewind_conversation: false,
        }),
    )
    .expect("confirm checkpoint restore");

    assert_eq!(
        std::fs::read_to_string(workspace.path().join("src/app.rs")).expect("read restored"),
        "fn original() {}\n"
    );
    assert!(
        !workspace.path().join("src/extra.rs").exists(),
        "newly created file must be removed on restore"
    );
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            !session
                .store
                .conversation()
                .overlays()
                .checkpoint_restore_open()
                .get_untracked()
        );
        assert_eq!(
            session.store.shell().toast_tone().get_untracked(),
            "success"
        );
    }
}

#[test]
fn an_incomplete_restore_is_told_and_leaves_the_conversation_alone() {
    use crate::messages::{ConversationMsg, DesktopMessage};
    use lilia_harness::WorkspaceCheckpointStore;

    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let project = runtime
        .create_project("Partial", Some(&workspace.path().display().to_string()))
        .expect("project");
    let conversation = runtime
        .create_conversation(Some(&project.id), "Partial")
        .expect("task");
    let session_id = runtime
        .ensure_conversation_session(&conversation.id)
        .expect("ensure session")
        .session_id;
    let sandbox = lilia_harness::WorkspaceSandbox::new(workspace.path()).expect("sandbox");
    let cp_store = WorkspaceCheckpointStore::from_lilia_home(home.path());
    let owner = lilia_harness::CallOwner {
        conversation: conversation.id.to_string(),
        turn: Some((session_id.clone(), String::from("turn-1"))),
    };
    for name in ["one", "two"] {
        sandbox.write_atomic(name, b"old").expect("seed");
    }
    let input = serde_json::json!({ "path": "one" });
    cp_store.watch_tool(&sandbox, &owner, ("workspace.delete_file", &input), || {
        (sandbox.delete_file("one").expect("delete"), true)
    });
    let input = serde_json::json!({ "from": "two", "to": "two2" });
    cp_store.watch_tool(&sandbox, &owner, ("workspace.rename_path", &input), || {
        (sandbox.rename_path("two", "two2").expect("rename"), true)
    });
    sandbox
        .write_atomic("one/by the user", b"")
        .expect("take the place");

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(2103).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    app.select_conversation(
        WindowId::PRIMARY,
        document.context_mut(),
        conversation.id.as_str(),
    )
    .expect("select task");
    let mut send = |app: &mut LiliaDesktopApp, message: ConversationMsg| {
        app.process_desktop_message(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            DesktopMessage::from(message),
        )
        .expect("message");
    };
    send(
        &mut app,
        ConversationMsg::RequestRestoreCodeCheckpoint(String::from("turn-1")),
    );
    let store = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store;
    let overlays = store.conversation().overlays();
    let preview = overlays.checkpoint_restore_preview().get_untracked();
    assert_eq!(preview.not_restorable, ["one"]);
    let moved = lilia_harness::RestoreChange {
        path: String::from("two"),
        kind: lilia_harness::RestoreChangeKind::MoveBack {
            is_edited: false,
            from: String::from("two2"),
        },
    };
    assert_eq!(preview.changes, [moved]);

    send(
        &mut app,
        ConversationMsg::ConfirmRestoreCodeCheckpoint {
            turn_id: String::from("turn-1"),
            rewind_conversation: true,
        },
    );
    assert!(workspace.path().join("two").exists());
    assert_eq!(store.shell().toast_tone().get_untracked(), "warning");
    let message = store.shell().toast_message().get_untracked();
    assert!(message.contains("one"), "{message}");
    let harness = app.harness_arc();
    let session = harness
        .read()
        .expect("harness")
        .ensure_conversation_session(&conversation.id)
        .expect("session");
    assert_eq!(session.session_id, session_id);
}

#[test]
fn p2_sidebar_pin_archive_sort_and_close_to_tray_persist_across_restart() {
    use crate::messages::{DesktopMessage, ShellMsg};
    use crate::panels::left_rail::{format_relative_time_compact, sort_sidebar_conversations};
    use crate::store::ConversationRow;

    // 1) Pure sorting and relative timestamp formatting checks.
    let mut rows = vec![
        ConversationRow {
            id: String::from("t-b"),
            project_id: String::from("p1"),
            title: String::from("Beta"),
            run_state: lilia_harness::ConversationRunState::Idle,
            updated_at_ms: 1_000,
            labels: Vec::new(),
            forked_from: None,
            of_workflow_run: false,
        },
        ConversationRow {
            id: String::from("t-a"),
            project_id: String::from("p1"),
            title: String::from("Alpha"),
            run_state: lilia_harness::ConversationRunState::Idle,
            updated_at_ms: 5_000,
            labels: Vec::new(),
            forked_from: None,
            of_workflow_run: false,
        },
        ConversationRow {
            id: String::from("t-c"),
            project_id: String::from("p1"),
            title: String::from("Gamma"),
            run_state: lilia_harness::ConversationRunState::Idle,
            updated_at_ms: 2_000,
            labels: Vec::new(),
            forked_from: None,
            of_workflow_run: false,
        },
    ];
    sort_sidebar_conversations(&mut rows, &[String::from("t-b")], "recent");
    let ids_recent: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids_recent, vec!["t-b", "t-a", "t-c"]);

    sort_sidebar_conversations(&mut rows, &[String::from("t-c")], "title");
    let ids_title: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids_title, vec!["t-c", "t-a", "t-b"]);

    assert_eq!(format_relative_time_compact(0, 10_000), "");
    assert_eq!(format_relative_time_compact(10_000, 35_000), "刚刚");
    assert_eq!(
        format_relative_time_compact(10_000, 10_000 + 5 * 60_000),
        "5 分钟"
    );
    assert_eq!(
        format_relative_time_compact(10_000, 10_000 + 3 * 3_600_000),
        "3 小时"
    );
    assert_eq!(
        format_relative_time_compact(10_000, 10_000 + 4 * 86_400_000),
        "4 天"
    );

    // 2) Full persistence through workspace-layout.json across restart.
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let project = runtime.create_project("OrgProj", None).expect("project");
    let conversation_1 = runtime
        .create_conversation(Some(&project.id), "Pinned Task")
        .expect("task 1");
    let conversation_2 = runtime
        .create_conversation(Some(&project.id), "Archived Task")
        .expect("task 2");

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(2103).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::TogglePinConversation(
            conversation_1.id.as_str().to_owned(),
        )),
    )
    .expect("pin task 1");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::ToggleArchiveConversation(
            conversation_2.id.as_str().to_owned(),
        )),
    )
    .expect("archive task 2");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::ToggleConversationSortMode),
    )
    .expect("toggle sort mode to title");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::ToggleCloseToTray),
    )
    .expect("toggle close_to_tray on");

    // Reopen from disk and verify all P2 sidebar & tray preferences survive.
    drop(app);
    let reopened_runtime = reopen_runtime(home.path(), LiliaMode::Standard);
    let mut reopened_app = LiliaDesktopApp::from_harness(reopened_runtime).expect("reopen app");
    let doc_id2 = DocumentId::new(2104).expect("doc id 2");
    let mut document2 = super::open_document(doc_id2);
    reopened_app
        .mount_window(WindowId::PRIMARY, document2.context_mut(), doc_id2)
        .expect("remount");

    let session = reopened_app
        .window_session(WindowId::PRIMARY)
        .expect("reopened session");
    assert_eq!(
        session
            .store
            .shell()
            .pinned_conversation_ids()
            .get_untracked(),
        vec![conversation_1.id.as_str().to_owned()]
    );
    assert_eq!(
        session
            .store
            .shell()
            .archived_conversation_ids()
            .get_untracked(),
        vec![conversation_2.id.as_str().to_owned()]
    );
    assert_eq!(
        session
            .store
            .shell()
            .conversation_sort_mode()
            .get_untracked(),
        "title"
    );
    assert!(session.store.shell().close_to_tray().get_untracked());
}

#[test]
fn p2_command_palette_quick_jump_projects_conversations_models_and_profiles() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let proj_a = runtime.create_project("AlphaRepo", None).expect("proj a");
    let proj_b = runtime.create_project("BetaRepo", None).expect("proj b");
    let conversation_a = runtime
        .create_conversation(Some(&proj_a.id), "Investigate Parser")
        .expect("task a");
    let conversation_b = runtime
        .create_conversation(Some(&proj_b.id), "Refactor Renderer")
        .expect("task b");
    runtime
        .save_provider_profile_with_secret(
            lilia_harness::LiliaProviderProfile {
                id: String::from("prov-one"),
                label: String::from("OpenAI Fast"),
                protocol_family: String::from("openai.chat-completions"),
                endpoint: String::from("http://127.0.0.1:11434/v1"),
                model: String::from("gpt-4o-mini"),
                credential_key: String::new(),
                is_default: true,
                models: Vec::new(),
                proxy_url: None,
                custom_headers: std::collections::BTreeMap::new(),
                context_window_override: None,
                model_limits: Default::default(),
                ..Default::default()
            },
            None,
        )
        .expect("save prov-one");
    runtime
        .save_provider_profile_with_secret(
            lilia_harness::LiliaProviderProfile {
                id: String::from("prov-two"),
                label: String::from("Local DeepSeek"),
                protocol_family: String::from("openai.chat-completions"),
                endpoint: String::from("http://127.0.0.1:11434/v1"),
                model: String::from("deepseek-coder"),
                credential_key: String::new(),
                is_default: false,
                models: Vec::new(),
                proxy_url: None,
                custom_headers: std::collections::BTreeMap::new(),
                context_window_override: None,
                model_limits: Default::default(),
                ..Default::default()
            },
            None,
        )
        .expect("save prov-two");
    let mut custom_spec = lilia_harness::LiliaProfileSpec::default_for_mode(LiliaMode::Code);
    custom_spec.system_instructions = vec![String::from("Review Rust code")];
    runtime
        .save_custom_profile("rust-reviewer", &custom_spec)
        .expect("save custom profile");

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(2105).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    app.select_conversation(
        WindowId::PRIMARY,
        document.context_mut(),
        conversation_a.id.as_str(),
    )
    .expect("select task A");

    // 1) Dynamic search matches Projects, Conversations, Models, and Custom Profiles with category badges.
    let proj_items =
        app.build_command_palette_items(WindowId::PRIMARY, document.context(), "BetaRepo");
    assert!(proj_items.iter().any(|item| {
        item.category.as_deref() == Some("项目")
            && item.action.as_str() == format!("jump.project:{}", proj_b.id.as_str())
    }));

    let conversation_items =
        app.build_command_palette_items(WindowId::PRIMARY, document.context(), "Renderer");
    assert!(conversation_items.iter().any(|item| {
        item.category.as_deref() == Some("任务")
            && item.action.as_str() == format!("jump.task:{}", conversation_b.id.as_str())
    }));

    let model_items =
        app.build_command_palette_items(WindowId::PRIMARY, document.context(), "deepseek");
    assert!(model_items.iter().any(|item| {
        item.category.as_deref() == Some("模型") && item.action.as_str() == "jump.provider:prov-two"
    }));

    let profile_items =
        app.build_command_palette_items(WindowId::PRIMARY, document.context(), "rust-reviewer");
    assert!(profile_items.iter().any(|item| {
        item.category.as_deref() == Some("配置")
            && item.action.as_str() == "jump.profile:rust-reviewer"
    }));

    // 2) Selecting each dynamic item executes the real jump/switch action.
    app.select_command_palette_action(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        &ActionId::new(format!("jump.task:{}", conversation_b.id.as_str())),
    )
    .expect("jump to task B");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .active_conversation_id()
            .get_untracked(),
        conversation_b.id.as_str()
    );

    app.select_command_palette_action(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        &ActionId::new(format!("jump.project:{}", proj_a.id.as_str())),
    )
    .expect("jump to project A");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .active_project_id()
            .get_untracked(),
        proj_a.id.as_str()
    );

    app.select_command_palette_action(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        &ActionId::new("jump.provider:prov-two"),
    )
    .expect("switch provider");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .settings()
            .providers()
            .get_untracked()
            .iter()
            .any(|p| p.id == "prov-two" && p.is_default)
    );

    app.select_command_palette_action(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        &ActionId::new("jump.profile:rust-reviewer"),
    )
    .expect("activate custom profile");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .conversation()
            .composer()
            .active_profile_name()
            .get_untracked(),
        "rust-reviewer"
    );
}

#[test]
fn the_workplace_menu_opens_the_diff_panel() {
    use crate::store::WorkbenchTab;

    let home = tempfile::tempdir().expect("temp home");
    let repo = tempfile::tempdir().expect("temp git repo");
    run_git(repo.path(), &["init"]);
    run_git(repo.path(), &["config", "user.email", "test@lilia.local"]);
    run_git(repo.path(), &["config", "user.name", "Lilia Test"]);
    std::fs::write(repo.path().join("README.md"), "hello\n").expect("write readme");
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "init"]);

    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let _project = runtime
        .create_project("GitRepo", Some(&repo.path().display().to_string()))
        .expect("project");

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(2106).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.tools().git().git_is_repo().get_untracked());
        assert!(
            !session
                .store
                .tools()
                .git()
                .git_branch()
                .get_untracked()
                .is_empty()
        );
        assert!(!session.store.shell().inspector_visible().get_untracked());
    }

    for target in [
        crate::target_ids::STATUS_WORKPLACE,
        crate::target_ids::WORKPLACE_SHOW_CHANGES,
    ] {
        let clicked = crate::agent_debug::handle_sync_request(
            &mut app,
            WindowId::PRIMARY,
            document.context_mut(),
            &serde_json::json!({ "command": "ui-click", "targetId": target }),
        );
        assert_eq!(clicked["ok"], true, "{target}: {clicked}");
        document.context_mut().flush_reactive().expect("flush");
        document.flush(viewport, &mut shaper).expect("layout");
    }

    let session = app.window_session(WindowId::PRIMARY).expect("session");
    assert!(session.store.shell().inspector_visible().get_untracked());
    assert_eq!(
        session.store.shell().active_right_panel().get_untracked(),
        WorkbenchTab::Diff
    );
}

#[test]
fn p2_close_to_tray_hides_with_one_time_toast_and_confirm_when_disabled() {
    use crate::messages::{DesktopMessage, ShellMsg};
    use nana_ui_platform::host::WindowCommand;

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(2107).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    // 1) With close_to_tray = false and active generation, closing opens ConfirmDialog instead of closing.
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .conversation()
            .live()
            .generating_conversation_ids()
            .set(vec![String::from("task-active")]);
    }
    let update = app.handle_close_requested(WindowId::PRIMARY, Some(document.context_mut()));
    assert!(update.window_commands.is_empty());
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .confirm_open()
            .get_untracked()
    );
    app.cancel_pending_action(WindowId::PRIMARY, document.context_mut())
        .expect("cancel confirm");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .conversation()
            .live()
            .generating_conversation_ids()
            .set(Vec::new());
    }

    // 2) With close_to_tray = true but tray_native = false, closing must NOT hide the taskbar (prevents lockout).
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::SetCloseToTray(true)),
    )
    .expect("enable close_to_tray");
    let update_no_tray =
        app.handle_close_requested(WindowId::PRIMARY, Some(document.context_mut()));
    assert!(
        !update_no_tray.window_commands.iter().any(|cmd| matches!(
            cmd,
            WindowCommand::SetSkipTaskbar {
                skip_taskbar: true,
                ..
            }
        )),
        "close_to_tray without an active native tray must not hide the taskbar"
    );

    // 3) With tray_native = true and close_to_tray = true, first close hides to tray and shows the one-time toast.
    app.set_tray_native_active_for_test(true);
    let update1 = app.handle_close_requested(WindowId::PRIMARY, Some(document.context_mut()));
    assert!(matches!(
        update1.window_commands.as_slice(),
        [
            WindowCommand::SetMinimized {
                minimized: true,
                ..
            },
            WindowCommand::SetSkipTaskbar {
                skip_taskbar: true,
                ..
            },
        ]
    ));
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.shell().toast_message().get_untracked(),
            "LiliaCode 已最小化到系统托盘"
        );
    }

    // Dismiss toast and close a second time: still hides to tray, but does not repeat the one-time toast.
    app.dismiss_toast(WindowId::PRIMARY, document.context_mut())
        .expect("dismiss toast");
    let update2 = app.handle_close_requested(WindowId::PRIMARY, Some(document.context_mut()));
    assert!(matches!(
        update2.window_commands.as_slice(),
        [
            WindowCommand::SetMinimized {
                minimized: true,
                ..
            },
            WindowCommand::SetSkipTaskbar {
                skip_taskbar: true,
                ..
            },
        ]
    ));
    assert!(
        !app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .toast_visible()
            .get_untracked(),
        "close-to-tray toast must only be shown once per session"
    );
}

#[test]
fn us06_browser_host_surface_mapping_coalescing_and_offline_routing() {
    use std::collections::VecDeque;

    use lilia_harness::{
        BrowserMouseButton, BrowserPointerEventKind, BrowserScope, BrowserSurfaceKeyInput,
        BrowserSurfaceWheelInput, ConversationId, ProjectId,
    };
    use nana_ui::runtime::{
        HostSurfaceEvent, InputModifiers, LogicalKey, LogicalPoint, LogicalRect, PointerButton,
    };

    use crate::app::{PendingBrowserSurfaceInput, push_coalesced_browser_surface_input};
    use crate::messages::{DesktopMessage, TerminalBrowserMsg};
    use crate::panels::browser_view::{
        map_host_surface_event_to_browser_msg, should_forward_browser_surface_key,
    };

    // 1) HostSurfaceEvent -> TerminalBrowserMsg mapping rules
    let bounds = LogicalRect::new(0.0, 0.0, 400.0, 260.0);
    let local = LogicalPoint::new(200.0, 130.0);
    let down = map_host_surface_event_to_browser_msg(&HostSurfaceEvent::PointerDown {
        uv: Some([0.5, 0.25]),
        local,
        bounds,
        button: PointerButton::Primary,
        modifiers: InputModifiers::empty(),
        click_count: 2,
    });
    assert!(matches!(
        down,
        Some(TerminalBrowserMsg::BrowserSurfacePointer {
            u,
            v,
            button: BrowserMouseButton::Left,
            kind: BrowserPointerEventKind::Down,
            click_count: 2,
        }) if (u - 0.5).abs() < 1e-6 && (v - 0.25).abs() < 1e-6
    ));
    assert!(
        map_host_surface_event_to_browser_msg(&HostSurfaceEvent::PointerDown {
            uv: None,
            local,
            bounds,
            button: PointerButton::Primary,
            modifiers: InputModifiers::empty(),
            click_count: 1,
        })
        .is_none(),
        "letterbox clicks without UV must be ignored"
    );
    let up = map_host_surface_event_to_browser_msg(&HostSurfaceEvent::PointerUp {
        uv: Some([1.2, -0.1]),
        local,
        bounds,
        button: PointerButton::Secondary,
        modifiers: InputModifiers::empty(),
    });
    assert!(matches!(
        up,
        Some(TerminalBrowserMsg::BrowserSurfacePointer {
            u,
            v,
            button: BrowserMouseButton::Right,
            kind: BrowserPointerEventKind::Up,
            click_count: 1,
        }) if (u - 1.0).abs() < 1e-6 && v.abs() < 1e-6
    ));

    // Wheel orientation inversion: NanaUI -40.0 (scroll down) -> CDP +40.0
    let wheel = map_host_surface_event_to_browser_msg(&HostSurfaceEvent::Wheel {
        uv: Some([0.4, 0.6]),
        local,
        bounds,
        delta_x: 0.0,
        delta_y: -40.0,
        modifiers: InputModifiers::empty(),
    });
    assert!(matches!(
        wheel,
        Some(TerminalBrowserMsg::BrowserSurfaceWheel {
            u,
            v,
            delta_x,
            delta_y,
        }) if (u - 0.4).abs() < 1e-6
            && (v - 0.6).abs() < 1e-6
            && delta_x == 0.0
            && (delta_y - 40.0).abs() < 1e-6
    ));

    // Printable KeyDown is suppressed so TextInput handles typing without doubling
    assert!(!should_forward_browser_surface_key(
        "a",
        InputModifiers::empty()
    ));
    assert!(!should_forward_browser_surface_key(
        " ",
        InputModifiers::empty()
    ));
    let ctrl_mod = InputModifiers {
        control: true,
        ..InputModifiers::empty()
    };
    assert!(!should_forward_browser_surface_key("Control", ctrl_mod));
    assert!(should_forward_browser_surface_key(
        "Enter",
        InputModifiers::empty()
    ));
    assert!(should_forward_browser_surface_key(
        "Backspace",
        InputModifiers::empty()
    ));
    assert!(should_forward_browser_surface_key(
        "ArrowDown",
        InputModifiers::empty()
    ));
    assert!(should_forward_browser_surface_key("c", ctrl_mod));
    assert!(
        map_host_surface_event_to_browser_msg(&HostSurfaceEvent::KeyDown {
            key: LogicalKey("a".into()),
            modifiers: InputModifiers::empty(),
            repeat: false,
        })
        .is_none()
    );
    assert!(matches!(
        map_host_surface_event_to_browser_msg(&HostSurfaceEvent::KeyDown {
            key: LogicalKey("Enter".into()),
            modifiers: InputModifiers::empty().with_shift(),
            repeat: false,
        }),
        Some(TerminalBrowserMsg::BrowserSurfaceKey {
            ref key,
            shift: true,
            ctrl: false,
            alt: false,
            meta: false,
        }) if key == "Enter"
    ));
    assert!(matches!(
        map_host_surface_event_to_browser_msg(&HostSurfaceEvent::TextInput {
            text: String::from("你好世界"),
        }),
        Some(TerminalBrowserMsg::BrowserSurfaceText(ref s)) if s == "你好世界"
    ));

    // 2) Rapid wheel and text coalescing keeps queue bounded without flooding CDP
    let scope = BrowserScope {
        project_id: ProjectId::new("proj-1").expect("project"),
        conversation_id: ConversationId::new("task-1").expect("task"),
        tab_id: String::from("tab-1"),
    };
    let mut queue = VecDeque::new();
    push_coalesced_browser_surface_input(
        &mut queue,
        scope.clone(),
        PendingBrowserSurfaceInput::Wheel(BrowserSurfaceWheelInput {
            u: 0.2,
            v: 0.3,
            delta_x: 0.0,
            delta_y: 30.0,
        }),
    );
    push_coalesced_browser_surface_input(
        &mut queue,
        scope.clone(),
        PendingBrowserSurfaceInput::Wheel(BrowserSurfaceWheelInput {
            u: 0.25,
            v: 0.35,
            delta_x: 5.0,
            delta_y: 45.0,
        }),
    );
    push_coalesced_browser_surface_input(
        &mut queue,
        scope.clone(),
        PendingBrowserSurfaceInput::Text(String::from("he")),
    );
    push_coalesced_browser_surface_input(
        &mut queue,
        scope.clone(),
        PendingBrowserSurfaceInput::Text(String::from("llo")),
    );
    push_coalesced_browser_surface_input(
        &mut queue,
        scope.clone(),
        PendingBrowserSurfaceInput::Key(BrowserSurfaceKeyInput {
            key: String::from("Enter"),
            shift: false,
            ctrl: false,
            alt: false,
            meta: false,
        }),
    );
    assert_eq!(queue.len(), 3);
    assert!(matches!(
        &queue[0].1,
        PendingBrowserSurfaceInput::Wheel(w)
            if (w.u - 0.25).abs() < 1e-6
                && (w.v - 0.35).abs() < 1e-6
                && (w.delta_x - 5.0).abs() < 1e-6
                && (w.delta_y - 75.0).abs() < 1e-6
    ));
    assert!(matches!(
        &queue[1].1,
        PendingBrowserSurfaceInput::Text(s) if s == "hello"
    ));

    // 3) Mounted HostSurface viewport size tracking & offline message routing safety
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(2108).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    let snap_path = home.path().join("surface.png");
    let png_bytes = super::write_sample_png(&snap_path, 8, 4, &[200u8; 128]);
    app.select_tab(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Browser,
    )
    .expect("open browser pane");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .tools()
            .browser()
            .browser_available()
            .set(false);
        session
            .store
            .tools()
            .browser()
            .browser_tabs()
            .set(vec![crate::store::BrowserTabRow {
                key: String::from("proj-1:task-1:tab-1"),
                project_id: String::from("proj-1"),
                conversation_id: String::from("task-1"),
                tab_id: String::from("tab-1"),
                safe_url: String::from("https://example.test"),
                title: String::from("Surface Test"),
                control_label: String::from("代理控制"),
                is_human_control: false,
                lifecycle: 1,
                page_version: 1,
                target_count: 0,
                targets: Vec::new(),
                screenshot_artifact: snap_path.to_string_lossy().into_owned(),
            }]);
        session
            .store
            .tools()
            .browser()
            .active_browser_tab_key()
            .set(String::from("proj-1:task-1:tab-1"));
    }

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(TerminalBrowserMsg::BrowserSnapshotDecoded {
            tab_key: String::from("proj-1:task-1:tab-1"),
            artifact_path: snap_path.to_string_lossy().into_owned(),
            page_version: 1,
            modified_nanos: 1,
            len: png_bytes.len() as u64,
            slot: String::from("lilia.browser.surface.tab-1"),
            width: 8,
            height: 4,
            rgba: vec![200u8; 128],
        }),
    )
    .expect("decode browser snapshot");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session
                .store
                .tools()
                .browser()
                .browser_viewport_size()
                .get_untracked(),
            Some([8, 4])
        );
        assert!(
            session
                .targets
                .mounted_node_id(
                    document.context().world(),
                    crate::target_ids::BROWSER_VIEWPORT_SURFACE,
                )
                .is_some(),
            "interactive HostSurface must be mounted when viewport texture is ready"
        );
    }

    // Route all 4 surface messages while browser is offline (and with browser_available=true but no live backend)
    for available in [false, true] {
        {
            let session = app.window_session(WindowId::PRIMARY).expect("session");
            session
                .store
                .tools()
                .browser()
                .browser_available()
                .set(available);
        }
        for msg in [
            TerminalBrowserMsg::BrowserSurfacePointer {
                u: 0.5,
                v: 0.5,
                button: BrowserMouseButton::Left,
                kind: BrowserPointerEventKind::Down,
                click_count: 1,
            },
            TerminalBrowserMsg::BrowserSurfaceWheel {
                u: 0.5,
                v: 0.5,
                delta_x: 0.0,
                delta_y: 60.0,
            },
            TerminalBrowserMsg::BrowserSurfaceKey {
                key: String::from("Enter"),
                shift: false,
                ctrl: false,
                alt: false,
                meta: false,
            },
            TerminalBrowserMsg::BrowserSurfaceText(String::from("abc")),
        ] {
            app.process_desktop_message(
                WindowId::PRIMARY,
                document.context_mut(),
                None,
                DesktopMessage::from(msg),
            )
            .expect("surface message must never panic or fail hard offline");
        }
    }
}

#[test]
fn us04_non_fatal_approval_denial_streams_resumed_turn_without_cancel_toast() {
    use crate::messages::{ConversationMsg, DesktopMessage};

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(2109).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    let conversation_id = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .conversation()
            .live()
            .generating_conversation_ids()
            .set(vec![String::from("task-us04")]);
        let mut streams = std::collections::BTreeMap::new();
        streams.insert(
            String::from("task-us04"),
            crate::store::LiveConversationStreamState::empty("task-us04"),
        );
        session
            .store
            .conversation()
            .live()
            .live_streams()
            .set(streams);
        session
            .store
            .shell()
            .active_conversation_id()
            .set(String::from("task-us04"));
        String::from("task-us04")
    };

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::StreamStatusNote {
            conversation_id: conversation_id.clone(),
            note: String::from("已拒绝本次调用，代理将继续调整方案..."),
        }),
    )
    .expect("stream status");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::StreamTextDelta {
            conversation_id: conversation_id.clone(),
            delta: String::from("好的，改用只读方式完成。"),
        }),
    )
    .expect("stream delta");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            session
                .store
                .conversation()
                .live()
                .generating_conversation_ids()
                .get_untracked()
                .iter()
                .any(|id| id == "task-us04")
        );
        assert_eq!(
            session
                .store
                .conversation()
                .live()
                .live_streams()
                .get_untracked()
                .get("task-us04")
                .map(|s| s.reply_text.as_str()),
            Some("好的，改用只读方式完成。")
        );
    }

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::TurnFinished {
            conversation_id,
            status_note: Some(String::from("本轮回复已完成")),
            error: None,
            cancelled: false,
            completed_cleanly: true,
        }),
    )
    .expect("turn finished cleanly after denial pivot");

    let session = app.window_session(WindowId::PRIMARY).expect("session");
    assert!(
        session
            .store
            .conversation()
            .live()
            .generating_conversation_ids()
            .get_untracked()
            .is_empty()
    );
    assert_ne!(
        session.store.shell().toast_message().get_untracked(),
        "已停止生成",
        "non-fatal denial completion must not report cancellation"
    );
}

#[test]
fn multi_session_parallel_streams_and_unread_badges_isolate_and_clear_on_select() {
    use crate::messages::{ConversationMsg, DesktopMessage};
    use crate::store::{LiveConversationStreamState, WorkbenchStoreStoreFields};
    use lilia_harness::LiliaMode;
    use nana_ui::runtime::DocumentId;

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let proj = runtime.create_project("proj", None).expect("project");
    let conversation_a = runtime
        .create_conversation(Some(&proj.id), "Task A")
        .expect("task a");
    let conversation_b = runtime
        .create_conversation(Some(&proj.id), "Task B")
        .expect("task b");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(2110).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    app.select_conversation(
        WindowId::PRIMARY,
        document.context_mut(),
        conversation_b.id.as_str(),
    )
    .expect("select B");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .conversation()
            .live()
            .generating_conversation_ids()
            .set(vec![
                conversation_a.id.as_str().to_owned(),
                conversation_b.id.as_str().to_owned(),
            ]);
        let mut streams = std::collections::BTreeMap::new();
        streams.insert(
            conversation_a.id.as_str().to_owned(),
            LiveConversationStreamState::empty(conversation_a.id.as_str().to_owned()),
        );
        streams.insert(
            conversation_b.id.as_str().to_owned(),
            LiveConversationStreamState::empty(conversation_b.id.as_str().to_owned()),
        );
        session
            .store
            .conversation()
            .live()
            .live_streams()
            .set(streams);
    }

    // Stream tool + text deltas to both Conversation A (background) and Conversation B (active) concurrently.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::StreamToolCallStarted {
            conversation_id: conversation_a.id.as_str().to_owned(),
            call_id: String::from("call-a1"),
            tool_name: String::from("read_file"),
            summary: String::from("read_file: src/main.rs"),
        }),
    )
    .expect("tool start A");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::StreamTextDelta {
            conversation_id: conversation_b.id.as_str().to_owned(),
            delta: String::from("Reply B"),
        }),
    )
    .expect("text delta B");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::TurnFinished {
            conversation_id: conversation_a.id.as_str().to_owned(),
            status_note: Some(String::from("本轮回复已完成")),
            error: None,
            cancelled: false,
            completed_cleanly: true,
        }),
    )
    .expect("finish A while viewing B");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let conv = session.store.conversation();
        assert_eq!(
            conv.live().generating_conversation_ids().get_untracked(),
            vec![conversation_b.id.as_str().to_owned()]
        );
        assert!(
            conv.live()
                .unread_conversation_ids()
                .get_untracked()
                .iter()
                .any(|id| id == conversation_a.id.as_str())
        );
        assert_eq!(
            conv.live()
                .live_streams()
                .get_untracked()
                .get(conversation_b.id.as_str())
                .map(|s| s.reply_text.as_str()),
            Some("Reply B")
        );
    }

    // Selecting Conversation A clears its unread indicator.
    app.select_conversation(
        WindowId::PRIMARY,
        document.context_mut(),
        conversation_a.id.as_str(),
    )
    .expect("select A");
    let session = app.window_session(WindowId::PRIMARY).expect("session");
    assert!(
        !session
            .store
            .conversation()
            .live()
            .unread_conversation_ids()
            .get_untracked()
            .iter()
            .any(|id| id == conversation_a.id.as_str())
    );
}

#[test]
fn decode_image_rgba8_bytes_supports_png_jpeg_webp_and_gif() {
    use image::{ImageFormat, Rgba, RgbaImage};
    use std::io::Cursor;

    let mut img = RgbaImage::new(2, 2);
    img.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
    img.put_pixel(1, 0, Rgba([0, 255, 0, 255]));
    img.put_pixel(0, 1, Rgba([0, 0, 255, 255]));
    img.put_pixel(1, 1, Rgba([255, 255, 255, 255]));
    let dyn_img = image::DynamicImage::ImageRgba8(img);

    for fmt in [
        ImageFormat::Png,
        ImageFormat::Jpeg,
        ImageFormat::WebP,
        ImageFormat::Gif,
    ] {
        let mut buf = Vec::new();
        let write_img = if fmt == ImageFormat::Jpeg {
            image::DynamicImage::ImageRgb8(dyn_img.to_rgb8())
        } else {
            dyn_img.clone()
        };
        write_img
            .write_to(&mut Cursor::new(&mut buf), fmt)
            .expect("encode test image");
        let (w, h, rgba) =
            crate::app::turn::decode_image_rgba8_bytes(&buf).expect("decode test image");
        assert_eq!((w, h), (2, 2));
        assert_eq!(rgba.len(), 2 * 2 * 4);
    }
}

#[test]
fn conversation_search_and_four_tier_permission_mode_work_cleanly() {
    use crate::store::{
        lilia_permission_mode_key, parse_lilia_permission_mode, permission_mode_label_zh,
    };
    use lilia_harness::LiliaPermissionMode;

    for (key, expected_mode, expected_label) in [
        ("ask", LiliaPermissionMode::Ask, "默认询问"),
        ("full", LiliaPermissionMode::AutoEdit, "自动编辑"),
        ("bypass", LiliaPermissionMode::Bypass, "跳过权限确认"),
        ("read_only", LiliaPermissionMode::ReadOnly, "只读"),
    ] {
        let parsed = parse_lilia_permission_mode(key);
        assert_eq!(parsed, expected_mode);
        assert_eq!(lilia_permission_mode_key(parsed), key);
        assert_eq!(permission_mode_label_zh(key), expected_label);
    }

    let entries = vec![
        crate::timeline::TimelineEntryRow::user("u1", "Fix Cargo.toml"),
        crate::timeline::TimelineEntryRow::reply("r1", "Updated dependencies cleanly."),
    ];
    assert_eq!(
        crate::app::turn::search_matches_for_entries(&entries, "cargo"),
        vec![String::from("u1")]
    );
    assert_eq!(
        crate::app::turn::search_matches_for_entries(&entries, "dependencies"),
        vec![String::from("r1")]
    );
    assert!(crate::app::turn::search_matches_for_entries(&entries, "   ").is_empty());
}

#[test]
fn wave2_cold_start_guard_and_unscoped_new_conversation_behavior() {
    let home = tempfile::tempdir().expect("tempdir");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(8101).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    // No user project opened -> NEW_CONVERSATION binds to the built-in default workspace backed by $LILIA_HOME/workspace.
    app.dispatch_window_action(
        WindowId::PRIMARY,
        document.context_mut(),
        &ActionId::new(ACTION_NEW_CONVERSATION),
    )
    .expect("new default-workspace task");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(session.store.shell().projects().len(), 1);
        assert_eq!(
            session.store.shell().projects().get_untracked()[0].id,
            lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID
        );
        assert_eq!(
            session.store.shell().projects().get_untracked()[0].workspace_path,
            home.path().join("workspace").display().to_string()
        );
        assert_eq!(session.store.shell().conversations().len(), 1);
        assert_eq!(
            session.store.shell().active_project_id().get_untracked(),
            lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID
        );
        assert_eq!(
            session.store.shell().conversations().get_untracked()[0].project_id,
            lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID
        );

        // Simulate cold start before background provider sync completes.
        session.store.shell().providers_initialized().set(false);
        session.store.settings().provider_ready().set(false);
        session
            .store
            .conversation()
            .composer()
            .draft_prompt()
            .set(String::from("hello during cold start"));
    }

    // Should NOT error while providers are still initializing; shows non-blocking toast instead.
    app.submit_prompt(WindowId::PRIMARY, document.context_mut())
        .expect("cold start submit should not hard-error before init completes");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.shell().toast_visible().get_untracked());
        assert!(
            session
                .store
                .shell()
                .toast_message()
                .get_untracked()
                .contains("初始化")
        );

        // Once initialized with no provider configured, submit must report missing provider cleanly.
        session.store.shell().providers_initialized().set(true);
    }
    let err = app
        .submit_prompt(WindowId::PRIMARY, document.context_mut())
        .expect_err("submit after init with no provider should error");
    assert!(err.to_string().contains("尚未配置模型服务"));

    // Default workspace project cannot be deleted or archived via desktop actions.
    app.delete_project(
        WindowId::PRIMARY,
        document.context_mut(),
        lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID,
    )
    .expect("guard delete default workspace");
    app.toggle_archive_project(
        WindowId::PRIMARY,
        document.context_mut(),
        lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID,
    )
    .expect("guard archive default workspace");
    let session = app.window_session(WindowId::PRIMARY).expect("session");
    assert_eq!(session.store.shell().projects().len(), 1);
    assert!(
        session
            .store
            .shell()
            .archived_project_ids()
            .get_untracked()
            .is_empty()
    );
}

#[test]
fn wave2_drafts_and_queued_prompts_persist_and_cleanup_orphaned_attachments() {
    let home = tempfile::tempdir().expect("tempdir");
    let att_dir = crate::composer::attachments_dir(home.path());
    std::fs::create_dir_all(&att_dir).expect("create attachments dir");
    let kept_file = att_dir.join("kept-note.txt");
    let orphan_file = att_dir.join("orphan-temp.txt");

    let conversation_id = {
        let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
        let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
        let doc_id = DocumentId::new(8102).expect("doc id");
        let mut document = super::open_document(doc_id);
        app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
            .expect("mount");
        app.dispatch_window_action(
            WindowId::PRIMARY,
            document.context_mut(),
            &ActionId::new(ACTION_NEW_CONVERSATION),
        )
        .expect("new task");

        std::fs::write(&kept_file, b"keep me").expect("write kept");
        let tid = {
            let session = app.window_session(WindowId::PRIMARY).expect("session");
            let tid = session
                .store
                .shell()
                .active_conversation_id()
                .get_untracked();
            session
                .store
                .conversation()
                .composer()
                .composer_attachments()
                .set(vec![crate::store::ComposerAttachmentRow {
                    id: String::from("att-kept"),
                    filename: String::from("kept-note.txt"),
                    mime_type: String::from("text/plain"),
                    stored_path: kept_file.to_string_lossy().into_owned(),
                    size_bytes: 7,
                    is_image: false,
                    width: None,
                    height: None,
                }]);
            session
                .store
                .conversation()
                .composer()
                .draft_prompt()
                .set(String::from("queued follow-up"));
            tid
        };
        app.enqueue_active_composer_prompt(WindowId::PRIMARY, document.context_mut())
            .expect("enqueue active composer prompt");
        app.process_desktop_message(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            crate::messages::DesktopMessage::from(
                crate::messages::ConversationMsg::DraftPromptChanged(String::from(
                    "persisted draft body",
                )),
            ),
        )
        .expect("update draft prompt");
        app.persist_drafts_sync();
        tid
    };

    std::fs::write(&orphan_file, b"delete orphan").expect("write orphan");
    let drafts_path = home.path().join("view-state").join("drafts.json");
    assert!(drafts_path.is_file(), "drafts.json must be persisted");

    // Reopening cleans up orphan_file (not referenced by drafts/queue) while keeping kept_file and restoring draft+queue.
    let runtime2 = reopen_runtime(home.path(), LiliaMode::Standard);
    let mut app2 = LiliaDesktopApp::from_harness(runtime2).expect("app2");
    app2.wait_for_attachment_cleanup();
    let doc2_id = DocumentId::new(8103).expect("doc2 id");
    let mut document2 = super::open_document(doc2_id);
    app2.mount_window(WindowId::PRIMARY, document2.context_mut(), doc2_id)
        .expect("mount2");

    assert!(
        kept_file.exists(),
        "draft-referenced attachment must survive cleanup"
    );
    assert!(
        !orphan_file.exists(),
        "orphaned un-sent attachment must be removed"
    );

    let session2 = app2.window_session(WindowId::PRIMARY).expect("session2");
    assert_eq!(
        session2
            .store
            .shell()
            .active_conversation_id()
            .get_untracked(),
        conversation_id
    );
    assert_eq!(
        session2
            .store
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked(),
        "persisted draft body"
    );
    let restored_queue: Vec<String> = session2
        .store
        .conversation()
        .composer()
        .queued_prompts()
        .get_untracked()
        .into_iter()
        .map(|q| q.prompt)
        .collect();
    assert_eq!(restored_queue, vec![String::from("queued follow-up")]);
}

#[test]
fn an_unreadable_conversation_keeps_its_draft_and_the_attachments_of_its_history() {
    let home = tempfile::tempdir().expect("tempdir");
    let att_dir = crate::composer::attachments_dir(home.path());
    std::fs::create_dir_all(&att_dir).expect("attachments dir");
    let sent = att_dir.join("sent-note.txt");
    let unused = att_dir.join("unused-note.txt");
    std::fs::write(&sent, b"sent").expect("sent file");
    std::fs::write(&unused, b"unused").expect("unused file");

    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let conversation = runtime
        .create_conversation(None, "Broken later")
        .expect("task");
    let session = runtime
        .ensure_conversation_session(&conversation.id)
        .expect("session");
    let message = serde_json::from_value(serde_json::json!({
        "role": "user",
        "content": "Read sent-note.txt",
    }))
    .expect("message");
    runtime
        .engine()
        .append_session_history(&session.session_id, vec![message], Vec::new(), false)
        .expect("history");
    let mut drafts = crate::app::PersistedDraftsState::default();
    drafts.conversation_drafts.insert(
        conversation.id.as_str().to_owned(),
        (String::from("half written"), Vec::new()),
    );
    crate::app::write_drafts_to_home(home.path(), &drafts).expect("drafts");
    drop(runtime);

    let start = || {
        let runtime = reopen_runtime(home.path(), LiliaMode::Standard);
        let app = LiliaDesktopApp::from_harness(runtime).expect("app");
        app.wait_for_attachment_cleanup();
        let drafts = crate::app::read_drafts_from_home(home.path());
        assert_eq!(
            drafts.conversation_drafts[conversation.id.as_str()].0,
            "half written"
        );
        assert!(sent.exists());
        app
    };
    drop(start());
    assert!(
        !unused.exists(),
        "cleanup works while everything is readable"
    );

    let app = start();
    app.harness_read()
        .product_store()
        .db()
        .lock()
        .execute("UPDATE conversations SET revision = 0", [])
        .expect("break the row");
    drop(app);
    std::fs::write(&unused, b"unused").expect("unused file");

    let app = start();
    assert!(unused.exists(), "the row may be readable again later");
    assert!(
        app.harness_read()
            .list_conversations()
            .expect("list")
            .is_empty()
    );
}

#[test]
fn wave2_queued_prompt_executes_slash_command_on_dequeue() {
    let home = tempfile::tempdir().expect("tempdir");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(8104).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    app.dispatch_window_action(
        WindowId::PRIMARY,
        document.context_mut(),
        &ActionId::new(ACTION_NEW_CONVERSATION),
    )
    .expect("new task");
    let conversation_id = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .shell()
        .active_conversation_id()
        .get_untracked();

    assert!(
        !app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .conversation()
            .composer()
            .plan_mode_enabled()
            .get_untracked()
    );
    app.dispatch_queued_prompt_sync(
        WindowId::PRIMARY,
        document.context_mut(),
        &conversation_id,
        crate::store::QueuedPromptItem {
            id: String::from("q1"),
            prompt: String::from("/plan"),
            attachments: Vec::new(),
            editor: None,
        },
    )
    .expect("dispatch queued /plan");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .conversation()
            .composer()
            .plan_mode_enabled()
            .get_untracked(),
        "queued /plan must execute slash command on dequeue"
    );
}

#[test]
fn wave2_at_file_mention_quotes_and_expands_paths_with_spaces() {
    let ws = tempfile::tempdir().expect("ws");
    let spaced_dir = ws.path().join("docs notes");
    std::fs::create_dir_all(&spaced_dir).expect("mkdir");
    let spaced_file = spaced_dir.join("design spec.md");
    std::fs::write(&spaced_file, "# Design Spec\nLine 2\n").expect("write");

    let token = crate::composer::format_mention_token("docs notes/design spec.md");
    assert_eq!(token, "@\"docs notes/design spec.md\"");

    let applied = crate::composer::apply_mention_selection(
        "review @\"docs notes/des",
        "docs notes/design spec.md",
    );
    assert_eq!(applied, "review @\"docs notes/design spec.md\" ");

    let expanded = crate::composer::expand_workspace_mentions(
        "Please inspect @\"docs notes/design spec.md\" carefully.",
        Some(ws.path()),
    );
    assert!(
        expanded.contains("<file path=\"docs notes/design spec.md\">")
            && expanded.contains("# Design Spec"),
        "expected quoted space path mention to expand: {expanded}"
    );
}

#[test]
fn wave2_approval_denial_reason_scoped_rule_and_diff_parsing() {
    let (cmd_prefix, path_glob) = crate::app::turn::extract_approval_rule_scope(
        "terminal.exec",
        "执行命令: cargo test --locked -p lilia-desktop",
        None,
    );
    assert_eq!(cmd_prefix.as_deref(), Some("cargo test"));
    assert_eq!(path_glob, None);

    let (json_cmd, json_glob) = crate::app::turn::extract_approval_rule_scope(
        "terminal.exec",
        "{\"command\":\"git status --short\"}",
        None,
    );
    assert_eq!(json_cmd.as_deref(), Some("git status"));
    assert_eq!(json_glob, None);

    let (cmd_prefix2, path_glob2) = crate::app::turn::extract_approval_rule_scope(
        "workspace.write_file",
        "写入 apps/desktop/src/app/turn.rs",
        None,
    );
    assert_eq!(cmd_prefix2, None);
    assert_eq!(path_glob2.as_deref(), Some("apps/desktop/src/app/**"));

    let (dir_cmd, dir_glob) = crate::app::turn::extract_approval_rule_scope(
        "workspace.create_dir",
        "{\"path\":\"apps/desktop/src/new_dir\"}",
        None,
    );
    assert_eq!(dir_cmd, None);
    assert_eq!(dir_glob.as_deref(), Some("apps/desktop/src/**"));

    let (rename_cmd, rename_glob) = crate::app::turn::extract_approval_rule_scope(
        "workspace.rename_path",
        "重命名 apps/desktop/src/old.rs",
        None,
    );
    assert_eq!(rename_cmd, None);
    assert_eq!(rename_glob.as_deref(), Some("apps/desktop/src/**"));

    let (del_cmd, del_glob) = crate::app::turn::extract_approval_rule_scope(
        "workspace.delete_dir",
        "删除目录 apps/desktop/tmp_dir/sub",
        None,
    );
    assert_eq!(del_cmd, None);
    assert_eq!(del_glob.as_deref(), Some("apps/desktop/tmp_dir/**"));
}

#[test]
fn wave2_streaming_delta_coalescing_batches_tokens_within_frame_budget() {
    let home = tempfile::tempdir().expect("tempdir");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(8105).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    app.dispatch_window_action(
        WindowId::PRIMARY,
        document.context_mut(),
        &ActionId::new(ACTION_NEW_CONVERSATION),
    )
    .expect("new task");

    let conversation_id = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let tid = session
            .store
            .shell()
            .active_conversation_id()
            .get_untracked();
        session
            .store
            .conversation()
            .live()
            .generating_conversation_ids()
            .set(vec![tid.clone()]);
        tid
    };

    // First delta flushes (no prior flush); subsequent rapid deltas within 33ms must coalesce.
    app.handle_stream_text_delta(
        WindowId::PRIMARY,
        document.context_mut(),
        &conversation_id,
        "Hello",
    )
    .expect("delta 1");
    app.hold_stream_flush();
    app.handle_stream_text_delta(
        WindowId::PRIMARY,
        document.context_mut(),
        &conversation_id,
        " ",
    )
    .expect("delta 2");
    app.handle_stream_text_delta(
        WindowId::PRIMARY,
        document.context_mut(),
        &conversation_id,
        "World",
    )
    .expect("delta 3");
    app.handle_stream_reasoning_delta(
        WindowId::PRIMARY,
        document.context_mut(),
        &conversation_id,
        "think-step",
    )
    .expect("reasoning delta");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let streams = session
            .store
            .conversation()
            .live()
            .live_streams()
            .get_untracked();
        assert_eq!(
            streams.get(&conversation_id).map(|s| s.reply_text.as_str()),
            Some("Hello"),
            "rapid tokens within 33ms must stay buffered instead of flushing every token"
        );
        assert!(
            app.has_pending_stream_flush(),
            "flush deadline must be scheduled"
        );
    }

    app.flush_pending_stream_deltas(WindowId::PRIMARY, document.context_mut())
        .expect("flush pending");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let streams = session
            .store
            .conversation()
            .live()
            .live_streams()
            .get_untracked();
        let state = streams.get(&conversation_id).expect("stream state");
        assert_eq!(state.reply_text, "Hello World");
        assert_eq!(state.reasoning_text, "think-step");
    }
}

#[test]
fn wave2_conversation_pin_archive_move_project_and_project_pin_archive_persist() {
    let home = tempfile::tempdir().expect("tempdir");
    let proj_a_dir = home.path().join("proj-a");
    let proj_b_dir = home.path().join("proj-b");
    std::fs::create_dir_all(&proj_a_dir).expect("mkdir a");
    std::fs::create_dir_all(&proj_b_dir).expect("mkdir b");

    let (proj_a_id, proj_b_id, pinned_conversation_id, archived_conversation_id) = {
        let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
        let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
        let doc_id = DocumentId::new(8106).expect("doc id");
        let mut document = super::open_document(doc_id);
        app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
            .expect("mount");

        app.open_project_folder(
            WindowId::PRIMARY,
            document.context_mut(),
            proj_a_dir.to_str().unwrap(),
        )
        .expect("open a");
        let pa = app
            .window_session(WindowId::PRIMARY)
            .unwrap()
            .store
            .shell()
            .active_project_id()
            .get_untracked();
        app.open_project_folder(
            WindowId::PRIMARY,
            document.context_mut(),
            proj_b_dir.to_str().unwrap(),
        )
        .expect("open b");
        let pb = app
            .window_session(WindowId::PRIMARY)
            .unwrap()
            .store
            .shell()
            .active_project_id()
            .get_untracked();
        app.new_conversation_in_project(WindowId::PRIMARY, document.context_mut(), &pa)
            .expect("task 1 in a");
        let tid_pinned = app
            .window_session(WindowId::PRIMARY)
            .unwrap()
            .store
            .shell()
            .active_conversation_id()
            .get_untracked();
        app.harness_read()
            .rename_conversation(
                &ConversationId::new(&tid_pinned).expect("task id"),
                "Pinned task",
            )
            .expect("name task 1");
        app.new_conversation_in_project(WindowId::PRIMARY, document.context_mut(), &pa)
            .expect("task 2 in a");
        let tid_archived = app
            .window_session(WindowId::PRIMARY)
            .unwrap()
            .store
            .shell()
            .active_conversation_id()
            .get_untracked();

        app.toggle_pin_conversation(WindowId::PRIMARY, document.context_mut(), &tid_pinned)
            .expect("pin task");
        app.toggle_archive_conversation(WindowId::PRIMARY, document.context_mut(), &tid_archived)
            .expect("archive task");
        app.move_conversation_to_project(
            WindowId::PRIMARY,
            document.context_mut(),
            &tid_pinned,
            &pb,
        )
        .expect("move task to b");
        app.toggle_pin_project(WindowId::PRIMARY, document.context_mut(), &pb)
            .expect("pin project b");
        app.toggle_archive_project(WindowId::PRIMARY, document.context_mut(), &pa)
            .expect("archive project a");
        (pa, pb, tid_pinned, tid_archived)
    };

    let runtime2 = reopen_runtime(home.path(), LiliaMode::Standard);
    let mut app2 = LiliaDesktopApp::from_harness(runtime2).expect("app2");
    let doc2_id = DocumentId::new(8107).expect("doc2 id");
    let mut document2 = super::open_document(doc2_id);
    app2.mount_window(WindowId::PRIMARY, document2.context_mut(), doc2_id)
        .expect("mount2");
    let shell2 = app2
        .window_session(WindowId::PRIMARY)
        .unwrap()
        .store
        .shell();
    assert!(
        shell2
            .pinned_conversation_ids()
            .get_untracked()
            .contains(&pinned_conversation_id)
    );
    assert!(
        shell2
            .archived_conversation_ids()
            .get_untracked()
            .contains(&archived_conversation_id)
    );
    assert!(
        shell2
            .pinned_project_ids()
            .get_untracked()
            .contains(&proj_b_id)
    );
    assert!(
        shell2
            .archived_project_ids()
            .get_untracked()
            .contains(&proj_a_id)
    );
    let moved_conversation = shell2
        .conversations()
        .get_untracked()
        .into_iter()
        .find(|t| t.id == pinned_conversation_id)
        .expect("task exists");
    assert_eq!(moved_conversation.project_id, proj_b_id);
}

#[test]
fn wave2_cross_conversation_message_search_markdown_export_system_theme_and_prompt_history() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback mock");
    let addr = listener.local_addr().expect("local addr");
    let server_handle = std::thread::spawn(move || {
        use std::io::{Read, Write};
        for idx in 0..2 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut header_end = None;
            let mut content_length = 0usize;
            while raw.len() < 1024 * 1024 {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        raw.extend_from_slice(&chunk[..n]);
                        if header_end.is_none()
                            && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            let end = pos + 4;
                            header_end = Some(end);
                            let headers = String::from_utf8_lossy(&raw[..pos]);
                            for line in headers.lines() {
                                if let Some((name, value)) = line.split_once(':')
                                    && name.trim().eq_ignore_ascii_case("content-length")
                                    && let Ok(len) = value.trim().parse::<usize>()
                                {
                                    content_length = len;
                                }
                            }
                        }
                        if let Some(end) = header_end
                            && raw.len() >= end + content_length
                        {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let reply_text = if idx == 0 {
                "First reply with photon_flux_42"
            } else {
                "Regenerated clean reply"
            };
            let body = serde_json::json!({
                "id": format!("chatcmpl-wave2-{idx}"),
                "object": "chat.completion",
                "model": "mock-model",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": reply_text },
                    "finish_reason": "stop"
                }],
                "usage": { "prompt_tokens": 5, "completion_tokens": 4, "total_tokens": 9 }
            })
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Write);
        }
    });

    let home = tempfile::tempdir().expect("tempdir");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let profile = lilia_harness::LiliaProviderProfile {
        id: String::from("mock-wave2"),
        label: String::from("Mock Wave2"),
        protocol_family: String::from("openai.chat-completions"),
        endpoint: format!("http://{addr}/v1"),
        model: String::from("mock-model"),
        credential_key: String::new(),
        is_default: true,
        models: Vec::new(),
        proxy_url: None,
        custom_headers: std::collections::BTreeMap::new(),
        context_window_override: None,
        model_limits: Default::default(),
        ..Default::default()
    };
    runtime
        .save_provider_profile_with_secret(profile, None)
        .expect("register mock provider");

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(8108).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    app.dispatch_window_action(
        WindowId::PRIMARY,
        document.context_mut(),
        &ActionId::new(ACTION_NEW_CONVERSATION),
    )
    .expect("new task");
    let conversation_id = app
        .window_session(WindowId::PRIMARY)
        .unwrap()
        .store
        .shell()
        .active_conversation_id()
        .get_untracked();
    app.window_session(WindowId::PRIMARY)
        .unwrap()
        .store
        .conversation()
        .composer()
        .draft_prompt()
        .set(String::from("unique needle photon_flux_42 inside message"));
    app.submit_prompt(WindowId::PRIMARY, document.context_mut())
        .expect("submit initial turn");

    // TimelineRetry must regenerate without appending a duplicate user message.
    let retry_row_id = {
        let entries = app
            .window_session(WindowId::PRIMARY)
            .unwrap()
            .store
            .conversation()
            .timeline()
            .timeline_entries()
            .get_untracked();
        entries
            .into_iter()
            .find(|e| e.user_turn_index.is_some())
            .expect("entry with user_turn_index")
            .id
    };
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        crate::messages::ConversationMsg::TimelineRetry(retry_row_id).into(),
    )
    .expect("timeline retry");
    let parsed_tid = lilia_harness::ConversationId::new(&conversation_id).unwrap();
    let msgs = app
        .harness()
        .conversation_messages(&parsed_tid)
        .expect("task messages");
    let user_msg_count = msgs
        .iter()
        .filter(|m| m.role == lilia_harness::AgentRole::User)
        .count();
    assert_eq!(
        user_msg_count, 1,
        "TimelineRetry must regenerate without appending duplicate user message"
    );
    let _ = server_handle.join();

    let md = crate::app::turn::build_markdown_export_from_entries(
        "Demo Chat",
        &[
            crate::timeline::TimelineEntryRow::user("u1", "Question?"),
            crate::timeline::TimelineEntryRow::reply("r1", "Answer!"),
        ],
    );
    assert!(md.contains("# Demo Chat") && md.contains("## 用户") && md.contains("## 助手"));

    // Theme "system" atomic persistence + OS appearance sync
    app.set_theme_preference(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::app::ThemePreference::System,
    )
    .expect("set system theme");
    assert_eq!(
        std::fs::read_to_string(home.path().join("appearance.theme"))
            .unwrap()
            .trim(),
        "system"
    );
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        crate::messages::ShellMsg::SystemAppearanceChanged(
            nana_ui_platform::SystemAppearance::Light,
        )
        .into(),
    )
    .expect("os light");
    assert_eq!(app.appearance(), nana_ui::theme::ThemeAppearance::Light);
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        crate::messages::ShellMsg::SystemAppearanceChanged(
            nana_ui_platform::SystemAppearance::Dark,
        )
        .into(),
    )
    .expect("os dark");
    assert_eq!(app.appearance(), nana_ui::theme::ThemeAppearance::Dark);

    // Prompt history recall Up/Down
    app.window_session(WindowId::PRIMARY)
        .unwrap()
        .store
        .conversation()
        .composer()
        .draft_prompt()
        .set(String::new());
    app.record_prompt_history("first prompt");
    app.record_prompt_history("second prompt");
    assert!(
        app.try_navigate_prompt_history(WindowId::PRIMARY, document.context_mut(), true)
            .unwrap()
    );
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .unwrap()
            .store
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked(),
        "second prompt"
    );
    assert!(
        app.try_navigate_prompt_history(WindowId::PRIMARY, document.context_mut(), true)
            .unwrap()
    );
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .unwrap()
            .store
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked(),
        "first prompt"
    );
    assert!(
        app.try_navigate_prompt_history(WindowId::PRIMARY, document.context_mut(), false)
            .unwrap()
    );
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .unwrap()
            .store
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked(),
        "second prompt"
    );
}

#[test]
fn wave2_files_multi_tab_dirty_guards_and_project_stash_preservation() {
    use crate::messages::{CodingMsg, DesktopMessage};
    use crate::store::WorkbenchTab;

    let home = tempfile::tempdir().expect("temp home");
    let proj_a = tempfile::tempdir().expect("temp proj a");
    let proj_b = tempfile::tempdir().expect("temp proj b");
    std::fs::write(proj_a.path().join("a.rs"), "pub fn a() -> i32 { 1 }\n").expect("write a.rs");
    std::fs::write(proj_a.path().join("b.rs"), "pub fn b() -> i32 { 2 }\n").expect("write b.rs");
    std::fs::write(proj_b.path().join("other.rs"), "pub fn other() {}\n").expect("write other.rs");

    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(2201).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.set_viewport_size(1440.0, 900.0);

    app.open_project_folder(
        WindowId::PRIMARY,
        document.context_mut(),
        &proj_b.path().to_string_lossy(),
    )
    .expect("open proj b");
    let proj_b_id = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .shell()
        .active_project_id()
        .get_untracked();

    app.open_project_folder(
        WindowId::PRIMARY,
        document.context_mut(),
        &proj_a.path().to_string_lossy(),
    )
    .expect("open proj a");
    let proj_a_id = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .shell()
        .active_project_id()
        .get_untracked();

    app.open_activity_detail(
        WindowId::PRIMARY,
        document.context_mut(),
        WorkbenchTab::Files,
        None,
    )
    .expect("open files panel");
    app.select_workspace_file(WindowId::PRIMARY, document.context_mut(), "a.rs")
        .expect("open a.rs");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::ReplaceSelectedFileContent(String::from(
            "pub fn a() -> i32 { 11 }\n",
        ))),
    )
    .expect("edit a.rs");

    app.select_workspace_file(WindowId::PRIMARY, document.context_mut(), "b.rs")
        .expect("open b.rs");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::ReplaceSelectedFileContent(String::from(
            "pub fn b() -> i32 { 22 }\n",
        ))),
    )
    .expect("edit b.rs");

    // Switching back to a.rs must preserve its unsaved edit buffer.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::ActivateWorkspaceTab(String::from("a.rs"))),
    )
    .expect("activate a.rs tab");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let tools = session.store.tools();
        assert_eq!(tools.files().open_files().len(), 2);
        assert_eq!(tools.files().selected_file_path().get_untracked(), "a.rs");
        assert_eq!(
            tools.files().selected_file_content().get_untracked(),
            "pub fn a() -> i32 { 11 }\n"
        );
        assert!(tools.files().selected_file_dirty().get_untracked());
    }

    // Closing dirty tab opens inline guard instead of dropping edits.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::CloseWorkspaceTab(String::from("a.rs"))),
    )
    .expect("close dirty tab");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tools()
            .files()
            .pending_close_dirty_tab()
            .get_untracked(),
        "a.rs"
    );
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::CancelCloseDirtyTab),
    )
    .expect("cancel close dirty tab");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tools()
            .files()
            .pending_close_dirty_tab()
            .get_untracked()
            .is_empty()
    );
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::ConfirmCloseDirtyTab {
            path: String::from("a.rs"),
            save: true,
        }),
    )
    .expect("save and close a.rs");
    assert_eq!(
        std::fs::read_to_string(proj_a.path().join("a.rs")).expect("read a.rs"),
        "pub fn a() -> i32 { 11 }\n"
    );
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tools()
            .files()
            .open_files()
            .len(),
        1
    );

    // Switching project stashes dirty b.rs and restores it upon return.
    app.select_project(WindowId::PRIMARY, document.context_mut(), &proj_b_id)
        .expect("switch to proj b");
    assert_ne!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tools()
            .files()
            .selected_file_path()
            .get_untracked(),
        "b.rs"
    );
    app.select_project(WindowId::PRIMARY, document.context_mut(), &proj_a_id)
        .expect("switch back to proj a");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let tools = session.store.tools();
        assert_eq!(tools.files().selected_file_path().get_untracked(), "b.rs");
        assert_eq!(
            tools.files().selected_file_content().get_untracked(),
            "pub fn b() -> i32 { 22 }\n"
        );
        assert!(tools.files().selected_file_dirty().get_untracked());
    }

    // RequestCloseFilesPanel prompts while dirty and SaveAllDirtyWorkspaceFiles closes after saving.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::RequestCloseFilesPanel),
    )
    .expect("request close files panel");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            session
                .store
                .tools()
                .files()
                .pending_close_panel_confirm()
                .get_untracked()
        );
        assert!(session.store.shell().inspector_visible().get_untracked());
    }
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::SaveAllDirtyWorkspaceFiles {
            close_panel_after: true,
        }),
    )
    .expect("save all dirty and close panel");
    document.flush(viewport, &mut shaper).expect("layout flush");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            !session
                .store
                .tools()
                .files()
                .pending_close_panel_confirm()
                .get_untracked()
        );
        assert!(!session.store.shell().inspector_visible().get_untracked());
        assert!(
            !session
                .store
                .tools()
                .files()
                .selected_file_dirty()
                .get_untracked()
        );
    }
    assert_eq!(
        std::fs::read_to_string(proj_a.path().join("b.rs")).expect("read b.rs"),
        "pub fn b() -> i32 { 22 }\n"
    );
}

#[test]
fn wave2_files_disk_conflict_detection_and_search_pagination_filters() {
    use crate::messages::{CodingMsg, DesktopMessage};
    use crate::store::{WORKSPACE_SEARCH_MAX_FILE_BYTES, WORKSPACE_SEARCH_PAGE_SIZE, WorkbenchTab};

    assert_eq!(WORKSPACE_SEARCH_PAGE_SIZE, 50);
    assert_eq!(WORKSPACE_SEARCH_MAX_FILE_BYTES, 256 * 1024);

    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    std::fs::create_dir_all(workspace.path().join("src")).expect("create src");
    std::fs::write(workspace.path().join("src").join("c.rs"), "fn init() {}\n")
        .expect("write c.rs");

    let mut rs_lines = String::new();
    for i in 0..55 {
        rs_lines.push_str(&format!("let item_{i} = \"Needle_{i}\";\n"));
    }
    std::fs::write(workspace.path().join("src").join("hits.rs"), &rs_lines).expect("write hits.rs");
    std::fs::write(workspace.path().join("notes.txt"), "needle in txt\n").expect("write notes.txt");
    let oversized = "needle ".repeat(45_000);
    assert!(oversized.len() > WORKSPACE_SEARCH_MAX_FILE_BYTES);
    std::fs::write(workspace.path().join("huge.txt"), oversized).expect("write huge.txt");

    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(2202).expect("doc id");
    let mut document = super::open_document(doc_id);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.open_project_folder(
        WindowId::PRIMARY,
        document.context_mut(),
        &workspace.path().to_string_lossy(),
    )
    .expect("open workspace");
    app.open_activity_detail(
        WindowId::PRIMARY,
        document.context_mut(),
        WorkbenchTab::Files,
        None,
    )
    .expect("open files");
    app.select_workspace_file(WindowId::PRIMARY, document.context_mut(), "src/c.rs")
        .expect("select src/c.rs");

    // Edit in buffer, then simulate external agent edit on disk before saving.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::ReplaceSelectedFileContent(String::from(
            "fn user_edit() {}\n",
        ))),
    )
    .expect("edit c.rs");
    std::fs::write(
        workspace.path().join("src").join("c.rs"),
        "fn agent_edit() {}\n",
    )
    .expect("external edit");

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::SaveWorkspaceFile),
    )
    .expect("save should detect conflict");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let tools = session.store.tools();
        assert!(tools.files().selected_file_disk_conflict().get_untracked());
        assert_eq!(
            tools.files().selected_file_content().get_untracked(),
            "fn user_edit() {}\n"
        );
    }
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("src").join("c.rs")).expect("disk c.rs"),
        "fn agent_edit() {}\n"
    );

    // Resolve by loading latest disk version.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::ResolveWorkspaceFileConflict {
            path: String::from("src/c.rs"),
            overwrite: false,
        }),
    )
    .expect("reload from disk");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let tools = session.store.tools();
        assert!(!tools.files().selected_file_disk_conflict().get_untracked());
        assert!(!tools.files().selected_file_dirty().get_untracked());
        assert_eq!(
            tools.files().selected_file_content().get_untracked(),
            "fn agent_edit() {}\n"
        );
    }

    // Trigger second conflict and resolve by overwriting disk.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::ReplaceSelectedFileContent(String::from(
            "fn keep_mine() {}\n",
        ))),
    )
    .expect("edit c.rs again");
    std::fs::write(
        workspace.path().join("src").join("c.rs"),
        "fn external_two() {}\n",
    )
    .expect("external edit 2");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::SaveWorkspaceFile),
    )
    .expect("detect conflict 2");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tools()
            .files()
            .selected_file_disk_conflict()
            .get_untracked()
    );
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::ResolveWorkspaceFileConflict {
            path: String::from("src/c.rs"),
            overwrite: true,
        }),
    )
    .expect("overwrite disk");
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("src").join("c.rs")).expect("disk c.rs"),
        "fn keep_mine() {}\n"
    );

    // Search pagination (page size = 50), skipped >256 KiB file, and glob/case/regex filters.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::SearchWorkspaceContent {
            query: String::from("needle"),
            offset: 0,
        }),
    )
    .expect("search page 0");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let tools = session.store.tools();
        assert_eq!(tools.files().workspace_search_hits().len(), 50);
        assert!(tools.files().workspace_search_has_more().get_untracked());
        assert_eq!(
            tools
                .files()
                .workspace_search_skipped_files()
                .get_untracked(),
            1
        );
    }
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::SearchWorkspaceContentPage(50)),
    )
    .expect("search page 1");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let tools = session.store.tools();
        assert_eq!(tools.files().workspace_search_hits().len(), 6);
        assert!(!tools.files().workspace_search_has_more().get_untracked());
    }
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::ToggleWorkspaceSearchCaseSensitive),
    )
    .expect("toggle case");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::ToggleWorkspaceSearchUseRegex),
    )
    .expect("toggle regex");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::SetWorkspaceSearchFileGlob(String::from("*.rs"))),
    )
    .expect("set glob");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::SearchWorkspaceContent {
            query: String::from("Needle_5[0-4]"),
            offset: 0,
        }),
    )
    .expect("regex glob search");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let hits = session
            .store
            .tools()
            .files()
            .workspace_search_hits()
            .get_untracked();
        assert_eq!(hits.len(), 5);
        assert!(hits.iter().all(|h| h.path.ends_with(".rs")));
    }
}

#[test]
fn wave2_git_conflicts_amend_tracking_stash_and_subagent_diff_view() {
    use crate::messages::{CodingMsg, DesktopMessage};
    use crate::store::{
        git_detailed_status_entries_from_snapshot_with_truncated, git_detailed_status_summary_text,
        parse_unified_diff_to_rows,
    };

    let detailed = lilia_harness::GitDetailedStatusSnapshot {
        branch: Some(String::from("feature/ui")),
        upstream: Some(String::from("origin/feature/ui")),
        ahead: 2,
        behind: 1,
        staged: vec![String::from("a.rs")],
        unstaged: Vec::new(),
        untracked: Vec::new(),
        unmerged: vec![lilia_harness::GitStatusEntry {
            path: String::from("lib.rs"),
            status: String::from("UU"),
        }],
        is_git_repo: true,
        has_commits: true,
    };
    let (entries, truncated) = git_detailed_status_entries_from_snapshot_with_truncated(&detailed);
    assert!(!truncated);
    assert_eq!(entries.len(), 1);
    let summary = git_detailed_status_summary_text(&detailed);
    assert!(summary.contains("↑2 ↓1"));
    assert!(summary.contains("1 冲突"));

    let (parsed_diff, diff_truncated) = parse_unified_diff_to_rows(
        "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n",
    );
    assert!(!diff_truncated);
    assert_eq!(parsed_diff.len(), 1);
    assert_eq!(parsed_diff[0].path, "src/lib.rs");
    assert_eq!(parsed_diff[0].hunks[0].lines.len(), 2);

    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    run_git(workspace.path(), &["init"]);
    run_git(workspace.path(), &["config", "user.name", "Lilia Test"]);
    run_git(
        workspace.path(),
        &["config", "user.email", "lilia@example.com"],
    );
    std::fs::write(workspace.path().join("lib.rs"), "pub fn v() -> i32 { 1 }\n")
        .expect("write lib.rs");
    run_git(workspace.path(), &["add", "."]);
    run_git(workspace.path(), &["commit", "-m", "base"]);
    run_git(workspace.path(), &["branch", "-M", "main"]);

    run_git(workspace.path(), &["checkout", "-b", "topic"]);
    std::fs::write(workspace.path().join("lib.rs"), "pub fn v() -> i32 { 2 }\n")
        .expect("write topic lib.rs");
    run_git(workspace.path(), &["commit", "-am", "topic change"]);

    run_git(workspace.path(), &["checkout", "main"]);
    std::fs::write(workspace.path().join("lib.rs"), "pub fn v() -> i32 { 3 }\n")
        .expect("write main lib.rs");
    run_git(workspace.path(), &["commit", "-am", "main change"]);

    let merge_out = std::process::Command::new("git")
        .current_dir(workspace.path())
        .args(["merge", "topic"])
        .output()
        .expect("run merge");
    assert!(!merge_out.status.success(), "expected merge conflict");

    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let _project = runtime
        .create_project("GitConflict", Some(&workspace.path().display().to_string()))
        .expect("create project");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(2203).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    app.refresh_diff(WindowId::PRIMARY, document.context_mut())
        .expect("refresh diff");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let conflicts = session.store.tools().git().git_conflicts().get_untracked();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].path, "lib.rs");
        assert_eq!(conflicts[0].status, "UU");
    }

    // Resolve using Ours and commit via --amend? First finish merge commit, then test --amend + stash.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::GitResolveConflict {
            path: String::from("lib.rs"),
            ours: true,
        }),
    )
    .expect("resolve conflict ours");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tools()
            .git()
            .git_conflicts()
            .is_empty()
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("lib.rs"))
            .expect("read ours")
            .replace("\r\n", "\n"),
        "pub fn v() -> i32 { 3 }\n"
    );
    run_git(workspace.path(), &["commit", "--no-edit"]);

    // Test --amend commit flow.
    std::fs::write(workspace.path().join("lib.rs"), "pub fn v() -> i32 { 4 }\n")
        .expect("modify lib.rs");
    run_git(workspace.path(), &["add", "lib.rs"]);
    app.window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .tools()
        .git()
        .draft_commit_message()
        .set(String::from("amended message"));
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::ToggleGitCommitAmend),
    )
    .expect("toggle amend");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::GitCommitChanges),
    )
    .expect("commit amend");
    let last_msg = String::from_utf8_lossy(
        &std::process::Command::new("git")
            .current_dir(workspace.path())
            .args(["log", "-1", "--pretty=%s"])
            .output()
            .expect("git log")
            .stdout,
    )
    .trim()
    .to_owned();
    assert_eq!(last_msg, "amended message");

    // Test sequential Stash push -> show preview -> apply -> drop.
    std::fs::write(workspace.path().join("lib.rs"), "pub fn v() -> i32 { 5 }\n")
        .expect("dirty lib.rs for stash");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::GitStashPush(Some(String::from("wip-stash")))),
    )
    .expect("stash push");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tools()
            .git()
            .git_stashes()
            .len(),
        1
    );
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::GitStashShow(Some(0))),
    )
    .expect("stash show");
    assert!(
        !app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tools()
            .git()
            .git_stash_preview_files()
            .is_empty()
    );
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::GitStashApply(Some(0))),
    )
    .expect("stash apply");
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("lib.rs"))
            .expect("applied lib.rs")
            .replace("\r\n", "\n"),
        "pub fn v() -> i32 { 5 }\n"
    );
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::GitStashDrop(Some(0))),
    )
    .expect("stash drop");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tools()
            .git()
            .git_stashes()
            .is_empty()
    );
}

#[test]
fn wave2_right_terminal_dock_pty_links_and_browser_controls() {
    use crate::messages::{DesktopMessage, TerminalBrowserMsg};
    use crate::store::{WorkbenchTab, extract_terminal_links};
    use nana_ui::runtime::TerminalView;

    let links = extract_terminal_links(
        "error at src/app/coding.rs:12:4 and see (https://lilia.dev/docs?q=1).",
    );
    assert_eq!(links.len(), 2);
    assert_eq!(links[0].target, "src/app/coding.rs:12:4");
    assert!(!links[0].is_url);
    assert_eq!(links[1].target, "https://lilia.dev/docs?q=1");
    assert!(links[1].is_url);

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(2204).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.open_activity_detail(
        WindowId::PRIMARY,
        document.context_mut(),
        WorkbenchTab::Diff,
        None,
    )
    .expect("open diff right panel");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(TerminalBrowserMsg::ToggleRightTerminalDock),
    )
    .expect("open right terminal dock");
    document.flush(viewport, &mut shaper).expect("layout flush");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(crate::store::is_dock_pane_open_untracked(
            session.store,
            WorkbenchTab::Terminal
        ));
        assert!(crate::store::is_dock_pane_open_untracked(
            session.store,
            WorkbenchTab::Diff
        ));
    }
    let mounted_roots = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .mounted
        .roots()
        .to_vec();
    let mounted_terminals = find_entities::<TerminalView>(document.context(), &mounted_roots);
    assert_eq!(
        mounted_terminals.len(),
        1,
        "terminal dock must mount TerminalView alongside Diff"
    );

    // Search bar, Clear, Browser allow_localhost & inspector subtabs.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(TerminalBrowserMsg::PtyToggleSearch),
    )
    .expect("toggle pty search");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(TerminalBrowserMsg::PtySearchQueryChanged(String::from(
            "warn",
        ))),
    )
    .expect("pty search query");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(TerminalBrowserMsg::BrowserToggleAllowLocalhost),
    )
    .expect("toggle localhost");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(TerminalBrowserMsg::BrowserSetInspectorSubtab("network")),
    )
    .expect("switch browser subtab");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(TerminalBrowserMsg::CancelActiveAgentTerminal),
    )
    .expect("session-scoped cancel");

    let session = app.window_session(WindowId::PRIMARY).expect("session");
    let tools = session.store.tools();
    assert!(tools.terminal().pty_search_open().get_untracked());
    assert_eq!(tools.terminal().pty_search_query().get_untracked(), "warn");
    assert!(tools.browser().browser_allow_localhost().get_untracked());
    assert_eq!(
        tools.browser().browser_inspector_subtab().get_untracked(),
        "network"
    );
}

#[test]
fn wave2_trajectory_gantt_offsets_provenance_and_cache_hit_ratio() {
    use crate::store::trajectory_rows_from_view;

    let mut metrics = lilia_harness::TrajectoryMetrics {
        total_events: 3,
        turn_count: 1,
        cache_hit_ratio: Some(0.625),
        ..Default::default()
    };
    metrics.usage.input_tokens = 100;
    metrics.usage.output_tokens = 40;
    metrics.usage.cache_read_tokens = 60;
    metrics.usage.cache_creation_tokens = 10;
    metrics.usage.total_tokens = 140;

    let raw = serde_json::json!({
        "session_id": "sess-gantt",
        "total_events": 3,
        "last_sequence": 3,
        "groups": [
            {
                "source_kind": "model",
                "provenance": {
                    "provider_id": "ctx-files",
                    "source_kind": "workspace_file",
                    "source_id": "src/main.rs",
                    "source_version": "v2"
                },
                "items": [
                    {
                        "sequence": 1,
                        "summary": "step one",
                        "timestamp_unix_ms": 1_000,
                        "turn_id": "turn-1"
                    },
                    {
                        "sequence": 3,
                        "summary": "step three",
                        "timestamp_unix_ms": 3_000,
                        "turn_id": "turn-1"
                    }
                ]
            },
            {
                "source_kind": "tool",
                "items": [
                    {
                        "sequence": 2,
                        "summary": "step two",
                        "timestamp_unix_ms": 1_500,
                        "turn_id": "turn-1",
                        "call_id": "call-2"
                    }
                ]
            }
        ],
        "pending_approvals": [],
        "metrics": metrics
    });
    let view: LiliaTrajectoryView = serde_json::from_value(raw).expect("parse trajectory");
    let rows = trajectory_rows_from_view(&view);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].backend_cache_hit_bp, Some(6250));
    assert_eq!(rows[0].provenance_provider_id, "ctx-files");
    assert_eq!(rows[0].provenance_source_id, "src/main.rs");
    assert_eq!(rows[0].total_span_ms, 2_000);
    assert_eq!(rows[1].start_offset_bp, 0);
    assert_eq!(rows[1].span_width_bp, 2_500);
    assert_eq!(rows[2].start_offset_bp, 2_500);
    assert_eq!(rows[2].span_width_bp, 7_500);
}

fn spawn_openai_mock_server(
    replies: Vec<String>,
) -> (std::net::SocketAddr, std::thread::JoinHandle<Vec<String>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback mock");
    let addr = listener.local_addr().expect("local addr");
    let handle = std::thread::spawn(move || {
        let mut received_bodies = Vec::new();
        for (idx, reply_text) in replies.into_iter().enumerate() {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut header_end = None;
            let mut content_length = 0usize;
            while raw.len() < 1024 * 1024 {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        raw.extend_from_slice(&chunk[..n]);
                        if header_end.is_none()
                            && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            let end = pos + 4;
                            header_end = Some(end);
                            let headers = String::from_utf8_lossy(&raw[..pos]);
                            for line in headers.lines() {
                                if let Some((name, value)) = line.split_once(':')
                                    && name.trim().eq_ignore_ascii_case("content-length")
                                    && let Ok(len) = value.trim().parse::<usize>()
                                {
                                    content_length = len;
                                }
                            }
                        }
                        if let Some(end) = header_end
                            && raw.len() >= end + content_length
                        {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            if let Some(end) = header_end {
                received_bodies.push(String::from_utf8_lossy(&raw[end..]).into_owned());
            }
            let body = serde_json::json!({
                "id": format!("chatcmpl-reg-{idx}"),
                "object": "chat.completion",
                "model": "mock-model",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": reply_text },
                    "finish_reason": "stop"
                }],
                "usage": { "prompt_tokens": 5, "completion_tokens": 4, "total_tokens": 9 }
            })
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
        received_bodies
    });
    (addr, handle)
}

#[test]
fn p0_1_attachment_created_via_prepare_file_attachment_survives_restart() {
    let (addr, server_handle) = spawn_openai_mock_server(vec![String::from("ack attachment")]);
    let home = tempfile::tempdir().expect("temp home");
    let src_dir = tempfile::tempdir().expect("temp src");
    let src_file = src_dir.path().join("architecture-notes.txt");
    std::fs::write(&src_file, "important architecture attachment").expect("write src");

    let stored_path;
    let orphan_path;
    {
        let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
        runtime
            .save_provider_profile_with_secret(
                lilia_harness::LiliaProviderProfile {
                    id: String::from("mock-p01"),
                    label: String::from("Mock"),
                    protocol_family: String::from("openai.chat-completions"),
                    endpoint: format!("http://{addr}/v1"),
                    model: String::from("mock-model"),
                    credential_key: String::new(),
                    is_default: true,
                    models: Vec::new(),
                    proxy_url: None,
                    custom_headers: std::collections::BTreeMap::new(),
                    context_window_override: None,
                    model_limits: Default::default(),
                    ..Default::default()
                },
                None,
            )
            .expect("save provider");
        let conversation = runtime
            .create_conversation(None, "Attachment Turn")
            .expect("create task");
        let prepared = runtime
            .prepare_file_attachment(&src_file)
            .expect("prepare_file_attachment");
        stored_path = prepared.attachment.path.clone();
        assert!(std::path::Path::new(&stored_path).is_file());

        let row = crate::store::ComposerAttachmentRow::from_prepared(&prepared);
        let parts = crate::composer::attachments_to_content_parts(std::slice::from_ref(&row));
        runtime
            .run_conversation_prompt_with_parts(
                &conversation.id,
                "please inspect attachment",
                parts,
            )
            .expect("submit turn with attachment parts");

        let att_dir = lilia_harness::attachments_dir(home.path());
        std::fs::create_dir_all(&att_dir).expect("mkdir attachments");
        orphan_path = att_dir.join("deadbeef-orphan-file.txt");
        std::fs::write(&orphan_path, "unreferenced").expect("write orphan");
    }

    let runtime2 = reopen_runtime(home.path(), LiliaMode::Standard);
    let app2 = LiliaDesktopApp::from_harness(runtime2).expect("restart app");
    app2.wait_for_attachment_cleanup();

    assert!(
        std::path::Path::new(&stored_path).is_file(),
        "submitted attachment at {stored_path} must survive restart cleanup"
    );
    assert!(
        !orphan_path.exists(),
        "unreferenced orphan attachment must still be cleaned up"
    );
    drop(app2);
    let _ = server_handle.join();
}

#[test]
fn p1_1_mcp_edit_preserves_existing_dot_mcp_json_source_path() {
    let home = tempfile::tempdir().expect("temp home");
    let project_dir = tempfile::tempdir().expect("temp project");
    let dot_mcp = project_dir.path().join(".mcp.json");
    std::fs::write(
        &dot_mcp,
        serde_json::json!({
            "mcpServers": {
                "repo-helper": {
                    "command": "echo",
                    "args": ["initial"]
                }
            }
        })
        .to_string(),
    )
    .expect("write .mcp.json");

    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(9101).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    app.open_project_folder(
        WindowId::PRIMARY,
        document.context_mut(),
        &project_dir.path().to_string_lossy(),
    )
    .expect("open project");
    app.sync_extensions_config(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store,
    )
    .expect("sync extensions");

    app.edit_mcp_server_in_scope(
        WindowId::PRIMARY,
        document.context_mut(),
        "repo-helper",
        "project",
    )
    .expect("edit mcp server");
    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        store
            .settings()
            .draft_mcp_args()
            .set(String::from("updated-arg"));
    }
    app.save_mcp_server(WindowId::PRIMARY, document.context_mut())
        .expect("save mcp server");

    let canonical_dot_mcp = std::fs::canonicalize(&dot_mcp).unwrap_or(dot_mcp.clone());
    let updated_raw = std::fs::read_to_string(&dot_mcp).expect("read updated .mcp.json");
    assert!(
        updated_raw.contains("updated-arg"),
        "editing server loaded from .mcp.json must write back to .mcp.json, got: {updated_raw}"
    );
    let configs = app
        .harness_read()
        .window_settings()
        .list_mcp_server_configs()
        .expect("list mcp configs");
    let cfg = configs
        .into_iter()
        .find(|c| c.name == "repo-helper")
        .expect("find repo-helper");
    assert_eq!(
        cfg.source_path
            .as_deref()
            .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())),
        Some(canonical_dot_mcp)
    );
}

#[test]
fn p1_2_artifact_browser_preview_writes_html_svg_and_keeps_modal_mermaid_only() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(9102).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    let html_frag = crate::app::turn::write_artifact_preview_file(
        home.path(),
        "html",
        "<section>Hello Preview</section>",
    )
    .expect("write html fragment");
    assert!(html_frag.starts_with(home.path().join("artifacts").join("previews")));
    assert_eq!(html_frag.extension().and_then(|e| e.to_str()), Some("html"));
    let html_body = std::fs::read_to_string(&html_frag).expect("read html preview");
    assert!(html_body.contains("<!doctype html>"));
    assert!(html_body.contains("<section>Hello Preview</section>"));

    let svg_file = crate::app::turn::write_artifact_preview_file(
        home.path(),
        "svg",
        "<svg viewBox=\"0 0 10 10\"></svg>",
    )
    .expect("write svg preview");
    assert_eq!(svg_file.extension().and_then(|e| e.to_str()), Some("svg"));
    assert_eq!(
        std::fs::read_to_string(&svg_file).expect("read svg"),
        "<svg viewBox=\"0 0 10 10\"></svg>"
    );

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        crate::messages::ConversationMsg::OpenArtifactPreview {
            title: String::from("HTML Preview"),
            kind: String::from("html"),
            source: String::from("<div>raw</div>"),
        }
        .into(),
    )
    .expect("dispatch html OpenArtifactPreview");
    let store = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store;
    assert!(
        !store
            .conversation()
            .overlays()
            .artifact_preview_open()
            .get_untracked(),
        "HTML must not open the raw-source modal"
    );

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        crate::messages::ConversationMsg::OpenArtifactPreview {
            title: String::from("Mermaid Preview"),
            kind: String::from("mermaid"),
            source: String::from("graph TD; A-->B;"),
        }
        .into(),
    )
    .expect("dispatch mermaid OpenArtifactPreview");
    assert!(
        store
            .conversation()
            .overlays()
            .artifact_preview_open()
            .get_untracked()
    );
    assert_eq!(
        store
            .conversation()
            .overlays()
            .artifact_preview_kind()
            .get_untracked(),
        "mermaid"
    );
}

#[test]
fn p1_4_providers_synced_error_unblocks_and_queued_submit_runs_when_ready() {
    let (addr, server_handle) = spawn_openai_mock_server(vec![String::from("queued reply ok")]);
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(9104).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    let store = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store;
    // Simulate background sync still in flight (as in RuntimeApplication::build with defer_heavy_io=true)
    store.shell().providers_initialized().set(false);
    assert!(!store.shell().providers_initialized().get_untracked());

    // Queue a prompt while providers are still initializing
    store
        .conversation()
        .composer()
        .draft_prompt()
        .set(String::from("hello after init"));
    app.submit_prompt(WindowId::PRIMARY, document.context_mut())
        .expect("queue submit while initializing");
    assert!(
        store.shell().conversations().len() == 0,
        "submit must wait in pending queue before provider init finishes"
    );

    // Register a real provider and complete ProvidersSynced -> queued submit auto-dispatches!
    app.harness_read()
        .save_provider_profile_with_secret(
            lilia_harness::LiliaProviderProfile {
                id: String::from("mock-p14"),
                label: String::from("Mock"),
                protocol_family: String::from("openai.chat-completions"),
                endpoint: format!("http://{addr}/v1"),
                model: String::from("mock-model"),
                credential_key: String::new(),
                is_default: true,
                models: Vec::new(),
                proxy_url: None,
                custom_headers: std::collections::BTreeMap::new(),
                context_window_override: None,
                model_limits: Default::default(),
                ..Default::default()
            },
            None,
        )
        .expect("save provider");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        crate::messages::SettingsMsg::ProvidersSynced {
            payload: Box::new(crate::messages::ProvidersSyncPayload {
                rows: Vec::new(),
                env_rows: Vec::new(),
                provider_ready: true,
            }),
            toast: None,
            reset_form: false,
            error: None,
        }
        .into(),
    )
    .expect("ProvidersSynced ready");

    assert!(store.shell().providers_initialized().get_untracked());
    assert!(
        store
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked()
            .is_empty(),
        "queued SyncSubmit must auto-dispatch once ProvidersSynced arrives"
    );
    let bodies = server_handle.join().expect("join server");
    assert_eq!(bodies.len(), 1);
    assert!(bodies[0].contains("hello after init"));

    // Also verify error payload still sets providers_initialized = true
    store.shell().providers_initialized().set(false);
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        crate::messages::SettingsMsg::ProvidersSynced {
            payload: Box::new(crate::messages::ProvidersSyncPayload {
                rows: Vec::new(),
                env_rows: Vec::new(),
                provider_ready: false,
            }),
            toast: Some(("error", String::from("模型服务初始化失败：boom"))),
            reset_form: false,
            error: Some(String::from("boom")),
        }
        .into(),
    )
    .expect("ProvidersSynced error");
    assert!(store.shell().providers_initialized().get_untracked());
}

#[test]
fn p1_5_apply_launch_request_drains_all_queued_cli_prompts_sequentially() {
    let (addr, server_handle) =
        spawn_openai_mock_server(vec![String::from("reply one"), String::from("reply two")]);
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    runtime
        .save_provider_profile_with_secret(
            lilia_harness::LiliaProviderProfile {
                id: String::from("mock-p15"),
                label: String::from("Mock"),
                protocol_family: String::from("openai.chat-completions"),
                endpoint: format!("http://{addr}/v1"),
                model: String::from("mock-model"),
                credential_key: String::new(),
                is_default: true,
                models: Vec::new(),
                proxy_url: None,
                custom_headers: std::collections::BTreeMap::new(),
                context_window_override: None,
                model_limits: Default::default(),
                ..Default::default()
            },
            None,
        )
        .expect("save provider");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(9105).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    crate::app::enqueue_cli_prompt(home.path(), "first cli prompt").expect("enqueue 1");
    crate::app::enqueue_cli_prompt(home.path(), "second cli prompt").expect("enqueue 2");

    let req = lilia_platform::launcher::LaunchRequest {
        mode: Some(String::from("code")),
        ..Default::default()
    };
    app.apply_launch_request(WindowId::PRIMARY, document.context_mut(), req)
        .expect("apply_launch_request");

    let bodies = server_handle.join().expect("join server");
    assert_eq!(bodies.len(), 2, "both queued CLI prompts must be executed");
    assert!(bodies[0].contains("first cli prompt"));
    assert!(bodies[1].contains("second cli prompt"));
}

#[test]
fn p1_6_pty_open_detected_link_uses_one_based_coords_and_exits_settings() {
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    std::fs::create_dir_all(workspace.path().join("src")).expect("mkdir src");
    std::fs::write(workspace.path().join("src/lib.rs"), "line1\nline2\nline3\n").expect("write");

    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(9106).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    app.open_project_folder(
        WindowId::PRIMARY,
        document.context_mut(),
        &workspace.path().to_string_lossy(),
    )
    .expect("open workspace");

    // Switch to full-page Settings first
    app.select_tab(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Settings,
    )
    .expect("open settings");

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        crate::messages::TerminalBrowserMsg::PtyOpenDetectedLink(String::from("src/lib.rs:12:5"))
            .into(),
    )
    .expect("pty open detected link");

    let store = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store;
    assert_eq!(
        store.shell().active_tab().get_untracked(),
        crate::store::WorkbenchTab::Files
    );
    assert!(store.shell().inspector_visible().get_untracked());
    assert!(crate::store::is_dock_pane_open_untracked(
        store,
        crate::store::WorkbenchTab::Files
    ));
    let jump = store
        .tools()
        .files()
        .pending_editor_jump()
        .get_untracked()
        .expect("pending_editor_jump");
    assert_eq!(jump.1, 12);
    assert_eq!(jump.2, 5);

    // Move live TextArea caret directly without TextChanged and verify resolve_live_editor_cursor reads it
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");
    let editor_node = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .targets
        .mounted_node_id(document.context().world(), crate::target_ids::FILES_EDITOR)
        .expect("FILES_EDITOR mounted");
    let ta_entity =
        nana_ui::runtime::Entity::<nana_ui::runtime::TextArea>::from_stable_id(editor_node);
    document
        .context_mut()
        .update_component(ta_entity, |ta, _| {
            let offset = "line1\nli".len();
            ta.state.selection = nana_ui::runtime::TextSelection::new(offset, offset);
        })
        .expect("move caret");
    assert_eq!(
        app.resolve_live_editor_cursor(WindowId::PRIMARY, document.context()),
        (1, 2)
    );
}

#[test]
fn p1_7_browser_allow_localhost_persists_across_restart() {
    let home = tempfile::tempdir().expect("temp home");
    {
        let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
        let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
        let doc_id = DocumentId::new(9107).expect("doc id");
        let mut document = super::open_document(doc_id);
        app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
            .expect("mount");

        app.process_desktop_message(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            crate::messages::TerminalBrowserMsg::BrowserToggleAllowLocalhost.into(),
        )
        .expect("toggle allow_localhost");
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        assert!(
            store
                .tools()
                .browser()
                .browser_allow_localhost()
                .get_untracked()
        );
        let prefs = app.workspace_layout_prefs();
        assert!(prefs.browser_allow_localhost);
        crate::app::write_workspace_layout_prefs_to_home(home.path(), &prefs)
            .expect("persist prefs");
    }

    let runtime2 = reopen_runtime(home.path(), LiliaMode::Standard);
    let app2 = LiliaDesktopApp::from_harness(runtime2).expect("restart app");
    assert!(app2.harness_read().browser_is_allow_localhost());
}

#[test]
fn p1_8_unicode_sidebar_search_and_prompt_history_cursor_reset() {
    let (addr, server_handle) = spawn_openai_mock_server(vec![String::from("ok")]);
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    runtime
        .save_provider_profile_with_secret(
            lilia_harness::LiliaProviderProfile {
                id: String::from("mock-p18"),
                label: String::from("Mock"),
                protocol_family: String::from("openai.chat-completions"),
                endpoint: format!("http://{addr}/v1"),
                model: String::from("mock-model"),
                credential_key: String::new(),
                is_default: true,
                models: Vec::new(),
                proxy_url: None,
                custom_headers: std::collections::BTreeMap::new(),
                context_window_override: None,
                model_limits: Default::default(),
                ..Default::default()
            },
            None,
        )
        .expect("save provider");
    let conversation = runtime
        .create_conversation(None, "Unicode Search")
        .expect("task");
    // Turkish dotted capital 'İ' expands from 2 bytes to 3 bytes on to_lowercase()
    runtime
        .run_conversation_prompt(
            &conversation.id,
            "İİİİİİİİİİ prefix before 中文target_token suffix",
        )
        .expect("run unicode prompt");
    let _ = server_handle.join();

    let query = lilia_harness::TextQuery::new("中文TARGET_token").unwrap();
    let hits = runtime.message_search().search(&query, || true).unwrap();
    let hits = hits.expect("a wanted search has an answer");
    let found = hits.get(conversation.id.as_str()).expect("must match task");
    assert_eq!(found.first(1, 80, 80)[0].excerpt.found, "中文target_token");

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(9108).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    app.record_prompt_history("older prompt");
    assert!(
        app.try_navigate_prompt_history(WindowId::PRIMARY, document.context_mut(), true)
            .expect("navigate up")
    );
    let store = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store;
    assert_eq!(
        store
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked(),
        "older prompt"
    );
    // Simulate user editing the draft after recalling history
    store
        .conversation()
        .composer()
        .draft_prompt()
        .set(String::from("older prompt edited"));
    assert!(
        !app.try_navigate_prompt_history(WindowId::PRIMARY, document.context_mut(), false)
            .expect("down after edit must be ignored instead of clobbering"),
    );
    assert_eq!(
        store
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked(),
        "older prompt edited"
    );
}

#[test]
fn p2_select_conversation_exits_settings() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let conversation = runtime
        .create_conversation(None, "Pending Task")
        .expect("task");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(9200).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    app.select_tab(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Settings,
    )
    .expect("open settings");
    app.select_conversation(
        WindowId::PRIMARY,
        document.context_mut(),
        conversation.id.as_str(),
    )
    .expect("select task from settings");
    let store = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store;
    assert_eq!(
        store.shell().active_tab().get_untracked(),
        crate::store::WorkbenchTab::Conversation
    );
}

#[test]
fn wave1_parity_redesign_slash_commands_thinking_and_draft_preservation() {
    use crate::composer::{ParsedSlashCommand, parse_slash_command, unrecognized_slash_command};
    use crate::timeline::{
        StepKind, TimelineEntryRow, TimelineRole, TimelineTone, fold_consecutive_steps,
    };

    assert_eq!(
        parse_slash_command("/model gpt-4o", &[]),
        Some(ParsedSlashCommand::Model(String::from("gpt-4o")))
    );
    assert_eq!(
        parse_slash_command("/effort high", &[]),
        Some(ParsedSlashCommand::Effort(String::from("high")))
    );
    assert_eq!(
        parse_slash_command("/permissions full", &[]),
        Some(ParsedSlashCommand::Permissions(String::from("full")))
    );
    assert_eq!(
        parse_slash_command("/diff", &[]),
        Some(ParsedSlashCommand::Diff)
    );
    assert_eq!(
        parse_slash_command("/help", &[]),
        Some(ParsedSlashCommand::Help)
    );
    assert_eq!(
        unrecognized_slash_command("/unknown_cmd arg", &[]),
        Some(String::from("unknown_cmd"))
    );
    assert_eq!(unrecognized_slash_command("/etc/hosts", &[]), None);

    // StepKind::Thinking must stay standalone and not fold into a group with Read steps
    let raw_steps = vec![
        TimelineEntryRow::step(
            "e-think",
            StepKind::Thinking,
            TimelineTone::Settled,
            "思考过程",
            "分析问题",
            "先检查配置文件",
            false,
        ),
        TimelineEntryRow::step(
            "e-read-1",
            StepKind::Read,
            TimelineTone::Settled,
            "读取文件",
            "Cargo.toml",
            "",
            false,
        ),
        TimelineEntryRow::step(
            "e-read-2",
            StepKind::Read,
            TimelineTone::Settled,
            "读取文件",
            "src/lib.rs",
            "",
            false,
        ),
    ];
    let rows = fold_consecutive_steps(raw_steps, &std::collections::HashSet::new());
    assert!(
        matches!(
            rows.first().map(TimelineEntryRow::role),
            Some(TimelineRole::Step(StepKind::Thinking))
        ),
        "Thinking step must stay standalone: {rows:?}"
    );
    assert!(
        matches!(
            rows.get(1).map(TimelineEntryRow::role),
            Some(TimelineRole::Group)
        ),
        "Adjacent Read steps should still group after standalone Thinking"
    );
    assert_eq!(
        TimelineEntryRow::step(
            "r1",
            StepKind::Read,
            TimelineTone::Settled,
            "读取",
            "a.rs",
            "",
            false
        )
        .inspect_target_tab(),
        Some(crate::store::WorkbenchTab::Files)
    );

    // Unsaved new-conversation draft is preserved across select_conversation and delete back to empty state
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(9201).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    let store = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store;
    assert!(
        store
            .shell()
            .active_conversation_id()
            .get_untracked()
            .is_empty()
    );
    store
        .conversation()
        .composer()
        .draft_prompt()
        .set(String::from("Unsaved new task prompt"));
    let conversation = app
        .harness_read()
        .create_conversation(None, "Existing Task")
        .expect("task");
    app.select_conversation(
        WindowId::PRIMARY,
        document.context_mut(),
        conversation.id.as_str(),
    )
    .expect("select existing task");
    assert_eq!(
        store
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked(),
        ""
    );
    app.delete_conversation(
        WindowId::PRIMARY,
        document.context_mut(),
        conversation.id.as_str(),
    )
    .expect("delete task returns to empty draft state");
    assert!(
        store
            .shell()
            .active_conversation_id()
            .get_untracked()
            .is_empty()
    );
    assert_eq!(
        store
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked(),
        "Unsaved new task prompt"
    );
}

#[test]
fn sidebar_wiring_persists_dock_height_marks_mcp_attention_and_renders_readonly_browser_tags() {
    use nana_ui::runtime::{Chip, Entity, SidebarRow, SidebarRowTone, Text};

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let conversation = runtime
        .create_conversation(None, "Attention Task")
        .expect("task");

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(9202).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    let session = app.window_session(WindowId::PRIMARY).expect("session");
    let store = session.store;
    app.select_conversation(
        WindowId::PRIMARY,
        document.context_mut(),
        conversation.id.as_str(),
    )
    .expect("select task");
    app.toggle_right_panel(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Diff,
    )
    .expect("open diff inspector");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        crate::messages::DesktopMessage::from(
            crate::messages::TerminalBrowserMsg::ToggleRightTerminalDock,
        ),
    )
    .expect("toggle terminal dock");
    app.set_right_terminal_dock_height_px(WindowId::PRIMARY, document.context(), 380);
    app.set_sidebar_width_px(WindowId::PRIMARY, document.context(), 290, false);
    let mut shaper = NanaTextShaper::default();
    document.context_mut().flush_reactive().expect("flush");
    document
        .flush(LayoutViewport::new(1280.0, 800.0), &mut shaper)
        .expect("layout flush");

    assert!(crate::store::is_dock_pane_open_untracked(
        store,
        crate::store::WorkbenchTab::Diff
    ));
    assert!(crate::store::is_dock_pane_open_untracked(
        store,
        crate::store::WorkbenchTab::Terminal
    ));

    // MCP elicitation on the active conversation must elevate the sidebar conversation row to Warning tone.
    store
        .settings()
        .mcp_elicitations()
        .set(vec![crate::store::McpElicitationRow {
            directory: None,
            key: String::from("mcp-1"),
            server_name: String::from("demo"),
            request_id_json: String::from("1"),
            message: String::from("Confirm"),
            schema_preview: String::from("{}"),
            fields: Vec::new(),
            conversations: vec![conversation.id.as_str().to_owned()],
            received_at_ms: 1,
        }]);
    document.context_mut().flush_reactive().expect("flush");
    let mounted_roots = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .mounted
        .roots()
        .to_vec();
    let attention_row_tone = find_entities::<SidebarRow>(document.context(), &mounted_roots)
        .into_iter()
        .find_map(|(_, e)| {
            document
                .context()
                .read(e, |row| {
                    (row.label.as_ref() == "Attention Task").then_some(row.tone)
                })
                .ok()
                .flatten()
        })
        .expect("Attention Task SidebarRow");
    assert_eq!(attention_row_tone, SidebarRowTone::Warning);

    // Browser target chips render as read-only Tag badges rather than orphaned clickable Chip controls.
    app.select_tab(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Browser,
    )
    .expect("open browser pane");
    store
        .tools()
        .browser()
        .active_browser_tab_key()
        .set(String::from("p:t:tab-1"));
    store
        .tools()
        .browser()
        .browser_tabs()
        .set(vec![crate::store::BrowserTabRow {
            key: String::from("p:t:tab-1"),
            project_id: String::from("p"),
            conversation_id: String::from("t"),
            tab_id: String::from("tab-1"),
            control_label: String::from("Agent"),
            is_human_control: false,
            title: String::from("Demo"),
            safe_url: String::from("https://example.org"),
            lifecycle: 1,
            page_version: 1,
            target_count: 1,
            targets: vec![crate::store::BrowserTargetRow {
                id: String::from("btn-submit"),
                role: String::from("button"),
                label: String::from("Submit"),
            }],
            screenshot_artifact: String::new(),
        }]);
    document.context_mut().flush_reactive().expect("flush");
    let toggle_id = collect_subtree_ids(document.context().world(), &mounted_roots)
        .into_iter()
        .find(|&id| {
            document
                .context()
                .world()
                .accessibility(id)
                .is_some_and(|a| a.label.as_deref() == Some("页面交互元素与摘录"))
        })
        .expect("browser details DisclosureHeaderButton");
    document
        .context_mut()
        .activate_node(toggle_id)
        .expect("expand browser details");
    document.context_mut().flush_reactive().expect("flush");
    let chip_node = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .targets
        .mounted_node_id(
            document.context().world(),
            &crate::target_ids::browser_target_chip_id("btn-submit"),
        )
        .expect("browser target tag mounted");
    let chip_texts: Vec<String> = find_entities::<Text>(document.context(), &[chip_node])
        .into_iter()
        .filter_map(|(_, te)| document.context().read(te, |t| t.value.clone()).ok())
        .collect();
    assert!(
        chip_texts.iter().any(|txt| txt.contains("Submit")),
        "expected readonly browser target tag containing Submit, got {chip_texts:?}"
    );
    assert!(
        document
            .context()
            .read(Entity::<Chip>::from_stable_id(chip_node), |_| ())
            .is_err()
    );

    // Layout prefs persistence & restore across reopen
    app.flush_workspace_layout_prefs_sync();
    let saved = crate::app::read_workspace_layout_prefs_from_home(home.path());
    assert_eq!(saved.right_terminal_dock_height_px, Some(380));
    assert_eq!(saved.sidebar_width_px, Some(290));
    drop(app);

    let runtime2 = reopen_runtime(home.path(), LiliaMode::Standard);
    let mut app2 = LiliaDesktopApp::from_harness(runtime2).expect("app2");
    let doc_id2 = DocumentId::new(9203).expect("doc id2");
    let mut document2 = super::open_document(doc_id2);
    app2.mount_window(WindowId::PRIMARY, document2.context_mut(), doc_id2)
        .expect("mount2");
    let store2 = app2
        .window_session(WindowId::PRIMARY)
        .expect("session2")
        .store;
    assert_eq!(
        store2
            .tools()
            .terminal()
            .right_terminal_dock_height_px()
            .get_untracked(),
        380
    );
    assert_eq!(store2.shell().sidebar_width_px().get_untracked(), 290);
}

fn count_element_tag(
    world: &nana_ui::runtime::UiWorld,
    roots: &[nana_ui::runtime::StableNodeId],
    expected_tag: &str,
) -> usize {
    collect_subtree_ids(world, roots)
        .into_iter()
        .filter(|id| {
            world.node(*id).is_some_and(|snapshot| match snapshot.kind {
                nana_ui::runtime::NodeKind::Element { ref tag } => tag.as_str() == expected_tag,
                _ => false,
            })
        })
        .count()
}

#[test]
fn batch1_zero_right_rail_and_frameless_conversation_on_startup() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(9301).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let session = app.window_session(WindowId::PRIMARY).expect("session");
    let shell_entity = session.shell;
    let has_right_rail = document
        .context()
        .read(shell_entity, |s| {
            s.model
                .layout()
                .region(&nana_ui::RegionId::Inspector)
                .is_some()
        })
        .expect("read shell");
    assert!(
        !has_right_rail,
        "DesktopShell must not define RegionId::Inspector right rail"
    );
    assert!(!session.store.shell().inspector_visible().get_untracked());
    assert_eq!(
        session.store.shell().dock_hidden().get_untracked(),
        crate::store::default_dock_hidden()
    );

    let roots = session.mounted.roots().to_vec();
    assert_eq!(
        count_element_tag(document.context().world(), &roots, "dock-header"),
        0,
        "solo frameless conversation must mount zero dock-header bars"
    );
    assert_eq!(
        count_element_tag(document.context().world(), &roots, "dock-title"),
        0,
        "solo frameless conversation must mount zero dock-title bars"
    );
    assert!(
        session
            .targets
            .mounted_node_id(document.context().world(), crate::target_ids::INSPECTOR)
            .is_none()
    );
    assert!(
        session
            .targets
            .mounted_node_id(
                document.context().world(),
                crate::target_ids::INSPECTOR_CLOSE
            )
            .is_none()
    );
}

#[test]
fn batch1_dock_smart_split_stack_and_close_restores_conversation() {
    use nana_ui::runtime::{Dock, Tabs};

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(9302).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.set_viewport_size(1440.0, 900.0);
    document.context_mut().flush_reactive().expect("flush");

    // 1) Open Terminal, Diff, and Files; all stack in the right Horizontal Dock group with zero bottom split.
    app.toggle_right_panel(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Terminal,
    )
    .expect("open terminal");
    app.toggle_right_panel(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Diff,
    )
    .expect("open diff");
    app.toggle_right_panel(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Files,
    )
    .expect("open files");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(crate::store::is_dock_pane_open_untracked(
            session.store,
            crate::store::WorkbenchTab::Terminal
        ));
        assert!(crate::store::is_dock_pane_open_untracked(
            session.store,
            crate::store::WorkbenchTab::Diff
        ));
        assert!(crate::store::is_dock_pane_open_untracked(
            session.store,
            crate::store::WorkbenchTab::Files
        ));

        let roots = session.mounted.roots().to_vec();
        assert_eq!(
            count_element_tag(document.context().world(), &roots, "dock-header"),
            1,
            "conversation must remain titleless while right-docked tool tabs share 1 dock-header"
        );
        let tab_strips = find_entities::<Tabs>(document.context(), &roots);
        assert!(
            tab_strips.iter().any(|(_, entity)| document
                .context()
                .read(*entity, |t| t.options.len() >= 3)
                .unwrap_or(false)),
            "Terminal, Diff, and Files must tab-stack inside a single right Dock Tabs strip"
        );
        let dock_entity = find_entities::<Dock>(document.context(), &roots)
            .into_iter()
            .next()
            .expect("Dock entity mounted")
            .1;
        let visible_root = document
            .context()
            .read(dock_entity, |d| d.visible_root())
            .expect("read dock")
            .expect("visible root");
        fn has_vertical_split(node: &nana_ui::runtime::DockNode) -> bool {
            match node {
                nana_ui::runtime::DockNode::Split {
                    axis: nana_ui::runtime::DockAxis::Vertical,
                    ..
                } => true,
                nana_ui::runtime::DockNode::Split { first, second, .. } => {
                    has_vertical_split(first) || has_vertical_split(second)
                }
                _ => false,
            }
        }
        assert!(
            !has_vertical_split(&visible_root),
            "no panel may dock at the bottom (vertical split): {visible_root:?}"
        );
        let flattened = visible_root.flatten();
        assert!(flattened.iter().any(|id| id.as_ref() == "conversation"));
        assert!(flattened.iter().any(|id| id.as_ref() == "terminal"));
        assert!(flattened.iter().any(|id| id.as_ref() == "diff"));
        assert!(flattened.iter().any(|id| id.as_ref() == "files"));
    }

    // 2) Close all open tool panes using INSPECTOR_CLOSE clicks and verify frameless Conversation restores.
    for step in 0..3 {
        let close_res = crate::agent_debug::handle_sync_request(
            &mut app,
            WindowId::PRIMARY,
            document.context_mut(),
            &serde_json::json!({
                "command": "ui-click",
                "targetId": crate::target_ids::INSPECTOR_CLOSE,
            }),
        );
        assert_eq!(close_res["ok"], true, "close step {step} failed");
        document.flush(viewport, &mut shaper).expect("flush close");
    }

    let session = app.window_session(WindowId::PRIMARY).expect("session");
    assert!(!session.store.shell().inspector_visible().get_untracked());
    assert_eq!(
        session.store.shell().active_tab().get_untracked(),
        crate::store::WorkbenchTab::Conversation
    );
    let roots = session.mounted.roots().to_vec();
    assert_eq!(
        count_element_tag(document.context().world(), &roots, "dock-header"),
        0,
        "closing all tool panes must restore solo frameless Conversation"
    );
}

#[test]
fn batch1_empty_conversation_centered_and_transitions_to_bottom() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(9303).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let (empty_composer_node, empty_composer_y, welcome_height, store) = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let node = session
            .targets
            .mounted_node_id(
                document.context().world(),
                crate::target_ids::COMPOSER_INPUT,
            )
            .expect("COMPOSER_INPUT mounted");
        let box_rect = document
            .context()
            .world()
            .layout_box(node)
            .expect("composer layout box");
        let welcome_node = session
            .targets
            .mounted_node_id(document.context().world(), crate::target_ids::TIMELINE)
            .expect("welcome timeline header mounted");
        let welcome_rect = document
            .context()
            .world()
            .layout_box(welcome_node)
            .expect("welcome layout box");
        (node, box_rect.y, welcome_rect.height, session.store)
    };
    assert!(
        welcome_height > 20.0,
        "empty welcome header must not collapse (got height={welcome_height})"
    );
    assert!(
        empty_composer_y > 540.0,
        "empty conversation composer should be anchored near the bottom (got y={empty_composer_y})"
    );

    // Adding a timeline entry should keep composer anchored at the bottom without remounting TextArea.
    store.conversation().timeline().timeline_entries().set(vec![
        crate::timeline::TimelineEntryRow::user("turn-1", "Hello"),
    ]);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let session = app.window_session(WindowId::PRIMARY).expect("session");
    let active_composer_node = session
        .targets
        .mounted_node_id(
            document.context().world(),
            crate::target_ids::COMPOSER_INPUT,
        )
        .expect("COMPOSER_INPUT still mounted");
    assert_eq!(
        active_composer_node, empty_composer_node,
        "transitioning from empty to active conversation must not unmount TextArea"
    );
    let active_y = document
        .context()
        .world()
        .layout_box(active_composer_node)
        .expect("active composer layout box")
        .y;
    assert!(
        (active_y - empty_composer_y).abs() < 40.0,
        "composer must remain anchored at bottom across empty->active transition (empty y={empty_composer_y}, active y={active_y})"
    );
}

#[test]
fn empty_canvas_shows_usage_overview() {
    use nana_ui::runtime::{CalendarHeatmap, Card, Progress, SegmentedOption, Text};

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(9304).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let store = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store;

    // Populate representative 3-range + multi-model usage stats and re-flush.
    let days_all: Vec<lilia_harness::UsageHeatmapDay> =
        crate::store::GlobalUsageOverview::empty_grid_now()
            .all
            .heatmap_days
            .into_iter()
            .enumerate()
            .map(|(i, d)| lilia_harness::UsageHeatmapDay {
                date_label: d.date_label,
                month: d.month,
                day: d.day,
                weekday: d.weekday,
                tokens: if !d.is_future && i % 3 == 0 {
                    (i as u64 + 1) * 900
                } else {
                    0
                },
                sessions: if !d.is_future && i % 3 == 0 { 2 } else { 0 },
                level: if d.is_future || i % 3 != 0 {
                    0
                } else {
                    ((i % 4) + 1) as u8
                },
                is_future: d.is_future,
            })
            .collect();

    let all_models = vec![
        lilia_harness::ModelUsageStats {
            model_id: String::from("anthropic/claude-sonnet-4"),
            total_tokens: 90_000,
            input_tokens: 68_000,
            output_tokens: 22_000,
            cache_read_tokens: 48_000,
            sessions: 10,
            estimated_cost_usd: 1.05,
            has_cost_estimate: true,
        },
        lilia_harness::ModelUsageStats {
            model_id: String::from("deepseek-chat"),
            total_tokens: 38_400,
            input_tokens: 28_200,
            output_tokens: 10_200,
            cache_read_tokens: 16_000,
            sessions: 4,
            estimated_cost_usd: 0.37,
            has_cost_estimate: true,
        },
    ];

    let range_30d = lilia_harness::UsageRangeStats {
        total_tokens: 64_200,
        input_tokens: 48_000,
        output_tokens: 16_200,
        cache_read_tokens: 32_000,
        cache_creation_tokens: 4_000,
        cache_hit_ratio: Some(0.665),
        estimated_cost_usd: 0.72,
        has_cost_estimate: true,
        total_sessions: 7,
        total_messages: 42,
        active_days: 5,
        current_streak_days: 3,
        peak_hour: Some(14),
        favorite_model: Some(String::from("anthropic/claude-sonnet-4")),
        models: all_models.clone(),
        heatmap_days: days_all.clone(),
    };
    let range_7d = lilia_harness::UsageRangeStats {
        total_tokens: 18_500,
        input_tokens: 14_000,
        output_tokens: 4_500,
        cache_read_tokens: 9_000,
        cache_creation_tokens: 1_000,
        cache_hit_ratio: Some(0.60),
        estimated_cost_usd: 0.21,
        has_cost_estimate: true,
        total_sessions: 3,
        total_messages: 16,
        active_days: 2,
        current_streak_days: 2,
        peak_hour: Some(11),
        favorite_model: Some(String::from("deepseek-chat")),
        models: vec![all_models[1].clone()],
        heatmap_days: days_all.clone(),
    };

    let mut stats = lilia_harness::GlobalUsageStats {
        total_tokens: 128_400,
        input_tokens: 96_200,
        output_tokens: 32_200,
        cache_read_tokens: 64_000,
        cache_creation_tokens: 8_000,
        cache_hit_ratio: Some(0.665),
        estimated_cost_usd: 1.42,
        has_cost_estimate: true,
        total_sessions: 14,
        total_messages: 86,
        active_days: 9,
        current_streak_days: 4,
        peak_hour: Some(9),
        favorite_model: Some(String::from("anthropic/claude-sonnet-4")),
        models: all_models,
        heatmap_weeks: lilia_harness::DEFAULT_USAGE_HEATMAP_WEEKS,
        heatmap_days: days_all,
        range_30d,
        range_7d,
    };
    let overview_state = crate::store::GlobalUsageOverview::from_harness(&stats);
    assert_eq!(overview_state.all.estimated_cost_label, "$1.42");
    assert_eq!(overview_state.all.cache_hit_label, "66.5%");
    assert_eq!(overview_state.all.peak_hour_label, "09:00");
    stats.has_cost_estimate = false;
    assert_eq!(
        crate::store::GlobalUsageOverview::from_harness(&stats)
            .all
            .estimated_cost_label,
        "--"
    );

    store.settings().global_usage().set(overview_state);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let (overview_node, heatmap_node) = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let overview = session
            .targets
            .mounted_node_id(
                document.context().world(),
                crate::target_ids::USAGE_OVERVIEW_CARD,
            )
            .expect("USAGE_OVERVIEW_CARD mounted after update");
        let heatmap = session
            .targets
            .mounted_node_id(
                document.context().world(),
                crate::target_ids::USAGE_HEATMAP_GRID,
            )
            .expect("USAGE_HEATMAP_GRID mounted after update");
        (overview, heatmap)
    };

    let tile_texts = find_entities::<Text>(document.context(), &[overview_node]);
    let texts: Vec<String> = tile_texts
        .iter()
        .filter_map(|(_, ent)| document.context().read(*ent, |t| t.value.to_string()).ok())
        .collect();
    let option_labels: Vec<String> =
        find_entities::<SegmentedOption>(document.context(), &[overview_node])
            .into_iter()
            .filter_map(|(_, ent)| {
                document
                    .context()
                    .read(ent, |opt| opt.label.to_string())
                    .ok()
            })
            .collect();
    for expected in ["概览", "模型", "全部", "30 天", "7 天"] {
        assert!(
            option_labels.iter().any(|l| l == expected),
            "missing expected usage segmented option `{expected}` in {option_labels:?}"
        );
    }
    let card_count = find_entities::<Card>(document.context(), &[overview_node]).len();
    assert!(
        card_count >= 7,
        "expected outer Card + 6 stat tile Cards, got {card_count}"
    );
    for expected in [
        "会话",
        "14",
        "消息",
        "86",
        "总 Token",
        "128k",
        "活跃天数",
        "9",
        "高峰时段",
        "09:00",
        "常用模型",
        "claude-sonnet-4",
    ] {
        assert!(
            texts.iter().any(|t| t == expected),
            "missing expected usage text `{expected}` in {texts:?}"
        );
    }

    // Verify 3x2 tile layout: row 1 labels share Y1, row 2 labels share Y2, and Y2 > Y1.
    let label_y = |lbl: &str| -> f32 {
        let (node_id, _) = tile_texts
            .iter()
            .find(|(_, ent)| {
                document
                    .context()
                    .read(*ent, |t| t.value == lbl)
                    .unwrap_or(false)
            })
            .unwrap_or_else(|| panic!("missing tile label `{lbl}`"));
        document
            .context()
            .world()
            .layout_box(*node_id)
            .expect("tile label layout box")
            .y
    };
    let r1 = [label_y("会话"), label_y("消息"), label_y("总 Token")];
    let r2 = [
        label_y("活跃天数"),
        label_y("高峰时段"),
        label_y("常用模型"),
    ];
    assert!(
        r1.windows(2).all(|w| (w[0] - w[1]).abs() < 2.0),
        "row 1 tiles must share Y: {r1:?}"
    );
    assert!(
        r2.windows(2).all(|w| (w[0] - w[1]).abs() < 2.0),
        "row 2 tiles must share Y: {r2:?}"
    );
    assert!(r2[0] > r1[0] + 20.0, "row 2 must sit below row 1");

    let overview_rect = document
        .context()
        .world()
        .layout_box(overview_node)
        .expect("overview card rect");
    assert!(
        (overview_rect.width - 524.0).abs() <= 4.0
            && overview_rect.height >= 220.0
            && overview_rect.height <= 360.0,
        "usage card geometry out of expected bounds: {overview_rect:?}"
    );
    let heatmap_rect = document
        .context()
        .world()
        .layout_box(heatmap_node)
        .expect("heatmap grid rect");
    assert!(
        (heatmap_rect.width - 492.0).abs() <= 2.0,
        "26-week 15px CalendarHeatmap must be 492px wide (got width={})",
        heatmap_rect.width
    );

    let cal_model = document
        .context()
        .read(
            nana_ui::runtime::Entity::<CalendarHeatmap>::from_stable_id(heatmap_node),
            |cal| cal.model(),
        )
        .expect("CalendarHeatmap entity mounted");
    assert_eq!(
        cal_model.week_count(),
        26,
        "heatmap must render 26 week columns"
    );
    assert_eq!(cal_model.cells.len(), 182, "heatmap must hold 26 * 7 cells");
    assert_eq!(cal_model.label_width, 0.0, "weekday label gutter must be 0");
    assert_eq!(
        cal_model.month_label_height, 0.0,
        "month label gutter must be 0"
    );

    // Clicking "7 天" range pill updates metrics to 7-day data.
    let click_7d = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::USAGE_RANGE_7D,
        }),
    );
    assert_eq!(click_7d["ok"], true, "click 7d failed: {click_7d:?}");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("flush 7d");
    let texts_7d: Vec<String> = find_entities::<Text>(document.context(), &[overview_node])
        .into_iter()
        .filter_map(|(_, ent)| document.context().read(ent, |t| t.value.to_string()).ok())
        .collect();
    assert!(
        texts_7d.iter().any(|t| t == "19k") && texts_7d.iter().any(|t| t == "11:00"),
        "7d range must switch displayed totals to 19k / 11:00, got {texts_7d:?}"
    );

    // Clicking "模型" tab displays per-model breakdown.
    let click_models = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::USAGE_TAB_MODELS,
        }),
    );
    assert_eq!(
        click_models["ok"], true,
        "click models tab failed: {click_models:?}"
    );
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("flush models");
    let texts_models: Vec<String> = find_entities::<Text>(document.context(), &[overview_node])
        .into_iter()
        .filter_map(|(_, ent)| document.context().read(ent, |t| t.value.to_string()).ok())
        .collect();
    assert!(
        texts_models.iter().any(|t| t == "deepseek-chat"),
        "Models tab must show 7d model `deepseek-chat`, got {texts_models:?}"
    );
    let progress_bars = find_entities::<Progress>(document.context(), &[overview_node]);
    assert!(
        !progress_bars.is_empty(),
        "Models tab must render NanaUI Progress share bars"
    );
}

#[test]
fn titlebar_mounts_visible_window_controls_without_overlap() {
    use nana_ui::runtime::{AppTitleBar, AppTitleBarControls, Entity};

    let doc_id = DocumentId::new(9305).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let handles = crate::view::mount_workbench_view_with_handles(
        document.context_mut(),
        doc_id,
        WorkbenchStore::initial(LiliaMode::Standard),
    )
    .expect("mount workbench handles");

    let viewport = LayoutViewport::new(1280.0, 800.0);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let title_bar_id = document
        .context()
        .read(handles.shell, |shell| shell.title_bar)
        .expect("read shell")
        .expect("DesktopShell must mount AppTitleBar");
    let (show_window_controls, controls_id) = document
        .context()
        .read(Entity::<AppTitleBar>::from_stable_id(title_bar_id), |bar| {
            (bar.show_window_controls, bar.controls)
        })
        .expect("read AppTitleBar");
    assert!(
        show_window_controls,
        "AppTitleBar must keep show_window_controls enabled"
    );
    let controls_id = controls_id.expect("AppTitleBar must mount controls slot");

    let world = document.context().world();
    assert!(
        world.is_mounted(controls_id),
        "AppTitleBarControls must be mounted"
    );
    let controls_layout = world
        .layout_node(controls_id)
        .expect("controls layout node");
    assert!(
        !controls_layout.intent.hidden,
        "AppTitleBarControls must not be hidden"
    );
    document
        .context()
        .read(
            Entity::<AppTitleBarControls>::from_stable_id(controls_id),
            |_| (),
        )
        .expect("controls node must be AppTitleBarControls");

    #[cfg(not(target_os = "macos"))]
    {
        use nana_ui::runtime::TITLE_BAR_HEIGHT;

        let controls_node = world.node(controls_id).expect("controls node");
        assert_eq!(
            controls_node.children.len(),
            3,
            "Windows/Linux titlebar must mount Minimize, Maximize, Close buttons"
        );
        let controls_box = world
            .layout_box(controls_id)
            .expect("AppTitleBarControls layout box");
        assert!(
            controls_box.width > 0.0
                && controls_box.height > 0.0
                && controls_box.y >= 0.0
                && controls_box.y + controls_box.height <= TITLE_BAR_HEIGHT + 0.5,
            "AppTitleBarControls must sit inside top titlebar band: {controls_box:?}"
        );
        for (idx, child_id) in controls_node.children.iter().enumerate() {
            let child_box = world
                .layout_box(*child_id)
                .unwrap_or_else(|| panic!("window control button {idx} missing layout box"));
            assert!(
                child_box.width > 0.0 && child_box.height > 0.0,
                "window control button {idx} must have positive size: {child_box:?}"
            );
            assert!(
                child_box.x >= controls_box.x - 0.5
                    && child_box.x + child_box.width <= viewport.width + 0.5
                    && child_box.y >= 0.0
                    && child_box.y + child_box.height <= TITLE_BAR_HEIGHT + 0.5,
                "window control button {idx} out of top-right titlebar bounds: {child_box:?}"
            );
        }

        let more_panels_id = handles
            .targets
            .mounted_node_id(world, crate::target_ids::TITLEBAR_MORE_PANELS)
            .expect("TITLEBAR_MORE_PANELS mounted");
        let more_panels_box = world
            .layout_box(more_panels_id)
            .expect("TITLEBAR_MORE_PANELS layout box");
        assert!(
            more_panels_box.x + more_panels_box.width <= controls_box.x + 0.5,
            "trailing toolbar ({more_panels_box:?}) must not overlap window controls ({controls_box:?})"
        );
    }
}

#[test]
fn danger_error_toast_splits_code_and_wraps_long_message() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(9306).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.set_viewport_size(1280.0, 800.0);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    // Measure a single-line info toast first for baseline comparison.
    let short_err = crate::app::DesktopError::Harness(lilia_harness::HarnessError::Agent(
        String::from("short"),
    ));
    app.record_error_status(WindowId::PRIMARY, document.context_mut(), &short_err);
    document
        .flush(viewport, &mut shaper)
        .expect("layout flush short");
    let short_height = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let toast_entity = session.active_toasts[0];
        document
            .context()
            .world()
            .layout_box(toast_entity.stable_id())
            .expect("short toast layout box")
            .height
    };
    app.dismiss_toast(WindowId::PRIMARY, document.context_mut())
        .expect("dismiss short toast");
    document
        .flush(viewport, &mut shaper)
        .expect("layout flush clear");

    let long_detail = "model endpoint returned HTTP 402: This model is from OpenCode API, which is billed from your balance, not your Go subscription. Your balance is empty.";
    let long_err = crate::app::DesktopError::Harness(lilia_harness::HarnessError::Agent(format!(
        "agent.adapter.http_status: {long_detail}"
    )));
    app.record_error_status(WindowId::PRIMARY, document.context_mut(), &long_err);
    document
        .flush(viewport, &mut shaper)
        .expect("layout flush long");

    let session = app.window_session(WindowId::PRIMARY).expect("session");
    assert_eq!(session.active_toasts.len(), 1);
    let toast_entity = session.active_toasts[0];
    let (title, description) = document
        .context()
        .read(toast_entity, |toast| {
            (
                toast.title.to_string(),
                toast.description.as_deref().map(str::to_owned),
            )
        })
        .expect("read toast");
    assert_eq!(title, "模型请求失败");
    assert_eq!(description.as_deref(), Some(long_detail));

    let long_box = document
        .context()
        .world()
        .layout_box(toast_entity.stable_id())
        .expect("long toast layout box");
    assert!(
        long_box.height > short_height + 16.0,
        "long danger toast must wrap across multiple lines (short={short_height}, long={})",
        long_box.height
    );
    assert!(
        long_box.height <= 360.0,
        "wrapped toast must fit within TOAST_MAX_HEIGHT: {}",
        long_box.height
    );
}

struct CloseLifecycleTestApp {
    home: tempfile::TempDir,
    inner: LiliaDesktopApp,
}

impl nana_ui::ApplicationState for CloseLifecycleTestApp {
    type Message = crate::view::DesktopMessage;
    type Error = crate::app::DesktopError;

    fn initialize(
        _context: &nana_ui::RuntimeProgramContext<Self::Message>,
    ) -> Result<Self, Self::Error> {
        let home = tempfile::tempdir().expect("isolated temp home");
        let runtime = super::open_runtime(home.path(), LiliaMode::Standard)?;
        let inner = LiliaDesktopApp::from_harness(runtime)?;
        Ok(Self { home, inner })
    }

    fn window_closed(&mut self, id: WindowId) {
        self.inner.window_closed(id);
    }

    fn theme(&self) -> std::sync::Arc<nana_ui::theme::CompiledTheme> {
        self.inner.theme()
    }

    fn build(
        &mut self,
        window: &mut nana_ui::ApplicationWindow,
        context: &nana_ui::RuntimeProgramContext<Self::Message>,
    ) -> Result<(), Self::Error> {
        self.inner.build(window, context)
    }

    fn window_event(
        &mut self,
        event: &nana_ui_platform::WindowEvent,
        context: &nana_ui::RuntimeProgramContext<Self::Message>,
    ) -> nana_ui::RuntimeProgramUpdate {
        self.inner.window_event(event, context)
    }

    fn input_event(
        &mut self,
        id: WindowId,
        input: nana_ui::RoutedInput<'_>,
        windows: &mut std::collections::HashMap<WindowId, nana_ui::ApplicationWindow>,
        context: &nana_ui::RuntimeProgramContext<Self::Message>,
    ) -> Result<nana_ui::RuntimeProgramUpdate, nana_ui::runtime::FrameworkError> {
        self.inner.input_event(id, input, windows, context)
    }

    fn next_wakeup(&self) -> Option<std::time::Instant> {
        self.inner.next_wakeup()
    }

    fn wake(
        &mut self,
        now: std::time::Instant,
        windows: &mut std::collections::HashMap<WindowId, nana_ui::ApplicationWindow>,
        context: &nana_ui::RuntimeProgramContext<Self::Message>,
    ) -> nana_ui::RuntimeProgramUpdate {
        self.inner.wake(now, windows, context)
    }

    fn close_requested(
        &mut self,
        id: WindowId,
        windows: &mut std::collections::HashMap<WindowId, nana_ui::ApplicationWindow>,
        context: &nana_ui::RuntimeProgramContext<Self::Message>,
    ) -> nana_ui::RuntimeProgramUpdate {
        self.inner.close_requested(id, windows, context)
    }

    fn update(
        &mut self,
        message: Self::Message,
        windows: &mut std::collections::HashMap<WindowId, nana_ui::ApplicationWindow>,
        context: &nana_ui::RuntimeProgramContext<Self::Message>,
    ) -> nana_ui::RuntimeProgramUpdate {
        self.inner.update(message, windows, context)
    }
}

#[test]
fn closing_primary_window_via_runtime_application_persists_layout_and_drafts_without_disposed_signal_panic()
 {
    use nana_ui::headless::{HeadlessOptions, HeadlessRuntime, headless_geometry};
    use nana_ui_devtools::offscreen::{OffscreenSnapshots, gpu_probe};
    use nana_ui_platform::WindowEvent;
    use std::time::Duration;

    use crate::messages::{ConversationMsg, ShellMsg};

    let probe = gpu_probe();
    assert!(
        probe.available,
        "offscreen GPU adapter unavailable: {}",
        probe.reason.as_deref().unwrap_or("unknown reason")
    );
    let snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
    let mut rt = HeadlessRuntime::<nana_ui::RuntimeApplication<CloseLifecycleTestApp>>::new(
        snapshots.gpu,
        nana_ui::WindowDescriptor::new("LiliaCode"),
        headless_geometry((1280.0, 800.0), 1.0),
        HeadlessOptions::default(),
    )
    .expect("create headless runtime");
    rt.turn_until_quiescent(Duration::from_millis(16), 8);

    let home_path = rt.program().state.home.path().to_path_buf();
    assert!(
        rt.program()
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .is_some()
    );

    // Mutate layout preferences and simulate an uncommitted mid-drag sidebar resize.
    rt.update(ShellMsg::ToggleSidebar.into());
    rt.update(ShellMsg::ToggleDiffLayout.into());
    {
        let program = rt.program_mut();
        let window = program
            .windows
            .get(&WindowId::PRIMARY)
            .expect("primary application window");
        program.state.inner.set_sidebar_width_px(
            WindowId::PRIMARY,
            window.document.context(),
            312,
            false,
        );
    }

    // Type a composer draft and close immediately before the 800ms debounce timer fires.
    rt.update(
        ConversationMsg::DraftPromptChanged(String::from("unsaved before immediate close")).into(),
    );

    rt.window_event(WindowEvent::CloseRequested {
        id: WindowId::PRIMARY,
    });

    assert!(rt.window(WindowId::PRIMARY).is_none());
    assert!(
        rt.program()
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .is_none()
    );

    let saved_prefs = crate::app::read_workspace_layout_prefs_from_home(&home_path);
    assert!(!saved_prefs.sidebar_visible);
    assert!(saved_prefs.diff_split_layout);
    assert_eq!(saved_prefs.sidebar_width_px, Some(312));

    let saved_drafts = crate::app::read_drafts_from_home(&home_path);
    assert!(
        saved_drafts
            .conversation_drafts
            .values()
            .any(|(text, _)| text == "unsaved before immediate close"),
        "expected unsent draft to be flushed on window close, got {:?}",
        saved_drafts.conversation_drafts
    );

    // Reopening from the same home must restore both layout preferences and the unsent draft.
    let _home = std::mem::replace(
        &mut rt.program_mut().state.home,
        tempfile::tempdir().expect("spare home"),
    );
    drop(rt);
    let runtime2 = reopen_runtime(&home_path, LiliaMode::Standard);
    let mut app2 = LiliaDesktopApp::from_harness(runtime2).expect("app2");
    let doc2_id = DocumentId::new(9801).expect("doc2 id");
    let mut document2 = super::open_document(doc2_id);
    app2.mount_window(WindowId::PRIMARY, document2.context_mut(), doc2_id)
        .expect("mount2");
    let store2 = app2
        .window_session(WindowId::PRIMARY)
        .expect("session2")
        .store;
    assert!(!store2.shell().sidebar_visible().get_untracked());
    assert!(store2.shell().diff_split_layout().get_untracked());
    assert_eq!(store2.shell().sidebar_width_px().get_untracked(), 312);
    assert_eq!(
        store2
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked(),
        "unsaved before immediate close"
    );
}

#[test]
fn tray_quit_and_confirm_close_persist_layout_and_drafts_on_window_closed() {
    use nana_ui::headless::{HeadlessOptions, HeadlessRuntime, headless_geometry};
    use nana_ui_devtools::offscreen::{OffscreenSnapshots, gpu_probe};
    use nana_ui_platform::WindowEvent;
    use nana_ui_platform::host::WindowCommand;
    use std::time::Duration;

    use crate::app::tray::TrayEvent;
    use crate::messages::{ConversationMsg, ShellMsg};

    let probe = gpu_probe();
    assert!(
        probe.available,
        "offscreen GPU adapter unavailable: {}",
        probe.reason.as_deref().unwrap_or("unknown reason")
    );

    // 1) Idle TrayEvent::Quit closes the window and persists dirty domain state in window_closed.
    let snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
    let mut rt1 = HeadlessRuntime::<nana_ui::RuntimeApplication<CloseLifecycleTestApp>>::new(
        snapshots.gpu.clone(),
        nana_ui::WindowDescriptor::new("LiliaCode"),
        headless_geometry((1280.0, 800.0), 1.0),
        HeadlessOptions::default(),
    )
    .expect("create headless runtime 1");
    rt1.turn_until_quiescent(Duration::from_millis(16), 8);
    let home1 = rt1.program().state.home.path().to_path_buf();

    rt1.update(ConversationMsg::DraftPromptChanged(String::from("draft via tray quit")).into());
    let tray_cmds = {
        let program = rt1.program_mut();
        let window = program
            .windows
            .get_mut(&WindowId::PRIMARY)
            .expect("primary window 1");
        let cx = window.document.context_mut();
        program
            .state
            .inner
            .set_sidebar_width_px(WindowId::PRIMARY, cx, 276, false);
        program
            .state
            .inner
            .handle_tray_event(WindowId::PRIMARY, cx, TrayEvent::Quit)
            .expect("handle tray quit")
    };
    assert_eq!(tray_cmds, vec![WindowCommand::Close(WindowId::PRIMARY)]);
    rt1.apply_update(nana_ui::RuntimeProgramUpdate {
        window_commands: tray_cmds,
        ..nana_ui::RuntimeProgramUpdate::default()
    });
    assert!(rt1.window(WindowId::PRIMARY).is_none());
    let prefs1 = crate::app::read_workspace_layout_prefs_from_home(&home1);
    assert_eq!(prefs1.sidebar_width_px, Some(276));
    let drafts1 = crate::app::read_drafts_from_home(&home1);
    assert!(
        drafts1
            .conversation_drafts
            .values()
            .any(|(text, _)| text == "draft via tray quit")
    );

    // 2) Active-work TrayEvent::Quit opens confirmation dialog, then ConfirmPendingAction closes
    //    and persists dirty domain state cleanly via window_closed.
    let mut rt2 = HeadlessRuntime::<nana_ui::RuntimeApplication<CloseLifecycleTestApp>>::new(
        snapshots.gpu,
        nana_ui::WindowDescriptor::new("LiliaCode"),
        headless_geometry((1280.0, 800.0), 1.0),
        HeadlessOptions::default(),
    )
    .expect("create headless runtime 2");
    rt2.turn_until_quiescent(Duration::from_millis(16), 8);
    let home2 = rt2.program().state.home.path().to_path_buf();

    rt2.update(ConversationMsg::DraftPromptChanged(String::from("draft via confirm close")).into());
    let ask_cmds = {
        let program = rt2.program_mut();
        let window = program
            .windows
            .get_mut(&WindowId::PRIMARY)
            .expect("primary window 2");
        let cx = window.document.context_mut();
        let store = program
            .state
            .inner
            .live_store(WindowId::PRIMARY, cx)
            .expect("live store 2");
        store
            .conversation()
            .live()
            .generating_conversation_ids()
            .set(vec![String::from("active-task")]);
        program
            .state
            .inner
            .set_right_terminal_dock_height_px(WindowId::PRIMARY, cx, 410);
        program
            .state
            .inner
            .handle_tray_event(WindowId::PRIMARY, cx, TrayEvent::Quit)
            .expect("tray quit prompts confirm")
    };
    assert!(
        !ask_cmds
            .iter()
            .any(|cmd| matches!(cmd, WindowCommand::Close(_)))
    );
    assert!(
        rt2.program()
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session 2")
            .store
            .shell()
            .confirm_open()
            .get_untracked()
    );

    rt2.update(ShellMsg::ConfirmPendingAction.into());
    // ConfirmCloseWindow returns Close -> HeadlessRuntime closes window and delivers Closed -> window_closed.
    if rt2.window(WindowId::PRIMARY).is_some() {
        rt2.window_event(WindowEvent::CloseRequested {
            id: WindowId::PRIMARY,
        });
    }
    assert!(rt2.window(WindowId::PRIMARY).is_none());
    let prefs2 = crate::app::read_workspace_layout_prefs_from_home(&home2);
    assert_eq!(prefs2.right_terminal_dock_height_px, Some(410));
    let drafts2 = crate::app::read_drafts_from_home(&home2);
    assert!(
        drafts2
            .conversation_drafts
            .values()
            .any(|(text, _)| text == "draft via confirm close")
    );
}

#[test]
fn sidebar_rows_single_line_indented_session_background_and_single_line_status_bar() {
    use nana_ui::runtime::{
        FlexWrap, SegmentedControl, SelectionChrome, SettingsSidebar, SidebarRow, StatusBar,
        WhiteSpaceSpec, sidebar_row_depth_inset,
    };
    use nana_ui::theme::space;

    let doc_id = DocumentId::new(1099).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let narrow_viewport = LayoutViewport::new(900.0, 800.0);

    let long_project = "这是一个非常非常长的项目名称用于测试侧边栏项目行在窄宽度下绝对不会自动换行而应保持单行省略显示_0123456789";
    let short_project = "ShortProj";
    let long_conversation = "这是一个非常非常长的会话标题用于测试侧边栏会话行在窄宽度下绝对不会自动换行且背景从图标位置开始缩进_0123456789";
    let short_conversation = "ShortTask";
    let temp_conversation = "TempChat";

    let mut initial = populated_sample_store();
    initial.shell.sidebar_visible = true;
    initial.shell.sidebar_width_px = 180;
    initial.shell.projects = vec![
        crate::store::ProjectRow {
            id: String::from(lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID),
            name: String::from(lilia_harness::DEFAULT_WORKSPACE_PROJECT_NAME),
            workspace_path: String::from("G:\\DefaultWorkspace"),
        },
        crate::store::ProjectRow {
            id: String::from("proj-long"),
            name: String::from(long_project),
            workspace_path: String::from("G:\\LongProj"),
        },
        crate::store::ProjectRow {
            id: String::from("proj-short"),
            name: String::from(short_project),
            workspace_path: String::from("G:\\ShortProj"),
        },
    ];
    initial.shell.conversations = vec![
        crate::store::ConversationRow {
            id: String::from("task-long"),
            project_id: String::from("proj-long"),
            title: String::from(long_conversation),
            run_state: lilia_harness::ConversationRunState::Idle,
            updated_at_ms: 0,
            labels: Vec::new(),
            forked_from: None,
            of_workflow_run: false,
        },
        crate::store::ConversationRow {
            id: String::from("task-short"),
            project_id: String::from("proj-short"),
            title: String::from(short_conversation),
            run_state: lilia_harness::ConversationRunState::Idle,
            updated_at_ms: 0,
            labels: Vec::new(),
            forked_from: None,
            of_workflow_run: false,
        },
        crate::store::ConversationRow {
            id: String::from("task-temp"),
            project_id: String::from(lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID),
            title: String::from(temp_conversation),
            run_state: lilia_harness::ConversationRunState::Idle,
            updated_at_ms: 0,
            labels: Vec::new(),
            forked_from: None,
            of_workflow_run: false,
        },
    ];
    initial.shell.active_project_id = String::from("proj-long");
    initial.shell.active_conversation_id = String::from("task-long");
    initial.shell.remote_host_enabled = true;
    initial.shell.remote_state_label = String::from("connected");
    initial.tools.git.git_is_repo = true;
    initial.tools.git.git_branch =
        String::from("feature/very-long-git-branch-name-that-must-truncate-on-single-line");
    initial.settings.total_tokens = 123_456;
    initial.settings.cache_hit_label = String::from("82%");
    initial.conversation.timeline.telemetry_context_window = 200_000;
    initial.conversation.timeline.telemetry_context_used_tokens = 64_000;
    initial.conversation.timeline.telemetry_context_percent = Some(32);

    let (mounted, store) =
        mount_workbench_view(document.context_mut(), doc_id, initial).expect("mount");
    for _ in 0..3 {
        document.context_mut().flush_reactive().expect("flush");
        document
            .flush(narrow_viewport, &mut shaper)
            .expect("layout");
    }

    let assert_sidebar_rows_projected_single_line = |doc: &RuntimeDocument| {
        let rows = find_entities::<SidebarRow>(doc.context(), mounted.roots());
        assert!(!rows.is_empty());
        for (node_id, entity) in &rows {
            let label = doc
                .context()
                .read(*entity, |r| r.label.clone())
                .expect("read SidebarRow");
            let projected = doc
                .context()
                .world()
                .node_style(*node_id)
                .unwrap_or_else(|| {
                    panic!("projected NodeStyle for SidebarRow `{label}` must exist")
                });
            assert_eq!(
                projected.layout.white_space,
                WhiteSpaceSpec::Nowrap,
                "SidebarRow `{label}` projected style must set WhiteSpaceSpec::Nowrap"
            );
            assert!(
                projected.layout.text_overflow_ellipsis,
                "SidebarRow `{label}` projected style must set text_overflow_ellipsis = true"
            );
        }
        rows
    };

    let sidebar_rows = assert_sidebar_rows_projected_single_line(&document);

    let row_box = |label: &str| {
        let (node_id, _) = sidebar_rows
            .iter()
            .find(|(_, e)| {
                document
                    .context()
                    .read(*e, |r| r.label.as_ref() == label)
                    .unwrap_or(false)
            })
            .unwrap_or_else(|| panic!("SidebarRow `{label}` must exist"));
        document
            .context()
            .world()
            .layout_box(*node_id)
            .unwrap_or_else(|| panic!("LayoutBox for `{label}` must exist"))
    };

    let long_proj_box = row_box(long_project);
    let short_proj_box = row_box(short_project);
    let long_conversation_box = row_box(long_conversation);
    let short_conversation_box = row_box(short_conversation);
    let temp_conversation_box = row_box(temp_conversation);

    assert!(
        (long_proj_box.height - short_proj_box.height).abs() < 0.5,
        "long project row must stay single-line (long={}, short={})",
        long_proj_box.height,
        short_proj_box.height
    );
    assert!(
        (long_conversation_box.height - short_conversation_box.height).abs() < 0.5,
        "long session row must stay single-line (long={}, short={})",
        long_conversation_box.height,
        short_conversation_box.height
    );

    let expected_indent = (sidebar_row_depth_inset(1) - space::MD).max(0.0);
    assert!(
        ((long_conversation_box.x - long_proj_box.x) - expected_indent).abs() < 0.5,
        "child session row background box must indent by {expected_indent}px to icon edge (proj_x={}, task_x={})",
        long_proj_box.x,
        long_conversation_box.x
    );
    assert!(
        ((long_conversation_box.x + long_conversation_box.width)
            - (long_proj_box.x + long_proj_box.width))
            .abs()
            < 0.5,
        "child session row right edge must stay aligned with project row right edge (proj_right={}, task_right={})",
        long_proj_box.x + long_proj_box.width,
        long_conversation_box.x + long_conversation_box.width
    );
    assert!(
        ((temp_conversation_box.x - long_proj_box.x) - expected_indent).abs() < 0.5,
        "default workspace session row must indent by {expected_indent}px (proj_x={}, temp_x={})",
        long_proj_box.x,
        temp_conversation_box.x
    );

    let status_bars = find_entities::<StatusBar>(document.context(), mounted.roots());
    assert_eq!(status_bars.len(), 1);
    let (sb_id, _) = status_bars[0];
    let sb_narrow_box = document
        .context()
        .world()
        .layout_box(sb_id)
        .expect("StatusBar narrow layout box");

    let wide_viewport = LayoutViewport::new(1600.0, 800.0);
    document
        .flush(wide_viewport, &mut shaper)
        .expect("wide layout");
    let sb_wide_box = document
        .context()
        .world()
        .layout_box(sb_id)
        .expect("StatusBar wide layout box");
    assert!(
        (sb_narrow_box.height - sb_wide_box.height).abs() < 0.5,
        "status bar must remain single-line at narrow width (narrow={}, wide={})",
        sb_narrow_box.height,
        sb_wide_box.height
    );

    store
        .shell()
        .active_tab()
        .set(crate::store::WorkbenchTab::Settings);
    for _ in 0..3 {
        document
            .context_mut()
            .flush_reactive()
            .expect("flush settings");
        document
            .flush(narrow_viewport, &mut shaper)
            .expect("settings layout");
    }
    assert!(
        !find_entities::<SettingsSidebar>(document.context(), mounted.roots()).is_empty(),
        "Settings view must mount SettingsSidebar"
    );
    let _settings_sidebar_rows = assert_sidebar_rows_projected_single_line(&document);

    let assert_all_segmented_nowrap = |doc: &RuntimeDocument, ctx: &str| {
        let segmented_bars = find_entities::<SegmentedControl>(doc.context(), mounted.roots());
        let mut checked = 0usize;
        let mut seen = Vec::new();
        for (node_id, entity) in segmented_bars {
            let (label, chrome, wrap) = doc
                .context()
                .read(entity, |s| {
                    (s.label.clone(), s.chrome_value(), s.wrap_value())
                })
                .expect("read SegmentedControl");
            seen.push((label.clone(), chrome, wrap));
            if chrome != SelectionChrome::Segmented || label.is_none() {
                continue;
            }
            checked += 1;
            assert!(
                !wrap,
                "[{ctx}] SegmentedControl `{label:?}` must set wrap = false"
            );
            let projected = doc
                .context()
                .world()
                .node_style(node_id)
                .unwrap_or_else(|| {
                    panic!(
                        "[{ctx}] projected NodeStyle for SegmentedControl `{label:?}` must exist"
                    )
                });
            assert_eq!(
                projected.layout.flex_wrap,
                FlexWrap::NoWrap,
                "[{ctx}] SegmentedControl `{label:?}` projected style must use FlexWrap::NoWrap"
            );
        }
        assert!(
            checked > 0,
            "[{ctx}] expected mounted SelectionChrome::Segmented controls, seen={seen:?}"
        );
    };
    assert_all_segmented_nowrap(&document, "settings-appearance");

    store
        .settings()
        .active_settings_section()
        .set(crate::store::SettingsSection::Capabilities);
    for _ in 0..3 {
        document
            .context_mut()
            .flush_reactive()
            .expect("flush capabilities");
        document
            .flush(narrow_viewport, &mut shaper)
            .expect("capabilities layout");
    }
    assert_all_segmented_nowrap(&document, "settings-capabilities");

    store
        .shell()
        .dock_hidden()
        .update(|hidden| hidden.retain(|id| id != "diff"));
    store
        .shell()
        .active_tab()
        .set(crate::store::WorkbenchTab::Diff);
    store
        .shell()
        .active_right_panel()
        .set(crate::store::WorkbenchTab::Diff);
    store.shell().inspector_visible().set(true);
    for _ in 0..3 {
        document.context_mut().flush_reactive().expect("flush diff");
        document
            .flush(narrow_viewport, &mut shaper)
            .expect("diff layout");
    }
    assert_all_segmented_nowrap(&document, "diff");
}

#[test]
fn settings_telemetry_syncs_prompt_assembly_and_toggles_preview() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1099).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let store = app
        .window_session(WindowId::PRIMARY)
        .expect("window session")
        .store;
    let settings = store.settings();

    let baseline_hash = settings.prompt_prefix_hash().get_untracked();
    assert!(
        !baseline_hash.is_empty(),
        "prompt prefix hash must populate on mount"
    );
    assert!(!settings.prompt_model_family().get_untracked().is_empty());
    let layers = settings.prompt_layers().get_untracked();
    assert!(layers.iter().any(|l| l.segment_id == "builtin.000.core"));
    assert!(layers.iter().any(|l| l.segment_id == "builtin.010.mode"));
    assert!(
        layers
            .iter()
            .any(|l| l.segment_id == "builtin.020.model_overlay")
    );
    assert!(!settings.prompt_plan_mode_active().get_untracked());
    assert!(!settings.prompt_preview_expanded().get_untracked());

    // Open Settings -> Advanced -> system tab where prompt inspection card renders.
    settings
        .active_settings_section()
        .set(crate::store::SettingsSection::Advanced);
    settings.advanced_subtab().set(String::from("system"));
    document
        .context_mut()
        .flush_reactive()
        .expect("flush settings");
    document
        .flush(viewport, &mut shaper)
        .expect("layout settings");

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        crate::messages::SettingsMsg::TogglePromptPreview.into(),
    )
    .expect("toggle prompt preview open");
    document
        .context_mut()
        .flush_reactive()
        .expect("flush expanded");
    document
        .flush(viewport, &mut shaper)
        .expect("layout expanded");
    assert!(settings.prompt_preview_expanded().get_untracked());

    // Create a conversation and toggle Plan Mode via UI message: static prefix hash must stay invariant
    // while `prompt_plan_mode_active` flips and the Trailing `plan_mode` layer appears.
    app.dispatch_window_action(
        WindowId::PRIMARY,
        document.context_mut(),
        &ActionId::new(ACTION_NEW_CONVERSATION),
    )
    .expect("create new task");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        crate::messages::ConversationMsg::TogglePlanMode.into(),
    )
    .expect("toggle plan mode on");
    document
        .context_mut()
        .flush_reactive()
        .expect("flush plan mode");
    document
        .flush(viewport, &mut shaper)
        .expect("layout plan mode");

    assert_eq!(
        settings.prompt_prefix_hash().get_untracked(),
        baseline_hash,
        "enabling Plan Mode must keep static KV prefix hash invariant"
    );
    assert!(settings.prompt_plan_mode_active().get_untracked());
    assert!(
        settings
            .prompt_layers()
            .get_untracked()
            .iter()
            .any(|l| l.segment_id == "trailing.plan_mode" && l.placement == "Trailing")
    );

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        crate::messages::SettingsMsg::TogglePromptPreview.into(),
    )
    .expect("toggle prompt preview closed");
    assert!(!settings.prompt_preview_expanded().get_untracked());

    // Saving a new default provider must immediately synchronize `prompt_model_id` & `prompt_model_family`.
    settings
        .draft_provider_id()
        .set(String::from("gemini-test"));
    settings
        .draft_provider_label()
        .set(String::from("Gemini Test"));
    settings
        .draft_protocol_family()
        .set(String::from("openai.chat-completions"));
    settings
        .draft_endpoint()
        .set(String::from("http://127.0.0.1:18080/v1"));
    settings
        .draft_provider_model_rows()
        .set(enabled_model_rows(&["gemini-2.5-pro"]));
    settings.draft_provider_is_default().set(true);
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        crate::messages::SettingsMsg::SaveProviderProfile.into(),
    )
    .expect("save default provider");
    document
        .context_mut()
        .flush_reactive()
        .expect("flush provider sync");
    assert_eq!(settings.prompt_model_id().get_untracked(), "gemini-2.5-pro");
    assert_eq!(settings.prompt_model_family().get_untracked(), "Gemini");
}

#[test]
fn sidebar_footer_settings_row_is_vertically_centered_between_divider_and_bottom() {
    for (index, appearance) in [ThemeAppearance::Light, ThemeAppearance::Dark]
        .into_iter()
        .enumerate()
    {
        let doc_id = DocumentId::new(1950 + index as u64).expect("valid document id");
        let mut document = super::open_document(doc_id);
        document
            .context_mut()
            .set_theme_tokens(nana_ui::theme::builtin_theme_arc(appearance))
            .expect("install builtin theme");
        let mut shaper = NanaTextShaper::default();
        let handles = crate::view::mount_workbench_view_with_handles(
            document.context_mut(),
            doc_id,
            populated_sample_store(),
        )
        .expect("mount workbench");

        document.context_mut().flush_reactive().expect("flush");
        document
            .flush(LayoutViewport::new(1280.0, 800.0), &mut shaper)
            .expect("layout flush");

        let world = document.context().world();
        let settings_id = handles
            .targets
            .mounted_node_id(world, crate::target_ids::TAB_SETTINGS)
            .expect("TAB_SETTINGS mounted");
        let footer_id = world
            .node(settings_id)
            .and_then(|n| n.parent)
            .expect("settings footer parent");
        let divider_id = world
            .node(footer_id)
            .expect("footer node")
            .children
            .iter()
            .copied()
            .find(|&child| {
                matches!(
                    &world.node(child).expect("child node").kind,
                    nana_ui::runtime::NodeKind::Element { tag } if tag == "divider"
                )
            })
            .expect("footer divider");

        let mut frame_id = None;
        let mut cursor = world.node(footer_id).and_then(|n| n.parent);
        while let Some(anc) = cursor {
            if matches!(
                &world.node(anc).expect("ancestor node").kind,
                nana_ui::runtime::NodeKind::Element { tag } if tag == "sidebar-frame"
            ) {
                frame_id = Some(anc);
                break;
            }
            cursor = world.node(anc).and_then(|n| n.parent);
        }
        let frame_id = frame_id.expect("sidebar-frame ancestor");

        let divider_box = world.layout_box(divider_id).expect("divider box");
        let settings_box = world.layout_box(settings_id).expect("settings box");
        let frame_box = world.layout_box(frame_id).expect("frame box");

        let gap_above = settings_box.y - (divider_box.y + divider_box.height);
        let gap_below = (frame_box.y + frame_box.height) - (settings_box.y + settings_box.height);
        assert!(
            gap_above > 0.0,
            "{appearance:?}: gap_above should be positive, got {gap_above}"
        );
        assert!(
            gap_below > 0.0,
            "{appearance:?}: gap_below should be positive, got {gap_below}"
        );
        assert!(
            (gap_above - gap_below).abs() <= 0.5,
            "{appearance:?}: settings row should be vertically centered (gap_above={gap_above}, gap_below={gap_below})"
        );
    }
}

#[test]
fn footer_menus_have_no_hints_and_model_reasoning_slider_works() {
    use nana_ui::NanaTextShaper;
    use nana_ui::runtime::{ActionMenuItemVisual, DocumentId, LayoutViewport};
    use nana_ui_platform::WindowId;

    assert_eq!(
        crate::panels::conversation::reasoning_effort_to_step("auto"),
        0.0
    );
    assert_eq!(
        crate::panels::conversation::reasoning_effort_to_step("low"),
        1.0
    );
    assert_eq!(
        crate::panels::conversation::reasoning_effort_to_step("medium"),
        2.0
    );
    assert_eq!(
        crate::panels::conversation::reasoning_effort_to_step("high"),
        3.0
    );
    assert_eq!(
        crate::panels::conversation::step_to_reasoning_effort(-1.0),
        "auto"
    );
    assert_eq!(
        crate::panels::conversation::step_to_reasoning_effort(1.0),
        "low"
    );
    assert_eq!(
        crate::panels::conversation::step_to_reasoning_effort(2.0),
        "medium"
    );
    assert_eq!(
        crate::panels::conversation::step_to_reasoning_effort(9.0),
        "high"
    );

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1901).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.set_viewport_size(1280.0, 820.0);

    let session = app.window_session(WindowId::PRIMARY).expect("session");
    let store = session.store;
    store.shell().providers_initialized().set(true);
    store.settings().provider_ready().set(true);
    store.settings().providers().set(vec![
        crate::store::ProviderProfileRow {
            id: String::from("deepseek"),
            label: String::from("DeepSeek"),
            protocol_family: String::from("openai"),
            endpoint: String::from("https://api.deepseek.com/v1"),
            model: String::from("deepseek-v4"),
            models: vec![String::from("deepseek-v4")],
            credential_key: String::from("deepseek"),
            is_default: true,
            has_credential: true,
            is_local_keyless: false,
        },
        crate::store::ProviderProfileRow {
            id: String::from("anthropic"),
            label: String::from("Anthropic"),
            protocol_family: String::from("anthropic"),
            endpoint: String::from("https://api.anthropic.com"),
            model: String::from("claude-sonnet-4"),
            models: vec![String::from("claude-sonnet-4")],
            credential_key: String::from("anthropic"),
            is_default: false,
            has_credential: true,
            is_local_keyless: false,
        },
    ]);
    store
        .conversation()
        .composer()
        .provider_models()
        .set(std::collections::BTreeMap::from([(
            String::from("deepseek"),
            vec![
                String::from("deepseek-v4"),
                String::from("deepseek-reasoner"),
            ],
        )]));
    store
        .conversation()
        .timeline()
        .telemetry_context_window()
        .set(128_000);
    store
        .conversation()
        .timeline()
        .telemetry_context_used_tokens()
        .set(42_000);
    store
        .conversation()
        .timeline()
        .telemetry_context_percent()
        .set(Some(33));

    let viewport = LayoutViewport::new(1280.0, 820.0);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    let snap = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({ "command": "ui-snapshot" }),
    );
    assert_eq!(snap["ok"], true);
    let targets: Vec<&str> = snap["snapshot"]["targets"]
        .as_array()
        .expect("targets")
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect();
    assert!(targets.contains(&crate::target_ids::STATUS_CONTEXT_RING));
    assert!(targets.contains(&crate::target_ids::COMPOSER_MODE_MENU));
    assert!(targets.contains(&crate::target_ids::COMPOSER_MODEL_MENU));

    // Open each bottom menu in turn and confirm zero ActionMenuItem hints exist.
    for menu_target in [
        crate::target_ids::COMPOSER_QUICK_ACTIONS,
        crate::target_ids::COMPOSER_MODE_MENU,
        crate::target_ids::COMPOSER_MODEL_MENU,
    ] {
        let open_res = crate::agent_debug::handle_sync_request(
            &mut app,
            WindowId::PRIMARY,
            document.context_mut(),
            &serde_json::json!({
                "command": "ui-click",
                "targetId": menu_target,
            }),
        );
        assert_eq!(open_res["ok"], true, "failed to open {menu_target}");
        document.flush(viewport, &mut shaper).expect("layout");

        let menu_node = {
            let session = app.window_session(WindowId::PRIMARY).expect("session");
            session
                .targets
                .mounted_node_id(document.context().world(), menu_target)
                .expect("mounted menu node")
        };
        let mut stack = vec![menu_node];
        while let Some(node_id) = stack.pop() {
            if let Some(item) = document
                .context()
                .world()
                .widget_visual_as::<ActionMenuItemVisual>(node_id)
            {
                assert!(
                    item.hint.is_none(),
                    "bottom menu {menu_target} item {:?} still has hint {:?}",
                    item.label,
                    item.hint
                );
            }
            if let Some(node) = document.context().world().node(node_id) {
                stack.extend(node.children.iter().copied());
            }
        }

        if menu_target == crate::target_ids::COMPOSER_MODEL_MENU {
            let high_target = crate::target_ids::composer_reasoning_target_id("high");
            let click_high = crate::agent_debug::handle_sync_request(
                &mut app,
                WindowId::PRIMARY,
                document.context_mut(),
                &serde_json::json!({
                    "command": "ui-click",
                    "targetId": high_target,
                }),
            );
            assert_eq!(click_high["ok"], true);
            document.flush(viewport, &mut shaper).expect("layout");
            let effort = app
                .window_session(WindowId::PRIMARY)
                .expect("session")
                .store
                .conversation()
                .composer()
                .conversation_reasoning_effort()
                .get_untracked();
            assert_eq!(effort, "high");
        }

        // Close open menu before opening next.
        let _ = crate::agent_debug::handle_sync_request(
            &mut app,
            WindowId::PRIMARY,
            document.context_mut(),
            &serde_json::json!({
                "command": "ui-click",
                "targetId": menu_target,
            }),
        );
        document.flush(viewport, &mut shaper).expect("layout");
    }
}

#[test]
fn whole_app_workspace_tree_lazy_dir_expand_and_filter() {
    use crate::store::WorkbenchTab;
    use crate::{CodingMsg, DesktopMessage};

    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    std::fs::write(workspace.path().join("README.md"), "# Lazy Tree\n").expect("write README.md");
    std::fs::create_dir_all(workspace.path().join("empty_dir")).expect("create empty_dir");
    std::fs::create_dir_all(workspace.path().join("src").join("nested"))
        .expect("create src/nested");
    std::fs::write(
        workspace.path().join("src").join("lib.rs"),
        "pub fn ok() {}\n",
    )
    .expect("write src/lib.rs");
    std::fs::write(
        workspace.path().join("src").join("nested").join("deep.rs"),
        "pub fn deep() {}\n",
    )
    .expect("write src/nested/deep.rs");
    std::fs::write(workspace.path().join(".gitignore"), "ignored_dir/\n")
        .expect("write .gitignore");
    std::fs::create_dir_all(workspace.path().join("ignored_dir")).expect("create ignored_dir");
    std::fs::write(
        workspace.path().join("ignored_dir").join("secret.txt"),
        "secret\n",
    )
    .expect("write ignored_dir/secret.txt");

    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1199).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.set_viewport_size(1440.0, 900.0);
    app.open_project_folder(
        WindowId::PRIMARY,
        document.context_mut(),
        &workspace.path().to_string_lossy(),
    )
    .expect("open project");
    app.open_activity_detail(
        WindowId::PRIMARY,
        document.context_mut(),
        WorkbenchTab::Files,
        None,
    )
    .expect("open files tab");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let snap = session
            .store
            .tools()
            .files()
            .workspace_tree()
            .get_untracked();
        let root_entries = snap
            .dir_children
            .get("")
            .expect("root directory should be loaded lazily");
        assert!(
            root_entries
                .iter()
                .any(|e| e.path == "README.md" && !e.is_dir)
        );
        assert!(
            root_entries
                .iter()
                .any(|e| e.path == "empty_dir" && e.is_dir)
        );
        assert!(root_entries.iter().any(|e| e.path == "src" && e.is_dir));
        assert!(
            !root_entries.iter().any(|e| e.path == "ignored_dir"),
            "gitignored dir must be excluded from root entries: {root_entries:?}"
        );
        assert!(
            !snap.dir_children.contains_key("src"),
            "collapsed subdir src must not be eagerly loaded"
        );
        assert!(
            !snap.dir_children.contains_key("src/nested"),
            "collapsed nested subdir must not be eagerly loaded"
        );
    }

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::ToggleFilesExpandedDir(String::from("src"))),
    )
    .expect("expand src");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let snap = session
            .store
            .tools()
            .files()
            .workspace_tree()
            .get_untracked();
        let src_entries = snap
            .dir_children
            .get("src")
            .expect("expanded src should be loaded");
        assert!(
            src_entries
                .iter()
                .any(|e| e.path == "src/lib.rs" && !e.is_dir)
        );
        assert!(
            src_entries
                .iter()
                .any(|e| e.path == "src/nested" && e.is_dir)
        );
        assert!(
            !snap.dir_children.contains_key("src/nested"),
            "collapsed grandchild src/nested must remain unloaded"
        );
    }

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::ToggleFilesExpandedDir(String::from(
            "src/nested",
        ))),
    )
    .expect("expand src/nested");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let snap = session
            .store
            .tools()
            .files()
            .workspace_tree()
            .get_untracked();
        let nested_entries = snap
            .dir_children
            .get("src/nested")
            .expect("expanded src/nested should be loaded");
        assert!(
            nested_entries
                .iter()
                .any(|e| e.path == "src/nested/deep.rs" && !e.is_dir)
        );
    }

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::SetFilesTreeFilter(String::from("deep"))),
    )
    .expect("set filter");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let snap = session
            .store
            .tools()
            .files()
            .workspace_tree()
            .get_untracked();
        assert_eq!(snap.filter_query, "deep");
        assert!(
            snap.filter_entries
                .iter()
                .any(|e| e.path == "src/nested/deep.rs")
        );
        assert!(
            !snap
                .filter_entries
                .iter()
                .any(|e| e.path == "ignored_dir/secret.txt")
        );
    }

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::SetFilesTreeFilter(String::new())),
    )
    .expect("clear filter");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let snap = session
            .store
            .tools()
            .files()
            .workspace_tree()
            .get_untracked();
        assert!(snap.filter_query.is_empty());
        assert!(snap.filter_entries.is_empty());
    }

    app.delete_workspace_dir(WindowId::PRIMARY, document.context_mut(), "src/nested")
        .expect("delete expanded dir src/nested");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let snap = session
            .store
            .tools()
            .files()
            .workspace_tree()
            .get_untracked();
        let expanded = session
            .store
            .tools()
            .files()
            .files_expanded_dirs()
            .get_untracked();
        assert!(
            !snap.dir_children.contains_key("src/nested"),
            "deleted subdir cache key must be pruned"
        );
        assert!(
            !expanded.iter().any(|dir| dir == "src/nested"),
            "deleted subdir must be removed from expanded dirs"
        );
        let src_entries = snap
            .dir_children
            .get("src")
            .expect("parent dir src should remain cached and refreshed");
        assert!(
            !src_entries.iter().any(|e| e.path == "src/nested"),
            "parent dir src must no longer list deleted src/nested"
        );
    }
}

#[test]
fn desktop_provider_editor_saves_per_model_limits_and_migrates_provider_override() {
    use lilia_harness::{LiliaModelLimits, LiliaProviderProfile};

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1213).expect("valid doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    app.apply_provider_preset(WindowId::PRIMARY, document.context_mut(), "ollama")
        .expect("ollama preset");
    let settings = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .settings();
    settings.draft_provider_model_rows().update(|rows| {
        rows[0].context_window = String::from("32000");
        rows[0].max_output = String::from("4096");
        rows[1].max_output = String::from("8192");
    });
    app.save_provider_profile(WindowId::PRIMARY, document.context_mut())
        .expect("save provider");

    let saved = app
        .harness_read()
        .list_provider_profiles()
        .expect("list profiles")
        .into_iter()
        .find(|p| p.id == "ollama-local")
        .expect("saved provider");
    assert_eq!(
        saved.model_limits,
        std::collections::BTreeMap::from([
            (
                String::from("deepseek-r1:8b"),
                LiliaModelLimits {
                    context_window: None,
                    max_output_tokens: Some(8192),
                },
            ),
            (
                String::from("qwen2.5-coder:7b"),
                LiliaModelLimits {
                    context_window: Some(32_000),
                    max_output_tokens: Some(4096),
                },
            ),
        ])
    );

    app.harness_read()
        .save_provider_profile(LiliaProviderProfile {
            id: String::from("legacy"),
            protocol_family: String::from("openai.chat-completions"),
            endpoint: String::from("http://127.0.0.1:11434/v1"),
            model: String::from("m1"),
            models: vec![String::from("m1"), String::from("m2")],
            context_window_override: Some(64_000),
            ..Default::default()
        })
        .expect("save legacy profile");
    app.edit_provider_profile(WindowId::PRIMARY, document.context_mut(), "legacy")
        .expect("edit legacy");
    assert!(
        settings
            .draft_provider_model_rows()
            .get_untracked()
            .iter()
            .all(|row| row.context_window == "64000")
    );
    app.save_provider_profile(WindowId::PRIMARY, document.context_mut())
        .expect("save migrated");
    let migrated = app
        .harness_read()
        .list_provider_profiles()
        .expect("list profiles")
        .into_iter()
        .find(|p| p.id == "legacy")
        .expect("migrated provider");
    assert_eq!(migrated.context_window_override, None);
    assert!(
        ["m1", "m2"]
            .iter()
            .all(|m| migrated.model_limits[*m].context_window == Some(64_000))
    );
}

fn enabled_model_rows(models: &[&str]) -> Vec<crate::store::DraftProviderModelRow> {
    models
        .iter()
        .map(|model| {
            crate::store::DraftProviderModelRow::new(
                (*model).to_owned(),
                true,
                lilia_harness::LiliaModelLimits::default(),
            )
        })
        .collect()
}

#[test]
fn desktop_inline_provider_editor_keeps_selection_and_discards_changes() {
    use crate::messages::SettingsMsg;
    use crate::store::provider_draft_snapshot;

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1214).expect("valid doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    let store = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store;
    let settings = store.settings();
    let send = |app: &mut LiliaDesktopApp, document: &mut RuntimeDocument, msg: SettingsMsg| {
        app.process_desktop_message(WindowId::PRIMARY, document.context_mut(), None, msg.into())
            .expect("settings message");
    };

    send(
        &mut app,
        &mut document,
        SettingsMsg::OpenProviderCatalog(true),
    );
    assert!(settings.provider_catalog_open().get_untracked());
    send(
        &mut app,
        &mut document,
        SettingsMsg::ApplyProviderPreset(String::from("ollama")),
    );
    assert!(!settings.provider_catalog_open().get_untracked());
    assert!(settings.provider_draft_open().get_untracked());
    assert!(settings.editing_provider_id().get_untracked().is_empty());

    send(
        &mut app,
        &mut document,
        SettingsMsg::SetDraftDefaultModel(String::from("deepseek-r1:8b")),
    );
    send(&mut app, &mut document, SettingsMsg::SaveProviderProfile);

    let saved = app
        .harness_read()
        .list_provider_profiles()
        .expect("list profiles")
        .into_iter()
        .find(|p| p.id == "ollama-local")
        .expect("saved provider");
    assert_eq!(saved.model, "deepseek-r1:8b");
    assert_eq!(saved.models, vec!["deepseek-r1:8b", "qwen2.5-coder:7b"]);
    assert_eq!(
        settings.editing_provider_id().get_untracked(),
        "ollama-local"
    );
    assert_eq!(
        provider_draft_snapshot(store),
        settings.draft_provider_baseline().get_untracked()
    );

    settings
        .draft_provider_label()
        .set(String::from("Changed label"));
    settings.draft_provider_model_rows().update(|rows| {
        rows[0].max_output = String::from("2048");
    });
    assert_ne!(
        provider_draft_snapshot(store),
        settings.draft_provider_baseline().get_untracked()
    );
    send(&mut app, &mut document, SettingsMsg::ResetProviderForm);
    assert_eq!(settings.draft_provider_label().get_untracked(), saved.label);
    assert!(
        settings
            .draft_provider_model_rows()
            .get_untracked()
            .iter()
            .all(|row| row.max_output.is_empty())
    );
    assert_eq!(
        provider_draft_snapshot(store),
        settings.draft_provider_baseline().get_untracked()
    );
}

#[test]
fn sidebar_hides_archived_header_folder_buttons_and_conversation_leading_icons() {
    use nana_ui::runtime::{ListItemVisual, SidebarFrame, SidebarRow, SidebarSection, Text};

    let doc_id = DocumentId::new(1215).expect("valid document id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    let mut initial = WorkbenchStore::initial(LiliaMode::Standard);
    initial.shell.sidebar_visible = true;
    initial.shell.projects = vec![
        crate::store::ProjectRow {
            id: String::from(lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID),
            name: String::from(lilia_harness::DEFAULT_WORKSPACE_PROJECT_NAME),
            workspace_path: String::from("/tmp/default-workspace"),
        },
        crate::store::ProjectRow {
            id: String::from("proj-active"),
            name: String::from("Active Project"),
            workspace_path: String::from("/tmp/active-project"),
        },
        crate::store::ProjectRow {
            id: String::from("proj-archived"),
            name: String::from("Archived Project"),
            workspace_path: String::from("/tmp/archived-project"),
        },
    ];
    initial.shell.conversations = vec![
        crate::store::ConversationRow {
            id: String::from("task-proj-active"),
            project_id: String::from("proj-active"),
            title: String::from("Visible Project Task"),
            run_state: lilia_harness::ConversationRunState::Idle,
            updated_at_ms: 2_000,
            labels: Vec::new(),
            forked_from: None,
            of_workflow_run: false,
        },
        crate::store::ConversationRow {
            id: String::from("task-proj-archived"),
            project_id: String::from("proj-active"),
            title: String::from("Archived Project Task"),
            run_state: lilia_harness::ConversationRunState::Idle,
            updated_at_ms: 1_900,
            labels: Vec::new(),
            forked_from: None,
            of_workflow_run: false,
        },
        crate::store::ConversationRow {
            id: String::from("task-temp-active"),
            project_id: String::from(lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID),
            title: String::from("Visible Default Workspace Task"),
            run_state: lilia_harness::ConversationRunState::Idle,
            updated_at_ms: 1_800,
            labels: Vec::new(),
            forked_from: None,
            of_workflow_run: false,
        },
        crate::store::ConversationRow {
            id: String::from("task-temp-archived"),
            project_id: String::from(lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID),
            title: String::from("Archived Temp Task"),
            run_state: lilia_harness::ConversationRunState::Idle,
            updated_at_ms: 1_700,
            labels: Vec::new(),
            forked_from: None,
            of_workflow_run: false,
        },
    ];
    initial.shell.archived_project_ids = vec![String::from("proj-archived")];
    initial.shell.archived_conversation_ids = vec![
        String::from("task-proj-archived"),
        String::from("task-temp-archived"),
    ];
    initial.shell.active_project_id = String::from("proj-active");
    initial.shell.active_conversation_id = String::from("task-proj-active");

    let handles =
        crate::view::mount_workbench_view_with_handles(document.context_mut(), doc_id, initial)
            .expect("mount workbench");
    for _ in 0..3 {
        document.context_mut().flush_reactive().expect("flush");
        document.flush(viewport, &mut shaper).expect("layout");
    }

    let assert_sidebar_state = |doc: &RuntimeDocument| {
        let mounted_targets = handles.targets.mounted_targets(doc.context().world());
        assert!(
            !mounted_targets.contains("lilia.workbench.open-project"),
            "sidebar must not mount create/open-folder button"
        );
        assert!(
            !mounted_targets.contains("lilia.workbench.sidebar.archived-toggle"),
            "sidebar must not mount archived toggle"
        );
        assert!(
            !mounted_targets
                .iter()
                .any(|id| id.starts_with("lilia.project.collapse.")),
            "project rows must not mount left collapse chevron button"
        );
        assert!(
            !mounted_targets.iter().any(|id| id.ends_with(".unscoped")),
            "sidebar must not mount move-to-unscoped menu target"
        );
        assert!(
            !mounted_targets.contains(&crate::target_ids::project_delete_target_id(
                lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID
            )),
            "default workspace project must not expose delete menu item"
        );
        assert!(
            !mounted_targets.contains(&crate::target_ids::project_archive_target_id(
                lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID
            )),
            "default workspace project must not expose archive menu item"
        );

        let frames = find_entities::<SidebarFrame>(doc.context(), handles.mounted.roots());
        assert_eq!(frames.len(), 1);
        let sidebar_root = &[frames[0].0];

        let sidebar_texts: Vec<String> = find_entities::<Text>(doc.context(), sidebar_root)
            .into_iter()
            .filter_map(|(_, entity)| doc.context().read(entity, |t| t.value.to_string()).ok())
            .collect();
        assert!(
            !sidebar_texts.iter().any(|text| text == "项目"),
            "sidebar body must not display top '项目' header title"
        );

        let section_titles: Vec<String> =
            find_entities::<SidebarSection>(doc.context(), sidebar_root)
                .into_iter()
                .filter_map(|(_, entity)| doc.context().read(entity, |s| s.title.to_string()).ok())
                .collect();
        assert!(
            !section_titles
                .iter()
                .any(|title| title == "已归档" || title == "已归档项目" || title == "临时对话"),
            "sidebar must not render archived or temporary sections: {section_titles:?}"
        );

        let rows: Vec<(nana_ui::runtime::StableNodeId, String)> =
            find_entities::<SidebarRow>(doc.context(), sidebar_root)
                .into_iter()
                .filter_map(|(id, entity)| {
                    doc.context()
                        .read(entity, |row| (id, row.label.to_string()))
                        .ok()
                })
                .collect();
        let row_labels: Vec<&str> = rows.iter().map(|(_, label)| label.as_str()).collect();
        assert!(row_labels.contains(&lilia_harness::DEFAULT_WORKSPACE_PROJECT_NAME));
        assert!(row_labels.contains(&"Active Project"));
        assert!(row_labels.contains(&"Visible Project Task"));
        assert!(row_labels.contains(&"Visible Default Workspace Task"));
        assert!(!row_labels.contains(&"Archived Project"));
        assert!(!row_labels.contains(&"Archived Project Task"));
        assert!(!row_labels.contains(&"Archived Temp Task"));

        let row_visual = |label: &str| {
            let (id, _) = rows
                .iter()
                .find(|(_, row_label)| row_label == label)
                .unwrap_or_else(|| panic!("missing SidebarRow `{label}`"));
            doc.context()
                .world()
                .widget_visual_as::<ListItemVisual>(*id)
                .cloned()
                .unwrap_or_default()
        };

        assert!(
            row_visual("Active Project").leading.is_some(),
            "project row must keep its folder icon"
        );
        assert_eq!(
            row_visual("Visible Project Task").leading,
            None,
            "project conversation row must not have a leading icon"
        );
        assert_eq!(
            row_visual("Visible Default Workspace Task").leading,
            None,
            "default workspace conversation row must not have a leading icon"
        );
    };

    assert_sidebar_state(&document);

    // Searching for an archived item must still keep all archived projects and conversations hidden.
    handles
        .store
        .shell()
        .sidebar_search()
        .set(String::from("Archived"));
    for _ in 0..3 {
        document.context_mut().flush_reactive().expect("flush");
        document.flush(viewport, &mut shaper).expect("layout");
    }
    let frames = find_entities::<SidebarFrame>(document.context(), handles.mounted.roots());
    let sidebar_root = &[frames[0].0];
    let search_row_labels: Vec<String> =
        find_entities::<SidebarRow>(document.context(), sidebar_root)
            .into_iter()
            .filter_map(|(_, entity)| {
                document
                    .context()
                    .read(entity, |row| row.label.to_string())
                    .ok()
            })
            .collect();
    assert!(!search_row_labels.iter().any(|l| l.contains("Archived")));
}

#[test]
fn sidebar_context_menu_project_and_conversation_actions_and_workspace_settings() {
    use nana_ui::runtime::{ActionMenuItem, Entity, SidebarRow};

    use crate::{DesktopMessage, PendingConfirmAction, ShellMsg};

    let home = tempfile::tempdir().expect("tempdir");
    let proj_a_dir = home.path().join("alpha-ws");
    let proj_b_dir = home.path().join("beta-ws");
    std::fs::create_dir_all(&proj_a_dir).expect("mkdir a");
    std::fs::create_dir_all(&proj_b_dir).expect("mkdir b");

    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let proj_a = runtime
        .create_project("Alpha", Some(proj_a_dir.to_str().unwrap()))
        .expect("create proj a");
    let proj_b = runtime
        .create_project("Beta", Some(proj_b_dir.to_str().unwrap()))
        .expect("create proj b");
    let conversation_1 = runtime
        .create_conversation(Some(&proj_a.id), "First Conversation")
        .expect("create task 1");
    let _ = runtime
        .ensure_conversation_session(&conversation_1.id)
        .expect("bind session 1");
    let conversation_2 = runtime
        .create_conversation(Some(&proj_a.id), "Second Conversation")
        .expect("create task 2");
    let _ = runtime
        .ensure_conversation_session(&conversation_2.id)
        .expect("bind session 2");
    let default_conversation = runtime
        .create_conversation(
            Some(&lilia_harness::default_workspace_project_id()),
            "Default Workspace Conversation",
        )
        .expect("create default task");

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(9801).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    let settle_doc = |app: &mut LiliaDesktopApp,
                      doc: &mut RuntimeDocument,
                      shaper: &mut NanaTextShaper| {
        for _ in 0..3 {
            let msgs = doc.context_mut().take_program_messages();
            for raw in msgs {
                if let Ok(msg) = raw.downcast::<DesktopMessage>() {
                    app.process_desktop_message(WindowId::PRIMARY, doc.context_mut(), None, *msg)
                        .expect("process queued message");
                }
            }
            doc.context_mut().flush_reactive().expect("flush");
            doc.flush(viewport, shaper).expect("layout");
        }
    };
    settle_doc(&mut app, &mut document, &mut shaper);

    // 1. Open project context menu for Alpha: verify all expected items and keep_tools state.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::OpenSidebarContextMenu {
            kind: crate::store::SidebarMenuKind::Project,
            target_id: proj_a.id.as_str().to_owned(),
            anchor: Some((88.0, 140.0)),
        }),
    )
    .expect("open project menu");
    settle_doc(&mut app, &mut document, &mut shaper);

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let shell = session.store.shell();
        assert_eq!(
            shell.sidebar_menu_kind().get_untracked(),
            crate::store::SidebarMenuKind::Project
        );
        assert_eq!(
            shell.sidebar_menu_target_id().get_untracked(),
            proj_a.id.as_str()
        );
        let menu_open = document
            .context()
            .read(session.sidebar_context_menu, |m| m.open)
            .expect("read menu");
        assert!(menu_open);

        let mounted_targets = session.targets.mounted_targets(document.context().world());
        for expected in [
            crate::target_ids::project_menu_new_conversation_target_id(proj_a.id.as_str()),
            crate::target_ids::project_pin_target_id(proj_a.id.as_str()),
            crate::target_ids::project_rename_target_id(proj_a.id.as_str()),
            crate::target_ids::project_settings_target_id(proj_a.id.as_str()),
            crate::target_ids::project_open_dir_target_id(proj_a.id.as_str()),
            crate::target_ids::project_archive_all_conversations_target_id(proj_a.id.as_str()),
            crate::target_ids::project_delete_target_id(proj_a.id.as_str()),
        ] {
            assert!(
                mounted_targets.contains(&expected),
                "project menu missing expected target `{expected}`"
            );
        }

        let proj_node = session
            .targets
            .mounted_node_id(
                document.context().world(),
                &crate::target_ids::project_target_id(proj_a.id.as_str()),
            )
            .expect("project row mounted");
        let keep_tools = document
            .context()
            .read(Entity::<SidebarRow>::from_stable_id(proj_node), |row| {
                row.keep_tools
            })
            .expect("read project row");
        assert!(keep_tools, "open project menu must keep row tools visible");
    }

    // 2. Default workspace project menu must omit Delete while keeping New Chat / Pin / Rename / Settings / Open Dir / Archive All.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::OpenSidebarContextMenu {
            kind: crate::store::SidebarMenuKind::Project,
            target_id: String::from(lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID),
            anchor: Some((88.0, 96.0)),
        }),
    )
    .expect("open default workspace menu");
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let mounted_targets = session.targets.mounted_targets(document.context().world());
        assert!(
            !mounted_targets.contains(&crate::target_ids::project_delete_target_id(
                lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID
            )),
            "default workspace menu must not expose delete"
        );
        assert!(
            mounted_targets.contains(&crate::target_ids::project_settings_target_id(
                lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID
            ))
        );
        assert!(
            mounted_targets.contains(&crate::target_ids::project_open_dir_target_id(
                lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID
            ))
        );
        assert!(mounted_targets.contains(
            &crate::target_ids::project_archive_all_conversations_target_id(
                lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID
            )
        ));
    }

    // 3. Workspace settings dialog saves name & defaults, and new conversations inherit them.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::OpenWorkspaceSettings(
            proj_a.id.as_str().to_owned(),
        )),
    )
    .expect("open workspace settings");
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let shell = session.store.shell();
        assert!(shell.workspace_settings_open().get_untracked());
        assert_eq!(shell.workspace_settings_name().get_untracked(), "Alpha");
    }
    for msg in [
        ShellMsg::SetWorkspaceSettingsName(String::from("Alpha Studio")),
        ShellMsg::SetWorkspaceSettingsPermissionMode(String::from("full")),
        ShellMsg::SetWorkspaceSettingsReasoningEffort(String::from("high")),
        ShellMsg::SetWorkspaceSettingsPlanMode(true),
        ShellMsg::SaveWorkspaceSettings,
    ] {
        app.process_desktop_message(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            DesktopMessage::from(msg),
        )
        .expect("update and save workspace settings");
    }
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            !session
                .store
                .shell()
                .workspace_settings_open()
                .get_untracked()
        );
        let guard = app.harness_read();
        let saved_proj = guard
            .product_store()
            .get_project(&proj_a.id)
            .expect("reload project");
        assert_eq!(saved_proj.name, "Alpha Studio");
        assert_eq!(
            saved_proj
                .settings
                .values
                .get("default_permission_mode")
                .map(String::as_str),
            Some("full")
        );
        assert_eq!(
            saved_proj
                .settings
                .values
                .get("default_reasoning_effort")
                .map(String::as_str),
            Some("high")
        );
        assert_eq!(
            saved_proj
                .settings
                .values
                .get("default_plan_mode")
                .map(String::as_str),
            Some("true")
        );
    }

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::NewConversationInProject(
            proj_a.id.as_str().to_owned(),
        )),
    )
    .expect("create task in configured workspace");
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let created_tid = session
            .store
            .shell()
            .active_conversation_id()
            .get_untracked();
        let parsed_tid = lilia_harness::ConversationId::new(&created_tid).expect("task id");
        let guard = app.harness_read();
        assert_eq!(
            guard.conversation_lilia_permission_mode(&parsed_tid),
            lilia_harness::LiliaPermissionMode::AutoEdit
        );
        assert_eq!(
            guard.conversation_reasoning_effort(&parsed_tid),
            lilia_harness::ReasoningEffort::High
        );
        assert!(guard.is_conversation_plan_mode(&parsed_tid));
    }

    // 4. Conversation context menu on non-active conversation_1: verify items, Copy ID, Fork, Continue in another workspace, Archive All, Open in New Window.
    let tid1 = conversation_1.id.as_str().to_owned();
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::OpenSidebarContextMenu {
            kind: crate::store::SidebarMenuKind::Conversation,
            target_id: tid1.clone(),
            anchor: Some((96.0, 210.0)),
        }),
    )
    .expect("open task menu");
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let mounted_targets = session.targets.mounted_targets(document.context().world());
        for expected in [
            crate::target_ids::conversation_pin_target_id(&tid1),
            crate::target_ids::conversation_rename_target_id(&tid1),
            crate::target_ids::conversation_fork_target_id(&tid1),
            crate::target_ids::conversation_continue_workspace_target_id(&tid1),
            crate::target_ids::conversation_open_window_target_id(&tid1),
            crate::target_ids::conversation_copy_id_target_id(&tid1),
            crate::target_ids::conversation_archive_target_id(&tid1),
            crate::target_ids::conversation_delete_target_id(&tid1),
        ] {
            assert!(
                mounted_targets.contains(&expected),
                "task menu missing expected target `{expected}`"
            );
        }

        // Click "在另一个工作区继续" (keep_open = true): stays open and shows back + target workspaces.
        let continue_node = session
            .targets
            .mounted_node_id(
                document.context().world(),
                &crate::target_ids::conversation_continue_workspace_target_id(&tid1),
            )
            .expect("continue item mounted");
        document
            .context_mut()
            .activate_action_menu_item(Entity::<ActionMenuItem>::from_stable_id(continue_node))
            .expect("activate continue-workspace");
    }
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.shell().sidebar_menu_subview().get_untracked(),
            "continue-workspace"
        );
        let menu_open = document
            .context()
            .read(session.sidebar_context_menu, |m| m.open)
            .expect("read menu");
        assert!(menu_open, "keep_open subview item must keep menu open");
        let mounted_targets = session.targets.mounted_targets(document.context().world());
        assert!(mounted_targets.contains(crate::target_ids::SIDEBAR_CONTEXT_MENU_BACK));
        assert!(
            mounted_targets.contains(&crate::target_ids::conversation_move_project_target_id(
                &tid1,
                proj_b.id.as_str()
            ))
        );

        // Activate "返回" -> back to root menu, still open.
        let back_node = session
            .targets
            .mounted_node_id(
                document.context().world(),
                crate::target_ids::SIDEBAR_CONTEXT_MENU_BACK,
            )
            .expect("back item mounted");
        document
            .context_mut()
            .activate_action_menu_item(Entity::<ActionMenuItem>::from_stable_id(back_node))
            .expect("activate back");
    }
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.shell().sidebar_menu_subview().get_untracked(),
            ""
        );
        let menu_open = document
            .context()
            .read(session.sidebar_context_menu, |m| m.open)
            .expect("read menu");
        assert!(menu_open);
    }

    // Copy Conversation ID writes exact conversation_1 id to clipboard.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::CopyConversationId(tid1.clone())),
    )
    .expect("copy task id");
    let copied =
        nana_ui_platform::read_shared_clipboard(&crate::clipboard::host()).expect("read clipboard");
    assert_eq!(copied.as_deref(), Some(tid1.as_str()));

    // Fork non-active conversation_1 creates a fork and selects it.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::ForkConversation(tid1.clone())),
    )
    .expect("fork non-active task");
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let active_tid = session
            .store
            .shell()
            .active_conversation_id()
            .get_untracked();
        assert_ne!(active_tid, tid1);
        let forked_row = session
            .store
            .shell()
            .conversations()
            .get_untracked()
            .into_iter()
            .find(|t| t.id == active_tid)
            .expect("forked task present");
        assert_eq!(forked_row.title, "First Conversation (Fork)");
        assert_eq!(forked_row.project_id, proj_a.id.as_str());
    }

    // Continue conversation_1 in Beta workspace moves & activates it.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::ContinueConversationInProject {
            conversation_id: tid1.clone(),
            project_id: proj_b.id.as_str().to_owned(),
        }),
    )
    .expect("continue task in beta");
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.shell().active_project_id().get_untracked(),
            proj_b.id.as_str()
        );
        assert_eq!(
            session
                .store
                .shell()
                .active_conversation_id()
                .get_untracked(),
            tid1
        );
    }

    // Archive all conversations in Alpha Studio archives Alpha's remaining conversations without touching Beta or Default.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::RequestConfirm(
            PendingConfirmAction::ArchiveAllProjectConversations(proj_a.id.as_str().to_owned()),
        )),
    )
    .expect("request archive all");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::ConfirmPendingAction),
    )
    .expect("confirm archive all");
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let archived = session
            .store
            .shell()
            .archived_conversation_ids()
            .get_untracked();
        assert!(archived.contains(&conversation_2.id.as_str().to_owned()));
        assert!(!archived.contains(&tid1));
        assert!(!archived.contains(&default_conversation.id.as_str().to_owned()));
    }

    // Open conversation_1 in new window emits WindowCommand::Open, mounts directly onto (proj_b, tid1), and re-focuses on repeat.
    let cmds = app
        .process_desktop_message(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            DesktopMessage::from(ShellMsg::OpenConversationInNewWindow(tid1.clone())),
        )
        .expect("open task in new window");
    let new_win_id = cmds
        .iter()
        .find_map(|cmd| match cmd {
            nana_ui_platform::host::WindowCommand::Open { id, .. } => Some(*id),
            _ => None,
        })
        .expect("expected WindowCommand::Open");
    assert_ne!(new_win_id, WindowId::PRIMARY);

    let doc2_id = DocumentId::new(9802).expect("doc2 id");
    let mut doc2 = super::open_document(doc2_id);
    app.mount_window(new_win_id, doc2.context_mut(), doc2_id)
        .expect("mount dedicated window");
    {
        let sec_session = app.window_session(new_win_id).expect("secondary session");
        assert_eq!(
            sec_session
                .store
                .shell()
                .active_project_id()
                .get_untracked(),
            proj_b.id.as_str()
        );
        assert_eq!(
            sec_session
                .store
                .shell()
                .active_conversation_id()
                .get_untracked(),
            tid1
        );
    }
    let repeat_cmds = app
        .process_desktop_message(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            DesktopMessage::from(ShellMsg::OpenConversationInNewWindow(tid1.clone())),
        )
        .expect("re-focus existing window");
    assert_eq!(
        repeat_cmds,
        vec![nana_ui_platform::host::WindowCommand::Focus(new_win_id)]
    );
}

#[test]
fn archive_conversation_skips_confirm_when_idle_confirms_when_running_and_supports_toast_undo() {
    use crate::{DesktopMessage, PendingConfirmAction, ShellMsg};

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let proj_dir = home.path().join("archive-proj");
    std::fs::create_dir_all(&proj_dir).expect("mkdir");
    let project = runtime
        .create_project("Archive Project", Some(proj_dir.to_str().unwrap()))
        .expect("project");
    let idle_conversation = runtime
        .create_conversation(Some(&project.id), "Idle Pinned Task")
        .expect("idle task");
    let generating_conversation = runtime
        .create_conversation(Some(&project.id), "Generating Task")
        .expect("generating task");
    let persisted_running_conversation = runtime
        .create_conversation(Some(&project.id), "Persisted Running Task")
        .expect("persisted running task");
    let extra_conversation = runtime
        .create_conversation(Some(&project.id), "Extra Pinned Task")
        .expect("extra task");

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(9810).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    app.set_viewport_size(1280.0, 800.0);

    let settle_doc = |app: &mut LiliaDesktopApp,
                      doc: &mut RuntimeDocument,
                      shaper: &mut NanaTextShaper| {
        for _ in 0..3 {
            let msgs = doc.context_mut().take_program_messages();
            for raw in msgs {
                if let Ok(msg) = raw.downcast::<DesktopMessage>() {
                    app.process_desktop_message(WindowId::PRIMARY, doc.context_mut(), None, *msg)
                        .expect("process queued message");
                }
            }
            doc.context_mut().flush_reactive().expect("flush");
            doc.flush(viewport, shaper).expect("layout");
        }
    };
    settle_doc(&mut app, &mut document, &mut shaper);

    let idle_id = idle_conversation.id.as_str().to_owned();
    let gen_id = generating_conversation.id.as_str().to_owned();
    let running_id = persisted_running_conversation.id.as_str().to_owned();
    let extra_id = extra_conversation.id.as_str().to_owned();

    // Pin idle_conversation and extra_conversation so Undo restores pinned state too.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::TogglePinConversation(idle_id.clone())),
    )
    .expect("pin idle task");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::TogglePinConversation(extra_id.clone())),
    )
    .expect("pin extra task");
    settle_doc(&mut app, &mut document, &mut shaper);

    // 1. Non-running conversation archives immediately without ConfirmDialog, shows Undo toast, and Undo restores archive + pin.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::ToggleArchiveConversation(idle_id.clone())),
    )
    .expect("archive idle task");
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(!session.store.shell().confirm_open().get_untracked());
        assert!(
            session
                .store
                .shell()
                .archived_conversation_ids()
                .get_untracked()
                .contains(&idle_id)
        );
        assert!(
            !session
                .store
                .shell()
                .pinned_conversation_ids()
                .get_untracked()
                .contains(&idle_id)
        );
        assert!(session.store.shell().toast_visible().get_untracked());
        let toast_entity = *session.active_toasts.last().expect("archive toast");
        let action_label = document
            .context()
            .read(toast_entity, |t| t.action.as_deref().map(str::to_owned))
            .expect("read toast");
        assert_eq!(action_label.as_deref(), Some("撤销"));
        assert!(
            session
                .targets
                .mounted_node_id(document.context().world(), crate::target_ids::TOAST_ACTION)
                .is_some()
        );
    }

    let undo_click = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::TOAST_ACTION,
        }),
    );
    assert_eq!(undo_click["ok"], true);
    document
        .flush(viewport, &mut shaper)
        .expect("flush after undo click");
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            !session
                .store
                .shell()
                .archived_conversation_ids()
                .get_untracked()
                .contains(&idle_id),
            "toast Undo must unarchive the task"
        );
        assert!(
            session
                .store
                .shell()
                .pinned_conversation_ids()
                .get_untracked()
                .contains(&idle_id),
            "toast Undo must restore pinned state"
        );
        assert_eq!(
            session.store.shell().toast_message().get_untracked(),
            "已撤销归档"
        );
        let stored = app
            .harness_read()
            .product_store()
            .get_conversation(&idle_conversation.id)
            .expect("stored idle task");
        assert!(!stored.archived);
        assert!(stored.pinned);
    }

    // 2. Running conversation (generating_conversation_ids) prompts ConfirmDialog; cancel keeps unarchived, confirm archives + Undo restores.
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .conversation()
            .live()
            .generating_conversation_ids()
            .set(vec![gen_id.clone()]);
    }
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::ToggleArchiveConversation(gen_id.clone())),
    )
    .expect("archive generating task prompts confirm");
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.shell().confirm_open().get_untracked());
        assert!(
            session
                .store
                .shell()
                .confirm_message()
                .get_untracked()
                .contains("正在运行")
        );
        assert!(
            !session
                .store
                .shell()
                .archived_conversation_ids()
                .get_untracked()
                .contains(&gen_id)
        );
    }
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::CancelPendingAction),
    )
    .expect("cancel archive running task");
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(!session.store.shell().confirm_open().get_untracked());
        assert!(
            !session
                .store
                .shell()
                .archived_conversation_ids()
                .get_untracked()
                .contains(&gen_id)
        );
    }

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::ToggleArchiveConversation(gen_id.clone())),
    )
    .expect("reopen confirm for generating task");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::ConfirmPendingAction),
    )
    .expect("confirm archive running task");
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(!session.store.shell().confirm_open().get_untracked());
        assert!(
            session
                .store
                .shell()
                .archived_conversation_ids()
                .get_untracked()
                .contains(&gen_id)
        );
        assert!(
            session
                .targets
                .mounted_node_id(document.context().world(), crate::target_ids::TOAST_ACTION)
                .is_some()
        );
    }
    let undo_running_click = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::TOAST_ACTION,
        }),
    );
    assert_eq!(undo_running_click["ok"], true);
    document
        .flush(viewport, &mut shaper)
        .expect("flush after undo running click");
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            !session
                .store
                .shell()
                .archived_conversation_ids()
                .get_untracked()
                .contains(&gen_id)
        );
    }

    // 3. Conversation with status == "Running" also triggers running confirmation.
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .conversation()
            .live()
            .generating_conversation_ids()
            .set(Vec::new());
        let mut conversations = session.store.shell().conversations().get_untracked();
        if let Some(row) = conversations.iter_mut().find(|t| t.id == running_id) {
            row.run_state = lilia_harness::ConversationRunState::Running;
        }
        session.store.shell().conversations().set(conversations);
    }
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::ToggleArchiveConversation(running_id.clone())),
    )
    .expect("archive Running-status task prompts confirm");
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.shell().confirm_open().get_untracked());
        assert!(
            !session
                .store
                .shell()
                .archived_conversation_ids()
                .get_untracked()
                .contains(&running_id)
        );
    }
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::CancelPendingAction),
    )
    .expect("cancel Running-status confirm");

    // 4. ArchiveAllProjectConversations shows Undo toast and Undo restores all conversations and their pins.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::RequestConfirm(
            PendingConfirmAction::ArchiveAllProjectConversations(project.id.as_str().to_owned()),
        )),
    )
    .expect("request archive all");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::ConfirmPendingAction),
    )
    .expect("confirm archive all");
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let archived = session
            .store
            .shell()
            .archived_conversation_ids()
            .get_untracked();
        assert!(archived.contains(&idle_id));
        assert!(archived.contains(&extra_id));
        assert!(
            session
                .targets
                .mounted_node_id(document.context().world(), crate::target_ids::TOAST_ACTION)
                .is_some()
        );
    }
    let undo_all_click = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::TOAST_ACTION,
        }),
    );
    assert_eq!(undo_all_click["ok"], true);
    document
        .flush(viewport, &mut shaper)
        .expect("flush after undo all click");
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let archived = session
            .store
            .shell()
            .archived_conversation_ids()
            .get_untracked();
        assert!(!archived.contains(&idle_id));
        assert!(!archived.contains(&gen_id));
        assert!(!archived.contains(&running_id));
        assert!(!archived.contains(&extra_id));
        let pinned = session
            .store
            .shell()
            .pinned_conversation_ids()
            .get_untracked();
        assert!(pinned.contains(&idle_id));
        assert!(pinned.contains(&extra_id));
    }
}

#[test]
fn live_stream_segments_preserve_chronological_interleaving_of_user_thinking_tools_and_reply() {
    use crate::store::{LiveConversationStreamState, LiveStreamSegmentKind};

    let mut state = LiveConversationStreamState::empty("task-chrono");
    state.set_pending_user_prompt(String::from("请检查 Cargo.toml"));
    state.push_reasoning_delta("step 1");
    state.push_tool_started("c1", "read_file", "read_file: Cargo.toml");
    state.push_tool_finished("c1", true, "ok");
    state.push_reasoning_delta("step 2");
    state.push_reply_delta("final");

    let segs = state.effective_segments();
    assert_eq!(segs.len(), 5);
    assert_eq!(segs[0].kind, LiveStreamSegmentKind::User);
    assert_eq!(segs[0].text, "请检查 Cargo.toml");
    assert_eq!(segs[1].kind, LiveStreamSegmentKind::Thinking);
    assert_eq!(segs[1].text, "step 1");
    assert!(segs[1].settled);
    assert_eq!(segs[2].kind, LiveStreamSegmentKind::Tool);
    assert_eq!(segs[2].call_id, "c1");
    assert!(segs[2].settled);
    assert_eq!(segs[3].kind, LiveStreamSegmentKind::Thinking);
    assert_eq!(segs[3].text, "step 2");
    assert!(segs[3].settled);
    assert_eq!(segs[4].kind, LiveStreamSegmentKind::Reply);
    assert_eq!(segs[4].text, "final");
}

#[test]
fn live_stream_renders_user_before_interleaved_thinking_tool_thinking_and_reply_in_vertical_order()
{
    use nana_ui::runtime::NativeMarkdown;

    let mut state = crate::store::LiveConversationStreamState::empty("task-1");
    state.set_pending_user_prompt(String::from("USER_PROMPT_MARKER"));
    state.push_reasoning_delta("THINK_ONE_MARKER");
    state.push_tool_started("call-1", "read_file", "TOOL_SUMMARY_MARKER");
    state.push_tool_finished("call-1", true, "done");
    state.push_reasoning_delta("THINK_TWO_MARKER");
    state.push_reply_delta("REPLY_BODY_MARKER");

    let mut initial = crate::store::WorkbenchStore::initial(lilia_harness::LiliaMode::Standard);
    initial.shell.projects = vec![crate::store::ProjectRow {
        id: String::from("proj-1"),
        name: String::from("Proj"),
        workspace_path: String::from("/tmp/proj"),
    }];
    initial.shell.conversations = vec![crate::store::ConversationRow {
        id: String::from("task-1"),
        project_id: String::from("proj-1"),
        title: String::from("Chrono Task"),
        run_state: lilia_harness::ConversationRunState::Running,
        updated_at_ms: 0,
        labels: Vec::new(),
        forked_from: None,
        of_workflow_run: false,
    }];
    initial.shell.active_project_id = String::from("proj-1");
    initial.shell.active_conversation_id = String::from("task-1");
    initial.conversation.live.generating_conversation_ids = vec![String::from("task-1")];
    initial
        .conversation
        .live
        .live_streams
        .insert(String::from("task-1"), state);

    let doc_id = DocumentId::new(8391).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 900.0);
    let (mounted, _store) =
        mount_workbench_view(document.context_mut(), doc_id, initial).expect("mount");
    for _ in 0..4 {
        document.context_mut().flush_reactive().expect("flush");
        document.flush(viewport, &mut shaper).expect("layout");
    }

    let find_md_y = |needle: &str| -> f32 {
        let node_id = find_entities::<NativeMarkdown>(document.context(), mounted.roots())
            .into_iter()
            .find(|(_, e)| {
                document
                    .context()
                    .read(*e, |md| md.plain_text().contains(needle))
                    .unwrap_or(false)
            })
            .unwrap_or_else(|| panic!("missing NativeMarkdown containing {needle}"))
            .0;
        document
            .context()
            .world()
            .layout_box(node_id)
            .unwrap_or_else(|| panic!("missing layout box for {needle}"))
            .y
    };
    let find_text_ys = |needle: &str| -> Vec<f32> {
        let mut ys: Vec<f32> =
            find_entities::<nana_ui::runtime::Text>(document.context(), mounted.roots())
                .into_iter()
                .filter(|(_, e)| {
                    document
                        .context()
                        .read(*e, |t| t.value.contains(needle))
                        .unwrap_or(false)
                })
                .filter_map(|(id, _)| document.context().world().layout_box(id).map(|rect| rect.y))
                .collect();
        ys.sort_by(|a, b| a.total_cmp(b));
        ys
    };

    let user_y = find_md_y("USER_PROMPT_MARKER");
    let reply_y = find_md_y("REPLY_BODY_MARKER");
    let thinking_ys = find_text_ys("思考");
    let tool_ys = find_text_ys("TOOL_SUMMARY_MARKER");

    assert!(
        thinking_ys.len() >= 2,
        "expected 2 distinct thinking blocks in chronological order, got {thinking_ys:?}"
    );
    assert_eq!(tool_ys.len(), 1, "expected 1 tool row, got {tool_ys:?}");
    let thinking1_y = thinking_ys[0];
    let tool1_y = tool_ys[0];
    let thinking2_y = thinking_ys[1];

    assert!(
        user_y < thinking1_y
            && thinking1_y < tool1_y
            && tool1_y < thinking2_y
            && thinking2_y < reply_y,
        "expected strict vertical chronological order: user({user_y}) < thinking1({thinking1_y}) < tool1({tool1_y}) < thinking2({thinking2_y}) < reply({reply_y})"
    );
}

#[test]
fn composer_permission_model_and_effort_persist_globally_across_conversations_and_restart() {
    use crate::messages::{ConversationMsg, DesktopMessage, ShellMsg};

    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");
    let ws_configured = tempfile::tempdir().expect("temp ws configured");

    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    runtime
        .save_provider_profile_with_secret(
            lilia_harness::LiliaProviderProfile {
                id: String::from("prov-a"),
                label: String::from("Provider A"),
                protocol_family: String::from("openai.chat-completions"),
                endpoint: String::from("http://127.0.0.1:11434/v1"),
                model: String::from("model-a1"),
                credential_key: String::new(),
                is_default: true,
                models: vec![String::from("model-a1"), String::from("model-a2")],
                proxy_url: None,
                custom_headers: std::collections::BTreeMap::new(),
                context_window_override: None,
                model_limits: Default::default(),
                ..Default::default()
            },
            None,
        )
        .expect("save prov-a");
    runtime
        .save_provider_profile_with_secret(
            lilia_harness::LiliaProviderProfile {
                id: String::from("prov-b"),
                label: String::from("Provider B"),
                protocol_family: String::from("openai.chat-completions"),
                endpoint: String::from("http://127.0.0.1:11434/v1"),
                model: String::from("model-b1"),
                credential_key: String::new(),
                is_default: false,
                models: vec![String::from("model-b1"), String::from("model-b2")],
                proxy_url: None,
                custom_headers: std::collections::BTreeMap::new(),
                context_window_override: None,
                model_limits: Default::default(),
                ..Default::default()
            },
            None,
        )
        .expect("save prov-b");
    let proj_default = runtime
        .create_project("Default", Some(ws.path().to_str().unwrap()))
        .expect("create proj default");
    let mut proj_override = runtime
        .create_project("Configured", Some(ws_configured.path().to_str().unwrap()))
        .expect("create proj configured");
    proj_override.settings.values.insert(
        String::from("default_permission_mode"),
        String::from("read_only"),
    );
    proj_override.revision = proj_override.revision.next();
    runtime
        .product_store()
        .upsert_project(&proj_override)
        .expect("save configured project");

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(9811).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    let settle_doc = |app: &mut LiliaDesktopApp,
                      doc: &mut RuntimeDocument,
                      shaper: &mut NanaTextShaper| {
        for _ in 0..3 {
            let msgs = doc.context_mut().take_program_messages();
            for raw in msgs {
                if let Ok(msg) = raw.downcast::<DesktopMessage>() {
                    app.process_desktop_message(WindowId::PRIMARY, doc.context_mut(), None, *msg)
                        .expect("process queued message");
                }
            }
            doc.context_mut().flush_reactive().expect("flush");
            doc.flush(viewport, shaper).expect("layout");
        }
    };
    settle_doc(&mut app, &mut document, &mut shaper);

    // 1. With no active conversation, set permission=bypass, then choose non-default provider+model and effort=high.
    // Switching model when active_conversation_id is empty MUST NOT wipe out permission_mode="bypass".
    for msg in [
        DesktopMessage::from(ConversationMsg::SetConversationPermissionMode(
            String::from("bypass"),
        )),
        DesktopMessage::from(ConversationMsg::SetConversationModelOverride {
            provider_id: Some(String::from("prov-b")),
            model: Some(String::from("model-b2")),
        }),
        DesktopMessage::from(ConversationMsg::SetConversationReasoningEffort(
            String::from("high"),
        )),
    ] {
        app.process_desktop_message(WindowId::PRIMARY, document.context_mut(), None, msg)
            .expect("apply global composer settings");
    }
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let composer = session.store.conversation().composer();
        assert_eq!(composer.permission_mode().get_untracked(), "bypass");
        assert_eq!(
            composer.conversation_reasoning_effort().get_untracked(),
            "high"
        );
        assert_eq!(
            composer.conversation_provider_override().get_untracked(),
            None
        );
        assert_eq!(composer.conversation_model_override().get_untracked(), None);
        let providers = session.store.settings().providers().get_untracked();
        let default_prov = providers
            .iter()
            .find(|p| p.is_default)
            .expect("default provider");
        assert_eq!(default_prov.id, "prov-b");
        assert_eq!(default_prov.model, "model-b2");
    }

    // 2. Creating a new conversation in a normal workspace inherits global Bypass & High effort.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::NewConversationInProject(
            proj_default.id.as_str().to_owned(),
        )),
    )
    .expect("new task in default project");
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let tid = session
            .store
            .shell()
            .active_conversation_id()
            .get_untracked();
        assert!(!tid.is_empty());
        assert_eq!(
            session
                .store
                .conversation()
                .composer()
                .permission_mode()
                .get_untracked(),
            "bypass"
        );
        assert_eq!(
            session
                .store
                .conversation()
                .composer()
                .conversation_reasoning_effort()
                .get_untracked(),
            "high"
        );
        let parsed = lilia_harness::ConversationId::new(&tid).expect("tid");
        assert_eq!(
            app.harness_read()
                .conversation_lilia_permission_mode(&parsed),
            lilia_harness::LiliaPermissionMode::Bypass
        );
    }

    // 3. Explicit workspace default_permission_mode still takes precedence over global default.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::NewConversationInProject(
            proj_override.id.as_str().to_owned(),
        )),
    )
    .expect("new task in configured project");
    settle_doc(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let tid = session
            .store
            .shell()
            .active_conversation_id()
            .get_untracked();
        let parsed = lilia_harness::ConversationId::new(&tid).expect("tid");
        assert_eq!(
            app.harness_read()
                .conversation_lilia_permission_mode(&parsed),
            lilia_harness::LiliaPermissionMode::ReadOnly
        );
        assert_eq!(
            session
                .store
                .conversation()
                .composer()
                .permission_mode()
                .get_untracked(),
            "read_only"
        );
    }

    drop(app);

    // 4. Reopening desktop app on the same LILIA_HOME preserves global model, permission, and effort.
    let reopened_runtime = reopen_runtime(home.path(), LiliaMode::Standard);
    assert_eq!(
        reopened_runtime.global_lilia_permission_mode(),
        lilia_harness::LiliaPermissionMode::Bypass
    );
    assert_eq!(
        reopened_runtime.default_reasoning_effort(),
        lilia_harness::ReasoningEffort::High
    );
    let reopened_app = LiliaDesktopApp::from_harness(reopened_runtime).expect("reopen app");
    let providers = reopened_app
        .harness_read()
        .list_provider_profiles()
        .expect("list providers");
    let default_prov = providers
        .into_iter()
        .find(|p| p.is_default)
        .expect("default provider after restart");
    assert_eq!(default_prov.id, "prov-b");
    assert_eq!(default_prov.model, "model-b2");
}

#[test]
fn diagram_lightbox_renders_diagram_view_and_handles_invalid_mermaid() {
    use crate::messages::{ConversationMsg, DesktopMessage};
    use nana_ui::runtime::{DiagramView, Text};

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(9310).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("flush layout");

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::OpenMarkdownDiagram {
            source: String::from("stateDiagram-v2\n  [*] --> Idle\n  Idle --> Running"),
        }),
    )
    .expect("open valid diagram lightbox");
    for _ in 0..3 {
        document.context_mut().flush_reactive().expect("flush");
        document.flush(viewport, &mut shaper).expect("flush layout");
    }

    let dialog_id = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .targets
            .mounted_node_id(
                document.context().world(),
                crate::target_ids::MARKDOWN_DIAGRAM_DIALOG,
            )
            .expect("diagram dialog mounted")
    };
    let diagrams = find_entities::<DiagramView>(document.context(), &[dialog_id]);
    assert_eq!(
        diagrams.len(),
        1,
        "valid Mermaid lightbox should mount one DiagramView"
    );

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::OpenMarkdownDiagram {
            source: String::from("notADiagram\n  broken -> node"),
        }),
    )
    .expect("open invalid diagram lightbox");
    for _ in 0..3 {
        document.context_mut().flush_reactive().expect("flush");
        document.flush(viewport, &mut shaper).expect("flush layout");
    }

    let diagrams_after = find_entities::<DiagramView>(document.context(), &[dialog_id]);
    assert!(
        diagrams_after.is_empty(),
        "invalid Mermaid lightbox should fall back without mounting DiagramView"
    );
    let fallback_texts = find_entities::<Text>(document.context(), &[dialog_id]);
    let has_raw_source = fallback_texts.into_iter().any(|(_, ent)| {
        document
            .context()
            .read(ent, |t| t.value.contains("notADiagram"))
            .unwrap_or(false)
    });
    assert!(
        has_raw_source,
        "invalid Mermaid fallback should render original source text"
    );
}

#[test]
fn panel_toolbar_segmented_controls_use_compact_and_search_chips_expose_accessible_names() {
    use crate::messages::{CodingMsg, DesktopMessage, ShellMsg};
    use nana_ui::runtime::{Chip, Entity, SegmentedControl, SelectionChrome};

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(9311).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("flush layout");

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::ToggleRightPanel(
            crate::store::WorkbenchTab::Files,
        )),
    )
    .expect("open files panel");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(CodingMsg::SetFilesSidebarMode("search")),
    )
    .expect("open files search mode");
    for _ in 0..3 {
        document.context_mut().flush_reactive().expect("flush");
        document.flush(viewport, &mut shaper).expect("flush layout");
    }

    let roots = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .mounted
        .roots()
        .to_vec();
    let files_segmented = find_entities::<SegmentedControl>(document.context(), &roots)
        .into_iter()
        .find(|(_, ent)| {
            document
                .context()
                .read(*ent, |s| s.label.as_deref() == Some("文件侧栏视图"))
                .unwrap_or(false)
        })
        .map(|(_, ent)| {
            document
                .context()
                .read(ent, |s| {
                    (s.chrome_value(), s.compact_value(), s.wrap_value())
                })
                .expect("read segmented")
        })
        .expect("files toolbar segmented control mounted");
    assert_eq!(
        files_segmented,
        (SelectionChrome::Segmented, true, false),
        "panel toolbar segmented control must be compact and nowrap"
    );

    let (case_id, regex_id) = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let world = document.context().world();
        (
            session
                .targets
                .mounted_node_id(world, crate::target_ids::FILES_SEARCH_CASE_TOGGLE)
                .expect("case toggle chip mounted"),
            session
                .targets
                .mounted_node_id(world, crate::target_ids::FILES_SEARCH_REGEX_TOGGLE)
                .expect("regex toggle chip mounted"),
        )
    };
    let case_chip = document
        .context()
        .read(Entity::<Chip>::from_stable_id(case_id), |c| {
            (c.label.clone(), c.accessible_name.clone())
        })
        .expect("read case chip");
    assert_eq!(case_chip.0.as_ref(), "Aa 区分大小写");
    assert_eq!(case_chip.1.as_deref(), Some("区分大小写"));

    let regex_chip = document
        .context()
        .read(Entity::<Chip>::from_stable_id(regex_id), |c| {
            (c.label.clone(), c.accessible_name.clone())
        })
        .expect("read regex chip");
    assert_eq!(regex_chip.0.as_ref(), ".* 正则");
    assert_eq!(regex_chip.1.as_deref(), Some("使用正则表达式"));
    assert_eq!(
        document
            .context()
            .world()
            .accessibility(case_id)
            .and_then(|a| a.label.as_deref().map(str::to_owned)),
        Some(String::from("区分大小写"))
    );
    assert_eq!(
        document
            .context()
            .world()
            .accessibility(regex_id)
            .and_then(|a| a.label.as_deref().map(str::to_owned)),
        Some(String::from("使用正则表达式"))
    );
}

#[test]
fn archived_conversation_displays_status_blocks_mutations_and_restores_on_unarchive() {
    use crate::view::compute_breadcrumb_items;
    use crate::{ConversationMsg, DesktopMessage, PendingConfirmAction, ShellMsg};

    let home = tempfile::tempdir().expect("temp home");
    let proj_dir = home.path().join("archived-ui-proj");
    std::fs::create_dir_all(&proj_dir).expect("mkdir");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let project = runtime
        .create_project("Archived UI Proj", Some(proj_dir.to_str().unwrap()))
        .expect("project");
    let conversation_a = runtime
        .create_conversation(Some(&project.id), "Alpha Chat")
        .expect("task a");
    let conversation_b = runtime
        .create_conversation(Some(&project.id), "Beta Chat")
        .expect("task b");
    let conversation_a_id = conversation_a.id.as_str().to_owned();
    let conversation_b_id = conversation_b.id.as_str().to_owned();
    let proj_id = project.id.as_str().to_owned();

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    let doc_id = DocumentId::new(9891).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    app.set_viewport_size(1280.0, 800.0);

    let settle = |app: &mut LiliaDesktopApp,
                  doc: &mut RuntimeDocument,
                  shaper: &mut NanaTextShaper| {
        for _ in 0..3 {
            let msgs = doc.context_mut().take_program_messages();
            for raw in msgs {
                if let Ok(msg) = raw.downcast::<DesktopMessage>() {
                    app.process_desktop_message(WindowId::PRIMARY, doc.context_mut(), None, *msg)
                        .expect("process queued message");
                }
            }
            doc.context_mut().flush_reactive().expect("flush");
            doc.flush(viewport, shaper).expect("layout");
        }
    };
    settle(&mut app, &mut document, &mut shaper);

    app.select_conversation(
        WindowId::PRIMARY,
        document.context_mut(),
        &conversation_a_id,
    )
    .expect("select task a");
    settle(&mut app, &mut document, &mut shaper);

    // Before archiving: normal composer mounted, archived UI not mounted, breadcrumb has no archived suffix.
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let world = document.context().world();
        assert!(
            session
                .targets
                .mounted_node_id(world, crate::target_ids::COMPOSER_INPUT)
                .is_some()
        );
        assert!(
            session
                .targets
                .mounted_node_id(world, crate::target_ids::CONVERSATION_ARCHIVED_BANNER)
                .is_none()
        );
        assert!(
            session
                .targets
                .mounted_node_id(world, crate::target_ids::TITLEBAR_ARCHIVED_BADGE)
                .is_none()
        );
        let crumbs: Vec<String> = compute_breadcrumb_items(session.store)
            .into_iter()
            .map(|c| c.label.to_string())
            .collect();
        assert_eq!(crumbs, vec!["Archived UI Proj", "Alpha Chat"]);
    }

    // Archive active task_a.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::ToggleArchiveConversation(
            conversation_a_id.clone(),
        )),
    )
    .expect("archive task a");
    settle(&mut app, &mut document, &mut shaper);

    // Verify archived status is clearly displayed and editable composer is replaced.
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let world = document.context().world();
        assert_eq!(
            session
                .store
                .shell()
                .active_conversation_id()
                .get_untracked(),
            conversation_a_id
        );
        let crumbs: Vec<String> = compute_breadcrumb_items(session.store)
            .into_iter()
            .map(|c| c.label.to_string())
            .collect();
        assert_eq!(crumbs, vec!["Archived UI Proj", "Alpha Chat（已归档）"]);
        assert!(
            session
                .targets
                .mounted_node_id(world, crate::target_ids::TITLEBAR_ARCHIVED_BADGE)
                .is_some(),
            "titlebar must display archived badge"
        );
        assert!(
            session
                .targets
                .mounted_node_id(world, crate::target_ids::CONVERSATION_ARCHIVED_BANNER)
                .is_some(),
            "conversation must display archived banner"
        );
        assert!(
            session
                .targets
                .mounted_node_id(world, crate::target_ids::CONVERSATION_UNARCHIVE)
                .is_some(),
            "archived banner must expose unarchive button"
        );
        assert!(
            session
                .targets
                .mounted_node_id(world, crate::target_ids::COMPOSER_INPUT)
                .is_none(),
            "archived conversation must unmount editable composer input"
        );
        assert!(
            session
                .targets
                .mounted_node_id(world, crate::target_ids::COMPOSER_SEND)
                .is_none(),
            "archived conversation must unmount send button"
        );
    }

    // Command palette must show （已归档） even when the archived conversation is active.
    let palette_items =
        app.build_command_palette_items(WindowId::PRIMARY, document.context(), "Alpha");
    let alpha_item = palette_items
        .iter()
        .find(|item| item.action.as_str() == format!("jump.task:{conversation_a_id}"))
        .expect("alpha task in command palette");
    assert!(
        alpha_item.label.contains("（已归档）") && alpha_item.label.contains("（当前）"),
        "active archived task palette item must show both archived and active tags, got: {}",
        alpha_item.label
    );

    // Attempting to submit prompt or compact must be blocked with archived toast.
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .conversation()
            .composer()
            .draft_prompt()
            .set(String::from("Attempt on archived conversation"));
    }
    app.submit_prompt(WindowId::PRIMARY, document.context_mut())
        .expect("submit_prompt blocked gracefully");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            session
                .store
                .shell()
                .toast_message()
                .get_untracked()
                .contains("已归档"),
            "submitting on archived task must show archived warning toast"
        );
        assert!(
            app.harness_read()
                .conversation_messages(&conversation_a.id)
                .expect("messages")
                .is_empty(),
            "no message may be persisted on an archived task"
        );
    }
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::CompactActiveSession),
    )
    .expect("compact blocked gracefully");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            session
                .store
                .shell()
                .toast_message()
                .get_untracked()
                .contains("已归档")
        );
    }

    // Central ConversationMsg mutation gate must also block TogglePlanMode & ApproveAllPending.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::TogglePlanMode),
    )
    .expect("plan mode blocked via central gate");
    assert!(
        !app.harness_read()
            .is_conversation_plan_mode(&conversation_a.id)
    );
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ConversationMsg::ApproveAllPending),
    )
    .expect("approve_all blocked via central gate");

    // Clicking the unarchive button restores the conversation and remounts the composer.
    let unarchive_click = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::CONVERSATION_UNARCHIVE,
        }),
    );
    assert_eq!(unarchive_click["ok"], true);
    document
        .flush(viewport, &mut shaper)
        .expect("flush after unarchive click");
    settle(&mut app, &mut document, &mut shaper);

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let world = document.context().world();
        assert!(
            !session
                .store
                .shell()
                .archived_conversation_ids()
                .get_untracked()
                .contains(&conversation_a_id)
        );
        let crumbs: Vec<String> = compute_breadcrumb_items(session.store)
            .into_iter()
            .map(|c| c.label.to_string())
            .collect();
        assert_eq!(crumbs, vec!["Archived UI Proj", "Alpha Chat"]);
        assert!(
            session
                .targets
                .mounted_node_id(world, crate::target_ids::TITLEBAR_ARCHIVED_BADGE)
                .is_none()
        );
        assert!(
            session
                .targets
                .mounted_node_id(world, crate::target_ids::CONVERSATION_ARCHIVED_BANNER)
                .is_none()
        );
        assert!(
            session
                .targets
                .mounted_node_id(world, crate::target_ids::COMPOSER_INPUT)
                .is_some()
        );
        assert!(
            session
                .targets
                .mounted_node_id(world, crate::target_ids::COMPOSER_SEND)
                .is_some()
        );
    }

    // Archiving the parent project must also place active conversations into read-only archived UI and restore via CONVERSATION_UNARCHIVE.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::ToggleArchiveProject(proj_id.clone())),
    )
    .expect("archive parent project");
    settle(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let world = document.context().world();
        assert!(
            session
                .targets
                .mounted_node_id(world, crate::target_ids::TITLEBAR_ARCHIVED_BADGE)
                .is_some(),
            "task under archived project must display titlebar archived badge"
        );
        assert!(
            session
                .targets
                .mounted_node_id(world, crate::target_ids::CONVERSATION_ARCHIVED_BANNER)
                .is_some(),
            "task under archived project must display archived banner"
        );
        assert!(
            session
                .targets
                .mounted_node_id(world, crate::target_ids::COMPOSER_INPUT)
                .is_none(),
            "task under archived project must unmount editable composer"
        );
    }
    let unarchive_proj_click = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::CONVERSATION_UNARCHIVE,
        }),
    );
    assert_eq!(unarchive_proj_click["ok"], true);
    document
        .flush(viewport, &mut shaper)
        .expect("flush after project unarchive click");
    settle(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let world = document.context().world();
        assert!(
            !session
                .store
                .shell()
                .archived_project_ids()
                .get_untracked()
                .contains(&proj_id)
        );
        assert!(
            session
                .targets
                .mounted_node_id(world, crate::target_ids::COMPOSER_INPUT)
                .is_some(),
            "unarchiving parent project must remount editable composer"
        );
    }

    // Archiving all conversations in a project and selecting that project must never auto-select an archived conversation.
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::RequestConfirm(
            PendingConfirmAction::ArchiveAllProjectConversations(proj_id.clone()),
        )),
    )
    .expect("request archive all");
    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::ConfirmPendingAction),
    )
    .expect("confirm archive all");
    settle(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let archived = session
            .store
            .shell()
            .archived_conversation_ids()
            .get_untracked();
        assert!(archived.contains(&conversation_a_id));
        assert!(archived.contains(&conversation_b_id));
        assert!(
            session
                .store
                .shell()
                .active_conversation_id()
                .get_untracked()
                .is_empty(),
            "archiving all tasks in a project must not fall back to an archived task"
        );
    }

    app.select_project(WindowId::PRIMARY, document.context_mut(), &proj_id)
        .expect("select project with only archived tasks");
    settle(&mut app, &mut document, &mut shaper);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            session
                .store
                .shell()
                .active_conversation_id()
                .get_untracked()
                .is_empty(),
            "selecting a project with only archived tasks must keep active_task_id empty"
        );
    }
}

#[test]
fn open_settings_drawer_owns_the_keyboard_until_escape_closes_it() {
    use nana_ui_platform::{InputModifiers, KeyInput, KeyState, LogicalKey, PhysicalKey};

    use crate::messages::SettingsMsg;
    use crate::store::{
        SettingsEditor, SettingsSection, WorkbenchTab, is_dock_pane_open_untracked,
    };

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(9401).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    for message in [
        SettingsMsg::SelectSettingsSection(SettingsSection::Advanced),
        SettingsMsg::OpenEditor(SettingsEditor::Hook),
    ] {
        app.process_desktop_message(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            message.into(),
        )
        .expect("open hook editor");
    }
    let store = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store;
    assert_eq!(
        store.settings().active_editor().get_untracked(),
        SettingsEditor::Hook
    );

    let mut press = |key: &str, primary: bool| {
        app.handle_key_shortcut(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            &KeyInput {
                logical: LogicalKey(key.to_owned().into()),
                physical: PhysicalKey(key.to_owned().into()),
                state: KeyState::Pressed,
                repeat: false,
                modifiers: InputModifiers {
                    control: primary,
                    ..InputModifiers::default()
                },
            },
            false,
        )
        .expect("shortcut")
    };
    press("k", true);
    press("1", true);
    assert!(!store.shell().command_palette_open().get_untracked());
    assert!(!is_dock_pane_open_untracked(store, WorkbenchTab::Diff));
    assert_eq!(
        store.settings().active_editor().get_untracked(),
        SettingsEditor::Hook
    );

    assert!(press("Escape", false));
    assert_eq!(
        store.settings().active_editor().get_untracked(),
        SettingsEditor::None
    );
    assert_eq!(
        store.shell().active_tab().get_untracked(),
        WorkbenchTab::Settings,
        "Escape closes the drawer, not the settings page under it"
    );
    assert!(
        press("k", true),
        "the palette opens again once it is closed"
    );
}

fn session_row(id: &str, project: &str, title: &str, age: i64) -> crate::store::ConversationRow {
    crate::store::ConversationRow {
        id: id.to_owned(),
        project_id: project.to_owned(),
        title: title.to_owned(),
        run_state: lilia_harness::ConversationRunState::Idle,
        updated_at_ms: 1_000_000 - age,
        labels: Vec::new(),
        forked_from: None,
        of_workflow_run: false,
    }
}

#[test]
fn sidebar_folds_long_projects_and_lists_sessions_that_wait_for_the_user() {
    let doc_id = DocumentId::new(9402).expect("doc id");
    let mut document = super::open_document(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 900.0);
    let mut initial = WorkbenchStore::initial(LiliaMode::Standard);
    initial.shell.projects = ["p1", "p2"]
        .into_iter()
        .map(|id| crate::store::ProjectRow {
            id: id.to_owned(),
            name: id.to_owned(),
            workspace_path: format!("/tmp/{id}"),
        })
        .collect();
    initial.shell.conversations = (0..10)
        .map(|i| session_row(&format!("t{i}"), "p1", &format!("会话 {i}"), i))
        .chain([session_row("other", "p2", "另一个项目的会话", 20)])
        .collect();
    initial.shell.active_project_id = String::from("p1");
    initial.shell.active_conversation_id = String::from("t9");
    initial.shell.global_pending_interactions = vec![crate::store::GlobalPendingInteractionRow {
        conversation_id: String::from("other"),
        conversation_title: String::from("另一个项目的会话"),
        kind_label: String::from("待审批 1"),
        count: 1,
    }];
    initial.conversation.live.generating_conversation_ids =
        vec![String::from("t7"), String::from("t9")];
    initial.conversation.live.unread_conversation_ids = vec![String::from("t0")];
    let handles =
        crate::view::mount_workbench_view_with_handles(document.context_mut(), doc_id, initial)
            .expect("mount workbench");
    let store = handles.store;
    let mut mounted = |document: &mut RuntimeDocument| {
        for _ in 0..3 {
            document.context_mut().flush_reactive().expect("flush");
            document.flush(viewport, &mut shaper).expect("layout");
        }
        handles.targets.mounted_targets(document.context().world())
    };

    let targets = mounted(&mut document);
    let shown = |targets: &std::collections::HashSet<String>| -> Vec<usize> {
        (0..10)
            .filter(|i| {
                targets.contains(&crate::target_ids::conversation_target_id(&format!("t{i}")))
            })
            .collect()
    };
    assert_eq!(
        shown(&targets),
        vec![0, 1, 2, 3, 4, 5, 7, 9],
        "six newest, plus the running one and the open one"
    );
    assert!(targets.contains(&crate::target_ids::project_show_more_target_id("p1")));
    assert!(!targets.contains(&crate::target_ids::project_show_more_target_id("p2")));

    let listed = |id| targets.contains(&crate::target_ids::sidebar_activity_target_id(id));
    assert!(
        listed("other"),
        "a session waiting for the user is listed on top"
    );
    assert!(!listed("t7"), "a running one is only marked in its project");
    assert!(!listed("t0"), "so is an unread one");

    let show_more = handles
        .targets
        .mounted_node_id(
            document.context().world(),
            &crate::target_ids::project_show_more_target_id("p1"),
        )
        .expect("show-more row");
    document
        .context_mut()
        .activate_node(show_more)
        .expect("unfold the project");
    let targets = mounted(&mut document);
    assert_eq!(shown(&targets).len(), 10);

    let open_waits = |targets: &std::collections::HashSet<String>| {
        targets.contains(&crate::target_ids::sidebar_activity_target_id("t9"))
    };
    store.shell().global_pending_interactions().update(|rows| {
        rows.push(crate::store::GlobalPendingInteractionRow {
            conversation_id: String::from("t9"),
            conversation_title: String::from("会话 9"),
            kind_label: String::from("待审批 1"),
            count: 1,
        });
    });
    assert!(!open_waits(&mounted(&mut document)));
    let project_page = crate::store::WorkbenchTab::Tasks;
    store.shell().active_tab().set(project_page);
    assert!(open_waits(&mounted(&mut document)), "the page hides it");
    let conversation = crate::store::WorkbenchTab::Conversation;
    store.shell().active_tab().set(conversation);
    assert!(!open_waits(&mounted(&mut document)));

    store.shell().global_pending_interactions().set(Vec::new());
    store
        .conversation()
        .live()
        .generating_conversation_ids()
        .set(Vec::new());
    store
        .conversation()
        .live()
        .unread_conversation_ids()
        .set(Vec::new());
    let targets = mounted(&mut document);
    assert!(!targets.contains(crate::target_ids::SIDEBAR_ACTIVITY));
}

#[test]
fn panel_toggle_brings_a_covered_panel_forward_before_closing_it() {
    use crate::store::{WorkbenchTab, is_dock_pane_front_untracked, is_dock_pane_open_untracked};

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(9403).expect("doc id");
    let mut document = super::open_document(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    let store = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store;
    let mut toggle = |tab| {
        app.toggle_right_panel(WindowId::PRIMARY, document.context_mut(), tab)
            .expect("toggle panel");
    };

    for covered in [WorkbenchTab::Terminal, WorkbenchTab::Files] {
        toggle(covered);
        toggle(WorkbenchTab::Diff);
        assert!(is_dock_pane_open_untracked(store, covered));
        assert!(!is_dock_pane_front_untracked(store, covered));

        toggle(covered);
        assert!(is_dock_pane_front_untracked(store, covered));
        assert!(is_dock_pane_open_untracked(store, WorkbenchTab::Diff));

        toggle(covered);
        assert!(!is_dock_pane_open_untracked(store, covered));
        assert!(is_dock_pane_front_untracked(store, WorkbenchTab::Diff));
        toggle(WorkbenchTab::Diff);
    }
}
