use lilia_harness::{AgentMessage, LiliaMode};
use nana_ui::NanaTextShaper;
use nana_ui::runtime::DocumentId;
use nana_ui::runtime::LayoutViewport;
use nana_ui::runtime::host::RuntimeDocument;
use nana_ui::runtime::view::{StoreList, StorePath};
use nana_ui_platform::WindowId;

use crate::app::LiliaDesktopApp;
use crate::store::{
    BrowserStoreStoreFields, ComposerStoreStoreFields, ConversationStoreStoreFields,
    FilesStoreStoreFields, GitStoreStoreFields, InteractionsStoreStoreFields,
    SettingsStoreStoreFields, ShellStoreStoreFields, TerminalStoreStoreFields,
    ToolsStoreStoreFields, WorkbenchStoreStoreFields,
};

#[test]
fn m7_ui_fixes_track_reply_turn_indices() {
    use std::collections::HashSet;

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
}

#[test]
fn m8_shell_shortcuts_resize_and_toast_auto_dismiss() {
    use std::borrow::Cow;
    use std::time::Duration;

    use nana_ui_platform::{InputModifiers, KeyInput, KeyState, LogicalKey, PhysicalKey};

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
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
            .shell()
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
            .shell()
            .inspector_visible()
            .get_untracked()
    );

    // Resize right inspector clamps cleanly
    app.resize_inspector(WindowId::PRIMARY, document.context_mut(), 512.0)
        .expect("resize inspector");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.shell().inspector_width_px().get_untracked(),
            512
        );
        assert!(
            session
                .store
                .shell()
                .inspector_user_resized()
                .get_untracked()
        );
    }
    app.resize_inspector(WindowId::PRIMARY, document.context_mut(), 9999.0)
        .expect("clamp max inspector");
    let inspector_width = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .shell()
        .inspector_width_px()
        .get_untracked();
    assert_eq!(inspector_width, crate::view::INSPECTOR_MAX_WIDTH_PX as u32);
    let session = app.window_session(WindowId::PRIMARY).expect("session");
    let shell_entity = session.shell;
    let inspector_region = document
        .context()
        .read(shell_entity, |shell| {
            shell
                .model
                .layout()
                .region(&nana_ui::RegionId::Inspector)
                .is_some()
        })
        .expect("read shell");
    assert!(
        !inspector_region,
        "DesktopShell must not define a fixed RegionId::Inspector right rail"
    );
    let top_ratio = match session.store.shell().dock_root().get_untracked() {
        nana_ui::runtime::DockNode::Split { ratio, .. } => ratio,
        other => panic!("expected top horizontal DockNode::Split, got {other:?}"),
    };
    assert!(
        (0.2..=0.8).contains(&top_ratio) && top_ratio < 0.56,
        "clamped max inspector width must shrink left split ratio from default 0.56, got {top_ratio}"
    );

    // Ctrl+N creates a new conversation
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
            .shell()
            .conversations()
            .len(),
        1
    );

    // Toast auto-dismiss: native NanaUI ToastStack expires after 4s for info and stays sticky for danger
    let dismissals = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    app.execute_slash_command(WindowId::PRIMARY, document.context_mut(), None, "/plan")
        .expect("slash plan");
    document.flush(viewport, &mut shaper).expect("layout toast");
    let toast_entity = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.shell().toast_visible().get_untracked());
        let entity = *session
            .active_toasts
            .last()
            .expect("active toast entity in ToastStack");
        let (tone, timeout) = document
            .context()
            .read(entity, |toast| (toast.tone, toast.timeout))
            .expect("read toast");
        assert_eq!(tone, nana_ui::runtime::ToastTone::Info);
        assert_eq!(timeout, Some(Duration::from_secs(4)));
        assert!(
            document
                .context()
                .world()
                .is_overlay_reachable(entity.stable_id())
        );
        entity
    };
    let dismissals_count = std::sync::Arc::clone(&dismissals);
    document
        .context_mut()
        .on(
            toast_entity,
            move |_, _: &nana_ui::runtime::ToastDismissed, _| {
                dismissals_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            },
        )
        .expect("subscribe ToastDismissed");
    // First frame starts the NanaUI toast timer; 6s later it fires ToastDismissed.
    document
        .context_mut()
        .advance_animations(Duration::from_secs(1));
    assert_eq!(dismissals.load(std::sync::atomic::Ordering::SeqCst), 0);
    document
        .context_mut()
        .advance_animations(Duration::from_secs(6));
    assert_eq!(dismissals.load(std::sync::atomic::Ordering::SeqCst), 1);
    app.dismiss_toast(WindowId::PRIMARY, document.context_mut())
        .expect("dismiss toast");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(!session.store.shell().toast_visible().get_untracked());
        assert!(session.active_toasts.is_empty());
    }

    // Danger toast stays sticky with timeout == None
    let err = crate::app::DesktopError::Harness(lilia_harness::HarnessError::Agent(String::from(
        "critical failure",
    )));
    app.record_error_status(WindowId::PRIMARY, document.context_mut(), &err);
    let danger_entity = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.shell().toast_visible().get_untracked());
        let entity = *session
            .active_toasts
            .last()
            .expect("danger toast entity in ToastStack");
        let (tone, timeout) = document
            .context()
            .read(entity, |toast| (toast.tone, toast.timeout))
            .expect("read toast");
        assert_eq!(tone, nana_ui::runtime::ToastTone::Danger);
        assert_eq!(timeout, None);
        entity
    };
    let dismissals_danger = std::sync::Arc::clone(&dismissals);
    document
        .context_mut()
        .on(
            danger_entity,
            move |_, _: &nana_ui::runtime::ToastDismissed, _| {
                dismissals_danger.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            },
        )
        .expect("subscribe danger ToastDismissed");
    document
        .context_mut()
        .advance_animations(Duration::from_secs(20));
    assert_eq!(dismissals.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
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
            .shell()
            .toast_visible()
            .get_untracked()
    );

    // Destructive actions go through ConfirmDialog overlay; Escape cancels safely, Confirm deletes
    let explicit_proj = home.path().join("explicit-confirm-proj");
    std::fs::create_dir_all(&explicit_proj).expect("mkdir explicit proj");
    app.open_project_folder(
        WindowId::PRIMARY,
        document.context_mut(),
        explicit_proj.to_str().expect("utf8 path"),
    )
    .expect("open explicit proj");
    let active_project_id = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .shell()
        .active_project_id()
        .get_untracked();
    assert!(!active_project_id.is_empty());
    let initial_projects = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .shell()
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
        assert!(session.store.shell().confirm_open().get_untracked());
        assert!(session.store.shell().confirm_danger().get_untracked());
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
        assert!(!session.store.shell().confirm_open().get_untracked());
        assert_eq!(session.store.shell().projects().len(), initial_projects);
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
        assert!(!session.store.shell().confirm_open().get_untracked());
        assert_eq!(session.store.shell().projects().len(), initial_projects - 1);
    }
}

#[test]
fn m10_target_registry_and_split_inspector_targets() {
    use crate::store::WorkbenchTab;

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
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
    app.select_tab(
        WindowId::PRIMARY,
        document.context_mut(),
        WorkbenchTab::Diff,
    )
    .expect("select diff tab");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout");

    let session = app.window_session(WindowId::PRIMARY).expect("session");
    assert!(session.store.shell().inspector_visible().get_untracked());

    let targets = crate::agent_debug::live_snapshot_targets_for_window(
        &session.targets,
        document.context().world(),
    );
    let has_target = |id: &str| targets.iter().any(|t| t.id == id);
    let node_bound = |id: &str| {
        targets
            .iter()
            .find(|t| t.id == id)
            .and_then(|t| t.node_id.as_ref())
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

    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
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
        let skills = session
            .store
            .conversation()
            .composer()
            .discovered_skills()
            .get_untracked();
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
        let list = session
            .store
            .conversation()
            .composer()
            .composer_attachments()
            .get_untracked();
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
            .conversation()
            .composer()
            .composer_attachments()
            .len(),
        0
    );

    // 3. Pasting a clipboard PNG or copied files persists them as composer attachments
    let clipboard = crate::clipboard::host();
    let clip_png = super::write_sample_png(
        &workspace.path().join("clip.png"),
        2,
        2,
        &[
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ],
    );
    let mut image_transfer = nana_ui_platform::DataTransfer::external();
    image_transfer
        .set_png(clip_png.clone())
        .expect("png transfer");
    nana_ui_platform::write_shared_clipboard_transfer(&clipboard, &image_transfer)
        .expect("seed clipboard png");
    assert!(
        app.paste_clipboard_attachments(WindowId::PRIMARY, document.context_mut())
            .expect("paste clipboard png")
    );
    let store = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store;
    let pasted = store
        .conversation()
        .composer()
        .composer_attachments()
        .get_untracked();
    assert_eq!(pasted.len(), 1);
    assert!(pasted[0].is_image);
    assert_eq!(pasted[0].mime_type, "image/png");
    assert_eq!(pasted[0].width, Some(2));
    assert_eq!(pasted[0].height, Some(2));
    assert!(pasted[0].stored_path.contains("attachments"));
    assert_eq!(
        std::fs::read(&pasted[0].stored_path).expect("read pasted png"),
        clip_png
    );

    let file_transfer = nana_ui_platform::DataTransfer::from_files(
        nana_ui_platform::TransferOrigin::External,
        &[workspace.path().join("README.md")],
    );
    nana_ui_platform::write_shared_clipboard_transfer(&clipboard, &file_transfer)
        .expect("seed clipboard files");
    assert!(
        app.paste_clipboard_attachments(WindowId::PRIMARY, document.context_mut())
            .expect("paste clipboard files")
    );
    let pasted = store
        .conversation()
        .composer()
        .composer_attachments()
        .get_untracked();
    assert_eq!(pasted.len(), 2);
    assert_eq!(pasted[1].filename, "README.md");
    for row in pasted {
        app.remove_composer_attachment(WindowId::PRIMARY, document.context_mut(), &row.id)
            .expect("remove pasted attachment");
    }

    // 4. @file fuzzy autocomplete & selection inserts @path without duplicating into attachments
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .conversation()
            .composer()
            .draft_prompt()
            .set(String::from("Please review @eng"));
        let files = session
            .store
            .tools()
            .files()
            .workspace_files()
            .get_untracked();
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
        let draft = session
            .store
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked();
        assert_eq!(draft, "Please review @src/engine.rs ");
        assert!(
            !session
                .store
                .conversation()
                .composer()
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
    assert!(
        crate::store::effective_mode(
            app.window_session(WindowId::PRIMARY)
                .expect("session")
                .store
        )
        .is_builtin(LiliaMode::Code)
    );

    let cleared = app
        .execute_slash_command(WindowId::PRIMARY, document.context_mut(), None, "/clear")
        .expect("slash clear");
    assert!(cleared);
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .conversations()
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

    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1304).expect("valid doc id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");

    // 1. CLI / single-instance LaunchRequest opens project, switches mode, creates titled conversation
    app.apply_launch_request(
        WindowId::PRIMARY,
        document.context_mut(),
        LaunchRequest {
            project_path: Some(workspace.path().to_path_buf()),
            mode: Some(String::from("code")),
            new_conversation_title: Some(String::from("CLI Handoff Task")),
            prompt: None,
            import_legacy_path: None,
        },
    )
    .expect("apply launch request");
    document.flush(viewport, &mut shaper).expect("layout");
    assert_eq!(app.harness().active_mode(), LiliaMode::Code);
    let initial_conversation_id = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let conversations = session.store.shell().conversations().get_untracked();
        assert!(conversations.iter().any(|t| t.title == "CLI Handoff Task"));
        session
            .store
            .shell()
            .active_conversation_id()
            .get_untracked()
    };
    assert!(!initial_conversation_id.is_empty());

    // 2. Plan Mode toggle updates both store and harness conversation state
    app.toggle_plan_mode(WindowId::PRIMARY, document.context_mut())
        .expect("enable plan mode");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            session
                .store
                .conversation()
                .composer()
                .plan_mode_enabled()
                .get_untracked()
        );
        let tid = lilia_contracts::ConversationId::new(&initial_conversation_id).expect("task id");
        assert!(app.harness().is_conversation_plan_mode(&tid));
    }
    app.toggle_plan_mode(WindowId::PRIMARY, document.context_mut())
        .expect("disable plan mode");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            !session
                .store
                .conversation()
                .composer()
                .plan_mode_enabled()
                .get_untracked()
        );
        let tid = lilia_contracts::ConversationId::new(&initial_conversation_id).expect("task id");
        assert!(!app.harness().is_conversation_plan_mode(&tid));
    }

    // 3. Fork creates a new branch conversation and switches active conversation; compact runs cleanly
    app.fork_conversation_at_turn(WindowId::PRIMARY, document.context_mut(), None)
        .expect("fork task");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let forked_id = session
            .store
            .shell()
            .active_conversation_id()
            .get_untracked();
        assert_ne!(forked_id, initial_conversation_id);
        assert!(session.store.shell().conversations().len() >= 2);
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
        session
            .store
            .conversation()
            .interactions()
            .pending_ask_users()
            .set(ask_rows);
        session
            .store
            .conversation()
            .interactions()
            .pending_plan_reviews()
            .set(plan_rows);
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
        let selected = session
            .store
            .conversation()
            .interactions()
            .ask_user_selected()
            .get_untracked();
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
    super::use_in_memory_credentials();
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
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
        session
            .store
            .settings()
            .draft_mcp_name()
            .set(String::from("fs-local"));
        session
            .store
            .settings()
            .draft_mcp_transport()
            .set(String::from("stdio"));
        session
            .store
            .settings()
            .draft_mcp_command()
            .set(String::from("npx"));
        session
            .store
            .settings()
            .draft_mcp_args()
            .set(String::from("-y @modelcontextprotocol/server-filesystem"));
    }
    app.save_mcp_server(WindowId::PRIMARY, document.context_mut())
        .expect("save mcp server");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let list = session.store.settings().mcp_servers().get_untracked();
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
        assert!(!session.store.settings().mcp_servers().get_untracked()[0].enabled);
    }
    app.edit_mcp_server_in_scope(
        WindowId::PRIMARY,
        document.context_mut(),
        "fs-local",
        "global",
    )
    .expect("edit mcp server");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.settings().draft_mcp_name().get_untracked(),
            "fs-local"
        );
        assert_eq!(
            session.store.settings().draft_mcp_command().get_untracked(),
            "npx"
        );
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
            .settings()
            .mcp_servers()
            .len(),
        0
    );

    // 2. Lifecycle Hook rule CRUD persisted via HookConfigStore
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .settings()
            .draft_hook_id()
            .set(String::from("audit-terminal"));
        session
            .store
            .settings()
            .draft_hook_event()
            .set(String::from("PreToolUse"));
        session
            .store
            .settings()
            .draft_hook_matcher()
            .set(String::from("terminal.*"));
        session
            .store
            .settings()
            .draft_hook_command()
            .set(String::from("echo"));
        session
            .store
            .settings()
            .draft_hook_args()
            .set(String::from("checked"));
    }
    app.save_hook_rule(WindowId::PRIMARY, document.context_mut())
        .expect("save hook rule");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let rules = session.store.settings().hook_rules().get_untracked();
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
            .settings()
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
            .settings()
            .hook_rules()
            .len(),
        0
    );

    // 3. Global Skill create, discover, invoke in composer, delete
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .settings()
            .draft_skill_name()
            .set(String::from("release-check"));
        session
            .store
            .settings()
            .draft_skill_description()
            .set(String::from("检查发布前所有门禁"));
        session
            .store
            .settings()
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
            session.store.shell().active_tab().get_untracked(),
            crate::store::WorkbenchTab::Conversation
        );
        assert_eq!(
            session
                .store
                .conversation()
                .composer()
                .draft_prompt()
                .get_untracked(),
            "/release-check "
        );
    }
    app.delete_global_skill_action(WindowId::PRIMARY, document.context_mut(), "release-check")
        .expect("delete skill");
    assert!(!home.path().join("skills").join("release-check").exists());

    // 4. Web Search config save (no plaintext API key persisted in web.json)
    app.window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .settings()
        .capabilities_subtab()
        .set(String::from("web_search"));
    app.select_settings_section(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::SettingsSection::Capabilities,
    )
    .expect("open web search settings");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .settings()
            .web_search_provider()
            .set(String::from("tavily"));
        session
            .store
            .settings()
            .web_search_endpoint()
            .set(String::from("https://api.tavily.com/search"));
        session
            .store
            .settings()
            .web_search_max_results()
            .set(String::from("7"));
        session
            .store
            .settings()
            .web_search_api_key()
            .set(String::new());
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

    // Flush unified Settings sections for Capabilities, Permissions, and Advanced subtabs cleanly
    for (section, cap_sub, adv_sub) in [
        (crate::store::SettingsSection::Permissions, None, None),
        (
            crate::store::SettingsSection::Capabilities,
            Some("mcp"),
            None,
        ),
        (
            crate::store::SettingsSection::Capabilities,
            Some("skills"),
            None,
        ),
        (crate::store::SettingsSection::Advanced, None, Some("hooks")),
        (
            crate::store::SettingsSection::Advanced,
            None,
            Some("extensions"),
        ),
    ] {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        if let Some(sub) = cap_sub {
            store.settings().capabilities_subtab().set(sub.to_owned());
        }
        if let Some(sub) = adv_sub {
            store.settings().advanced_subtab().set(sub.to_owned());
        }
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

    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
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
            .tools()
            .files()
            .draft_new_file_path()
            .set(String::from("src/demo.rs"));
    }
    app.create_workspace_file(WindowId::PRIMARY, document.context_mut())
        .expect("create file");
    assert!(workspace.path().join("src/demo.rs").is_file());
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session
                .store
                .tools()
                .files()
                .selected_file_path()
                .get_untracked(),
            "src/demo.rs"
        );
        assert_eq!(
            session
                .store
                .tools()
                .files()
                .selected_file_language()
                .get_untracked(),
            "rust"
        );
        assert!(
            !session
                .store
                .tools()
                .files()
                .selected_file_readonly()
                .get_untracked()
        );
        session
            .store
            .tools()
            .files()
            .selected_file_content()
            .set(String::from("pub fn answer() -> u32 { 42 }\n"));
    }
    app.mark_workspace_file_dirty(WindowId::PRIMARY, document.context_mut())
        .expect("mark dirty");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tools()
            .files()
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
            .tools()
            .files()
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
            .tools()
            .files()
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

    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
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
        let unstaged = session.store.tools().git().diff_files().get_untracked();
        assert_eq!(unstaged.len(), 1);
        assert_eq!(unstaged[0].hunk_count, 2);
        assert!(session.store.tools().git().staged_diff_files().is_empty());
    }

    // Stage hunk 0 only -> 1 staged hunk + 1 unstaged hunk
    app.git_stage_hunk(WindowId::PRIMARY, document.context_mut(), "sample.txt", 0)
        .expect("stage hunk 0");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session
                .store
                .tools()
                .git()
                .staged_diff_files()
                .get_untracked()[0]
                .hunk_count,
            1
        );
        assert_eq!(
            session.store.tools().git().diff_files().get_untracked()[0].hunk_count,
            1
        );
    }

    // Revert remaining unstaged hunk 0 -> unstaged becomes empty, staged stays 1 hunk
    app.git_revert_hunk(WindowId::PRIMARY, document.context_mut(), "sample.txt", 0)
        .expect("revert remaining hunk");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.tools().git().diff_files().is_empty());
        assert_eq!(
            session
                .store
                .tools()
                .git()
                .staged_diff_files()
                .get_untracked()[0]
                .hunk_count,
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
            .tools()
            .git()
            .draft_commit_message()
            .set(String::from("apply hunk 0 change"));
    }
    app.git_commit_changes(WindowId::PRIMARY, document.context_mut())
        .expect("commit");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(session.store.tools().git().git_entries().is_empty());
        assert!(session.store.tools().git().staged_diff_files().is_empty());
        assert_eq!(
            session
                .store
                .tools()
                .git()
                .draft_commit_message()
                .get_untracked(),
            ""
        );
    }
    document.flush(viewport, &mut shaper).expect("layout");
}

#[test]
fn m9_dual_track_terminal_pty_spawn_echo_resize_close_and_agent_cancel() {
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    let runtime = super::open_runtime(home.path(), LiliaMode::Code).expect("open");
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

    let auto_id = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(session.store.tools().terminal().pty_tabs().len(), 1);
        session
            .store
            .tools()
            .terminal()
            .active_pty_id()
            .get_untracked()
    };

    // Spawn a second real persistent interactive ConPTY tab
    let sid = app
        .pty_spawn_tab(WindowId::PRIMARY, document.context_mut(), None)
        .expect("spawn pty tab");
    assert!(!sid.is_empty());
    assert_ne!(sid, auto_id);
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(session.store.tools().terminal().pty_tabs().len(), 2);
        assert_eq!(
            session
                .store
                .tools()
                .terminal()
                .active_pty_id()
                .get_untracked(),
            sid
        );
    }
    app.pty_send_input(
        WindowId::PRIMARY,
        document.context_mut(),
        &sid,
        b"echo LILIA_DESKTOP_PTY_OK\r\n",
    )
    .expect("send command");

    // Poll TerminalGridSnapshot until shell echoes marker
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
    let mut saw_echo = false;
    while std::time::Instant::now() < deadline {
        app.pty_refresh_output(WindowId::PRIMARY, document.context_mut(), &sid)
            .expect("refresh pty");
        let snapshot = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tools()
            .terminal()
            .pty_screen()
            .get_untracked();
        let out = crate::store::terminal_snapshot_plain_text(&snapshot);
        if out.contains("LILIA_DESKTOP_PTY_OK") {
            saw_echo = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(80));
    }
    assert!(saw_echo, "interactive PTY must echo command output");

    // Verify lilia-contracts TerminalGridSnapshot -> NanaUI TerminalScreen mapping & TerminalView layout flush
    let grid = super::sample_grid_snapshot(
        80,
        20,
        &[(
            0,
            0,
            "PASS LILIA_DESKTOP_PTY_OK",
            lilia_contracts::TerminalCellColor::Indexed(2),
        )],
    );
    let screen = crate::panels::terminal_view::grid_snapshot_to_terminal_screen(
        &grid,
        nana_ui::theme::ThemeAppearance::Dark,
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
    app.pty_close_tab(WindowId::PRIMARY, document.context_mut(), &auto_id)
        .expect("close auto pty tab");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tools()
            .terminal()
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
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1404).expect("doc id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount");

    // 1. Memories CRUD
    app.window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .settings()
        .memory_auto_subtab()
        .set(String::from("memories"));
    app.select_settings_section(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::SettingsSection::MemoryAutomations,
    )
    .expect("memories section");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .settings()
            .draft_memory_title()
            .set(String::from("UI 视觉规范"));
        session
            .store
            .settings()
            .draft_memory_content()
            .set(String::from(
                "所有边框必须使用 outline 或 border(role, width)",
            ));
        session
            .store
            .settings()
            .draft_memory_tags()
            .set(String::from("nanaui, layout"));
    }
    app.save_memory_action(WindowId::PRIMARY, document.context_mut())
        .expect("save memory");
    let mem_id = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let list = session.store.settings().memories().get_untracked();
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
            .settings()
            .memories()
            .is_empty()
    );

    // 2. Automations CRUD + toggle + delete
    app.window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .settings()
        .memory_auto_subtab()
        .set(String::from("automations"));
    app.select_settings_section(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::SettingsSection::MemoryAutomations,
    )
    .expect("automations section");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .settings()
            .draft_automation_name()
            .set(String::from("每日巡检"));
        session
            .store
            .settings()
            .draft_automation_prompt()
            .set(String::from("检查工作区测试状态"));
        session
            .store
            .settings()
            .draft_automation_interval_secs()
            .set(String::from("1800"));
    }
    app.save_automation_action(WindowId::PRIMARY, document.context_mut())
        .expect("save automation");
    let auto_id = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let list = session.store.settings().automations().get_untracked();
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
            .settings()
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
            .settings()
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

    app.window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .settings()
        .advanced_subtab()
        .set(String::from("data_import"));
    app.select_settings_section(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::SettingsSection::Advanced,
    )
    .expect("data import section");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        session
            .store
            .settings()
            .draft_legacy_db_path()
            .set(legacy_db.to_string_lossy().into_owned());
    }
    app.preview_legacy_import_action(WindowId::PRIMARY, document.context_mut())
        .expect("preview legacy import");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            session
                .store
                .settings()
                .legacy_preview_ready()
                .get_untracked()
        );
        assert!(
            session
                .store
                .settings()
                .legacy_preview_summary()
                .get_untracked()
                .contains("1 个项目")
        );
        // Preview MUST NOT have auto-imported anything
        assert!(
            !session
                .store
                .shell()
                .projects()
                .get_untracked()
                .iter()
                .any(|p| p.name == "Legacy Project")
        );
        assert_eq!(session.store.shell().projects().len(), 1);
    }
    app.execute_legacy_import_action(WindowId::PRIMARY, document.context_mut())
        .expect("execute legacy import");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            !session
                .store
                .settings()
                .legacy_preview_ready()
                .get_untracked()
        );
        assert!(
            session
                .store
                .shell()
                .projects()
                .get_untracked()
                .iter()
                .any(|p| p.name == "Legacy Project")
        );
        assert!(
            session
                .store
                .shell()
                .conversations()
                .get_untracked()
                .iter()
                .any(|t| t.title == "Migrated Task")
        );
        assert_eq!(session.store.settings().migration_runs().len(), 1);
    }
    let legacy_bytes_after = std::fs::read(&legacy_db).expect("read legacy bytes after");
    assert_eq!(
        legacy_bytes_before, legacy_bytes_after,
        "legacy database file must remain strictly untouched"
    );

    // 4. System Tray headless lifecycle + TrayEvent window command routing
    app.start_system_tray(WindowId::PRIMARY, None, true);
    let hide_cmds = app
        .handle_tray_event(
            WindowId::PRIMARY,
            document.context_mut(),
            crate::app::tray::TrayEvent::HideWindow,
        )
        .expect("tray hide");
    assert_eq!(hide_cmds.len(), 2);
    let show_cmds = app
        .handle_tray_event(
            WindowId::PRIMARY,
            document.context_mut(),
            crate::app::tray::TrayEvent::ShowWindow,
        )
        .expect("tray show");
    assert_eq!(show_cmds.len(), 3);
    let _ = app
        .handle_tray_event(
            WindowId::PRIMARY,
            document.context_mut(),
            crate::app::tray::TrayEvent::ToggleKeepAwake,
        )
        .expect("tray keep awake");
    assert!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .remote_keep_awake()
            .get_untracked()
    );
    let keep_awake_checked = app.tray_menu().into_iter().find_map(|entry| match entry {
        nana_ui::MenuEntry::Item { id, checked, .. }
            if crate::app::tray::TrayEvent::from_menu_id(id)
                == Some(crate::app::tray::TrayEvent::ToggleKeepAwake) =>
        {
            Some(checked)
        }
        _ => None,
    });
    assert_eq!(keep_awake_checked, Some(true));
    let quit_cmds = app
        .handle_tray_event(
            WindowId::PRIMARY,
            document.context_mut(),
            crate::app::tray::TrayEvent::Quit,
        )
        .expect("tray quit");
    assert_eq!(quit_cmds.len(), 1);

    document.flush(viewport, &mut shaper).expect("layout");
}

#[test]
fn m9_browser_host_controls_and_m10_subagent_abort_route_cleanly() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let conversation = runtime
        .create_conversation(None, "Subagent Abort")
        .expect("create task");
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
            .tools()
            .browser()
            .browser_address_input()
            .set(String::from("https://example.org"));
    }
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tools()
            .browser()
            .browser_address_input()
            .get_untracked(),
        "https://example.org"
    );
    let scope = lilia_harness::BrowserScope {
        project_id: lilia_contracts::ProjectId::new("proj-test").expect("proj id"),
        conversation_id: lilia_contracts::ConversationId::new("task-test").expect("task id"),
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

    app.dismiss_toast(WindowId::PRIMARY, document.context_mut())
        .expect("dismiss toasts of the browser controls");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .active_conversation_id()
            .get_untracked(),
        conversation.id.as_str()
    );
    app.abort_subagent(WindowId::PRIMARY, document.context_mut(), "sub-nonexistent")
        .expect("abort nonexistent subagent gracefully");
    {
        let shell = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell();
        assert!(
            shell.toast_visible().get_untracked(),
            "aborting a subagent must surface visible feedback toast"
        );
        assert!(
            shell
                .toast_message()
                .get_untracked()
                .contains("sub-nonexistent")
        );
    }
    document.flush(viewport, &mut shaper).expect("layout");
}

#[test]
fn consolidation_custom_profiles_live_terminal_stream_and_periodic_automation_scheduler() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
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
            .settings()
            .draft_automation_name()
            .set(String::from("hourly-check"));
        store
            .settings()
            .draft_automation_prompt()
            .set(String::from("Check build health"));
        store
            .settings()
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
        .settings()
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
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        let store = session.store;
        assert!(
            store
                .tools()
                .terminal()
                .agent_terminal_running()
                .get_untracked()
        );
        assert_eq!(session.live_terminal_call_id, "call-live-1");
        assert!(
            store
                .tools()
                .terminal()
                .live_terminal_stdout()
                .get_untracked()
                .contains("running cargo test...")
        );
        assert!(
            store
                .tools()
                .terminal()
                .live_terminal_stderr()
                .get_untracked()
                .contains("warning: unused variable")
        );
        assert_eq!(
            store
                .tools()
                .terminal()
                .live_terminal_elapsed_ms()
                .get_untracked(),
            260
        );
        store
            .tools()
            .terminal()
            .terminal_subtab()
            .set(String::from("agent"));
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
    app.window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .settings()
        .advanced_subtab()
        .set(String::from("profiles"));
    app.select_settings_section(
        WindowId::PRIMARY,
        document.context_mut(),
        crate::store::SettingsSection::Advanced,
    )
    .expect("profiles section");
    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        store
            .settings()
            .draft_profile_name()
            .set(String::from("rust-reviewer"));
        store
            .settings()
            .draft_profile_base_mode()
            .set(String::from("code"));
        store
            .settings()
            .draft_profile_model_id()
            .set(String::from("gpt-4o-mini"));
        store
            .settings()
            .draft_profile_instructions()
            .set(String::from(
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
        let rows = store
            .conversation()
            .composer()
            .custom_profiles()
            .get_untracked();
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
        assert_eq!(
            store
                .conversation()
                .composer()
                .active_profile_name()
                .get_untracked(),
            "rust-reviewer"
        );
        assert_eq!(
            store
                .conversation()
                .composer()
                .active_mode()
                .get_untracked(),
            "code"
        );
        assert!(
            store
                .conversation()
                .composer()
                .custom_profiles()
                .get_untracked()[0]
                .is_active
        );
    }
    app.edit_custom_profile_action(WindowId::PRIMARY, document.context_mut(), "rust-reviewer")
        .expect("edit custom profile");
    assert_eq!(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .settings()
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
            .conversation()
            .composer()
            .custom_profiles()
            .get_untracked()
            .is_empty()
    );
}

#[test]
fn settings_wave2_permissions_and_custom_profile_extended_fields() {
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    runtime.set_active_workspace_root(Some(workspace.path().to_path_buf()));
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1391).expect("valid doc id");
    let mut document = RuntimeDocument::new(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");

    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        let settings = store.settings();
        settings
            .draft_permission_tool()
            .set(String::from("terminal.exec"));
        settings
            .draft_permission_command_prefix()
            .set(String::from("cargo test"));
        settings
            .draft_permission_path_glob()
            .set(String::from("crates/**"));
        settings
            .draft_permission_action()
            .set(String::from("allow"));
        settings.draft_permission_enabled().set(true);
    }
    app.add_permission_rule_action(WindowId::PRIMARY, document.context_mut())
        .expect("add rule");
    let rule_id = {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        let rules = store.settings().permission_rules().get_untracked();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].tool_pattern, "terminal.exec");
        assert_eq!(rules[0].command_prefix, "cargo test");
        assert_eq!(rules[0].path_glob, "crates/**");
        assert!(rules[0].enabled);
        rules[0].id.clone()
    };

    app.edit_permission_rule_action(WindowId::PRIMARY, document.context_mut(), &rule_id)
        .expect("edit rule");
    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        let settings = store.settings();
        assert_eq!(
            settings.draft_editing_permission_rule_id().get_untracked(),
            rule_id
        );
        assert_eq!(
            settings.draft_permission_command_prefix().get_untracked(),
            "cargo test"
        );
        assert_eq!(
            settings.draft_permission_path_glob().get_untracked(),
            "crates/**"
        );
        settings
            .draft_permission_command_prefix()
            .set(String::from("cargo clippy"));
    }
    app.add_permission_rule_action(WindowId::PRIMARY, document.context_mut())
        .expect("save edited rule");
    app.toggle_permission_rule_action(WindowId::PRIMARY, document.context_mut(), &rule_id, false)
        .expect("disable rule");
    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        let rules = store.settings().permission_rules().get_untracked();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].command_prefix, "cargo clippy");
        assert_eq!(rules[0].path_glob, "crates/**");
        assert!(!rules[0].enabled);
    }

    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        let settings = store.settings();
        settings.draft_profile_name().set(String::from("ops-guard"));
        settings.draft_profile_base_mode().set(String::from("code"));
        settings
            .draft_profile_model_id()
            .set(String::from("gpt-4o"));
        settings
            .draft_profile_instructions()
            .set(String::from("Prefer minimal patches."));
        settings
            .draft_profile_tool_allowlist()
            .set(String::from("fs.read, fs.write"));
        settings
            .draft_profile_context_providers()
            .set(String::from("workspace, git"));
        settings.draft_profile_max_steps().set(String::from("18"));
        settings
            .draft_profile_default_permission_mode()
            .set(String::from("auto_edit"));
    }
    app.save_custom_profile_action(WindowId::PRIMARY, document.context_mut())
        .expect("save expanded custom profile");
    app.edit_custom_profile_action(WindowId::PRIMARY, document.context_mut(), "ops-guard")
        .expect("edit expanded custom profile");
    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        let settings = store.settings();
        assert_eq!(
            settings.draft_profile_tool_allowlist().get_untracked(),
            "fs.read, fs.write"
        );
        assert_eq!(
            settings.draft_profile_context_providers().get_untracked(),
            "workspace, git"
        );
        assert_eq!(settings.draft_profile_max_steps().get_untracked(), "18");
        assert_eq!(
            settings
                .draft_profile_default_permission_mode()
                .get_untracked(),
            "auto_edit"
        );
        let extras = settings.custom_profile_extras().get_untracked();
        let extra = extras.get("ops-guard").expect("profile extra");
        assert_eq!(extra.max_steps_label, "最多 18 步");
        assert!(extra.tool_allowlist_summary.contains("fs.read"));
    }
}

#[test]
fn settings_wave2_memory_conversation_scope_and_project_filter() {
    use lilia_harness::{MemoryScope, MemorySource, SaveMemoryInput};

    for stored in ["conversation", "task"] {
        assert_eq!(crate::panels::settings::scope_label_zh(stored), "任务");
    }
    assert_eq!(
        crate::panels::settings::scope_label_zh("project"),
        "当前项目"
    );
    assert_eq!(crate::panels::settings::scope_label_zh("global"), "全局");

    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    let other_workspace = tempfile::tempdir().expect("other workspace");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let project_a = runtime
        .create_project("Project A", Some(&workspace.path().to_string_lossy()))
        .expect("project a");
    let project_b = runtime
        .create_project("Project B", Some(&other_workspace.path().to_string_lossy()))
        .expect("project b");
    let conversation_a = runtime
        .create_conversation(Some(&project_a.id), "Task A")
        .expect("task a");
    runtime.set_active_workspace_root(Some(workspace.path().to_path_buf()));

    let global_mem = runtime
        .save_memory(SaveMemoryInput {
            id: None,
            scope: MemoryScope::Global,
            project_id: None,
            conversation_id: None,
            title: String::from("global note"),
            content: String::from("global body"),
            tags: Vec::new(),
            source: MemorySource::default(),
        })
        .expect("global memory");
    let proj_a_mem = runtime
        .save_memory(SaveMemoryInput {
            id: None,
            scope: MemoryScope::Project,
            project_id: Some(project_a.id.to_string()),
            conversation_id: None,
            title: String::from("proj a note"),
            content: String::from("proj a body"),
            tags: Vec::new(),
            source: MemorySource::default(),
        })
        .expect("proj a memory");
    let proj_b_mem = runtime
        .save_memory(SaveMemoryInput {
            id: None,
            scope: MemoryScope::Project,
            project_id: Some(project_b.id.to_string()),
            conversation_id: None,
            title: String::from("proj b note"),
            content: String::from("proj b body"),
            tags: Vec::new(),
            source: MemorySource::default(),
        })
        .expect("proj b memory");

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1392).expect("valid doc id");
    let mut document = RuntimeDocument::new(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");

    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        store
            .shell()
            .active_project_id()
            .set(project_a.id.to_string());
        store
            .shell()
            .active_conversation_id()
            .set(conversation_a.id.to_string());
        store
            .settings()
            .draft_memory_scope()
            .set(String::from("conversation"));
        store
            .settings()
            .draft_memory_title()
            .set(String::from("task note"));
        store
            .settings()
            .draft_memory_content()
            .set(String::from("remember current task constraint"));
    }
    app.save_memory_action(WindowId::PRIMARY, document.context_mut())
        .expect("save task memory");
    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        app.sync_active_project_memory_ids(store);
        let active_ids = store.settings().active_project_memory_ids().get_untracked();
        assert!(active_ids.contains(&proj_a_mem.id));
        assert!(!active_ids.contains(&proj_b_mem.id));
        assert!(!active_ids.contains(&global_mem.id));

        let memories = store.settings().memories().get_untracked();
        assert!(
            memories
                .iter()
                .any(|m| m.title == "task note" && m.scope == "conversation")
        );
        let shown = |scope: MemoryScope, project: Option<&[String]>, search: &str| {
            let mut titles = memories
                .iter()
                .filter(|row| {
                    crate::panels::settings::memory_matches_filter(
                        row,
                        scope.as_str(),
                        project,
                        search,
                    )
                })
                .map(|row| row.title.as_str())
                .collect::<Vec<_>>();
            titles.sort_unstable();
            titles
        };
        let project = Some(&active_ids[..]);
        assert_eq!(shown(MemoryScope::Conversation, project, ""), ["task note"]);
        assert_eq!(shown(MemoryScope::Global, project, ""), ["global note"]);
        assert!(shown(MemoryScope::Project, project, "").contains(&"proj a note"));
        assert!(!shown(MemoryScope::Project, project, "").contains(&"proj b note"));
        assert!(shown(MemoryScope::Project, None, "").is_empty());
        assert_eq!(
            shown(MemoryScope::Conversation, project, " CONSTRAINT "),
            ["task note"]
        );
        assert!(shown(MemoryScope::Conversation, project, "body").is_empty());
    }
}

#[test]
fn settings_wave2_skills_toggle_warnings_scope_delete_and_frontmatter() {
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let project = runtime
        .create_project("Skill Workspace", Some(&workspace.path().to_string_lossy()))
        .expect("create project");
    runtime.set_active_workspace_root(Some(workspace.path().to_path_buf()));

    let global_skill_dir = home.path().join("skills").join("review-skill");
    std::fs::create_dir_all(&global_skill_dir).expect("create global skill dir");
    std::fs::write(
        global_skill_dir.join("SKILL.md"),
        "---\nname: review-skill\ndescription: Global review\nallowed-tools: [fs.read, fs.grep]\ndisable-model-invocation: true\n---\n\nOriginal global body.\n",
    )
    .expect("write global skill");

    let ws_skill_dir = workspace
        .path()
        .join(".lilia")
        .join("skills")
        .join("review-skill");
    std::fs::create_dir_all(&ws_skill_dir).expect("create workspace skill dir");
    std::fs::write(
        ws_skill_dir.join("SKILL.md"),
        "---\nname: review-skill\ndescription: Workspace review\n---\n\nWorkspace body.\n",
    )
    .expect("write workspace skill");

    let broken_skill_dir = workspace
        .path()
        .join(".lilia")
        .join("skills")
        .join("broken-skill");
    std::fs::create_dir_all(&broken_skill_dir).expect("create broken skill dir");
    std::fs::write(
        broken_skill_dir.join("SKILL.md"),
        "not valid skill markdown without frontmatter\n",
    )
    .expect("write broken skill");

    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1393).expect("valid doc id");
    let mut document = RuntimeDocument::new(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");

    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        store
            .shell()
            .active_project_id()
            .set(project.id.to_string());
    }
    app.sync_extensions_config(
        app.window_session(WindowId::PRIMARY)
            .expect("session")
            .store,
    )
    .expect("sync extensions config");
    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        let warnings = store.settings().skill_warnings().get_untracked();
        assert!(!warnings.is_empty());
        let details = store.settings().skill_details().get_untracked();
        assert!(
            details
                .iter()
                .any(|s| s.name == "review-skill" && s.enabled)
        );
    }

    app.toggle_skill_enabled_action(
        WindowId::PRIMARY,
        document.context_mut(),
        "review-skill",
        false,
    )
    .expect("disable skill");
    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        let details = store.settings().skill_details().get_untracked();
        assert!(
            details
                .iter()
                .any(|s| s.name == "review-skill" && !s.enabled)
        );
        assert!(
            !store
                .conversation()
                .composer()
                .discovered_skills()
                .get_untracked()
                .iter()
                .any(|s| s.name == "review-skill")
        );
    }

    app.delete_skill_in_scope_action(
        WindowId::PRIMARY,
        document.context_mut(),
        "review-skill",
        "workspace",
    )
    .expect("delete workspace skill only");
    assert!(!ws_skill_dir.exists());
    assert!(global_skill_dir.join("SKILL.md").exists());

    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        let settings = store.settings();
        settings
            .draft_editing_skill_name()
            .set(String::from("review-skill"));
        settings
            .draft_editing_skill_scope()
            .set(String::from("global"));
        settings.draft_skill_scope().set(String::from("global"));
        settings
            .draft_skill_name()
            .set(String::from("review-skill"));
        settings
            .draft_skill_description()
            .set(String::from("Updated global review"));
        settings
            .draft_skill_body()
            .set(String::from("Updated global body."));
    }
    app.create_global_skill_action(WindowId::PRIMARY, document.context_mut())
        .expect("update global skill");
    let updated_skill_md =
        std::fs::read_to_string(global_skill_dir.join("SKILL.md")).expect("read updated SKILL.md");
    assert!(updated_skill_md.contains("allowed-tools"));
    assert!(updated_skill_md.contains("disable-model-invocation: true"));
    assert!(updated_skill_md.contains("Updated global body."));
}

#[test]
fn settings_wave2_hooks_dry_run_and_scope_update_no_duplicate() {
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let project = runtime
        .create_project("Hook Workspace", Some(&workspace.path().to_string_lossy()))
        .expect("create project");
    runtime.set_active_workspace_root(Some(workspace.path().to_path_buf()));
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1394).expect("valid doc id");
    let mut document = RuntimeDocument::new(doc_id);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");

    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        store
            .shell()
            .active_project_id()
            .set(project.id.to_string());
        let settings = store.settings();
        settings.draft_hook_id().set(String::from("deploy-guard"));
        settings
            .draft_hook_event()
            .set(String::from("UserPromptSubmit"));
        settings
            .draft_hook_matcher_kind()
            .set(String::from("regex"));
        settings.draft_hook_matcher().set(String::from("^deploy.*"));
        settings.draft_hook_command().set(String::from("echo ok"));
        settings.draft_hook_timeout_ms().set(String::from("4500"));
        settings.draft_hook_scope().set(String::from("global"));
    }
    app.save_hook_rule(WindowId::PRIMARY, document.context_mut())
        .expect("save hook");
    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        let rules = store.settings().hook_rules().get_untracked();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].event, "UserPromptSubmit");
        let extras = store.settings().hook_extras().get_untracked();
        let extra = extras.get("global::deploy-guard").expect("hook extra");
        assert_eq!(extra.matcher_kind, "regex");
        assert_eq!(extra.timeout_ms, 4500);
    }
    app.edit_hook_rule(
        WindowId::PRIMARY,
        document.context_mut(),
        "deploy-guard",
        "global",
    )
    .expect("edit hook");
    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        store
            .settings()
            .draft_hook_test_tool()
            .set(String::from("deploy-prod"));
    }
    app.test_hook_dry_run_action(WindowId::PRIMARY, document.context_mut())
        .expect("dry run hook");
    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        assert!(store.settings().hook_dry_run_ok().get_untracked());
        let output = store.settings().hook_dry_run_summary().get_untracked();
        assert!(output.contains("命中"));
        store
            .settings()
            .draft_hook_scope()
            .set(String::from("project"));
    }
    app.save_hook_rule(WindowId::PRIMARY, document.context_mut())
        .expect("move hook scope");
    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        let rules = store.settings().hook_rules().get_untracked();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].scope, "project");
    }
}

#[test]
fn settings_wave2_remote_and_follow_system_theme_actions() {
    use nana_ui::runtime::{AppearanceSection, Entity};
    use nana_ui_platform::SystemAppearance;

    use crate::app::ThemePreference;
    use crate::messages::{DesktopMessage, ShellMsg};
    use crate::store::SettingsSection;

    let home = tempfile::tempdir().expect("temp home");
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");
    let doc_id = DocumentId::new(1395).expect("valid doc id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);
    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");

    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        store
            .settings()
            .draft_remote_pc_name()
            .set(String::from("Studio-PC"));
        store
            .settings()
            .draft_remote_port()
            .set(String::from("48888"));
    }
    app.save_remote_pc_name_action(WindowId::PRIMARY, document.context_mut())
        .expect("save pc name");
    app.save_remote_port_action(WindowId::PRIMARY, document.context_mut())
        .expect("save remote port");
    app.select_settings_section(
        WindowId::PRIMARY,
        document.context_mut(),
        SettingsSection::Appearance,
    )
    .expect("open appearance settings");
    app.set_theme_preference(
        WindowId::PRIMARY,
        document.context_mut(),
        ThemePreference::System,
    )
    .expect("enable follow system theme");
    document.flush(viewport, &mut shaper).expect("layout");
    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        assert_eq!(store.shell().remote_pc_name().get_untracked(), "Studio-PC");
        assert_eq!(
            store.settings().remote_configured_port().get_untracked(),
            48888
        );
        assert_eq!(store.shell().theme_preference().get_untracked(), "system");
    }

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::SystemAppearanceChanged(SystemAppearance::Light)),
    )
    .expect("os light change");
    {
        let store = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        assert_eq!(store.shell().theme_preference().get_untracked(), "system");
        assert_eq!(store.shell().theme_name().get_untracked(), "light");
    }

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::SystemAppearanceChanged(SystemAppearance::Dark)),
    )
    .expect("os dark change");
    document
        .flush(viewport, &mut shaper)
        .expect("layout after os change");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.shell().theme_preference().get_untracked(),
            "system"
        );
        assert_eq!(session.store.shell().theme_name().get_untracked(), "dark");
        let sec_id = session
            .targets
            .mounted_node_id(
                document.context().world(),
                crate::target_ids::SETTINGS_APPEARANCE_SECTION,
            )
            .expect("appearance section mounted");
        let theme_id = document
            .context()
            .read(Entity::<AppearanceSection>::from_stable_id(sec_id), |sec| {
                sec.theme_id.as_str().to_owned()
            })
            .expect("read appearance section");
        assert_eq!(theme_id, "lilia.system");
    }

    app.process_desktop_message(
        WindowId::PRIMARY,
        document.context_mut(),
        None,
        DesktopMessage::from(ShellMsg::SetThemePreference(String::from("light"))),
    )
    .expect("switch to explicit light");
    document
        .flush(viewport, &mut shaper)
        .expect("layout after light");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.shell().theme_preference().get_untracked(),
            "light"
        );
        let sec_id = session
            .targets
            .mounted_node_id(
                document.context().world(),
                crate::target_ids::SETTINGS_APPEARANCE_SECTION,
            )
            .expect("appearance section mounted");
        let theme_id = document
            .context()
            .read(Entity::<AppearanceSection>::from_stable_id(sec_id), |sec| {
                sec.theme_id.as_str().to_owned()
            })
            .expect("read appearance section");
        assert_eq!(theme_id, "nana.light");
    }
}
