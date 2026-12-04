use lilia_harness::{AgentMessage, LiliaHarnessRuntime, LiliaMode};
use nana_ui::NanaTextShaper;
use nana_ui::runtime::DocumentId;
use nana_ui::runtime::LayoutViewport;
use nana_ui::runtime::host::RuntimeDocument;
use nana_ui::runtime::view::{StoreList, StorePath};
use nana_ui_platform::WindowId;

use crate::app::LiliaDesktopApp;
use crate::store::WorkbenchStoreStoreFields;

#[test]
fn m7_ui_fixes_track_reply_turn_indices_and_debounce_window_state() {
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    use crate::timeline::{TimelineRole, timeline_entries_from_harness};

    // 1. Reply rows carry their corresponding user_turn_index
    let messages = vec![
        AgentMessage::user("First prompt"),
        AgentMessage::assistant("First answer"),
        AgentMessage::user("Second prompt"),
        AgentMessage::assistant("Second answer"),
    ];
    let entries = timeline_entries_from_harness(&messages, None, &HashSet::new());
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[0].role(), TimelineRole::User);
    assert_eq!(entries[0].user_turn_index, Some(0));
    assert_eq!(entries[1].role(), TimelineRole::Reply);
    assert_eq!(entries[1].user_turn_index, Some(0));
    assert!(entries[1].can_regenerate());
    assert_eq!(entries[2].role(), TimelineRole::User);
    assert_eq!(entries[2].user_turn_index, Some(1));
    assert_eq!(entries[3].role(), TimelineRole::Reply);
    assert_eq!(entries[3].user_turn_index, Some(1));
    assert!(entries[3].can_regenerate());

    // 2. Window resize writes are debounced instead of hitting disk on every pixel
    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1301).expect("valid doc id");
    let mut document = RuntimeDocument::new(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");

    let state_file = home.path().join("main-window-state.json");
    assert!(!state_file.exists());

    app.schedule_window_state_persist(1500.0, 920.0);
    assert!(
        !state_file.exists(),
        "debounced resize must not synchronously write JSON on each pixel"
    );
    assert!(app.window_state_flush_deadline().is_some());

    // Before deadline: still not written
    let now = Instant::now();
    app.process_timers(now, WindowId::PRIMARY, document.context_mut())
        .expect("timers before deadline");
    assert!(!state_file.exists());

    // After deadline: flushed once with latest dimensions
    app.schedule_window_state_persist(1600.0, 980.0);
    let after = Instant::now() + Duration::from_secs(1);
    app.process_timers(after, WindowId::PRIMARY, document.context_mut())
        .expect("timers after deadline");
    assert!(state_file.exists());
    assert_eq!(
        crate::app::read_window_size_from_home(home.path()),
        (1600.0, 980.0)
    );
    assert!(app.window_state_flush_deadline().is_none());

    // Explicit flush on close persists immediately
    app.schedule_window_state_persist(1366.0, 768.0);
    app.flush_window_state();
    assert_eq!(
        crate::app::read_window_size_from_home(home.path()),
        (1366.0, 768.0)
    );
}

#[test]
fn m8_shell_shortcuts_resize_and_toast_auto_dismiss() {
    use std::borrow::Cow;
    use std::time::Duration;

    use nana_ui_platform::{InputModifiers, KeyInput, KeyState, LogicalKey, PhysicalKey};

    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1302).expect("valid doc id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    let make_key = |logical: &'static str, ctrl: bool| KeyInput {
        physical: PhysicalKey(Cow::Borrowed(logical)),
        logical: LogicalKey(Cow::Borrowed(logical)),
        state: KeyState::Pressed,
        repeat: false,
        modifiers: InputModifiers {
            control: ctrl,
            ..InputModifiers::default()
        },
    };

    // Ctrl+B toggles sidebar
    assert!(
        app.handle_key_shortcut(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            &make_key("b", true),
            false,
        )
        .expect("ctrl+b")
    );
    assert!(
        !app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .sidebar_visible()
            .get_untracked()
    );

    // Ctrl+\ toggles right workbench panel
    assert!(
        app.handle_key_shortcut(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            &make_key("\\", true),
            false,
        )
        .expect("ctrl+backslash")
    );
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .inspector_visible()
            .get_untracked()
    );

    // Resize right inspector clamps cleanly
    app.resize_inspector(WindowId::PRIMARY, document.context_mut(), 512.0)
        .expect("resize inspector");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(session.store.inspector_width_px().get_untracked(), 512);
        assert!(session.store.inspector_user_resized().get_untracked());
    }
    app.resize_inspector(WindowId::PRIMARY, document.context_mut(), 9999.0)
        .expect("clamp max inspector");
    let inspector_width = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .inspector_width_px()
        .get_untracked();
    assert_eq!(inspector_width, crate::view::INSPECTOR_MAX_WIDTH_PX as u32);
    let shell_entity = app.window_session(WindowId::PRIMARY).expect("session").shell;
    let shell_extent = document
        .context()
        .read(shell_entity, |shell| {
            shell.model.region_extent(&nana_ui::RegionId::Inspector)
        })
        .expect("read shell");
    assert_eq!(shell_extent, inspector_width as f32);

    // Ctrl+N creates a new task
    assert!(
        app.handle_key_shortcut(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            &make_key("n", true),
            false,
        )
        .expect("ctrl+n")
    );
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tasks()
            .len(),
        1
    );

    // Toast auto-dismiss: native NanaUI Toast expires after 4s for info and stays sticky for danger
    let (toast_entity, status_host_id) = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let status_host = document
            .context()
            .read(session.shell, |shell| shell.status)
            .expect("read shell")
            .expect("status overlay host");
        (session.toast, status_host)
    };
    let dismissals = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let dismissals_count = std::sync::Arc::clone(&dismissals);
    document
        .context_mut()
        .on(toast_entity, move |_, _: &nana_ui::runtime::ToastDismissed, _| {
            dismissals_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })
        .expect("subscribe ToastDismissed");

    app.execute_slash_command(WindowId::PRIMARY, document.context_mut(), None, "/plan")
        .expect("slash plan");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.toast_visible().get_untracked());
        let (tone, timeout) = document
            .context()
            .read(toast_entity, |toast| (toast.tone, toast.timeout))
            .expect("read toast");
        assert_eq!(tone, nana_ui::runtime::ToastTone::Info);
        assert_eq!(timeout, Some(Duration::from_secs(4)));
        let host_state = document
            .context()
            .world()
            .overlay_host(status_host_id)
            .expect("status overlay host");
        assert_eq!(host_state.active, Some(toast_entity.stable_id()));
    }
    // First frame starts the NanaUI toast timer; 6s later it fires ToastDismissed.
    document.context_mut().advance_animations(Duration::from_secs(1));
    assert_eq!(dismissals.load(std::sync::atomic::Ordering::SeqCst), 0);
    document.context_mut().advance_animations(Duration::from_secs(6));
    assert_eq!(dismissals.load(std::sync::atomic::Ordering::SeqCst), 1);
    app.dismiss_toast(WindowId::PRIMARY, document.context_mut())
        .expect("dismiss toast");
    assert!(
        !app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .toast_visible()
            .get_untracked()
    );
    assert_eq!(
        document
            .context()
            .world()
            .overlay_host(status_host_id)
            .expect("status overlay host")
            .active,
        None
    );

    // Danger toast stays sticky with timeout == None
    let err = crate::app::DesktopError::Harness(lilia_harness::HarnessError::Agent(String::from(
        "critical failure",
    )));
    app.record_error_status(WindowId::PRIMARY, document.context_mut(), &err);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.toast_visible().get_untracked());
        let (tone, timeout) = document
            .context()
            .read(toast_entity, |toast| (toast.tone, toast.timeout))
            .expect("read toast");
        assert_eq!(tone, nana_ui::runtime::ToastTone::Danger);
        assert_eq!(timeout, None);
    }
    document.context_mut().advance_animations(Duration::from_secs(20));
    assert_eq!(dismissals.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .toast_visible()
            .get_untracked()
    );
    // Esc dismisses toast manually
    assert!(
        app.handle_key_shortcut(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            &make_key("Escape", false),
            false,
        )
        .expect("esc dismiss toast")
    );
    assert!(
        !app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .toast_visible()
            .get_untracked()
    );

    // Destructive actions go through ConfirmDialog overlay; Escape cancels safely, Confirm deletes
    let active_project_id = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .active_project_id()
        .get_untracked();
    assert!(!active_project_id.is_empty());
    let initial_projects = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .projects()
        .len();
    app.request_confirm(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::view::PendingConfirmAction::DeleteProject(active_project_id.clone()),
    )
    .expect("request confirm");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.confirm_open().get_untracked());
        assert!(session.store.confirm_danger().get_untracked());
        let dialog_open = document
            .context()
            .read(session.confirm_dialog, |dialog| dialog.open)
            .expect("read confirm dialog");
        assert!(dialog_open);
    }
    assert!(
        document
            .context_mut()
            .route_overlay_key(doc_id, nana_ui::runtime::OverlayKey::Escape)
            .expect("native overlay escape closes confirm dialog")
    );
    app.cancel_pending_action(WindowId::PRIMARY, document.context_mut())
        .expect("DialogToggled dispatches CancelPendingAction");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(!session.store.confirm_open().get_untracked());
        assert_eq!(session.store.projects().len(), initial_projects);
        let dialog_open = document
            .context()
            .read(session.confirm_dialog, |dialog| dialog.open)
            .expect("read confirm dialog");
        assert!(!dialog_open);
    }
    app.request_confirm(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::view::PendingConfirmAction::DeleteProject(active_project_id),
    )
    .expect("request confirm again");
    app.confirm_pending_action(WindowId::PRIMARY, document.context_mut())
        .expect("confirm delete project");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(!session.store.confirm_open().get_untracked());
        assert_eq!(session.store.projects().len(), initial_projects - 1);
    }
}

#[test]
fn m10_target_registry_and_split_inspector_targets() {
    use crate::store::WorkbenchTab;

    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1310).expect("valid doc id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    // Open Diff right panel while staying in split workspace view
    app.select_tab(WindowId::PRIMARY, document.context_mut(), WorkbenchTab::Diff)
        .expect("select diff tab");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    let session = app.window_session(WindowId::PRIMARY).expect("session");
    assert!(session.store.inspector_visible().get_untracked());

    let targets = crate::agent_debug::live_snapshot_targets_for_window(
        session.store,
        &session.targets,
        document.context().world(),
    );
    let has_target = |id: &str| targets.iter().any(|t| t.id == id);
    let node_bound = |id: &str| {
        targets
            .iter()
            .find(|t| t.id == id)
            .and_then(|t| t.node_id)
            .is_some()
    };

    assert!(has_target(crate::target_ids::TIMELINE));
    assert!(has_target(crate::target_ids::COMPOSER_INPUT));
    assert!(has_target(crate::target_ids::COMPOSER_SEND));
    assert!(has_target(crate::target_ids::INSPECTOR));
    assert!(has_target(crate::target_ids::DIFF_REFRESH));

    assert!(node_bound(crate::target_ids::COMPOSER_INPUT));
    assert!(node_bound(crate::target_ids::COMPOSER_SEND));
    assert!(node_bound(crate::target_ids::TIMELINE));
    assert!(node_bound(crate::target_ids::INSPECTOR));
    assert!(node_bound(crate::target_ids::DIFF_REFRESH));
}

#[test]
fn m8_composer_attachments_png_clipboard_mentions_and_slash_commands() {
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    std::fs::create_dir_all(workspace.path().join("src")).expect("mkdir src");
    std::fs::write(workspace.path().join("src/engine.rs"), "pub fn boot() {}\n")
        .expect("write engine.rs");
    std::fs::write(workspace.path().join("README.md"), "# Demo\n").expect("write README");
    let skill_dir = workspace.path().join(".agents/skills/code-audit");
    std::fs::create_dir_all(&skill_dir).expect("mkdir skill");
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: code-audit\ndescription: Audit Rust code carefully\n---\nCheck all files.\n",
    )
    .expect("write SKILL.md");

    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1303).expect("valid doc id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.open_project_folder(
        WindowId::PRIMARY,
        document.context_mut(),
        &workspace.path().display().to_string(),
    )
    .expect("open workspace");
    document.flush(viewport, &mut shaper).expect("layout");

    // 1. Skills discovered automatically from workspace .agents/skills
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let skills = session.store.discovered_skills().get_untracked();
        assert!(skills.iter().any(|s| s.name == "code-audit"));
        let slash_matches = crate::composer::matching_slash_commands("/code", &skills, 8);
        assert!(slash_matches.iter().any(|c| c.command == "/code-audit"));
    }

    // 2. File attachment persistence under $LILIA_HOME/artifacts/attachments/
    let added = app
        .attach_composer_files(
            WindowId::PRIMARY,
            document.context_mut(),
            vec![workspace.path().join("README.md")],
        )
        .expect("attach README.md");
    assert_eq!(added, 1);
    let attachment_id = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let list = session.store.composer_attachments().get_untracked();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].filename, "README.md");
        assert_eq!(list[0].mime_type, "text/markdown");
        assert!(std::path::Path::new(&list[0].stored_path).is_file());
        assert!(list[0].stored_path.contains("attachments"));
        list[0].id.clone()
    };
    app.remove_composer_attachment(WindowId::PRIMARY, document.context_mut(), &attachment_id)
        .expect("remove attachment");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .composer_attachments()
            .len(),
        0
    );

    // 3. Clipboard RGBA8 -> valid PNG encoding & persistence
    let clip_img = lilia_platform::ClipboardImage {
        width: 2,
        height: 2,
        rgba: vec![
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ],
    };
    let saved_img = crate::composer::persist_clipboard_image(home.path(), &clip_img)
        .expect("persist clipboard png");
    assert!(saved_img.is_image);
    assert_eq!(saved_img.mime_type, "image/png");
    assert_eq!(saved_img.width, Some(2));
    assert_eq!(saved_img.height, Some(2));
    let png_bytes = std::fs::read(&saved_img.stored_path).expect("read png");
    assert!(png_bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
    assert!(png_bytes.windows(4).any(|w| w == b"IEND"));

    // 4. @file fuzzy autocomplete & selection inserts @path without duplicating into attachments
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .draft_prompt()
            .set(String::from("Please review @eng"));
        let files = session.store.workspace_files().get_untracked();
        let mention =
            crate::composer::active_mention_query("Please review @eng").expect("mention query");
        let matches = crate::composer::match_workspace_mentions(&files, &mention.query, 8);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].path, "src/engine.rs");
    }
    app.select_mention_file(WindowId::PRIMARY, document.context_mut(), "src/engine.rs")
        .expect("select mention");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let draft = session.store.draft_prompt().get_untracked();
        assert_eq!(draft, "Please review @src/engine.rs ");
        assert!(
            !session
                .store
                .composer_attachments()
                .get_untracked()
                .iter()
                .any(|a| a.filename == "src/engine.rs")
        );
        let expanded = crate::composer::expand_workspace_mentions(&draft, Some(workspace.path()));
        assert!(expanded.contains("pub fn boot() {}"));
    }

    // 5. Slash commands execute real harness actions (/mode code, /clear)
    let handled = app
        .execute_slash_command(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            "/mode code",
        )
        .expect("slash mode code");
    assert!(handled);
    assert_eq!(app.harness().active_mode(), LiliaMode::Code);

    let cleared = app
        .execute_slash_command(WindowId::PRIMARY, document.context_mut(), None, "/clear")
        .expect("slash clear");
    assert!(cleared);
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tasks()
            .len(),
        1
    );
}

#[test]
fn part2_plan_mode_fork_compact_interactions_and_launch_request() {
    use lilia_harness::{ASK_USER_TOOL_NAME, InteractionRequest, SUBMIT_PLAN_TOOL_NAME};
    use lilia_platform::launcher::LaunchRequest;

    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    std::fs::write(
        workspace.path().join("Cargo.toml"),
        "[package]\nname = \"demo\"\n",
    )
    .expect("write Cargo.toml");

    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1304).expect("valid doc id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");

    // 1. CLI / single-instance LaunchRequest opens project, switches mode, creates titled task
    app.apply_launch_request(
        WindowId::PRIMARY,
        document.context_mut(),
        LaunchRequest {
            project_path: Some(workspace.path().to_path_buf()),
            mode: Some(String::from("code")),
            new_task_title: Some(String::from("CLI Handoff Task")),
            import_legacy_path: None,
        },
    )
    .expect("apply launch request");
    document.flush(viewport, &mut shaper).expect("layout");
    assert_eq!(app.harness().active_mode(), LiliaMode::Code);
    let initial_task_id = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let tasks = session.store.tasks().get_untracked();
        assert!(tasks.iter().any(|t| t.title == "CLI Handoff Task"));
        session.store.active_task_id().get_untracked()
    };
    assert!(!initial_task_id.is_empty());

    // 2. Plan Mode toggle updates both store and harness task state
    app.toggle_plan_mode(WindowId::PRIMARY, document.context_mut())
        .expect("enable plan mode");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.plan_mode_enabled().get_untracked());
        let tid = lilia_contracts::TaskId::new(&initial_task_id).expect("task id");
        assert!(app.harness().is_task_plan_mode(&tid));
    }
    app.toggle_plan_mode(WindowId::PRIMARY, document.context_mut())
        .expect("disable plan mode");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(!session.store.plan_mode_enabled().get_untracked());
        let tid = lilia_contracts::TaskId::new(&initial_task_id).expect("task id");
        assert!(!app.harness().is_task_plan_mode(&tid));
    }

    // 3. Fork creates a new branch task and switches active task; compact runs cleanly
    app.fork_task_at_turn(WindowId::PRIMARY, document.context_mut(), None)
        .expect("fork task");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let forked_id = session.store.active_task_id().get_untracked();
        assert_ne!(forked_id, initial_task_id);
        assert!(session.store.tasks().len() >= 2);
    }
    app.compact_active_session(WindowId::PRIMARY, document.context_mut())
        .expect("compact active session");

    // 4. AskUser + PlanReview interaction row mapping, selection toggles & layout render
    let ask_req: InteractionRequest = serde_json::from_value(serde_json::json!({
        "interaction_id": "int-ask-1",
        "session_id": "sess-1",
        "turn_id": "turn-1",
        "version": 1,
        "kind": "clarification",
        "source_tool": ASK_USER_TOOL_NAME,
        "permission_mode": "ask",
        "prompt": "确认数据库方案",
        "options": {
            "prompt": "请选择本次迁移目标",
            "questions": [
                {
                    "id": "engine",
                    "question": "选择存储引擎",
                    "options": [
                        { "label": "SQLite", "description": "本地零配置", "value": "sqlite" },
                        { "label": "PostgreSQL", "value": "postgres" }
                    ],
                    "multi_select": false,
                    "allow_free_text": true
                },
                {
                    "id": "features",
                    "question": "附加能力",
                    "options": [
                        { "label": "全文检索", "value": "fts" },
                        { "label": "WAL 模式", "value": "wal" }
                    ],
                    "multi_select": true,
                    "allow_free_text": false
                }
            ]
        }
    }))
    .expect("deserialize ask_user InteractionRequest");
    let plan_req: InteractionRequest = serde_json::from_value(serde_json::json!({
        "interaction_id": "int-plan-1",
        "session_id": "sess-1",
        "turn_id": "turn-2",
        "version": 1,
        "kind": "plan_confirm",
        "source_tool": SUBMIT_PLAN_TOOL_NAME,
        "permission_mode": "ask",
        "prompt": "审阅执行计划",
        "options": {
            "title": "实现会话分叉与压缩",
            "summary": "先更新数据层，再接入桌面端交互",
            "plan": "## 实施计划\n\n1. 扩展任务会话快照 API\n2. 接入桌面端分叉按钮与命令",
            "steps": [
                { "title": "扩展任务会话快照 API", "detail": "支持按轮次截断分叉" },
                { "title": "接入桌面端分叉按钮与命令", "detail": "在消息操作栏与斜杠面板触发" }
            ],
            "risks": ["需保留原任务历史不受影响"]
        }
    }))
    .expect("deserialize plan_confirm InteractionRequest");
    let requests = vec![ask_req, plan_req];
    let (ask_rows, plan_rows) = crate::app::interaction_rows_from_requests(&requests);
    assert_eq!(ask_rows.len(), 1);
    assert_eq!(ask_rows[0].questions.len(), 2);
    assert_eq!(plan_rows.len(), 1);
    assert_eq!(plan_rows[0].steps.len(), 2);

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session.store.pending_ask_users().set(ask_rows);
        session.store.pending_plan_reviews().set(plan_rows);
    }
    // Single-select replaces prior choice
    app.toggle_ask_user_option(
        WindowId::PRIMARY,
        document.context_mut(),
        "int-ask-1",
        "engine",
        "sqlite",
        false,
    )
    .expect("select sqlite");
    app.toggle_ask_user_option(
        WindowId::PRIMARY,
        document.context_mut(),
        "int-ask-1",
        "engine",
        "postgres",
        false,
    )
    .expect("switch to postgres");
    // Multi-select accumulates and toggles off
    app.toggle_ask_user_option(
        WindowId::PRIMARY,
        document.context_mut(),
        "int-ask-1",
        "features",
        "fts",
        true,
    )
    .expect("select fts");
    app.toggle_ask_user_option(
        WindowId::PRIMARY,
        document.context_mut(),
        "int-ask-1",
        "features",
        "wal",
        true,
    )
    .expect("select wal");
    app.toggle_ask_user_option(
        WindowId::PRIMARY,
        document.context_mut(),
        "int-ask-1",
        "features",
        "fts",
        true,
    )
    .expect("unselect fts");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let selected = session.store.ask_user_selected().get_untracked();
        assert_eq!(
            selected,
            vec![
                String::from("int-ask-1::engine::postgres"),
                String::from("int-ask-1::features::wal"),
            ]
        );
    }
    // Verify free_text routes to the first question with allow_free_text=true even when idx > 0
    let multi_free_text_form = lilia_harness::AskUserForm {
        prompt: Some(String::from("Multi-question check")),
        questions: vec![
            lilia_harness::AskUserQuestion {
                id: String::from("q0"),
                question: String::from("Choice only"),
                options: Vec::new(),
                multi_select: false,
                allow_free_text: false,
            },
            lilia_harness::AskUserQuestion {
                id: String::from("q1"),
                question: String::from("Details"),
                options: Vec::new(),
                multi_select: false,
                allow_free_text: true,
            },
        ],
    };
    let free_texts = std::collections::BTreeMap::from([(
        String::from("int-ask-2::q1"),
        String::from("custom answer for q1"),
    )]);
    let built_answers = crate::app::build_ask_user_answers(
        "int-ask-2",
        &multi_free_text_form,
        &[String::from("int-ask-2::q0::optA")],
        &free_texts,
    );
    assert_eq!(built_answers.len(), 2);
    assert_eq!(built_answers[0].selected_options, vec!["optA"]);
    assert_eq!(built_answers[0].free_text, None);
    assert_eq!(
        built_answers[1].free_text.as_deref(),
        Some("custom answer for q1")
    );
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");
}

#[test]
fn part2_mcp_hooks_skills_and_web_search_management_cards() {
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1305).expect("valid doc id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.open_project_folder(
        WindowId::PRIMARY,
        document.context_mut(),
        &workspace.path().display().to_string(),
    )
    .expect("open workspace");

    // 1. MCP server CRUD persisted via McpConfigStore
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session.store.draft_mcp_name().set(String::from("fs-local"));
        session
            .store
            .draft_mcp_transport()
            .set(String::from("stdio"));
        session.store.draft_mcp_command().set(String::from("npx"));
        session
            .store
            .draft_mcp_args()
            .set(String::from("-y @modelcontextprotocol/server-filesystem"));
    }
    app.save_mcp_server(WindowId::PRIMARY, document.context_mut())
        .expect("save mcp server");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let list = session.store.mcp_servers().get_untracked();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "fs-local");
        assert!(list[0].enabled);
    }
    app.toggle_mcp_server(
        WindowId::PRIMARY,
        document.context_mut(),
        "fs-local",
        "global",
        false,
    )
    .expect("disable mcp server");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(!session.store.mcp_servers().get_untracked()[0].enabled);
    }
    app.edit_mcp_server(WindowId::PRIMARY, document.context_mut(), "fs-local")
        .expect("edit mcp server");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(session.store.draft_mcp_name().get_untracked(), "fs-local");
        assert_eq!(session.store.draft_mcp_command().get_untracked(), "npx");
    }
    app.delete_mcp_server(
        WindowId::PRIMARY,
        document.context_mut(),
        "fs-local",
        "global",
    )
    .expect("delete mcp server");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .mcp_servers()
            .len(),
        0
    );

    // 2. Lifecycle Hook rule CRUD persisted via HookConfigStore
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .draft_hook_id()
            .set(String::from("audit-terminal"));
        session
            .store
            .draft_hook_event()
            .set(String::from("PreToolUse"));
        session
            .store
            .draft_hook_matcher()
            .set(String::from("terminal.*"));
        session.store.draft_hook_command().set(String::from("echo"));
        session.store.draft_hook_args().set(String::from("checked"));
    }
    app.save_hook_rule(WindowId::PRIMARY, document.context_mut())
        .expect("save hook rule");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let rules = session.store.hook_rules().get_untracked();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].id, "audit-terminal");
        assert!(rules[0].enabled);
    }
    app.toggle_hook_rule(
        WindowId::PRIMARY,
        document.context_mut(),
        "audit-terminal",
        "global",
        false,
    )
    .expect("disable hook rule");
    assert!(
        !app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .hook_rules()
            .get_untracked()[0]
            .enabled
    );
    app.delete_hook_rule(
        WindowId::PRIMARY,
        document.context_mut(),
        "audit-terminal",
        "global",
    )
    .expect("delete hook rule");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .hook_rules()
            .len(),
        0
    );

    // 3. Global Skill create, discover, invoke in composer, delete
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .draft_skill_name()
            .set(String::from("release-check"));
        session
            .store
            .draft_skill_description()
            .set(String::from("检查发布前所有门禁"));
        session
            .store
            .draft_skill_body()
            .set(String::from("1. 运行 cargo test\n2. 运行 clippy"));
    }
    app.create_global_skill_action(WindowId::PRIMARY, document.context_mut())
        .expect("create skill");
    assert!(
        home.path()
            .join("skills")
            .join("release-check")
            .join("SKILL.md")
            .is_file()
    );
    app.use_skill_in_composer(WindowId::PRIMARY, document.context_mut(), "release-check")
        .expect("use skill in composer");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.active_tab().get_untracked(),
            crate::store::WorkbenchTab::Conversation
        );
        assert_eq!(
            session.store.draft_prompt().get_untracked(),
            "/release-check "
        );
    }
    app.delete_global_skill_action(WindowId::PRIMARY, document.context_mut(), "release-check")
        .expect("delete skill");
    assert!(!home.path().join("skills").join("release-check").exists());

    // 4. Web Search config save (no plaintext API key persisted in web.json)
    app.select_settings_section(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::SettingsSection::WebSearch,
    )
    .expect("open web search settings");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .web_search_provider()
            .set(String::from("tavily"));
        session
            .store
            .web_search_endpoint()
            .set(String::from("https://api.tavily.com/search"));
        session
            .store
            .web_search_max_results()
            .set(String::from("7"));
        session.store.web_search_api_key().set(String::new());
    }
    app.save_web_search_config_action(WindowId::PRIMARY, document.context_mut())
        .expect("save web search config");
    let web_json =
        std::fs::read_to_string(home.path().join("config").join("web.json")).expect("web.json");
    assert!(web_json.contains("tavily"));
    assert!(web_json.contains("7"));
    assert!(!web_json.contains("api_key"));

    // SearXNG (default_credential_key == None) with API key persists credential_key and reloads has_api_key == true
    let searx_saved = app
        .harness()
        .save_web_search_config(
            lilia_harness::WebSearchConfig {
                provider: lilia_harness::WebSearchProviderKind::Searxng,
                credential_key: None,
                endpoint_override: Some(String::from("https://searx.local/search")),
                max_results: 6,
                timeout_ms: lilia_harness::WebSearchConfig::default().timeout_ms,
            },
            Some("searx-test-secret-token"),
        )
        .expect("save searxng with api key");
    assert_eq!(searx_saved.provider.as_str(), "searxng");
    assert!(app.harness().has_web_search_api_key(&searx_saved));
    let searx_json =
        std::fs::read_to_string(home.path().join("config").join("web.json")).expect("web.json");
    assert!(searx_json.contains("web.search.searxng"));
    assert!(!searx_json.contains("searx-test-secret-token"));
    let searx_reloaded = app
        .harness()
        .load_web_search_config()
        .expect("reload searxng");
    assert!(app.harness().has_web_search_api_key(&searx_reloaded));
    // Updating max_results without re-entering API key preserves credential_key
    let searx_updated = app
        .harness()
        .save_web_search_config(
            lilia_harness::WebSearchConfig {
                provider: lilia_harness::WebSearchProviderKind::Searxng,
                credential_key: None,
                endpoint_override: Some(String::from("https://searx.local/search")),
                max_results: 9,
                timeout_ms: lilia_harness::WebSearchConfig::default().timeout_ms,
            },
            None,
        )
        .expect("update searxng without api key");
    assert_eq!(searx_updated.max_results, 9);
    assert!(app.harness().has_web_search_api_key(&searx_updated));
    let _ = lilia_harness::delete_search_api_key("web.search.searxng");

    // Flush unified Settings sections for MCP, Skills, Hooks and Extensions cleanly
    for section in [
        crate::store::SettingsSection::Mcp,
        crate::store::SettingsSection::Skills,
        crate::store::SettingsSection::Hooks,
        crate::store::SettingsSection::Extensions,
    ] {
        app.select_settings_section(WindowId::PRIMARY, document.context_mut(), section)
            .expect("settings section");
        document
            .flush(viewport, &mut shaper)
            .expect("settings layout");
    }
}

#[test]
fn m9_files_editor_save_create_delete_and_ctrl_s() {
    use nana_ui_platform::{InputModifiers, KeyInput, KeyState, LogicalKey, PhysicalKey};
    use std::borrow::Cow;

    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    std::fs::write(workspace.path().join("README.md"), "# Hello\n").expect("write README");

    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Code).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1401).expect("doc id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    app.open_project_folder(
        WindowId::PRIMARY,
        document.context_mut(),
        &workspace.path().display().to_string(),
    )
    .expect("open workspace");
    app.open_activity_detail(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Files,
        None,
    )
    .expect("open files");

    // Create new file src/demo.rs
    app.toggle_new_file_form(WindowId::PRIMARY, document.context_mut())
        .expect("open new file form");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .draft_new_file_path()
            .set(String::from("src/demo.rs"));
    }
    app.create_workspace_file(WindowId::PRIMARY, document.context_mut())
        .expect("create file");
    assert!(workspace.path().join("src/demo.rs").is_file());
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.selected_file_path().get_untracked(),
            "src/demo.rs"
        );
        assert_eq!(
            session.store.selected_file_language().get_untracked(),
            "rust"
        );
        assert!(!session.store.selected_file_readonly().get_untracked());
        session
            .store
            .selected_file_content()
            .set(String::from("pub fn answer() -> u32 { 42 }\n"));
    }
    app.mark_workspace_file_dirty(WindowId::PRIMARY, document.context_mut())
        .expect("mark dirty");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .selected_file_dirty()
            .get_untracked()
    );

    // Ctrl+S saves dirty file to disk
    let ctrl_s = KeyInput {
        physical: PhysicalKey(Cow::Borrowed("KeyS")),
        logical: LogicalKey(Cow::Borrowed("s")),
        modifiers: InputModifiers {
            control: true,
            ..InputModifiers::default()
        },
        state: KeyState::Pressed,
        repeat: false,
    };
    assert!(
        app.handle_key_shortcut(
            WindowId::PRIMARY,
            document.context_mut(),
            None,
            &ctrl_s,
            false
        )
        .expect("ctrl+s")
    );
    assert!(
        !app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .selected_file_dirty()
            .get_untracked()
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("src/demo.rs")).expect("read saved"),
        "pub fn answer() -> u32 { 42 }\n"
    );

    // Delete file safely within workspace
    app.delete_workspace_file(WindowId::PRIMARY, document.context_mut(), "src/demo.rs")
        .expect("delete file");
    assert!(!workspace.path().join("src/demo.rs").exists());
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .selected_file_path()
            .get_untracked(),
        ""
    );
    document.flush(viewport, &mut shaper).expect("layout");
}

#[test]
fn m9_diff_hunk_stage_unstage_revert_and_commit() {
    let home = tempfile::tempdir().expect("temp home");
    let repo = tempfile::tempdir().expect("temp git repo");
    let run_git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .current_dir(repo.path())
            .args(args)
            .status()
            .expect("git command");
        assert!(status.success(), "git {args:?} failed");
    };
    run_git(&["init"]);
    run_git(&["config", "user.email", "lilia-test@example.com"]);
    run_git(&["config", "user.name", "Lilia Test"]);

    let mut base_lines: Vec<String> = (1..=30).map(|i| format!("line {i}")).collect();
    std::fs::write(repo.path().join("sample.txt"), base_lines.join("\n") + "\n")
        .expect("write base");
    run_git(&["add", "sample.txt"]);
    run_git(&["commit", "-m", "initial commit"]);

    // Create 2 separate hunks
    base_lines[1] = String::from("line 2 MODIFIED");
    base_lines[27] = String::from("line 28 MODIFIED");
    std::fs::write(repo.path().join("sample.txt"), base_lines.join("\n") + "\n")
        .expect("write modified");

    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Code).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1402).expect("doc id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    app.open_project_folder(
        WindowId::PRIMARY,
        document.context_mut(),
        &repo.path().display().to_string(),
    )
    .expect("open git repo");
    app.open_activity_detail(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Diff,
        None,
    )
    .expect("open diff");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let unstaged = session.store.diff_files().get_untracked();
        assert_eq!(unstaged.len(), 1);
        assert_eq!(unstaged[0].hunk_count, 2);
        assert!(session.store.staged_diff_files().is_empty());
    }

    // Stage hunk 0 only -> 1 staged hunk + 1 unstaged hunk
    app.git_stage_hunk(WindowId::PRIMARY, document.context_mut(), "sample.txt", 0)
        .expect("stage hunk 0");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.staged_diff_files().get_untracked()[0].hunk_count,
            1
        );
        assert_eq!(session.store.diff_files().get_untracked()[0].hunk_count, 1);
    }

    // Revert remaining unstaged hunk 0 -> unstaged becomes empty, staged stays 1 hunk
    app.git_revert_hunk(WindowId::PRIMARY, document.context_mut(), "sample.txt", 0)
        .expect("revert remaining hunk");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.diff_files().is_empty());
        assert_eq!(
            session.store.staged_diff_files().get_untracked()[0].hunk_count,
            1
        );
    }

    // Unstage hunk 0 then stage whole file and commit
    app.git_unstage_hunk(WindowId::PRIMARY, document.context_mut(), "sample.txt", 0)
        .expect("unstage hunk");
    app.git_stage_file(WindowId::PRIMARY, document.context_mut(), "sample.txt")
        .expect("stage file");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .draft_commit_message()
            .set(String::from("apply hunk 0 change"));
    }
    app.git_commit_changes(WindowId::PRIMARY, document.context_mut())
        .expect("commit");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.git_entries().is_empty());
        assert!(session.store.staged_diff_files().is_empty());
        assert_eq!(session.store.draft_commit_message().get_untracked(), "");
    }
    document.flush(viewport, &mut shaper).expect("layout");
}

#[test]
fn m9_dual_track_terminal_pty_spawn_echo_resize_close_and_agent_cancel() {
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Code).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1403).expect("doc id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");
    app.open_project_folder(
        WindowId::PRIMARY,
        document.context_mut(),
        &workspace.path().display().to_string(),
    )
    .expect("open workspace");
    app.open_activity_detail(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Terminal,
        None,
    )
    .expect("open terminal");

    // Spawn real persistent interactive ConPTY tab
    let sid = app
        .pty_spawn_tab(WindowId::PRIMARY, document.context_mut(), None)
        .expect("spawn pty tab");
    assert!(!sid.is_empty());
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(session.store.pty_tabs().len(), 1);
        assert_eq!(session.store.active_pty_id().get_untracked(), sid);
        session
            .store
            .draft_pty_command()
            .set(String::from("echo LILIA_DESKTOP_PTY_OK"));
    }
    app.pty_send_command_line(WindowId::PRIMARY, document.context_mut())
        .expect("send command");

    // Poll read_buffer until shell echoes marker
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
    let mut saw_echo = false;
    while std::time::Instant::now() < deadline {
        app.pty_refresh_output(WindowId::PRIMARY, document.context_mut(), &sid)
            .expect("refresh pty");
        let out = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .pty_output_text()
            .get_untracked();
        if out.contains("LILIA_DESKTOP_PTY_OK") {
            saw_echo = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(80));
    }
    assert!(saw_echo, "interactive PTY must echo command output");

    // Verify ANSI-to-TerminalScreen parser & TerminalView layout flush
    let screen = crate::terminal_screen::parse_ansi_to_terminal_screen(
        "\x1b[32mPASS\x1b[0m LILIA_DESKTOP_PTY_OK\r\n",
        80,
        20,
    );
    assert_eq!(screen.columns, 80);
    assert_eq!(screen.rows, 20);
    assert_eq!(screen.cells[0].text.as_ref(), "P");
    assert!(screen.cells[0].foreground.is_some());

    app.pty_resize(WindowId::PRIMARY, document.context_mut(), &sid, 100, 30)
        .expect("resize pty");
    document
        .flush(viewport, &mut shaper)
        .expect("layout pty view");

    app.pty_close_tab(WindowId::PRIMARY, document.context_mut(), &sid)
        .expect("close pty tab");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .pty_tabs()
            .is_empty()
    );

    // Agent command track cancel button action works cleanly
    app.cancel_active_agent_terminal(WindowId::PRIMARY, document.context_mut())
        .expect("cancel agent terminal");
}

#[test]
fn m10_memories_automations_legacy_import_wizard_and_system_tray() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1404).expect("doc id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    // 1. Memories CRUD
    app.select_settings_section(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::SettingsSection::Memories,
    )
    .expect("memories section");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .draft_memory_title()
            .set(String::from("UI 视觉规范"));
        session.store.draft_memory_content().set(String::from(
            "所有边框必须使用 outline 或 border(role, width)",
        ));
        session
            .store
            .draft_memory_tags()
            .set(String::from("nanaui, layout"));
    }
    app.save_memory_action(WindowId::PRIMARY, document.context_mut())
        .expect("save memory");
    let mem_id = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let list = session.store.memories().get_untracked();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].title, "UI 视觉规范");
        list[0].id.clone()
    };
    app.delete_memory_action(WindowId::PRIMARY, document.context_mut(), &mem_id)
        .expect("delete memory");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .memories()
            .is_empty()
    );

    // 2. Automations CRUD + toggle + delete
    app.select_settings_section(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::SettingsSection::Automations,
    )
    .expect("automations section");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .draft_automation_name()
            .set(String::from("每日巡检"));
        session
            .store
            .draft_automation_prompt()
            .set(String::from("检查工作区测试状态"));
        session
            .store
            .draft_automation_interval_secs()
            .set(String::from("1800"));
    }
    app.save_automation_action(WindowId::PRIMARY, document.context_mut())
        .expect("save automation");
    let auto_id = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let list = session.store.automations().get_untracked();
        assert_eq!(list.len(), 1);
        assert!(list[0].enabled);
        list[0].id.clone()
    };
    app.toggle_automation_action(WindowId::PRIMARY, document.context_mut(), &auto_id, false)
        .expect("pause automation");
    assert!(
        !app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .automations()
            .get_untracked()[0]
            .enabled
    );
    app.delete_automation_action(WindowId::PRIMARY, document.context_mut(), &auto_id)
        .expect("delete automation");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .automations()
            .is_empty()
    );

    // 3. Explicit read-only Legacy DB Import Wizard (preview -> confirm -> migration_runs)
    let legacy_dir = tempfile::tempdir().expect("legacy dir");
    let legacy_db = legacy_dir.path().join("lilia.db");
    {
        let conn = rusqlite::Connection::open(&legacy_db).expect("create legacy sqlite");
        conn.execute_batch(
            "CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT, workspace_path TEXT);
             CREATE TABLE tasks (id TEXT PRIMARY KEY, project_id TEXT, title TEXT, status TEXT);
             INSERT INTO projects VALUES ('leg-proj-1', 'Legacy Project', NULL);
             INSERT INTO tasks VALUES ('leg-task-1', 'leg-proj-1', 'Migrated Task', 'completed');",
        )
        .expect("seed legacy db");
    }
    let legacy_bytes_before = std::fs::read(&legacy_db).expect("read legacy bytes before");

    app.select_settings_section(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::SettingsSection::DataImport,
    )
    .expect("data import section");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .draft_legacy_db_path()
            .set(legacy_db.to_string_lossy().into_owned());
    }
    app.preview_legacy_import_action(WindowId::PRIMARY, document.context_mut())
        .expect("preview legacy import");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.legacy_preview_ready().get_untracked());
        assert!(
            session
                .store
                .legacy_preview_summary()
                .get_untracked()
                .contains("1 个项目")
        );
        // Preview MUST NOT have auto-imported anything
        assert!(session.store.projects().is_empty());
    }
    app.execute_legacy_import_action(WindowId::PRIMARY, document.context_mut())
        .expect("execute legacy import");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(!session.store.legacy_preview_ready().get_untracked());
        assert!(
            session
                .store
                .projects()
                .get_untracked()
                .iter()
                .any(|p| p.name == "Legacy Project")
        );
        assert!(
            session
                .store
                .tasks()
                .get_untracked()
                .iter()
                .any(|t| t.title == "Migrated Task")
        );
        assert_eq!(session.store.migration_runs().len(), 1);
    }
    let legacy_bytes_after = std::fs::read(&legacy_db).expect("read legacy bytes after");
    assert_eq!(
        legacy_bytes_before, legacy_bytes_after,
        "legacy database file must remain strictly untouched"
    );

    // 4. System Tray headless lifecycle + TrayEvent window command routing
    app.start_system_tray(WindowId::PRIMARY, None, true);
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tray_active()
            .get_untracked()
    );
    let hide_cmds = app
        .handle_tray_event(
            WindowId::PRIMARY,
            document.context_mut(),
            lilia_platform::tray::TrayEvent::HideWindow,
        )
        .expect("tray hide");
    assert_eq!(hide_cmds.len(), 2);
    let show_cmds = app
        .handle_tray_event(
            WindowId::PRIMARY,
            document.context_mut(),
            lilia_platform::tray::TrayEvent::ShowWindow,
        )
        .expect("tray show");
    assert_eq!(show_cmds.len(), 3);
    let _ = app
        .handle_tray_event(
            WindowId::PRIMARY,
            document.context_mut(),
            lilia_platform::tray::TrayEvent::ToggleKeepAwake,
        )
        .expect("tray keep awake");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tray_keep_awake()
            .get_untracked()
    );
    let quit_cmds = app
        .handle_tray_event(
            WindowId::PRIMARY,
            document.context_mut(),
            lilia_platform::tray::TrayEvent::Quit,
        )
        .expect("tray quit");
    assert_eq!(quit_cmds.len(), 1);

    document.flush(viewport, &mut shaper).expect("layout");
}

#[test]
fn m9_browser_host_controls_and_m10_subagent_abort_route_cleanly() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1405).expect("doc id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .browser_address_input()
            .set(String::from("https://example.org"));
    }
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .browser_address_input()
            .get_untracked(),
        "https://example.org"
    );
    let scope = lilia_harness::BrowserScope {
        project_id: lilia_contracts::ProjectId::new("proj-test").expect("proj id"),
        task_id: lilia_contracts::TaskId::new("task-test").expect("task id"),
        tab_id: String::from("tab-1"),
    };
    let _ = app.browser_host_navigate(WindowId::PRIMARY, document.context_mut(), None);
    let _ = app.browser_host_back(WindowId::PRIMARY, document.context_mut(), None, &scope);
    let _ = app.browser_host_forward(WindowId::PRIMARY, document.context_mut(), None, &scope);
    let _ = app.browser_host_reload(WindowId::PRIMARY, document.context_mut(), None, &scope);
    let _ = app.browser_host_screenshot(WindowId::PRIMARY, document.context_mut(), None, &scope);
    app.browser_approve_host_request_with_paths(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        9999,
        Some(Vec::new()),
    )
    .expect("approve missing host request gracefully");

    app.abort_subagent(WindowId::PRIMARY, document.context_mut(), "sub-nonexistent")
        .expect("abort nonexistent subagent gracefully");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .toast_visible()
            .get_untracked(),
        "aborting a subagent must surface visible feedback toast"
    );
    document.flush(viewport, &mut shaper).expect("layout");
}

#[test]
fn consolidation_custom_profiles_live_terminal_stream_and_periodic_automation_scheduler() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1490).expect("doc id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 820.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    // 1. Periodic automation scheduler arms only when at least one automation is enabled
    assert!(
        app.automation_tick_deadline().is_none(),
        "idle app with zero automations must not schedule periodic wakeups"
    );
    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        store
            .draft_automation_name()
            .set(String::from("hourly-check"));
        store
            .draft_automation_prompt()
            .set(String::from("Check build health"));
        store
            .draft_automation_interval_secs()
            .set(String::from("300"));
    }
    app.save_automation_action(WindowId::PRIMARY, document.context_mut())
        .expect("save automation");
    assert!(
        app.automation_tick_deadline().is_some(),
        "enabled automation must arm periodic next_wakeup deadline"
    );
    let auto_id = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .automations()
        .get_untracked()[0]
        .id
        .clone();
    app.toggle_automation_action(WindowId::PRIMARY, document.context_mut(), &auto_id, false)
        .expect("disable automation");
    assert!(
        app.automation_tick_deadline().is_none(),
        "disabling all automations must disarm periodic wakeups"
    );

    // 2. Live terminal.exec stream output feeds directly into Agent Records store + renders cleanly
    app.handle_live_terminal_chunk(
        WindowId::PRIMARY,
        document.context_mut(),
        "call-live-1",
        false,
        "running cargo test...\n",
        120,
    )
    .expect("stdout chunk");
    app.handle_live_terminal_chunk(
        WindowId::PRIMARY,
        document.context_mut(),
        "call-live-1",
        true,
        "warning: unused variable\n",
        260,
    )
    .expect("stderr chunk");
    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        assert!(store.agent_terminal_running().get_untracked());
        assert_eq!(store.live_terminal_call_id().get_untracked(), "call-live-1");
        assert!(
            store
                .live_terminal_stdout()
                .get_untracked()
                .contains("running cargo test...")
        );
        assert!(
            store
                .live_terminal_stderr()
                .get_untracked()
                .contains("warning: unused variable")
        );
        assert_eq!(store.live_terminal_elapsed_ms().get_untracked(), 260);
        store.terminal_subtab().set(String::from("agent"));
    }
    app.select_tab(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::WorkbenchTab::Terminal,
    )
    .expect("terminal tab");
    document
        .flush(viewport, &mut shaper)
        .expect("terminal live layout");

    // 3. Custom Profiles CRUD + activation end-to-end
    app.select_settings_section(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::SettingsSection::Profiles,
    )
    .expect("profiles section");
    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        store
            .draft_profile_name()
            .set(String::from("rust-reviewer"));
        store.draft_profile_base_mode().set(String::from("code"));
        store
            .draft_profile_model_id()
            .set(String::from("gpt-4o-mini"));
        store.draft_profile_instructions().set(String::from(
            "Always review Rust ownership and safety first.",
        ));
    }
    app.save_custom_profile_action(WindowId::PRIMARY, document.context_mut())
        .expect("save custom profile");
    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        let rows = store.custom_profiles().get_untracked();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "rust-reviewer");
        assert_eq!(rows[0].base_mode, "code");
        assert!(!rows[0].is_active);
    }
    app.activate_custom_profile_action(WindowId::PRIMARY, document.context_mut(), "rust-reviewer")
        .expect("activate custom profile");
    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        assert_eq!(store.active_profile_name().get_untracked(), "rust-reviewer");
        assert_eq!(store.active_mode().get_untracked(), "code");
        assert!(store.custom_profiles().get_untracked()[0].is_active);
    }
    app.edit_custom_profile_action(WindowId::PRIMARY, document.context_mut(), "rust-reviewer")
        .expect("edit custom profile");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .draft_profile_name()
            .get_untracked(),
        "rust-reviewer"
    );
    document
        .flush(viewport, &mut shaper)
        .expect("custom profiles layout");

    app.delete_custom_profile_action(WindowId::PRIMARY, document.context_mut(), "rust-reviewer")
        .expect("delete custom profile");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .custom_profiles()
            .get_untracked()
            .is_empty()
    );
}
