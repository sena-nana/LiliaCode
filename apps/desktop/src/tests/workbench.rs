use lilia_harness::{AgentMessage, LiliaHarnessRuntime, LiliaMode, LiliaTrajectoryView, TaskId};
use nana_ui::NanaTextShaper;
use nana_ui::runtime::host::RuntimeDocument;
use nana_ui::runtime::view::{StoreList, StorePath};
use nana_ui::runtime::{ActionId, DocumentId, KeyContext, LayoutViewport};
use nana_ui::theme::ThemeAppearance;
use nana_ui_platform::WindowId;

use crate::actions::{ACTION_MODE_CODE, ACTION_NEW_TASK, build_action_registry};
use crate::app::LiliaDesktopApp;
use crate::store::{WorkbenchStore, WorkbenchStoreStoreFields};
use crate::view::mount_workbench_view;

use super::{populated_sample_store, run_git};

#[test]
fn reactive_workbench_mounts_and_updates_store_cleanly() {
    let doc_id = DocumentId::new(1001).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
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

    assert_eq!(store.active_mode().get_untracked(), "standard");
    assert_eq!(store.projects().len(), 0);
    assert_eq!(store.tasks().len(), 0);
    assert_eq!(store.messages().len(), 0);
    assert_eq!(store.approvals().len(), 0);
    assert_eq!(store.trajectory().len(), 0);
    assert_eq!(store.pending_approval_count().get_untracked(), 0);
    assert!(!store.provider_ready().get_untracked());
    assert_eq!(store.cache_hit_label().get_untracked(), "--");

    let registry = build_action_registry();
    let ctx = KeyContext::new(["workbench"]);
    assert!(registry.is_available(&ActionId::new(ACTION_MODE_CODE), &ctx));
    assert!(registry.is_available(&ActionId::new(ACTION_NEW_TASK), &ctx));

    store.active_mode().set(String::from("code"));
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");
    assert_eq!(store.active_mode().get_untracked(), "code");
}

#[test]
fn desktop_app_persists_projects_tasks_and_syncs_trajectory_across_reopen() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1002).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 720.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(session.store.projects().len(), 0);
        assert_eq!(session.store.tasks().len(), 0);
    }

    app.dispatch_window_action(
        WindowId::PRIMARY,
        document.context_mut(),
        &ActionId::new(ACTION_NEW_TASK),
    )
    .expect("new task action");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let (created_project_id, created_task_id) = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(session.store.projects().len(), 1);
        assert_eq!(session.store.tasks().len(), 1);
        let project_id = session.store.active_project_id().get_untracked();
        let task_id = session.store.active_task_id().get_untracked();
        assert!(!project_id.is_empty());
        assert!(!task_id.is_empty());
        assert_eq!(session.store.pending_approval_count().get_untracked(), 0);
        (project_id, task_id)
    };

    app.dispatch_window_action(
        WindowId::PRIMARY,
        document.context_mut(),
        &ActionId::new(ACTION_MODE_CODE),
    )
    .expect("switch mode action");
    document.flush(viewport, &mut shaper).expect("layout flush");
    assert_eq!(app.harness().active_mode(), LiliaMode::Code);
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .active_mode()
            .get_untracked(),
        "code"
    );

    drop(app);

    let reopened_runtime =
        LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("reopen");
    let mut reopened_app = LiliaDesktopApp::from_harness(reopened_runtime).expect("recreate");
    let doc2_id = DocumentId::new(1003).expect("valid document id");
    let mut document2 = RuntimeDocument::new(doc2_id);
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
    assert_eq!(reopened_session.store.projects().len(), 1);
    assert_eq!(reopened_session.store.tasks().len(), 1);
    assert_eq!(
        reopened_session.store.active_project_id().get_untracked(),
        created_project_id
    );
    assert_eq!(
        reopened_session.store.active_task_id().get_untracked(),
        created_task_id
    );

    let second_project = reopened_app
        .harness()
        .create_project("Secondary", None)
        .expect("create secondary project");
    let second_task = reopened_app
        .harness()
        .create_task(Some(&second_project.id), "Secondary task")
        .expect("create secondary task");
    let _ = reopened_app
        .harness()
        .ensure_task_session(&second_task.id)
        .expect("bind secondary task session");

    reopened_app
        .select_task(
            WindowId::PRIMARY,
            document2.context_mut(),
            second_task.id.as_str(),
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
            session.store.active_project_id().get_untracked(),
            second_project.id.as_str()
        );
        assert_eq!(
            session.store.active_task_id().get_untracked(),
            second_task.id.as_str()
        );
        assert_eq!(session.store.pending_approval_count().get_untracked(), 0);
        assert_eq!(session.store.trajectory().len(), 0);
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
            session.store.active_project_id().get_untracked(),
            empty_project.id.as_str()
        );
        assert_eq!(session.store.active_task_id().get_untracked(), "");
        assert_eq!(session.store.trajectory().len(), 0);
    }
}

#[test]
fn prompt_submission_with_missing_provider_fails_cleanly_without_corrupting_timeline() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1004).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.dispatch_window_action(
        WindowId::PRIMARY,
        document.context_mut(),
        &ActionId::new(ACTION_NEW_TASK),
    )
    .expect("create task");

    let task_id = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(!session.store.provider_ready().get_untracked());
        session
            .store
            .draft_prompt()
            .set(String::from("Inspect workspace"));
        session.store.active_task_id().get_untracked()
    };

    let err = app
        .submit_prompt(WindowId::PRIMARY, document.context_mut())
        .expect_err("missing provider must fail cleanly");
    assert!(err.to_string().contains("尚未配置模型服务"));

    let session = app.window_session(WindowId::PRIMARY).expect("session");
    session.store.status_text().set(err.to_string());
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    assert_eq!(session.store.messages().len(), 0);
    assert_eq!(
        session.store.draft_prompt().get_untracked(),
        "Inspect workspace"
    );
    assert!(
        session
            .store
            .status_text()
            .get_untracked()
            .contains("尚未配置模型服务")
    );

    let parsed_task = TaskId::new(&task_id).expect("task id");
    assert!(
        app.harness()
            .task_messages(&parsed_task)
            .expect("task messages")
            .is_empty()
    );
}

#[test]
fn approval_card_and_cache_telemetry_project_cleanly_into_store() {
    let initial = populated_sample_store();
    let doc_id = DocumentId::new(1005).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let (_mounted, store) =
        mount_workbench_view(document.context_mut(), doc_id, initial).expect("mount view");

    document.context_mut().flush_reactive().expect("flush");
    document
        .flush(LayoutViewport::new(1280.0, 800.0), &mut shaper)
        .expect("layout flush");

    assert!(store.provider_ready().get_untracked());
    assert_eq!(store.messages().len(), 2);
    let messages = store.messages().get_untracked();
    assert_eq!(messages[0].role_label, "User");
    assert_eq!(messages[1].role_label, "Assistant");

    assert_eq!(store.approvals().len(), 1);
    assert_eq!(store.pending_approval_count().get_untracked(), 1);
    let approval = store.approvals().get_untracked().pop().expect("approval");
    assert_eq!(approval.session_id, "sess-1");
    assert_eq!(approval.turn_id, "turn-1");
    assert_eq!(approval.action_id, "act-1");
    assert_eq!(approval.tool, "workspace.write_file");
    assert_eq!(approval.summary, "Write README.md");
    assert_eq!(approval.version, 2);

    assert_eq!(store.total_tokens().get_untracked(), 300);
    assert_eq!(store.cache_read_tokens().get_untracked(), 200);
    assert_eq!(store.cache_creation_tokens().get_untracked(), 40);
    assert_eq!(store.cache_hit_label().get_untracked(), "80.0%");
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

    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Code).expect("open");
    let project = runtime
        .create_project(
            "GitWorkspace",
            Some(&workspace.path().display().to_string()),
        )
        .expect("create project");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1020).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.active_tab().get_untracked(),
            crate::store::WorkbenchTab::Conversation
        );
        assert_eq!(
            session.store.active_project_id().get_untracked(),
            project.id.as_str()
        );
        assert!(session.store.git_is_repo().get_untracked());
        assert_eq!(session.store.diff_files().len(), 1);
        assert_eq!(session.store.diff_files().get_untracked()[0].path, "lib.rs");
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
    let files = session.store.diff_files().get_untracked();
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
            .active_tab()
            .get_untracked(),
        crate::store::WorkbenchTab::Terminal
    );
}

#[test]
fn desktop_save_provider_profile_writes_non_secret_providers_json() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1021).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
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
            .draft_provider_id()
            .set(String::from("openai-main"));
        session
            .store
            .draft_protocol_family()
            .set(String::from("openai.chat-completions"));
        session
            .store
            .draft_endpoint()
            .set(String::from("https://api.openai.com/v1"));
        session.store.draft_model().set(String::from("gpt-4o-mini"));
        session
            .store
            .draft_credential_key()
            .set(String::from("provider.openai-main"));
        session.store.draft_provider_is_default().set(true);
    }

    app.save_provider_profile(WindowId::PRIMARY, document.context_mut())
        .expect("save provider profile");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let session = app.window_session(WindowId::PRIMARY).expect("session");
    let providers = session.store.providers().get_untracked();
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0].id, "openai-main");
    assert_eq!(providers[0].protocol_family, "openai.chat-completions");
    assert_eq!(providers[0].endpoint, "https://api.openai.com/v1");
    assert_eq!(providers[0].model, "gpt-4o-mini");
    assert_eq!(providers[0].credential_key, "provider.openai-main");
    assert!(providers[0].is_default);
    assert_eq!(session.store.draft_provider_id().get_untracked(), "");

    let raw_json =
        std::fs::read_to_string(home.path().join("providers.json")).expect("read providers.json");
    assert!(raw_json.contains("openai-main"));
    assert!(!raw_json.contains("api_key"));
    assert!(!raw_json.contains("sk-"));

    // Reject raw secret entered into credential_key.
    session
        .store
        .draft_provider_id()
        .set(String::from("bad-provider"));
    session
        .store
        .draft_protocol_family()
        .set(String::from("openai.chat-completions"));
    session
        .store
        .draft_endpoint()
        .set(String::from("https://api.openai.com/v1"));
    session.store.draft_model().set(String::from("gpt-4o-mini"));
    session
        .store
        .draft_credential_key()
        .set(String::from("sk-secret-value"));
    let err = app
        .save_provider_profile(WindowId::PRIMARY, document.context_mut())
        .expect_err("must reject raw secret in credential_key");
    assert!(err.to_string().contains("credential_key"));
}

#[test]
fn desktop_syncs_subagents_terminal_records_and_domain_summary() {
    use lilia_contracts::{
        AgentSessionRef, ArtifactId, MilestoneId, ProductArtifact, ProductEntity, ProductMilestone,
        ProductWorkflow, ProjectAsset, ProjectAssetId, ProjectAssetKind, WorkflowId,
    };
    use lilia_harness::{AgentRole, SubAgentRunStatus, SubagentNode};
    use lilia_storage::ProductRepository as _;

    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let project = runtime.create_project("DomainRepo", None).expect("project");
    let task = runtime
        .create_task(Some(&project.id), "Inspect domain and subagents")
        .expect("task");

    let milestone = ProductMilestone::new(
        MilestoneId::new("ms-desktop-1").expect("ms id"),
        project.id.clone(),
        "M3 Desktop Panels",
    )
    .expect("milestone");
    runtime
        .product_store()
        .create_entity(ProductEntity::Milestone(milestone))
        .expect("store milestone");

    let mut workflow = ProductWorkflow::new(
        WorkflowId::new("wf-desktop-1").expect("wf id"),
        "Verify Diff",
    )
    .expect("workflow");
    workflow.publish();
    runtime
        .product_store()
        .create_entity(ProductEntity::Workflow(workflow))
        .expect("store workflow");

    let asset = ProjectAsset::new(
        ProjectAssetId::new("asset-desktop-1").expect("asset id"),
        project.id,
        ProjectAssetKind::Architecture,
        "Style Standard",
        "docs/design/style-standard.md",
    )
    .expect("asset");
    runtime
        .product_store()
        .create_entity(ProductEntity::ProjectAsset(asset))
        .expect("store asset");

    let mut memory = ProductArtifact::new(
        ArtifactId::new("mem-desktop-1").expect("artifact id"),
        task.id,
        AgentSessionRef::new("sess-desktop-1").expect("session ref"),
        "memory:nanaui-borders",
        "text/plain",
    )
    .expect("artifact");
    memory.provenance = Some(String::from("memory"));
    runtime
        .product_store()
        .create_entity(ProductEntity::Artifact(memory))
        .expect("store memory");

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1022).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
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

    let session = app.window_session(WindowId::PRIMARY).expect("session");
    assert_eq!(session.store.domain_memory_count().get_untracked(), 1);
    assert_eq!(session.store.domain_milestone_count().get_untracked(), 1);
    assert_eq!(session.store.domain_workflow_count().get_untracked(), 1);
    assert_eq!(session.store.domain_asset_count().get_untracked(), 1);
    assert_eq!(session.store.domain_items().len(), 3);

    // Verify SubagentRow and TerminalRecordRow projection helpers cleanly.
    let subagent_rows = crate::store::subagent_rows_from_nodes(&[SubagentNode {
        subagent_id: String::from("sub-1"),
        parent_event_id: Some(String::from("evt-root")),
        child_session_id: None,
        status: SubAgentRunStatus::Completed,
        summary: String::from("Reviewed changes"),
        event_count: 3,
    }]);
    assert_eq!(subagent_rows.len(), 1);
    assert_eq!(subagent_rows[0].status, "completed");
    assert_eq!(subagent_rows[0].event_count, 3);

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
    let terminal_rows = crate::store::terminal_rows_from_task(&[term_msg], None);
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
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Creator).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1040).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    app.select_settings_section(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::SettingsSection::Extensions,
    )
    .expect("switch to settings extensions section");
    app.refresh_runtime(WindowId::PRIMARY, document.context_mut())
        .expect("refresh runtime");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.active_tab().get_untracked(),
            crate::store::WorkbenchTab::Settings
        );
        assert_eq!(
            session.store.active_settings_section().get_untracked(),
            crate::store::SettingsSection::Extensions
        );
        assert_eq!(
            session.store.runtime_active_mode().get_untracked(),
            "creator"
        );
        assert!(
            session
                .store
                .runtime_tools()
                .get_untracked()
                .iter()
                .any(|tool| tool.name == "creator.inspect_runtime")
        );
        assert!(
            session
                .store
                .runtime_context_providers()
                .get_untracked()
                .iter()
                .any(|provider| provider.id == "lilia.context.plugins")
        );
        assert_eq!(session.store.user_plugins().len(), 0);

        session
            .store
            .draft_plugin_id()
            .set(String::from("demo-helper"));
        session
            .store
            .draft_plugin_name()
            .set(String::from("Demo Helper"));
        session
            .store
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
        assert_eq!(session.store.draft_plugin_id().get_untracked(), "");
        assert_eq!(session.store.draft_plugin_name().get_untracked(), "");
        assert_eq!(session.store.draft_plugin_description().get_untracked(), "");
        let plugins = session.store.user_plugins().get_untracked();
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
            .status_text()
            .get_untracked()
            .contains("扩展 `demo-helper` 校验通过")
    );

    app.reload_plugin(WindowId::PRIMARY, document.context_mut(), "demo-helper")
        .expect("first reload");
    document.flush(viewport, &mut shaper).expect("layout flush");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let scopes = session.store.runtime_scopes().get_untracked();
        assert!(scopes.iter().any(|scope| {
            scope.plugin_id == "demo-helper" && scope.generation == 1 && scope.state == "Active"
        }));
    }

    app.reload_plugin(WindowId::PRIMARY, document.context_mut(), "demo-helper")
        .expect("second reload");
    document.flush(viewport, &mut shaper).expect("layout flush");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let scopes = session.store.runtime_scopes().get_untracked();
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
                .status_text()
                .get_untracked()
                .contains("已热重载扩展 `demo-helper`")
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
        let plugins = session.store.user_plugins().get_untracked();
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
            .status_text()
            .get_untracked()
            .contains("校验失败")
    );

    assert!(
        app.reload_plugin(WindowId::PRIMARY, document.context_mut(), "bad-web-plugin")
            .is_err()
    );
    assert!(
        !app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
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
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1060).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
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
            session.store.active_tab().get_untracked(),
            crate::store::WorkbenchTab::Browser
        );
        assert_eq!(
            session.store.browser_available().get_untracked(),
            app.harness().browser_available()
        );
        assert!(session.store.browser_tabs().is_empty());
        assert!(session.store.browser_host_requests().is_empty());
    }

    // Verify BrowserSessionManager fails loudly when unavailable and URL redaction + WebSurfaceRequest helper work.
    let sample_scope = BrowserScope {
        project_id: ProjectId::new("proj-1").expect("proj id"),
        task_id: TaskId::new("task-1").expect("task id"),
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
    let png_bytes =
        crate::composer::encode_rgba_png(2, 2, &[255u8; 16]).expect("encode sample png");
    let snap_path = home.path().join("browser-sample.png");
    std::fs::write(&snap_path, &png_bytes).expect("write sample png");
    let (data_uri, paint_key) =
        crate::app::load_snapshot_data_uri(&snap_path.to_string_lossy())
            .expect("decode valid png snapshot");
    assert!(data_uri.starts_with("data:image/png;base64,"));
    assert_ne!(paint_key, 0);
    assert!(
        crate::app::load_snapshot_data_uri(&home.path().join("missing.png").to_string_lossy())
            .is_none()
    );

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
        assert!(!session.store.remote_host_enabled().get_untracked());
        assert_eq!(
            session.store.remote_state_label().get_untracked(),
            "disabled"
        );
        assert!(
            session
                .store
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
        assert!(session.store.remote_host_enabled().get_untracked());
        assert_eq!(session.store.remote_state_label().get_untracked(), "ready");
    }

    // Start pairing and assert lilia-remote://pair?v=1&... URI.
    app.remote_start_pairing(WindowId::PRIMARY, document.context_mut())
        .expect("start remote pairing");
    document.flush(viewport, &mut shaper).expect("layout flush");
    let pairing_uri = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.remote_state_label().get_untracked(),
            "pairing"
        );
        let uri = session.store.remote_pairing_uri().get_untracked();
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
                .remote_pairing_uri()
                .get_untracked()
                .is_empty()
        );
        let devices = session.store.remote_devices().get_untracked();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].device_id, "android-pixel-9");
        assert_eq!(devices[0].device_name, "Pixel 9 Pro");
    }

    // Reopen $LILIA_HOME cleanly and verify persistence, then revoke via desktop UI.
    drop(app);
    let reopened_runtime =
        LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("reopen");
    let mut reopened_app = LiliaDesktopApp::from_harness(reopened_runtime).expect("recreate");
    let doc2_id = DocumentId::new(1061).expect("doc2 id");
    let mut document2 = RuntimeDocument::new(doc2_id);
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
        assert!(session.store.remote_host_enabled().get_untracked());
        assert_eq!(session.store.remote_state_label().get_untracked(), "ready");
        assert!(
            session
                .store
                .remote_pairing_uri()
                .get_untracked()
                .is_empty()
        );
        assert_eq!(session.store.remote_devices().len(), 1);
        assert_eq!(
            session.store.remote_devices().get_untracked()[0].device_id,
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
    assert_eq!(target_ids::task_target_id("t1"), "lilia.task.t1");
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
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    assert_eq!(app.appearance(), ThemeAppearance::Light);

    let doc_id = DocumentId::new(1100).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(session.store.theme_name().get_untracked(), "light");
        assert!(!session.store.inspector_visible().get_untracked());
        assert_eq!(session.store.inspector_width_px().get_untracked(), 460);
    }

    app.toggle_inspector(WindowId::PRIMARY, document.context_mut())
        .expect("show inspector");
    document.flush(viewport, &mut shaper).expect("layout flush");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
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
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1101).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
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
    assert!(target_ids.contains(&crate::target_ids::TAB_FILES));
    assert!(target_ids.contains(&crate::target_ids::TAB_SETTINGS));
    assert!(target_ids.contains(&crate::target_ids::PROJECT_OPEN));
    assert!(target_ids.contains(&crate::target_ids::THEME_LIGHT));
    assert!(target_ids.contains(&crate::target_ids::COMPOSER_INPUT));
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

    let new_task_res = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::NEW_TASK,
        }),
    );
    assert_eq!(new_task_res["ok"], true);
    assert_eq!(new_task_res["observation"]["projectCount"], 1);
    assert_eq!(new_task_res["observation"]["taskCount"], 1);

    let toggle_res = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::INSPECTOR_TOGGLE,
        }),
    );
    assert_eq!(toggle_res["ok"], true);
    assert_eq!(toggle_res["observation"]["inspectorVisible"], true);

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

    let toggle_close_res = crate::agent_debug::handle_sync_request(
        &mut app,
        WindowId::PRIMARY,
        document.context_mut(),
        &serde_json::json!({
            "command": "ui-click",
            "targetId": crate::target_ids::INSPECTOR_TOGGLE,
        }),
    );
    assert_eq!(toggle_close_res["ok"], true);
    assert_eq!(toggle_close_res["observation"]["inspectorVisible"], false);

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
            request: serde_json::json!({
                "command": "resize-panel-frame",
                "extent": "368",
            }),
            responder: tx,
        },
    );
    app.complete_pending_frame_probes(WindowId::PRIMARY);
    let resize_reply = rx.recv().expect("frame reply");
    assert_eq!(resize_reply["ok"], true);
    assert!(
        resize_reply["durationMs"]
            .as_f64()
            .is_some_and(|ms| ms >= 0.0)
    );
    assert_eq!(resize_reply["observation"]["inspectorWidthPx"], 368);
}

#[test]
fn performance_fixture_v2_seeds_and_loads_persisted_events() {
    use lilia_contracts::{
        AgentSessionBinding, AgentSessionRef, BindingId, ProductRevision, ProductTask, Project,
        ProjectId,
    };
    use lilia_storage::ProductRepository as _;

    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");

    let project_id = ProjectId::new("v2-perf-project").expect("proj id");
    runtime
        .product_store()
        .create_project(Project::new(project_id.clone(), "Perf").expect("project"))
        .expect("create project");
    let task_id = TaskId::new("v2-perf-task").expect("task id");
    runtime
        .product_store()
        .create_task(
            ProductTask::new(task_id.clone(), Some(project_id), "Perf Task").expect("task"),
        )
        .expect("create task");
    let profile_id = runtime.active_profile().profile_id.clone();
    runtime
        .product_store()
        .record_binding(AgentSessionBinding {
            binding_id: BindingId::new("v2-perf-binding").expect("binding id"),
            task_id: task_id.clone(),
            conversation_id: None,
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

    let reopened =
        LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("reopen");
    let trajectory = reopened.task_trajectory(&task_id).expect("trajectory");
    assert_eq!(trajectory.total_events, event_count);

    let mut app = LiliaDesktopApp::from_harness(reopened).expect("app");
    let doc_id = DocumentId::new(1102).expect("doc id");
    let mut document = RuntimeDocument::new(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    let session = app.window_session(WindowId::PRIMARY).expect("session");
    assert_eq!(
        session.store.timeline_event_count().get_untracked(),
        event_count
    );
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
    assert_eq!(collapsed.len(), 5);
    assert_eq!(collapsed[0].role(), TimelineRole::User);
    assert!(collapsed[0].key_node);

    assert_eq!(collapsed[1].role(), TimelineRole::Group);
    assert_eq!(collapsed[1].title, "已完成 3 个步骤");
    assert!(!collapsed[1].key_node);
    assert!(collapsed[1].can_expand);
    assert!(!collapsed[1].expanded);
    assert!(collapsed[1].markdown.contains("思考"));
    assert!(collapsed[1].markdown.contains("读取"));
    assert!(collapsed[1].markdown.contains("搜索"));

    assert_eq!(collapsed[2].role(), TimelineRole::Reply);
    assert_eq!(collapsed[2].markdown, "已完成检查。");
    assert!(collapsed[2].key_node);

    assert_eq!(collapsed[3].role(), TimelineRole::Step(StepKind::Error));
    assert_eq!(collapsed[3].tone(), TimelineTone::Failed);
    assert!(!collapsed[3].key_node);

    assert_eq!(collapsed[4].role(), TimelineRole::Reply);
    assert_eq!(
        collapsed[4].markdown,
        "补充一条仅在 messages 中的后续回复。"
    );

    let mut expanded_ids = HashSet::new();
    expanded_ids.insert(collapsed[1].id.clone());
    let expanded = timeline_entries_from_harness(&messages, Some(&view), &expanded_ids);
    assert!(expanded[1].expanded);

    // Fallback when trajectory is absent or empty.
    let fallback = timeline_entries_from_harness(&messages[..2], None, &HashSet::new());
    assert_eq!(fallback.len(), 2);
    assert_eq!(fallback[0].role(), TimelineRole::User);
    assert_eq!(fallback[1].role(), TimelineRole::Reply);
}

#[test]
fn desktop_app_handles_timeline_expand_quote_and_copy_messages() {
    use lilia_contracts::{
        AgentSessionBinding, AgentSessionRef, BindingId, ProductRevision, ProductTask, Project,
        ProjectId,
    };
    use lilia_storage::ProductRepository as _;

    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");

    let project_id = ProjectId::new("proj-tl").expect("proj id");
    runtime
        .product_store()
        .create_project(Project::new(project_id.clone(), "Timeline Proj").expect("project"))
        .expect("create project");
    let task_id = TaskId::new("task-tl").expect("task id");
    runtime
        .product_store()
        .create_task(
            ProductTask::new(task_id.clone(), Some(project_id), "Timeline Task").expect("task"),
        )
        .expect("create task");
    let profile_id = runtime.active_profile().profile_id.clone();
    runtime
        .product_store()
        .record_binding(AgentSessionBinding {
            binding_id: BindingId::new("bind-tl").expect("binding id"),
            task_id: task_id.clone(),
            conversation_id: None,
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
    let mut document = RuntimeDocument::new(doc_id);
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
            .timeline_entries()
            .get_untracked();
        assert!(entries[1].expanded);
    }

    app.timeline_quote(WindowId::PRIMARY, document.context_mut(), &reply_id)
        .expect("quote");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.draft_prompt().get_untracked(),
            "> 已查看 Cargo.toml，配置正常。\n\n"
        );
    }

    app.timeline_copy(WindowId::PRIMARY, document.context_mut(), &reply_id)
        .expect("copy");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.status_text().get_untracked(),
            "已复制到剪贴板"
        );
    }
}

#[test]
fn activity_panel_drill_down_back_and_width_behavior() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1140).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(!session.store.inspector_visible().get_untracked());
        assert_eq!(session.store.inspector_width_px().get_untracked(), 460);
        assert!(session.store.activity_focus_id().get_untracked().is_empty());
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
        assert!(session.store.inspector_visible().get_untracked());
        assert_eq!(
            session.store.active_tab().get_untracked(),
            crate::store::WorkbenchTab::Diff
        );
        assert_eq!(
            session.store.activity_focus_id().get_untracked(),
            "src/main.rs"
        );
        assert_eq!(
            session.store.inspector_width_px().get_untracked(),
            crate::view::default_detail_width_for_viewport(1440.0)
        );
        assert_eq!(session.store.inspector_width_px().get_untracked(), 634);
    }

    app.close_right_panel(WindowId::PRIMARY, document.context_mut())
        .expect("close right panel");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(!session.store.inspector_visible().get_untracked());
        assert_eq!(
            session.store.active_tab().get_untracked(),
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
        assert!(session.store.inspector_user_resized().get_untracked());
        assert_eq!(session.store.inspector_width_px().get_untracked(), 460);
    }
}

#[test]
fn right_workbench_supports_single_panel_toggle_switch_and_close() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Code).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1140).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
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
        assert!(session.store.inspector_visible().get_untracked());
        assert_eq!(
            session.store.active_right_panel().get_untracked(),
            crate::store::WorkbenchTab::Diff
        );
        assert_eq!(session.store.inspector_width_px().get_untracked(), 634);
    }

    app.toggle_right_panel(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Terminal,
    )
    .expect("switch right panel to terminal");
    document
        .flush(viewport, &mut shaper)
        .expect("flush switched panel");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.inspector_visible().get_untracked());
        assert_eq!(
            session.store.active_right_panel().get_untracked(),
            crate::store::WorkbenchTab::Terminal
        );
        assert_eq!(
            session.store.active_tab().get_untracked(),
            crate::store::WorkbenchTab::Terminal
        );
    }

    app.toggle_right_panel(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Terminal,
    )
    .expect("toggle terminal closed");
    document
        .flush(viewport, &mut shaper)
        .expect("flush closed panel");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(!session.store.inspector_visible().get_untracked());
        assert_eq!(
            session.store.active_tab().get_untracked(),
            crate::store::WorkbenchTab::Conversation
        );
    }
}

#[cfg(debug_assertions)]
#[test]
fn blocking_interaction_disables_composer_send_until_resolved() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1143).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session.store.draft_prompt().set(String::from("执行任务"));
        session
            .store
            .approvals()
            .set(vec![crate::store::ApprovalRow {
                session_id: String::from("s1"),
                turn_id: String::from("t1"),
                action_id: String::from("act-1"),
                tool: String::from("terminal.exec"),
                summary: String::from("cargo test"),
                version: 1,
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
        session.store.approvals().set(Vec::new());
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
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Code).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1141).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session.store.timeline_entries().set(vec![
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
        assert!(session.store.inspector_visible().get_untracked());
        assert_eq!(session.store.active_tab().get_untracked(), expected_tab);
    }
}

#[cfg(debug_assertions)]
#[test]
fn settings_extensions_renders_as_full_center_page_hiding_inspector() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1142).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");

    app.toggle_inspector(WindowId::PRIMARY, document.context_mut())
        .expect("open inspector first");
    app.select_settings_section(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::SettingsSection::Extensions,
    )
    .expect("select settings extensions section");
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
fn whole_app_project_tree_folder_open_and_task_creation() {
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

    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1160).expect("doc id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let workspace_str = workspace.path().to_string_lossy().into_owned();
    app.open_project_folder(WindowId::PRIMARY, document.context_mut(), &workspace_str)
        .expect("open project folder");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let project_id = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(session.store.projects().len(), 1);
        let pid = session.store.active_project_id().get_untracked();
        assert!(!pid.is_empty());
        assert!(session.store.git_is_repo().get_untracked());
        assert!(session.store.toast_visible().get_untracked());
        assert_eq!(session.store.toast_tone().get_untracked(), "success");
        let file_paths: Vec<String> = session
            .store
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
            .projects()
            .len(),
        1
    );

    app.new_task_in_project(WindowId::PRIMARY, document.context_mut(), &project_id)
        .expect("create first task in project");
    let first_task_id = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .active_task_id()
        .get_untracked();
    assert!(!first_task_id.is_empty());

    app.new_task_in_project(WindowId::PRIMARY, document.context_mut(), &project_id)
        .expect("create second task in project");
    document.flush(viewport, &mut shaper).expect("layout flush");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let tasks = session.store.tasks().get_untracked();
        assert_eq!(tasks.len(), 2);
        assert!(tasks.iter().all(|t| t.project_id == project_id));
        let active_task = session.store.active_task_id().get_untracked();
        assert_ne!(active_task, first_task_id);
    }

    app.toggle_project_collapse(WindowId::PRIMARY, document.context_mut(), &project_id)
        .expect("collapse project");
    document.flush(viewport, &mut shaper).expect("layout flush");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .collapsed_project_ids()
            .get_untracked(),
        vec![project_id.clone()]
    );

    app.toggle_project_collapse(WindowId::PRIMARY, document.context_mut(), &project_id)
        .expect("expand project");
    document.flush(viewport, &mut shaper).expect("layout flush");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .collapsed_project_ids()
            .get_untracked()
            .is_empty()
    );

    // Verify sidebar search filters cleanly across matching and non-matching queries.
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session.store.sidebar_search().set(String::from("任务"));
    }
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .sidebar_search()
            .set(String::from("unmatched-filter-xyz"));
    }
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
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
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1161).expect("doc id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    for (section, expected_label) in [
        (SettingsSection::Appearance, "外观"),
        (SettingsSection::Providers, "模型服务"),
        (SettingsSection::Profiles, "自定义配置"),
        (SettingsSection::Mcp, "MCP 服务"),
        (SettingsSection::Skills, "技能管理"),
        (SettingsSection::Hooks, "生命周期 Hooks"),
        (SettingsSection::Extensions, "本地扩展"),
        (SettingsSection::WebSearch, "联网搜索"),
        (SettingsSection::Memories, "长期记忆"),
        (SettingsSection::Automations, "定时自动化"),
        (SettingsSection::DataImport, "旧数据导入"),
        (SettingsSection::Remote, "远程控制"),
        (SettingsSection::Telemetry, "运行概览"),
    ] {
        app.select_settings_section(WindowId::PRIMARY, document.context_mut(), section)
            .expect("select settings section");
        document.flush(viewport, &mut shaper).expect("layout flush");
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.active_tab().get_untracked(),
            WorkbenchTab::Settings
        );
        assert_eq!(
            session.store.active_settings_section().get_untracked(),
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
            "https://api.anthropic.com/v1",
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
        assert_eq!(session.store.draft_provider_id().get_untracked(), id);
        assert_eq!(
            session.store.draft_protocol_family().get_untracked(),
            protocol
        );
        assert_eq!(session.store.draft_endpoint().get_untracked(), endpoint);
        assert_eq!(session.store.draft_model().get_untracked(), model);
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

    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Code).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1162).expect("doc id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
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
            session.store.active_tab().get_untracked(),
            WorkbenchTab::Files
        );
        assert!(session.store.inspector_visible().get_untracked());
        assert_eq!(session.store.inspector_width_px().get_untracked(), 634);
        assert_eq!(
            session.store.selected_file_path().get_untracked(),
            "src/lib.rs"
        );
        assert!(
            session
                .store
                .selected_file_content()
                .get_untracked()
                .contains("pub fn answer() -> u32")
        );
        assert!(!session.store.selected_file_truncated().get_untracked());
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
            .diff_split_layout()
            .get_untracked()
    );
}

#[test]
fn whole_app_toast_notification_and_dismiss() {
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1163).expect("doc id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1440.0, 900.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    assert!(
        !app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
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
        assert!(session.store.toast_visible().get_untracked());
        assert_eq!(session.store.toast_tone().get_untracked(), "success");
        assert!(
            session
                .store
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
        assert!(session.store.toast_visible().get_untracked());
        assert_eq!(session.store.toast_tone().get_untracked(), "success");
        assert!(
            session
                .store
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
            .toast_visible()
            .get_untracked()
    );
}

#[test]
fn desktop_ollama_preset_secret_save_clears_draft_and_manages_projects_and_window_state() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1210).expect("valid doc id");
    let mut document = RuntimeDocument::new(doc_id);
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
            session.store.draft_provider_id().get_untracked(),
            "ollama-local"
        );
        assert_eq!(
            session.store.draft_endpoint().get_untracked(),
            "http://127.0.0.1:11434/v1"
        );
        assert_eq!(
            session.store.draft_model().get_untracked(),
            "qwen2.5-coder:7b"
        );
    }
    app.save_provider_profile(WindowId::PRIMARY, document.context_mut())
        .expect("save ollama");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.provider_ready().get_untracked());
        assert_eq!(session.store.providers().len(), 1);
        assert!(session.store.providers().get_untracked()[0].is_local_keyless);
    }

    // 2. Saving a keyed provider stores secret in Keychain, never leaks to providers.json,
    //    and immediately clears `draft_api_key`.
    let unique_id = format!("test-cloud-{}", std::process::id());
    let secret_sample = "sk-never-write-this-to-disk-998877";
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session.store.draft_provider_id().set(unique_id.clone());
        session
            .store
            .draft_protocol_family()
            .set(String::from("openai.chat-completions"));
        session
            .store
            .draft_endpoint()
            .set(String::from("https://api.openai.com/v1"));
        session.store.draft_model().set(String::from("gpt-4o-mini"));
        session
            .store
            .draft_api_key()
            .set(String::from(secret_sample));
        session.store.draft_provider_is_default().set(true);
    }
    app.save_provider_profile(WindowId::PRIMARY, document.context_mut())
        .expect("save keyed provider");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            session.store.draft_api_key().get_untracked().is_empty(),
            "draft_api_key must be cleared immediately after saving"
        );
        assert_eq!(session.store.providers().len(), 2);
    }
    let providers_json =
        std::fs::read_to_string(home.path().join("providers.json")).expect("providers.json");
    assert!(!providers_json.contains(secret_sample));

    app.delete_provider_profile(WindowId::PRIMARY, document.context_mut(), &unique_id)
        .expect("delete keyed provider");

    // 3. Project & Task rename and delete
    app.dispatch_window_action(
        WindowId::PRIMARY,
        document.context_mut(),
        &ActionId::new(ACTION_NEW_TASK),
    )
    .expect("new task");
    let (project_id, task_id) = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        (
            session.store.active_project_id().get_untracked(),
            session.store.active_task_id().get_untracked(),
        )
    };
    app.start_rename_project(WindowId::PRIMARY, document.context_mut(), &project_id)
        .expect("start rename project");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .rename_draft()
            .set(String::from("Renamed Desktop Project"));
    }
    app.commit_rename(WindowId::PRIMARY, document.context_mut())
        .expect("commit project rename");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.projects().get_untracked()[0].name,
            "Renamed Desktop Project"
        );
    }

    app.start_rename_task(WindowId::PRIMARY, document.context_mut(), &task_id)
        .expect("start rename task");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .rename_draft()
            .set(String::from("Renamed Desktop Task"));
    }
    app.commit_rename(WindowId::PRIMARY, document.context_mut())
        .expect("commit task rename");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.tasks().get_untracked()[0].title,
            "Renamed Desktop Task"
        );
    }

    app.delete_task(WindowId::PRIMARY, document.context_mut(), &task_id)
        .expect("delete task");
    app.delete_project(WindowId::PRIMARY, document.context_mut(), &project_id)
        .expect("delete project");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(session.store.tasks().len(), 0);
        assert_eq!(session.store.projects().len(), 0);
    }

    // 4. Window size state round-trip
    crate::app::write_window_size_to_home(home.path(), 1536.0, 912.0).expect("write window state");
    let restored = crate::app::read_window_size_from_home(home.path());
    assert_eq!(restored, (1536.0, 912.0));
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
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    let mut initial = populated_sample_store();
    initial.active_tab = crate::store::WorkbenchTab::Diff;
    initial.inspector_visible = true;
    initial.inspector_width_px = 640;
    initial.active_right_panel = crate::store::WorkbenchTab::Diff;
    initial.git_is_repo = true;
    initial.git_branch = String::from("main");
    initial.git_entries.push(crate::store::GitStatusEntryRow {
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
    initial.diff_files.push(crate::store::DiffFileRow {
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
    let scroll_labels: Vec<String> = find_entities::<ScrollView>(document.context(), mounted.roots())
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
                severity: String::from("错误"),
                message: String::from("未使用的变量"),
            },
            crate::store::LspDiagnosticRow {
                path: String::from("src/other.rs"),
                line: 1,
                character: 1,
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
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    let mut initial = populated_sample_store();
    initial.active_tab = crate::store::WorkbenchTab::Files;
    initial.inspector_visible = true;
    initial.inspector_width_px = 640;
    initial.active_right_panel = crate::store::WorkbenchTab::Files;
    initial.workspace_files = vec![crate::store::WorkspaceFileEntryRow {
        path: String::from("src/main.rs"),
        name: String::from("main.rs"),
        parent_path: String::new(),
        is_dir: false,
        depth: 0,
    }];
    initial.selected_file_path = String::from("src/main.rs");
    initial.selected_file_language = String::from("rust");
    initial.selected_file_readonly = true;
    initial.selected_file_truncated = true;
    initial.selected_file_content = normalized.clone();
    initial.lsp_diagnostics = vec![crate::store::LspDiagnosticRow {
        path: String::from("src/main.rs"),
        line: 2,
        character: 9,
        severity: String::from("错误"),
        message: String::from("未使用的变量"),
    }];

    let (mounted, store) =
        mount_workbench_view(document.context_mut(), doc_id, initial).expect("mount");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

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
    store.lsp_diagnostics().push(crate::store::LspDiagnosticRow {
        path: String::from("src/main.rs"),
        line: 1,
        character: 4,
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
    use nana_ui::ButtonKind;
    use nana_ui::runtime::{Button, TextInput};

    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(1083).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");

    let store = app.window_session(WindowId::PRIMARY).expect("session").store;
    store.pending_ask_users().set(vec![crate::store::AskUserCardRow {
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

    let staging_kind = find_entities::<Button>(document.context(), &roots)
        .into_iter()
        .find_map(|(_, e)| {
            document
                .context()
                .read(e, |b| (b.label == "Staging").then_some(b.kind))
                .ok()
                .flatten()
        })
        .expect("Staging button");
    assert_eq!(staging_kind, ButtonKind::Selected);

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
    let prod_kind = find_entities::<Button>(document.context(), &roots)
        .into_iter()
        .find_map(|(_, e)| {
            document
                .context()
                .read(e, |b| (b.label == "Production").then_some(b.kind))
                .ok()
                .flatten()
        })
        .expect("Production button");
    assert_eq!(prod_kind, ButtonKind::Selected);
}

#[test]
fn stage1_streaming_autocomplete_timeline_and_sidebar_preserve_stable_nodes() {
    use nana_ui::runtime::{Button, ListItem, NativeMarkdown, Popover, SidebarRow};

    let doc_id = DocumentId::new(1084).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    let mut initial = populated_sample_store();
    initial.projects = vec![crate::store::ProjectRow {
        id: String::from("proj-1"),
        name: String::from("Alpha Project"),
        workspace_path: String::from("G:\\Alpha"),
    }];
    initial.tasks = vec![crate::store::TaskRow {
        id: String::from("task-1"),
        project_id: String::from("proj-1"),
        title: String::from("Initial Task"),
        status: String::from("idle"),
    }];
    initial.active_project_id = String::from("proj-1");
    initial.active_task_id = String::from("task-1");
    initial.is_generating = true;
    initial.generating_task_id = String::from("task-1");
    initial.streaming_reply_text = String::from("Streaming chunk 1");
    initial.draft_prompt = String::from("/");
    initial.timeline_entries = vec![crate::timeline::TimelineEntryRow::step(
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
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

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
    store
        .streaming_reply_text()
        .set(String::from("Streaming chunk 1\n\nStreaming chunk 2"));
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

    // 2. Autocomplete Popover keeps zero-height point anchor and updates ListItem selection in place.
    let popover_id = find_entities::<Popover>(document.context(), mounted.roots())
        .into_iter()
        .find(|(_, e)| {
            document
                .context()
                .read(*e, |p| p.trigger.as_ref() == "命令与文件补全")
                .unwrap_or(false)
        })
        .expect("autocomplete Popover")
        .0;
    let popover_box = document
        .context()
        .world()
        .layout_box(popover_id)
        .expect("Popover box");
    assert!(
        popover_box.height <= 0.01,
        "autocomplete anchor height should be 0.0, got {}",
        popover_box.height
    );
    let items_before: Vec<_> = find_entities::<ListItem>(document.context(), &[popover_id])
        .into_iter()
        .collect();
    assert!(items_before.len() >= 2);
    assert!(
        document
            .context()
            .read(items_before[0].1, |li| li.selected)
            .expect("item 0")
    );
    assert!(
        !document
            .context()
            .read(items_before[1].1, |li| li.selected)
            .expect("item 1")
    );

    store.composer_popup_selected().set(1);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    let items_after = find_entities::<ListItem>(document.context(), &[popover_id]);
    assert_eq!(
        items_after.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        items_before.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        "autocomplete ListItems must not rebuild when selection index changes"
    );
    assert!(
        !document
            .context()
            .read(items_after[0].1, |li| li.selected)
            .expect("item 0 after")
    );
    assert!(
        document
            .context()
            .read(items_after[1].1, |li| li.selected)
            .expect("item 1 after")
    );

    // 3. Timeline row expand updates in place without rebuilding row controls.
    let step_btn_before = find_entities::<Button>(document.context(), mounted.roots())
        .into_iter()
        .find(|(_, e)| {
            document
                .context()
                .read(*e, |b| b.label == "运行")
                .unwrap_or(false)
        })
        .expect("timeline step button")
        .0;
    let mut next_timeline = store.timeline_entries().get_untracked();
    next_timeline[0].expanded = true;
    store.timeline_entries().set(next_timeline);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");
    let step_btn_after = find_entities::<Button>(document.context(), mounted.roots())
        .into_iter()
        .find(|(id, _)| *id == step_btn_before);
    assert!(
        step_btn_after.is_some(),
        "timeline row button must keep StableNodeId when expanded toggles"
    );

    // 4. Sidebar project and task rename update SidebarRow labels in place without subtree rebuild.
    let proj_row_before = find_entities::<SidebarRow>(document.context(), mounted.roots())
        .into_iter()
        .find(|(_, e)| {
            document
                .context()
                .read(*e, |r| r.label.as_ref() == "Alpha Project")
                .unwrap_or(false)
        })
        .expect("Alpha Project SidebarRow");
    let task_row_before = find_entities::<SidebarRow>(document.context(), mounted.roots())
        .into_iter()
        .find(|(_, e)| {
            document
                .context()
                .read(*e, |r| r.label.as_ref() == "Initial Task")
                .unwrap_or(false)
        })
        .expect("Initial Task SidebarRow");

    store.projects().set(vec![crate::store::ProjectRow {
        id: String::from("proj-1"),
        name: String::from("Beta Project"),
        workspace_path: String::from("G:\\Alpha"),
    }]);
    store.tasks().set(vec![crate::store::TaskRow {
        id: String::from("task-1"),
        project_id: String::from("proj-1"),
        title: String::from("Renamed Task"),
        status: String::from("idle"),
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
            .read(task_row_before.1, |r| r.label.to_string())
            .expect("renamed task SidebarRow"),
        "Renamed Task"
    );
}

#[test]
fn stage1_terminal_switches_ansi_palette_with_theme_automatically() {
    use nana_ui::runtime::TerminalView;
    use nana_ui::theme::builtin_theme_arc;

    let doc_id = DocumentId::new(1085).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    document
        .context_mut()
        .set_theme_tokens(builtin_theme_arc(ThemeAppearance::Dark))
        .expect("install dark theme");
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    let mut initial = populated_sample_store();
    initial.active_tab = crate::store::WorkbenchTab::Terminal;
    initial.inspector_visible = true;
    initial.inspector_width_px = 640;
    initial.active_right_panel = crate::store::WorkbenchTab::Terminal;
    initial.terminal_subtab = String::from("interactive");
    initial.pty_tabs = vec![crate::store::PtyTabRow {
        session_id: String::from("pty-theme"),
        title: String::from("pwsh"),
        cwd: String::from("G:\\LiliaCode"),
        shell: String::from("pwsh.exe"),
        alive: true,
    }];
    initial.active_pty_id = String::from("pty-theme");
    initial.pty_output_text = String::from("\x1b[37mhello\x1b[0m");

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
        Some(crate::terminal_screen::ansi_basic_color(7, false, false))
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
        Some(crate::terminal_screen::ansi_basic_color(7, false, true))
    );
}

#[test]
fn stage2_flat_composer_textarea_has_no_border_and_uses_auto_grow() {
    use nana_ui::runtime::{TextArea, TextChanged, TextSelection};

    let doc_id = DocumentId::new(1086).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    let handles =
        crate::view::mount_workbench_view_with_handles(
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
            assert!(ta.style.border.is_none());
            assert!(ta.style.interaction.hovered.border.is_none());
            assert!(ta.style.interaction.focused.border.is_none());
            assert!(ta.style.interaction.disabled.border.is_none());
            assert_eq!(ta.style.layout.border_width, Some(0.0));
            assert!(ta.style.layout.theme.border_width.is_none());
            assert_eq!(ta.auto_grow, Some((2, 6)));
        })
        .expect("read composer TextArea");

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
fn stage2_sidebar_parent_project_shows_ancestor_active_when_task_selected() {
    use nana_ui::runtime::{SidebarRow, SidebarRowState};

    let doc_id = DocumentId::new(1087).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    let mut initial = populated_sample_store();
    initial.projects = vec![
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
    initial.tasks = vec![crate::store::TaskRow {
        id: String::from("task-1"),
        project_id: String::from("proj-1"),
        title: String::from("Active Task"),
        status: String::from("idle"),
    }];
    initial.active_project_id = String::from("proj-1");
    initial.active_task_id = String::from("task-1");

    let (mounted, store) =
        mount_workbench_view(document.context_mut(), doc_id, initial).expect("mount");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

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
        SidebarRowState::AncestorActive
    );
    assert_eq!(read_state(&document, "Beta Project"), SidebarRowState::Idle);
    assert_eq!(read_state(&document, "Active Task"), SidebarRowState::Active);

    store.active_task_id().set(String::new());
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");
    assert_eq!(read_state(&document, "Alpha Project"), SidebarRowState::Active);
}

#[test]
fn stage2_settings_controls_select_unit_textarea_switch_a11y_and_footers() {
    use nana_ui::runtime::{
        NumberInput, Select, SelectChanged, Switch, TextArea, TextChanged, TextSelection,
    };

    let doc_id = DocumentId::new(1088).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    let mut initial = populated_sample_store();
    initial.active_tab = crate::store::WorkbenchTab::Settings;
    initial.active_settings_section = crate::store::SettingsSection::WebSearch;
    initial.automations.push(crate::store::AutomationItemRow {
        id: String::from("auto-1"),
        name: String::from("Nightly Check"),
        prompt: String::from("Run cargo check"),
        interval_secs: 3600,
        enabled: true,
        last_run_label: String::new(),
    });
    initial.mcp_servers.push(crate::store::McpServerRow {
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
    });
    initial.hook_rules.push(crate::store::HookRuleRow {
        id: String::from("guard-push"),
        scope: String::from("project"),
        event: String::from("PreToolUse"),
        matcher: String::from("terminal.*"),
        command: String::from("python"),
        args_text: String::from("guard.py"),
        enabled: true,
    });

    let (mounted, store) =
        mount_workbench_view(document.context_mut(), doc_id, initial).expect("mount");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    // 1. WebSearch uses Select with 7 options and SelectChanged updates state
    let select_entity = find_entities::<Select>(document.context(), mounted.roots())
        .into_iter()
        .next()
        .expect("WebSearch Select")
        .1;
    document
        .context()
        .read(select_entity, |sel| {
            assert_eq!(sel.options.len(), 7);
            assert_eq!(sel.label.as_deref(), Some("搜索引擎"));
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
    document.context_mut().flush_reactive().expect("flush");
    assert_eq!(
        document
            .context()
            .read(select_entity, |sel| sel.value.as_deref().map(str::to_owned))
            .expect("read updated Select"),
        Some(String::from("tavily"))
    );

    // 2. Automations: NumberInput.unit("秒"), TextArea for prompt, accessible Switch name
    store
        .active_settings_section()
        .set(crate::store::SettingsSection::Automations);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    let number_entity = find_entities::<NumberInput>(document.context(), mounted.roots())
        .into_iter()
        .next()
        .expect("Automations interval NumberInput")
        .1;
    document
        .context()
        .read(number_entity, |num| {
            assert_eq!(num.unit.as_deref(), Some("秒"));
        })
        .expect("read NumberInput unit");

    let prompt_area = find_entities::<TextArea>(document.context(), mounted.roots())
        .into_iter()
        .next()
        .expect("Automations prompt TextArea")
        .1;
    document
        .context()
        .read(prompt_area, |ta| {
            assert_eq!(ta.auto_grow, Some((2, 5)));
        })
        .expect("read TextArea auto_grow");
    document
        .context_mut()
        .update_component(prompt_area, |_, cx| {
            cx.emit(TextChanged {
                value: "Line 1\nLine 2".into(),
                selection: TextSelection::caret(0),
            })
        })
        .expect("emit TextChanged");
    assert_eq!(
        store.draft_automation_prompt().get_untracked(),
        "Line 1\nLine 2"
    );

    let auto_switch_names: Vec<Option<String>> =
        find_entities::<Switch>(document.context(), mounted.roots())
            .into_iter()
            .filter_map(|(_, e)| {
                document
                    .context()
                    .read(e, |sw| sw.accessible_name.as_deref().map(str::to_owned))
                    .ok()
            })
            .collect();
    assert!(
        auto_switch_names
            .iter()
            .flatten()
            .any(|name| name.contains("Nightly Check")),
        "automation Switch must carry semantic accessible_name, got {auto_switch_names:?}"
    );

    // Every TextInput / TextArea / NumberInput SettingsRow is stacked so control never squeezes label/hint
    for (row_id, row_entity) in
        find_entities::<nana_ui::runtime::SettingsRow>(document.context(), mounted.roots())
    {
        let (label, stacked, control) = document
            .context()
            .read(row_entity, |r| (r.label.to_string(), r.stacked, r.control))
            .expect("read SettingsRow");
        assert!(
            stacked,
            "Automations SettingsRow `{label}` must be stacked"
        );
        if let Some(ctrl_id) = control {
            let row_box = document.context().world().layout_box(row_id).expect("row box");
            let ctrl_box = document
                .context()
                .world()
                .layout_box(ctrl_id)
                .expect("ctrl box");
            assert!(
                ctrl_box.y > row_box.y,
                "stacked SettingsRow `{label}` control should sit below label ({} > {})",
                ctrl_box.y,
                row_box.y
            );
        }
    }

    // 3. MCP & Hooks switches carry semantic accessible_name
    for (section, expected_sub) in [
        (crate::store::SettingsSection::Mcp, "filesystem"),
        (crate::store::SettingsSection::Hooks, "guard-push"),
    ] {
        store.active_settings_section().set(section);
        document.context_mut().flush_reactive().expect("flush");
        document.flush(viewport, &mut shaper).expect("layout");
        let names: Vec<String> = find_entities::<Switch>(document.context(), mounted.roots())
            .into_iter()
            .filter_map(|(_, e)| {
                document
                    .context()
                    .read(e, |sw| sw.accessible_name.as_deref().map(str::to_owned))
                    .ok()
                    .flatten()
            })
            .collect();
        assert!(
            names.iter().any(|n| n.contains(expected_sub)),
            "{section:?} Switch must carry accessible_name with `{expected_sub}`, got {names:?}"
        );
    }

    // 4. Profiles & Skills use TextArea for multiline instructions/body
    for section in [
        crate::store::SettingsSection::Profiles,
        crate::store::SettingsSection::Skills,
    ] {
        store.active_settings_section().set(section);
        document.context_mut().flush_reactive().expect("flush");
        document.flush(viewport, &mut shaper).expect("layout");
        let areas = find_entities::<TextArea>(document.context(), mounted.roots());
        assert!(
            !areas.is_empty(),
            "{section:?} multiline field must use TextArea"
        );
    }
}

#[test]
fn stage2_interaction_cards_dedup_header_and_confirm_dialog_targets_bind_buttons() {
    use nana_ui::runtime::{Button, InteractionRequestCard, Text};

    let doc_id = DocumentId::new(1089).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    let mut initial = populated_sample_store();
    initial.pending_plan_reviews.push(crate::store::PlanReviewCardRow {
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
    initial.pending_ask_users.push(crate::store::AskUserCardRow {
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
    initial.confirm_open = true;
    initial.confirm_title = String::from("确认删除");
    initial.confirm_message = String::from("此操作不可撤销");
    initial.confirm_action_label = String::from("确认删除");
    initial.confirm_danger = true;

    let handles = crate::view::mount_workbench_view_with_handles(
        document.context_mut(),
        doc_id,
        initial,
    )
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
    let cards = find_entities::<InteractionRequestCard>(document.context(), handles.mounted.roots());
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
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1901).expect("doc id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.dispatch_window_action(
        WindowId::PRIMARY,
        document.context_mut(),
        &ActionId::new(ACTION_NEW_TASK),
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
            p.items
                .iter()
                .any(|item| item.action.as_str() == ACTION_NEW_TASK && item.shortcut.is_some())
        })
        .expect("read palette items");
    assert!(initial_has_shortcut, "keymap shortcut must project to palette item");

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
    app.select_command_palette_action(WindowId::PRIMARY, document.context_mut(), None, &chosen_action)
        .expect("execute palette action");
    document.flush(viewport, &mut shaper).expect("layout");

    assert!(
        !app.is_command_palette_active(WindowId::PRIMARY, document.context())
            .expect("palette closed after execution")
    );
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .active_mode()
            .get_untracked(),
        "code"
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
        assert!(session.store.confirm_open().get_untracked());
        assert!(!session.store.command_palette_open().get_untracked());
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
        assert!(session.store.confirm_open().get_untracked());
        assert!(!session.store.command_palette_open().get_untracked());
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
    use nana_ui::runtime::{EmptyState, SegmentedOption, TextInput};

    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let project = runtime
        .create_project("Unbound", None)
        .expect("create unbound project");
    let project_row = crate::store::ProjectRow::from_project(&project);
    assert_eq!(project_row.workspace_path, "未绑定工作区");

    let scope = BrowserScope {
        project_id: ProjectId::new("proj-unbound").expect("pid"),
        task_id: TaskId::new("task-1").expect("tid"),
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
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    let mut initial = populated_sample_store();
    initial.active_tab = crate::store::WorkbenchTab::Browser;
    initial.inspector_visible = true;
    initial.active_right_panel = crate::store::WorkbenchTab::Browser;
    initial.browser_available = true;
    initial.active_browser_tab_key = String::from("proj-demo:task-demo:tab-1");
    initial.browser_tabs = vec![crate::store::BrowserTabRow {
        key: String::from("proj-demo:task-demo:tab-1"),
        project_id: String::from("proj-demo"),
        task_id: String::from("task-demo"),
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
    initial.browser_host_requests = vec![download_row];

    let (mounted, store) =
        mount_workbench_view(document.context_mut(), doc_id, initial).expect("mount");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    let empty_titles: Vec<String> =
        find_entities::<EmptyState>(document.context(), mounted.roots())
            .into_iter()
            .filter_map(|(_, e)| document.context().read(e, |s| s.title.to_string()).ok())
            .collect();
    assert!(
        !empty_titles.iter().any(|t| t == "暂无待处理网页请求"),
        "non-empty host requests must not mount dead EmptyState: {empty_titles:?}"
    );
    let input_labels: Vec<String> =
        find_entities::<TextInput>(document.context(), mounted.roots())
            .into_iter()
            .filter_map(|(_, e)| {
                document
                    .context()
                    .read(e, |ti| ti.label.as_deref().unwrap_or_default().to_owned())
                    .ok()
            })
            .collect();
    assert!(input_labels.iter().any(|l| l == "点击目标"));
    assert!(input_labels.iter().any(|l| l == "输入目标"));
    assert!(!input_labels.iter().any(|l| l.contains("选择器")));

    // Settings -> Hooks displays readable Chinese event labels while preserving stored enum key
    store
        .active_tab()
        .set(crate::store::WorkbenchTab::Settings);
    store
        .active_settings_section()
        .set(crate::store::SettingsSection::Hooks);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");
    let hook_option_labels: Vec<String> =
        find_entities::<SegmentedOption>(document.context(), mounted.roots())
            .into_iter()
            .filter_map(|(_, e)| document.context().read(e, |opt| opt.label.to_string()).ok())
            .collect();
    assert!(hook_option_labels.iter().any(|l| l == "工具执行前"));
    assert!(hook_option_labels.iter().any(|l| l == "会话开始"));
    assert_eq!(store.draft_hook_event().get_untracked(), "PreToolUse");
}
