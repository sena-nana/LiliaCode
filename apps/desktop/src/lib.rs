pub mod actions;
#[cfg(debug_assertions)]
pub mod agent_debug;
pub mod app;
pub mod panels;
pub mod store;
pub mod target_ids;
pub mod timeline;
pub mod view;

pub use app::LiliaDesktopApp;
pub use view::DesktopMessage;

#[cfg(test)]
mod tests {
    use lilia_harness::{
        AgentMessage, LiliaHarnessRuntime, LiliaMode, LiliaTrajectoryView, PermissionRequest,
        TaskId,
    };
    use nana_ui::NanaTextShaper;
    use nana_ui::runtime::host::RuntimeDocument;
    use nana_ui::runtime::view::{StoreList, StorePath};
    use nana_ui::runtime::{ActionId, DocumentId, KeyContext, LayoutViewport};
    use nana_ui::theme::{ThemeAppearance, builtin_theme_arc};
    use nana_ui_devtools::offscreen::{OffscreenSnapshots, Size, gpu_probe};
    use nana_ui_platform::WindowId;

    use crate::actions::{ACTION_MODE_CODE, ACTION_NEW_TASK, build_action_registry};
    use crate::app::LiliaDesktopApp;
    use crate::store::{WorkbenchStore, WorkbenchStoreStoreFields};
    use crate::view::mount_workbench_view;

    fn sample_permission_request() -> PermissionRequest {
        serde_json::from_value(serde_json::json!({
            "session_id": "sess-1",
            "turn_id": "turn-1",
            "action_id": "act-1",
            "tool": "workspace.write_file",
            "side_effect": "workspace_write",
            "summary": "Write README.md",
            "version": 2
        }))
        .expect("valid permission request")
    }

    fn populated_sample_store() -> WorkbenchStore {
        let mut view = LiliaTrajectoryView::empty("sess-1");
        view.total_events = 3;
        view.last_sequence = Some(3);
        view.metrics.total_events = 3;
        view.metrics.turn_count = 1;
        view.metrics.usage.input_tokens = 250;
        view.metrics.usage.output_tokens = 50;
        view.metrics.usage.total_tokens = 300;
        view.metrics.usage.cache_read_tokens = 200;
        view.metrics.usage.cache_creation_tokens = 40;
        view.metrics.cache_hit_ratio = Some(0.8);
        view.pending_approvals.push(sample_permission_request());

        let messages = vec![
            AgentMessage::user("Update README.md with build instructions"),
            AgentMessage::assistant("Preparing workspace.write_file for README.md."),
        ];

        let mut store = WorkbenchStore::from_persisted(
            LiliaMode::Code,
            &[],
            &[],
            String::from("proj-demo"),
            String::from("task-demo"),
            &messages,
            Some(&view),
            true,
        );
        store.draft_prompt = String::from("Continue refactoring");
        store
    }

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
        let runtime =
            LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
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
        let runtime =
            LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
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
        assert!(err.to_string().contains("provider_unavailable"));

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
                .contains("provider_unavailable")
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
    fn offscreen_snapshots_render_workbench_in_light_and_dark_themes() {
        let probe = gpu_probe();
        assert!(
            probe.available,
            "offscreen GPU adapter unavailable: {}",
            probe.reason.as_deref().unwrap_or("unknown reason")
        );

        let mut snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
        let size = Size::new(1280, 800);
        let mut rendered_frames = Vec::new();

        for (index, appearance) in [ThemeAppearance::Light, ThemeAppearance::Dark]
            .into_iter()
            .enumerate()
        {
            let doc_id = DocumentId::new(1010 + index as u64).expect("valid document id");
            let mut document = RuntimeDocument::new(doc_id);
            document
                .context_mut()
                .set_theme_tokens(builtin_theme_arc(appearance))
                .expect("install builtin theme");
            let mut shaper = NanaTextShaper::default();
            let (_mounted, _store) =
                mount_workbench_view(document.context_mut(), doc_id, populated_sample_store())
                    .expect("mount workbench");

            document.context_mut().flush_reactive().expect("flush");
            document
                .flush(
                    LayoutViewport::new(size.width as f32, size.height as f32),
                    &mut shaper,
                )
                .expect("layout flush");

            let image = snapshots
                .paint_image(document.scene(), size, [0.0, 0.0, 0.0, 1.0], None, None)
                .expect("paint offscreen snapshot");
            let pixels = image.pixels();
            assert_eq!(pixels.len(), (size.width * size.height * 4) as usize);

            let first_pixel = &pixels[..4];
            let has_variance = pixels.as_chunks::<4>().0.iter().any(|px| px != first_pixel);
            assert!(
                has_variance,
                "{appearance:?} snapshot produced uniform flat pixels"
            );
            rendered_frames.push(pixels.to_vec());
        }

        assert_ne!(
            rendered_frames[0], rendered_frames[1],
            "Light and Dark workbench snapshots must differ visually"
        );
    }

    fn run_git(repo: &std::path::Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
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
        let runtime =
            LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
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

        let raw_json = std::fs::read_to_string(home.path().join("providers.json"))
            .expect("read providers.json");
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
            AgentSessionRef, ArtifactId, MilestoneId, ProductArtifact, ProductEntity,
            ProductMilestone, ProductWorkflow, ProjectAsset, ProjectAssetId, ProjectAssetKind,
            WorkflowId,
        };
        use lilia_harness::{AgentRole, SubAgentRunStatus, SubagentNode};
        use lilia_storage::ProductRepository as _;

        let home = tempfile::tempdir().expect("temp home");
        let runtime =
            LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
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
    fn offscreen_snapshots_render_diff_and_settings_tabs_in_light_and_dark_themes() {
        let probe = gpu_probe();
        assert!(
            probe.available,
            "offscreen GPU adapter unavailable: {}",
            probe.reason.as_deref().unwrap_or("unknown reason")
        );

        let mut snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
        let size = Size::new(1280, 800);

        for (tab_idx, tab) in [
            crate::store::WorkbenchTab::Diff,
            crate::store::WorkbenchTab::Settings,
        ]
        .into_iter()
        .enumerate()
        {
            let mut frames = Vec::new();
            for (theme_idx, appearance) in [ThemeAppearance::Light, ThemeAppearance::Dark]
                .into_iter()
                .enumerate()
            {
                let doc_id =
                    DocumentId::new(1030 + (tab_idx * 10 + theme_idx) as u64).expect("doc id");
                let mut document = RuntimeDocument::new(doc_id);
                document
                    .context_mut()
                    .set_theme_tokens(builtin_theme_arc(appearance))
                    .expect("install builtin theme");
                let mut shaper = NanaTextShaper::default();
                let mut initial = populated_sample_store();
                initial.active_tab = tab;
                initial.git_is_repo = true;
                initial.git_branch = String::from("main");
                initial.git_status_summary =
                    String::from("Branch: main · 0 staged · 1 unstaged · 0 untracked");
                initial.git_entries.push(crate::store::GitStatusEntryRow {
                    id: String::from("unstaged:src/lib.rs"),
                    bucket: String::from("Unstaged"),
                    path: String::from("src/lib.rs"),
                });
                initial.diff_files.push(crate::store::DiffFileRow {
                    path: String::from("src/lib.rs"),
                    is_binary: false,
                    hunk_count: 1,
                    hunks: vec![crate::store::DiffHunkRow {
                        id: String::from("src/lib.rs:0"),
                        header: String::from("@@ -1,2 +1,2 @@"),
                        lines: vec![
                            crate::store::DiffLineRow {
                                id: String::from("src/lib.rs:0:0"),
                                kind: String::from("removed"),
                                prefix: String::from("-"),
                                text: String::from("let old = 1;"),
                            },
                            crate::store::DiffLineRow {
                                id: String::from("src/lib.rs:0:1"),
                                kind: String::from("added"),
                                prefix: String::from("+"),
                                text: String::from("let new = 2;"),
                            },
                        ],
                    }],
                });
                initial.providers.push(crate::store::ProviderProfileRow {
                    id: String::from("openai-main"),
                    label: String::from("OpenAI Main"),
                    protocol_family: String::from("openai.chat-completions"),
                    endpoint: String::from("https://api.openai.com/v1"),
                    model: String::from("gpt-4o-mini"),
                    credential_key: String::from("provider.openai-main"),
                    is_default: true,
                    has_credential: true,
                    is_local_keyless: false,
                });

                let (_mounted, _store) =
                    mount_workbench_view(document.context_mut(), doc_id, initial)
                        .expect("mount workbench");
                document.context_mut().flush_reactive().expect("flush");
                document
                    .flush(
                        LayoutViewport::new(size.width as f32, size.height as f32),
                        &mut shaper,
                    )
                    .expect("layout flush");

                let image = snapshots
                    .paint_image(document.scene(), size, [0.0, 0.0, 0.0, 1.0], None, None)
                    .expect("paint offscreen snapshot");
                let pixels = image.pixels();
                assert_eq!(pixels.len(), (size.width * size.height * 4) as usize);
                let first_pixel = &pixels[..4];
                assert!(
                    pixels.as_chunks::<4>().0.iter().any(|px| px != first_pixel),
                    "{tab:?} {appearance:?} snapshot produced uniform flat pixels"
                );
                frames.push(pixels.to_vec());
            }
            assert_ne!(
                frames[0], frames[1],
                "{tab:?} Light and Dark snapshots must differ visually"
            );
        }
    }

    #[test]
    fn desktop_plugins_tab_scaffolds_validates_reloads_and_refreshes_runtime() {
        let home = tempfile::tempdir().expect("temp home");
        let runtime =
            LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Creator).expect("open");
        let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

        let doc_id = DocumentId::new(1040).expect("valid document id");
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
            &ActionId::new(crate::actions::ACTION_TAB_PLUGINS),
        )
        .expect("switch to plugins tab");
        app.refresh_runtime(WindowId::PRIMARY, document.context_mut())
            .expect("refresh runtime");
        document.flush(viewport, &mut shaper).expect("layout flush");

        {
            let session = app.window_session(WindowId::PRIMARY).expect("session");
            assert_eq!(
                session.store.active_tab().get_untracked(),
                crate::store::WorkbenchTab::Plugins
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
                .contains("Validated plugin `demo-helper`")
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
                    .contains("prev disposed: true")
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
                .contains("invalid")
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
    fn offscreen_snapshots_render_plugins_tab_in_light_and_dark_themes() {
        let probe = gpu_probe();
        assert!(
            probe.available,
            "offscreen GPU adapter unavailable: {}",
            probe.reason.as_deref().unwrap_or("unknown reason")
        );

        let mut snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
        let size = Size::new(1280, 800);
        let mut frames = Vec::new();

        for (theme_idx, appearance) in [ThemeAppearance::Light, ThemeAppearance::Dark]
            .into_iter()
            .enumerate()
        {
            let doc_id = DocumentId::new(1050 + theme_idx as u64).expect("doc id");
            let mut document = RuntimeDocument::new(doc_id);
            document
                .context_mut()
                .set_theme_tokens(builtin_theme_arc(appearance))
                .expect("install builtin theme");
            let mut shaper = NanaTextShaper::default();
            let mut initial = populated_sample_store();
            initial.active_tab = crate::store::WorkbenchTab::Plugins;
            initial.runtime_active_mode = String::from("creator");
            initial.runtime_scopes = vec![
                crate::store::RuntimeScopeRow {
                    scope_id: String::from("scope-root-1"),
                    plugin_id: String::from("lilia.plugin.creator"),
                    generation: 1,
                    state: String::from("Active"),
                },
                crate::store::RuntimeScopeRow {
                    scope_id: String::from("scope-user-2"),
                    plugin_id: String::from("demo-helper"),
                    generation: 2,
                    state: String::from("Active"),
                },
            ];
            initial.runtime_tools = vec![
                crate::store::RuntimeToolRow {
                    name: String::from("creator.inspect_runtime"),
                },
                crate::store::RuntimeToolRow {
                    name: String::from("creator.scaffold_plugin"),
                },
            ];
            initial.runtime_context_providers = vec![crate::store::ContextProviderRow {
                id: String::from("lilia.context.plugins"),
            }];
            initial.user_plugins = vec![
                crate::store::UserPluginRow {
                    plugin_id: String::from("demo-helper"),
                    name: String::from("Demo Helper"),
                    version: String::from("0.1.0"),
                    path: String::from("~/.lilia/plugins/demo-helper"),
                    valid: true,
                    errors_summary: String::new(),
                },
                crate::store::UserPluginRow {
                    plugin_id: String::from("bad-plugin"),
                    name: String::from("Bad Plugin"),
                    version: String::from("0.1.0"),
                    path: String::from("~/.lilia/plugins/bad-plugin"),
                    valid: false,
                    errors_summary: String::from("forbidden JS/TS/web files detected: index.js"),
                },
            ];

            let (_mounted, _store) = mount_workbench_view(document.context_mut(), doc_id, initial)
                .expect("mount workbench");
            document.context_mut().flush_reactive().expect("flush");
            document
                .flush(
                    LayoutViewport::new(size.width as f32, size.height as f32),
                    &mut shaper,
                )
                .expect("layout flush");

            let image = snapshots
                .paint_image(document.scene(), size, [0.0, 0.0, 0.0, 1.0], None, None)
                .expect("paint offscreen snapshot");
            let pixels = image.pixels();
            assert_eq!(pixels.len(), (size.width * size.height * 4) as usize);
            let first_pixel = &pixels[..4];
            assert!(
                pixels.as_chunks::<4>().0.iter().any(|px| px != first_pixel),
                "Plugins {appearance:?} snapshot produced uniform flat pixels"
            );
            frames.push(pixels.to_vec());
        }

        assert_ne!(
            frames[0], frames[1],
            "Plugins Light and Dark snapshots must differ visually"
        );
    }

    #[test]
    fn desktop_browser_and_remote_controls_sync_and_persist_across_reopen() {
        use lilia_harness::{
            AndroidEndpoint, BrowserControl, BrowserHostRequest, BrowserHostRequestKind,
            BrowserPage, BrowserScope, BrowserState, PROTOCOL_VERSION, PairDeviceInput, ProjectId,
        };
        use std::sync::Arc;

        let home = tempfile::tempdir().expect("temp home");
        let runtime =
            LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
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
            assert!(!session.store.browser_available().get_untracked());
            assert_eq!(
                session.store.browser_backend_label().get_untracked(),
                "Unavailable (no native WebSurface attached)"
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
        let open_err = app
            .harness()
            .browser_sessions()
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
        let sink: nana_ui::WebFrameSink = Arc::new(|_frame| {});
        let ws_req = crate::panels::web_surface_request_for_scope(
            &sample_row,
            1,
            Some(nana_ui::WebSurfaceCommand::Reload),
            sink,
        );
        assert_eq!(ws_req.id, "proj-1:task-1:tab-main");
        assert_eq!(ws_req.restore_url, "https://example.test/app");
        assert_eq!(ws_req.desc.size, [1280, 720]);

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
    fn offscreen_snapshots_render_browser_and_remote_settings_in_light_and_dark_themes() {
        let probe = gpu_probe();
        assert!(
            probe.available,
            "offscreen GPU adapter unavailable: {}",
            probe.reason.as_deref().unwrap_or("unknown reason")
        );

        let mut snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
        let size = Size::new(1280, 800);

        for (tab_idx, tab) in [
            crate::store::WorkbenchTab::Browser,
            crate::store::WorkbenchTab::Settings,
        ]
        .into_iter()
        .enumerate()
        {
            let mut frames = Vec::new();
            for (theme_idx, appearance) in [ThemeAppearance::Light, ThemeAppearance::Dark]
                .into_iter()
                .enumerate()
            {
                let doc_id =
                    DocumentId::new(1070 + (tab_idx * 10 + theme_idx) as u64).expect("doc id");
                let mut document = RuntimeDocument::new(doc_id);
                document
                    .context_mut()
                    .set_theme_tokens(builtin_theme_arc(appearance))
                    .expect("install builtin theme");
                let mut shaper = NanaTextShaper::default();
                let mut initial = populated_sample_store();
                initial.active_tab = tab;
                initial.browser_available = false;
                initial.browser_backend_label =
                    String::from("Unavailable (no native WebSurface attached)");
                initial.browser_tabs = vec![crate::store::BrowserTabRow {
                    key: String::from("proj-demo:task-demo:tab-1"),
                    project_id: String::from("proj-demo"),
                    task_id: String::from("task-demo"),
                    tab_id: String::from("tab-1"),
                    control_label: String::from("Agent"),
                    is_human_control: false,
                    title: String::from("Lilia Docs"),
                    safe_url: String::from("https://example.test/docs"),
                    lifecycle: 1,
                    page_version: 3,
                    target_count: 2,
                    screenshot_artifact: String::from("resource://browser/screenshots/demo.png"),
                }];
                initial.browser_host_requests = vec![crate::store::BrowserHostRequestRow {
                    id: 7,
                    scope_label: String::from("proj-demo:task-demo:tab-1"),
                    kind_label: String::from("Download"),
                    detail: String::from("File: report.pdf"),
                    lifecycle: 1,
                    page_version: 3,
                }];
                initial.remote_host_enabled = true;
                initial.remote_state_label = String::from("pairing");
                initial.remote_pc_name = String::from("Lilia Workstation");
                initial.remote_pairing_uri = String::from(
                    "lilia-remote://pair?v=1&ticket=t1&endpoint=ep1&name=Lilia&bridge=http%3A%2F%2F127.0.0.1%3A41478",
                );
                initial.remote_devices = vec![crate::store::RemoteDeviceRow {
                    device_id: String::from("android-pixel-9"),
                    device_name: String::from("Pixel 9"),
                    paired_at_unix_ms: 1_700_000_000_000,
                    last_seen_unix_ms: 1_700_000_100_000,
                }];

                let (_mounted, _store) =
                    mount_workbench_view(document.context_mut(), doc_id, initial)
                        .expect("mount workbench");
                document.context_mut().flush_reactive().expect("flush");
                document
                    .flush(
                        LayoutViewport::new(size.width as f32, size.height as f32),
                        &mut shaper,
                    )
                    .expect("layout flush");

                let image = snapshots
                    .paint_image(document.scene(), size, [0.0, 0.0, 0.0, 1.0], None, None)
                    .expect("paint offscreen snapshot");
                let pixels = image.pixels();
                assert_eq!(pixels.len(), (size.width * size.height * 4) as usize);
                let first_pixel = &pixels[..4];
                assert!(
                    pixels.as_chunks::<4>().0.iter().any(|px| px != first_pixel),
                    "{tab:?} {appearance:?} snapshot produced uniform flat pixels"
                );
                frames.push(pixels.to_vec());
            }
            assert_ne!(
                frames[0], frames[1],
                "{tab:?} Light and Dark snapshots must differ visually"
            );
        }
    }

    #[test]
    fn product_shell_paints_offscreen() {
        let probe = gpu_probe();
        assert!(
            probe.available,
            "offscreen GPU adapter unavailable: {}",
            probe.reason.as_deref().unwrap_or("unknown reason")
        );

        let dir = std::env::var_os("LILIA_OFFSCREEN_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../target/offscreen-screenshots")
            });
        let theme_raw =
            std::env::var("LILIA_OFFSCREEN_THEME").unwrap_or_else(|_| String::from("light"));
        let appearance = match theme_raw.to_ascii_lowercase().as_str() {
            "light" => ThemeAppearance::Light,
            "dark" => ThemeAppearance::Dark,
            other => panic!("unsupported LILIA_OFFSCREEN_THEME `{other}`"),
        };
        let width: u32 = std::env::var("LILIA_OFFSCREEN_WIDTH")
            .ok()
            .map(|raw| raw.parse().expect("valid LILIA_OFFSCREEN_WIDTH"))
            .unwrap_or(1180);
        let height: u32 = std::env::var("LILIA_OFFSCREEN_HEIGHT")
            .ok()
            .map(|raw| raw.parse().expect("valid LILIA_OFFSCREEN_HEIGHT"))
            .unwrap_or(760);

        let mut snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
        let doc_id = DocumentId::new(1090).expect("valid document id");
        let mut document = RuntimeDocument::new(doc_id);
        document
            .context_mut()
            .set_theme_tokens(builtin_theme_arc(appearance))
            .expect("install builtin theme");
        let mut shaper = NanaTextShaper::default();

        let (_mounted, _store) =
            mount_workbench_view(document.context_mut(), doc_id, populated_sample_store())
                .expect("mount workbench");
        document.context_mut().flush_reactive().expect("flush");
        document
            .flush(
                LayoutViewport::new(width as f32, height as f32),
                &mut shaper,
            )
            .expect("layout flush");

        let filename = format!("conversation-{width}x{height}-{theme_raw}.png");
        let written = nana_ui_devtools::offscreen::write_scene(
            &mut snapshots,
            &dir,
            &filename,
            document.scene(),
            Size::new(width, height),
            [0.0, 0.0, 0.0, 1.0],
            None,
            None,
        )
        .expect("write offscreen PNG");
        assert!(written.is_file(), "PNG file missing: {}", written.display());
        assert!(
            written.metadata().expect("PNG metadata").len() > 0,
            "PNG file is empty: {}",
            written.display()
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
        let runtime =
            LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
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
            assert_eq!(session.store.inspector_width_px().get_untracked(), 320);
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
            280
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
            760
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
        let runtime =
            LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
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
        assert_eq!(observed["observation"]["inspectorWidthPx"], 320);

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
        let runtime =
            LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");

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

        use crate::timeline::{
            StepKind, TimelineRole, TimelineTone, timeline_entries_from_harness,
        };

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
        let runtime =
            LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");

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
    fn offscreen_snapshots_render_signature_timeline_in_light_and_dark_themes() {
        use crate::timeline::{StepKind, TimelineEntryRow, TimelineRole, TimelineTone};

        let probe = gpu_probe();
        assert!(
            probe.available,
            "offscreen GPU adapter unavailable: {}",
            probe.reason.as_deref().unwrap_or("unknown reason")
        );

        let mut store = WorkbenchStore::initial(LiliaMode::Code);
        store.active_project_id = String::from("proj-sig");
        store.active_task_id = String::from("task-sig");
        store.provider_ready = true;
        store.timeline_entries = vec![
            TimelineEntryRow::user(
                "sig-user-1",
                "请帮我检查 `apps/desktop` 的对话时间线布局，确保气泡、步骤轨和 Markdown 渲染清晰。",
            ),
            TimelineEntryRow {
                id: String::from("sig-group-1"),
                role_kind: TimelineRole::Group.as_str().to_owned(),
                step_kind: String::new(),
                tone: TimelineTone::Settled.as_str().to_owned(),
                title: String::from("已完成 3 个步骤"),
                detail: String::from("思考 · 读取 Cargo.toml · 搜索 timeline_row"),
                markdown: String::from(
                    "- **思考** 检查原有时间线布局\n- **读取** apps/desktop/Cargo.toml\n- **搜索** timeline_row",
                ),
                expanded: false,
                can_expand: true,
                can_retry: false,
                can_copy: true,
                can_branch: false,
                key_node: false,
                user_turn_index: None,
            },
            TimelineEntryRow::step(
                "sig-step-expanded",
                StepKind::Run,
                TimelineTone::Settled,
                "运行",
                "cargo check -p lilia-desktop",
                "```text\nChecking lilia-desktop v0.1.0\nFinished `dev` profile in 4.2s\n```",
                true,
            ),
            TimelineEntryRow::reply(
                "sig-reply-1",
                "### 时间线重构已完成\n\n已恢复 LiliaCode 标志性布局：\n\n- 右侧 `AccentSoft` 用户气泡与非对称圆角\n- 左侧 28px 连续时间线轨道与 `StepKind` 圆形节点\n- 无边框开放画布渲染助手回答\n\n```rust\nlet rail = TIMELINE_RAIL;\n```",
            ),
        ];

        let mut snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
        let size = Size::new(1280, 800);
        let showcase_dir =
            std::env::var_os("LILIA_TIMELINE_SHOWCASE_DIR").map(std::path::PathBuf::from);
        let mut rendered_frames = Vec::new();

        for (index, (appearance, theme_name)) in [
            (ThemeAppearance::Light, "light"),
            (ThemeAppearance::Dark, "dark"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut themed_store = store.clone();
            themed_store.theme_name = String::from(theme_name);

            let doc_id = DocumentId::new(1130 + index as u64).expect("valid document id");
            let mut document = RuntimeDocument::new(doc_id);
            document
                .context_mut()
                .set_theme_tokens(builtin_theme_arc(appearance))
                .expect("install builtin theme");
            let mut shaper = NanaTextShaper::default();
            let (_mounted, _store) =
                mount_workbench_view(document.context_mut(), doc_id, themed_store)
                    .expect("mount workbench");

            let viewport = LayoutViewport::new(size.width as f32, size.height as f32);
            for _ in 0..3 {
                document.context_mut().flush_reactive().expect("flush");
                document.flush(viewport, &mut shaper).expect("layout flush");
            }

            let bg = document
                .context()
                .world()
                .style_model()
                .color(nana_ui::runtime::SemanticColorRole::Background);
            let clear = [bg.r, bg.g, bg.b, bg.a];

            if let Some(dir) = &showcase_dir {
                let filename = format!("timeline-signature-{theme_name}.png");
                let written = nana_ui_devtools::offscreen::write_scene(
                    &mut snapshots,
                    dir,
                    &filename,
                    document.scene(),
                    size,
                    clear,
                    None,
                    None,
                )
                .expect("write signature showcase PNG");
                assert!(written.is_file());
            }

            let image = snapshots
                .paint_image(document.scene(), size, clear, None, None)
                .expect("paint offscreen snapshot");
            let pixels = image.pixels();
            assert_eq!(pixels.len(), (size.width * size.height * 4) as usize);

            let first_pixel = &pixels[..4];
            let has_variance = pixels.as_chunks::<4>().0.iter().any(|px| px != first_pixel);
            assert!(
                has_variance,
                "{appearance:?} signature timeline snapshot produced uniform flat pixels"
            );
            rendered_frames.push(pixels.to_vec());
        }

        assert_ne!(
            rendered_frames[0], rendered_frames[1],
            "Light and Dark signature timeline snapshots must differ visually"
        );
    }

    #[test]
    fn activity_panel_drill_down_back_and_width_behavior() {
        let home = tempfile::tempdir().expect("temp home");
        let runtime =
            LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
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
            assert_eq!(session.store.inspector_width_px().get_untracked(), 320);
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

        app.back_to_activity_overview(WindowId::PRIMARY, document.context_mut())
            .expect("back to overview");
        document.flush(viewport, &mut shaper).expect("layout flush");

        {
            let session = app.window_session(WindowId::PRIMARY).expect("session");
            assert!(session.store.inspector_visible().get_untracked());
            assert_eq!(
                session.store.active_tab().get_untracked(),
                crate::store::WorkbenchTab::Conversation
            );
            assert!(session.store.activity_focus_id().get_untracked().is_empty());
            assert_eq!(session.store.inspector_width_px().get_untracked(), 320);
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
    fn right_floating_cards_support_simultaneous_multi_card_toggle_and_close() {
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

        app.toggle_right_card(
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
                session.store.open_right_cards().get_untracked(),
                vec![crate::store::WorkbenchTab::Diff]
            );
            assert_eq!(session.store.inspector_width_px().get_untracked(), 634);
        }

        app.toggle_right_card(
            WindowId::PRIMARY,
            document.context_mut(),
            crate::store::WorkbenchTab::Terminal,
        )
        .expect("toggle terminal open alongside diff");
        document
            .flush(viewport, &mut shaper)
            .expect("flush two open cards");
        {
            let session = app.window_session(WindowId::PRIMARY).expect("session");
            assert!(session.store.inspector_visible().get_untracked());
            assert_eq!(
                session.store.open_right_cards().get_untracked(),
                vec![
                    crate::store::WorkbenchTab::Diff,
                    crate::store::WorkbenchTab::Terminal
                ]
            );
        }

        app.close_right_card(
            WindowId::PRIMARY,
            document.context_mut(),
            crate::store::WorkbenchTab::Diff,
        )
        .expect("close diff while leaving terminal open");
        document
            .flush(viewport, &mut shaper)
            .expect("flush remaining card");
        {
            let session = app.window_session(WindowId::PRIMARY).expect("session");
            assert!(session.store.inspector_visible().get_untracked());
            assert_eq!(
                session.store.open_right_cards().get_untracked(),
                vec![crate::store::WorkbenchTab::Terminal]
            );
        }

        app.toggle_right_card(
            WindowId::PRIMARY,
            document.context_mut(),
            crate::store::WorkbenchTab::Terminal,
        )
        .expect("toggle terminal closed");
        document
            .flush(viewport, &mut shaper)
            .expect("flush empty right column");
        {
            let session = app.window_session(WindowId::PRIMARY).expect("session");
            assert!(!session.store.inspector_visible().get_untracked());
            assert!(session.store.open_right_cards().get_untracked().is_empty());
        }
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
    fn plugins_tab_renders_as_full_center_page_hiding_inspector() {
        let home = tempfile::tempdir().expect("temp home");
        let runtime =
            LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
        let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

        let doc_id = DocumentId::new(1142).expect("valid document id");
        let mut document = RuntimeDocument::new(doc_id);
        let mut shaper = NanaTextShaper::default();
        let viewport = LayoutViewport::new(1440.0, 900.0);
        app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
            .expect("mount window");

        app.toggle_inspector(WindowId::PRIMARY, document.context_mut())
            .expect("open inspector first");
        app.select_tab(
            WindowId::PRIMARY,
            document.context_mut(),
            crate::store::WorkbenchTab::Plugins,
        )
        .expect("select plugins tab");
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
    fn offscreen_snapshots_render_activity_overview_and_detail_modes() {
        use crate::timeline::{StepKind, TimelineEntryRow, TimelineTone};

        let probe = gpu_probe();
        assert!(
            probe.available,
            "offscreen GPU adapter unavailable: {}",
            probe.reason.as_deref().unwrap_or("unknown reason")
        );

        let mut base = populated_sample_store();
        base.inspector_visible = true;
        base.git_is_repo = true;
        base.git_branch = String::from("main");
        base.git_status_summary =
            String::from("Branch: main · 1 staged · 1 unstaged · 0 untracked");
        base.git_entries = vec![
            crate::store::GitStatusEntryRow {
                id: String::from("staged:apps/desktop/src/panels/right_rail.rs"),
                bucket: String::from("Staged"),
                path: String::from("apps/desktop/src/panels/right_rail.rs"),
            },
            crate::store::GitStatusEntryRow {
                id: String::from("unstaged:apps/desktop/src/view.rs"),
                bucket: String::from("Unstaged"),
                path: String::from("apps/desktop/src/view.rs"),
            },
        ];
        base.diff_files = vec![crate::store::DiffFileRow {
            path: String::from("apps/desktop/src/view.rs"),
            is_binary: false,
            hunk_count: 1,
            hunks: vec![crate::store::DiffHunkRow {
                id: String::from("apps/desktop/src/view.rs:0"),
                header: String::from("@@ -200,4 +200,6 @@"),
                lines: vec![
                    crate::store::DiffLineRow {
                        id: String::from("apps/desktop/src/view.rs:0:0"),
                        kind: String::from("context"),
                        prefix: String::from(" "),
                        text: String::from("let inspector_toggle = widget("),
                    },
                    crate::store::DiffLineRow {
                        id: String::from("apps/desktop/src/view.rs:0:1"),
                        kind: String::from("added"),
                        prefix: String::from("+"),
                        text: String::from(
                            "    .visible(move || !store.active_tab().get().is_full_page())",
                        ),
                    },
                ],
            }],
        }];
        base.terminal_records = vec![crate::store::TerminalRecordRow {
            id: String::from("term-msg-1"),
            call_summary: String::from("terminal.exec (cargo check -p lilia-desktop)"),
            exit_label: String::from("exit 0"),
            is_error: false,
            stdout: String::from("Finished `dev` profile in 3.8s"),
            stderr: String::new(),
            duration_label: String::from("3812 ms"),
        }];
        base.subagents = vec![crate::store::SubagentRow {
            subagent_id: String::from("agent-verify-ui"),
            parent_event_id: String::from("evt-3"),
            status: String::from("completed"),
            summary: String::from("已验证桌面布局与主题对比度"),
            event_count: 4,
        }];
        base.domain_items = vec![crate::store::DomainItemRow {
            id: String::from("milestone:m-ui"),
            kind: String::from("Milestone"),
            title: String::from("右侧活动面板重构"),
            status: String::from("active"),
        }];
        base.runtime_tools = vec![
            crate::store::RuntimeToolRow {
                name: String::from("workspace.read_file"),
            },
            crate::store::RuntimeToolRow {
                name: String::from("coding.git_diff"),
            },
        ];
        base.timeline_entries = vec![
            TimelineEntryRow::user("u1", "请帮我检查并重构右侧工作面板的交互。"),
            TimelineEntryRow::step(
                "s1",
                StepKind::Edit,
                TimelineTone::Settled,
                "编辑",
                "apps/desktop/src/panels/right_rail.rs",
                "",
                false,
            ),
            TimelineEntryRow::step(
                "s2",
                StepKind::Run,
                TimelineTone::Settled,
                "运行",
                "cargo check -p lilia-desktop",
                "",
                false,
            ),
            TimelineEntryRow::reply(
                "r1",
                "已完成双态活动面板重构：默认展示紧凑概览，点击任一改动文件或时间线步骤即可下钻详情。",
            ),
        ];
        base.overview_changes_expanded = true;
        base.overview_live_expanded = true;
        base.overview_outputs_expanded = true;
        base.overview_context_expanded = true;

        let mut snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
        let size = Size::new(1440, 900);
        let showcase_dir =
            std::env::var_os("LILIA_TIMELINE_SHOWCASE_DIR").map(std::path::PathBuf::from);
        let mut overview_frames = Vec::new();

        for (idx, (appearance, theme_name, tab, width, suffix)) in [
            (
                ThemeAppearance::Light,
                "light",
                crate::store::WorkbenchTab::Conversation,
                320,
                "activity-overview-light",
            ),
            (
                ThemeAppearance::Dark,
                "dark",
                crate::store::WorkbenchTab::Conversation,
                320,
                "activity-overview-dark",
            ),
            (
                ThemeAppearance::Dark,
                "dark",
                crate::store::WorkbenchTab::Diff,
                634,
                "activity-diff-detail-dark",
            ),
            (
                ThemeAppearance::Dark,
                "dark",
                crate::store::WorkbenchTab::Plugins,
                320,
                "plugins-center-dark",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let mut store = base.clone();
            store.theme_name = String::from(theme_name);
            store.active_tab = tab;
            store.inspector_width_px = width;
            if tab == crate::store::WorkbenchTab::Diff {
                store.activity_focus_id = String::from("apps/desktop/src/view.rs");
            }

            let doc_id = DocumentId::new(1150 + idx as u64).expect("doc id");
            let mut document = RuntimeDocument::new(doc_id);
            document
                .context_mut()
                .set_theme_tokens(builtin_theme_arc(appearance))
                .expect("theme");
            let mut shaper = NanaTextShaper::default();
            let (_mounted, _store) =
                mount_workbench_view(document.context_mut(), doc_id, store).expect("mount");
            let viewport = LayoutViewport::new(size.width as f32, size.height as f32);
            for _ in 0..3 {
                document.context_mut().flush_reactive().expect("flush");
                document.flush(viewport, &mut shaper).expect("layout");
            }

            let bg = document
                .context()
                .world()
                .style_model()
                .color(nana_ui::runtime::SemanticColorRole::Background);
            let clear = [bg.r, bg.g, bg.b, bg.a];

            if let Some(dir) = &showcase_dir {
                let filename = format!("{suffix}.png");
                let written = nana_ui_devtools::offscreen::write_scene(
                    &mut snapshots,
                    dir,
                    &filename,
                    document.scene(),
                    size,
                    clear,
                    None,
                    None,
                )
                .expect("write showcase PNG");
                assert!(written.is_file());
            }

            let image = snapshots
                .paint_image(document.scene(), size, clear, None, None)
                .expect("paint");
            let pixels = image.pixels();
            let first = &pixels[..4];
            assert!(pixels.as_chunks::<4>().0.iter().any(|px| px != first));
            if idx < 2 {
                overview_frames.push(pixels.to_vec());
            }
        }

        assert_ne!(
            overview_frames[0], overview_frames[1],
            "Activity overview light and dark snapshots must differ visually"
        );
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

        let runtime =
            LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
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
        let runtime =
            LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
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
                vec![
                    String::from("LiliaCode"),
                    String::from("设置"),
                    String::from(expected_label)
                ]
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
        std::fs::create_dir_all(workspace.path().join("target").join("debug"))
            .expect("create target");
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
        let runtime =
            LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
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
    fn offscreen_snapshots_render_whole_app_redesign_showcase() {
        use crate::store::{
            ContextProviderRow, DiffFileRow, DiffHunkRow, DiffLineRow, GitStatusEntryRow,
            ProjectRow, ProviderProfileRow, RuntimeScopeRow, RuntimeToolRow, SettingsSection,
            SubagentRow, TaskRow, TerminalRecordRow, UserPluginRow, WorkbenchTab,
            WorkspaceFileEntryRow,
        };
        use crate::timeline::{StepKind, TimelineEntryRow, TimelineTone};

        let probe = gpu_probe();
        assert!(
            probe.available,
            "offscreen GPU adapter unavailable: {}",
            probe.reason.as_deref().unwrap_or("unknown reason")
        );

        let empty_base = WorkbenchStore::initial(LiliaMode::Standard);

        let mut overview_base = populated_sample_store();
        overview_base.active_project_id = String::from("proj-lilia");
        overview_base.active_task_id = String::from("task-layout");
        overview_base.projects = vec![
            ProjectRow {
                id: String::from("proj-lilia"),
                name: String::from("LiliaCode"),
                workspace_path: String::from("D:/PROJECT/workspace/LiliaCode"),
            },
            ProjectRow {
                id: String::from("proj-nana"),
                name: String::from("NanaUI"),
                workspace_path: String::from("D:/PROJECT/workspace/NanaUI"),
            },
        ];
        overview_base.tasks = vec![
            TaskRow {
                id: String::from("task-layout"),
                project_id: String::from("proj-lilia"),
                title: String::from("全应用布局与信息架构重构"),
                status: String::from("Running"),
            },
            TaskRow {
                id: String::from("task-diff"),
                project_id: String::from("proj-lilia"),
                title: String::from("接入原生 DiffView 分栏对比"),
                status: String::from("Completed"),
            },
            TaskRow {
                id: String::from("task-tree"),
                project_id: String::from("proj-nana"),
                title: String::from("优化 TreeView 折叠节点间距"),
                status: String::from("Completed"),
            },
        ];
        overview_base.providers = vec![
            ProviderProfileRow {
                id: String::from("openai-main"),
                label: String::from("OpenAI Main"),
                protocol_family: String::from("openai.chat-completions"),
                endpoint: String::from("https://api.openai.com/v1"),
                model: String::from("gpt-4o-mini"),
                credential_key: String::from("provider.openai-main"),
                is_default: true,
                has_credential: true,
                is_local_keyless: false,
            },
            ProviderProfileRow {
                id: String::from("anthropic-main"),
                label: String::from("Anthropic Main"),
                protocol_family: String::from("anthropic.messages"),
                endpoint: String::from("https://api.anthropic.com/v1"),
                model: String::from("claude-sonnet-4-20250514"),
                credential_key: String::from("provider.anthropic-main"),
                is_default: false,
                has_credential: true,
                is_local_keyless: false,
            },
        ];
        overview_base.inspector_visible = true;
        overview_base.inspector_width_px = 320;
        overview_base.git_is_repo = true;
        overview_base.git_branch = String::from("feat/whole-app-redesign");
        overview_base.git_status_summary =
            String::from("feat/whole-app-redesign · 1 个暂存 · 2 个未暂存 · 0 个未跟踪");
        overview_base.git_entries = vec![
            GitStatusEntryRow {
                id: String::from("staged:apps/desktop/src/view.rs"),
                bucket: String::from("Staged"),
                path: String::from("apps/desktop/src/view.rs"),
            },
            GitStatusEntryRow {
                id: String::from("unstaged:apps/desktop/src/panels/status_bar.rs"),
                bucket: String::from("Unstaged"),
                path: String::from("apps/desktop/src/panels/status_bar.rs"),
            },
            GitStatusEntryRow {
                id: String::from("unstaged:apps/desktop/src/panels/files_view.rs"),
                bucket: String::from("Unstaged"),
                path: String::from("apps/desktop/src/panels/files_view.rs"),
            },
        ];
        overview_base.diff_files = vec![DiffFileRow {
            path: String::from("apps/desktop/src/view.rs"),
            is_binary: false,
            hunk_count: 1,
            hunks: vec![DiffHunkRow {
                id: String::from("apps/desktop/src/view.rs:0"),
                header: String::from("@@ -295,6 +295,10 @@"),
                lines: vec![
                    DiffLineRow {
                        id: String::from("apps/desktop/src/view.rs:0:0"),
                        kind: String::from("context"),
                        prefix: String::from(" "),
                        text: String::from(
                            "let shell = widget(DesktopShell::from_model(initial_model))",
                        ),
                    },
                    DiffLineRow {
                        id: String::from("apps/desktop/src/view.rs:0:1"),
                        kind: String::from("removed"),
                        prefix: String::from("-"),
                        text: String::from("    .status(status_bar);"),
                    },
                    DiffLineRow {
                        id: String::from("apps/desktop/src/view.rs:0:2"),
                        kind: String::from("added"),
                        prefix: String::from("+"),
                        text: String::from("    .status(toast_overlay);"),
                    },
                    DiffLineRow {
                        id: String::from("apps/desktop/src/view.rs:0:3"),
                        kind: String::from("added"),
                        prefix: String::from("+"),
                        text: String::from(
                            "let root = widget(Stack::fill_column(0.0)).children((shell, status_bar));",
                        ),
                    },
                ],
            }],
        }];
        overview_base.workspace_files = vec![
            WorkspaceFileEntryRow {
                path: String::from("Cargo.toml"),
                name: String::from("Cargo.toml"),
                parent_path: String::new(),
                is_dir: false,
                depth: 0,
            },
            WorkspaceFileEntryRow {
                path: String::from("README.md"),
                name: String::from("README.md"),
                parent_path: String::new(),
                is_dir: false,
                depth: 0,
            },
            WorkspaceFileEntryRow {
                path: String::from("apps"),
                name: String::from("apps"),
                parent_path: String::new(),
                is_dir: true,
                depth: 0,
            },
            WorkspaceFileEntryRow {
                path: String::from("apps/desktop"),
                name: String::from("desktop"),
                parent_path: String::from("apps"),
                is_dir: true,
                depth: 1,
            },
            WorkspaceFileEntryRow {
                path: String::from("apps/desktop/Cargo.toml"),
                name: String::from("Cargo.toml"),
                parent_path: String::from("apps/desktop"),
                is_dir: false,
                depth: 2,
            },
            WorkspaceFileEntryRow {
                path: String::from("apps/desktop/src"),
                name: String::from("src"),
                parent_path: String::from("apps/desktop"),
                is_dir: true,
                depth: 2,
            },
            WorkspaceFileEntryRow {
                path: String::from("apps/desktop/src/view.rs"),
                name: String::from("view.rs"),
                parent_path: String::from("apps/desktop/src"),
                is_dir: false,
                depth: 3,
            },
            WorkspaceFileEntryRow {
                path: String::from("apps/desktop/src/lib.rs"),
                name: String::from("lib.rs"),
                parent_path: String::from("apps/desktop/src"),
                is_dir: false,
                depth: 3,
            },
        ];
        overview_base.selected_file_path = String::from("apps/desktop/src/view.rs");
        overview_base.selected_file_content = String::from(
            "pub(crate) fn default_detail_width_for_viewport(viewport_width_px: f32) -> u32 {\n    (viewport_width_px * 0.44).clamp(380.0, 640.0).round() as u32\n}\n",
        );
        overview_base.terminal_records = vec![TerminalRecordRow {
            id: String::from("term-1"),
            call_summary: String::from("cargo check -p lilia-desktop"),
            exit_label: String::from("exit 0"),
            is_error: false,
            stdout: String::from("Finished `dev` profile in 4.1s"),
            stderr: String::new(),
            duration_label: String::from("4120 ms"),
        }];
        overview_base.subagents = vec![SubagentRow {
            subagent_id: String::from("redesign-work-surface"),
            parent_event_id: String::from("evt-12"),
            status: String::from("completed"),
            summary: String::from("已完成宽版 DiffView 与 Files 浏览器装配"),
            event_count: 6,
        }];
        overview_base.runtime_tools = vec![
            RuntimeToolRow {
                name: String::from("workspace.read_file"),
            },
            RuntimeToolRow {
                name: String::from("coding.git_diff"),
            },
        ];
        overview_base.timeline_entries = vec![
            TimelineEntryRow::user(
                "u1",
                "请对 LiliaCode 桌面端执行全应用布局重构：接入项目树、2 列设置、宽版 Diff/Files 工作面与全局状态栏。",
            ),
            TimelineEntryRow::step(
                "s1",
                StepKind::Edit,
                TimelineTone::Settled,
                "编辑",
                "apps/desktop/src/view.rs",
                "",
                false,
            ),
            TimelineEntryRow::step(
                "s2",
                StepKind::Run,
                TimelineTone::Settled,
                "运行",
                "cargo check -p lilia-desktop",
                "",
                false,
            ),
            TimelineEntryRow::reply(
                "r1",
                "已完成 Claude Desktop 风格重构：\n\n- 右侧栏重做为带圆角阴影的独立浮动卡片，并内置内容标签栏\n- 输入框与下方状态条精简对齐，保持单行发送栏不换行\n- 设置页与活动面板全面采用分类卡片组编排",
            ),
        ];
        overview_base.overview_changes_expanded = true;
        overview_base.overview_live_expanded = true;
        overview_base.overview_outputs_expanded = true;
        overview_base.overview_context_expanded = true;
        overview_base.toast_visible = true;
        overview_base.toast_tone = String::from("success");
        overview_base.toast_message = String::from("已打开项目 LiliaCode");

        let mut diff_wide_dark = overview_base.clone();
        diff_wide_dark.theme_name = String::from("dark");
        diff_wide_dark.active_tab = WorkbenchTab::Diff;
        diff_wide_dark.open_right_cards = vec![WorkbenchTab::Diff];
        diff_wide_dark.inspector_width_px = 634;
        diff_wide_dark.diff_split_layout = false;
        diff_wide_dark.activity_focus_id = String::from("apps/desktop/src/view.rs");
        diff_wide_dark.toast_visible = false;

        let mut files_wide_dark = overview_base.clone();
        files_wide_dark.theme_name = String::from("dark");
        files_wide_dark.active_tab = WorkbenchTab::Files;
        files_wide_dark.open_right_cards = vec![WorkbenchTab::Files];
        files_wide_dark.inspector_width_px = 634;
        files_wide_dark.toast_visible = false;

        let mut multi_cards_dark = overview_base.clone();
        multi_cards_dark.theme_name = String::from("dark");
        multi_cards_dark.active_tab = WorkbenchTab::Diff;
        multi_cards_dark.open_right_cards = vec![WorkbenchTab::Diff, WorkbenchTab::Terminal];
        multi_cards_dark.inspector_width_px = 634;
        multi_cards_dark.diff_split_layout = false;
        multi_cards_dark.activity_focus_id = String::from("apps/desktop/src/view.rs");
        multi_cards_dark.toast_visible = false;

        let mut settings_appearance_dark = overview_base.clone();
        settings_appearance_dark.theme_name = String::from("dark");
        settings_appearance_dark.active_tab = WorkbenchTab::Settings;
        settings_appearance_dark.active_settings_section = SettingsSection::Appearance;
        settings_appearance_dark.inspector_visible = false;
        settings_appearance_dark.toast_visible = false;

        let mut settings_providers_dark = overview_base.clone();
        settings_providers_dark.theme_name = String::from("dark");
        settings_providers_dark.active_tab = WorkbenchTab::Settings;
        settings_providers_dark.active_settings_section = SettingsSection::Providers;
        settings_providers_dark.inspector_visible = false;
        settings_providers_dark.toast_visible = false;
        settings_providers_dark.draft_provider_id = String::from("openai-main");
        settings_providers_dark.draft_protocol_family = String::from("openai.chat-completions");
        settings_providers_dark.draft_endpoint = String::from("https://api.openai.com/v1");
        settings_providers_dark.draft_model = String::from("gpt-4o-mini");
        settings_providers_dark.draft_credential_key = String::from("provider.openai-main");

        let mut plugins_dark = overview_base.clone();
        plugins_dark.theme_name = String::from("dark");
        plugins_dark.active_tab = WorkbenchTab::Plugins;
        plugins_dark.inspector_visible = false;
        plugins_dark.toast_visible = false;
        plugins_dark.runtime_active_mode = String::from("creator");
        plugins_dark.runtime_scopes = vec![RuntimeScopeRow {
            scope_id: String::from("scope-workspace"),
            plugin_id: String::from("lilia-plugin-workspace"),
            generation: 2,
            state: String::from("active"),
        }];
        plugins_dark.runtime_context_providers = vec![ContextProviderRow {
            id: String::from("lilia.context.plugins"),
        }];
        plugins_dark.user_plugins = vec![
            UserPluginRow {
                plugin_id: String::from("rust-workspace-helper"),
                name: String::from("Rust Workspace Helper"),
                version: String::from("0.2.0"),
                path: String::from("~/.lilia/plugins/rust-workspace-helper"),
                valid: true,
                errors_summary: String::new(),
            },
            UserPluginRow {
                plugin_id: String::from("git-commit-reviewer"),
                name: String::from("Git Commit Reviewer"),
                version: String::from("0.1.4"),
                path: String::from("~/.lilia/plugins/git-commit-reviewer"),
                valid: true,
                errors_summary: String::new(),
            },
        ];

        let mut empty_dark = empty_base.clone();
        empty_dark.theme_name = String::from("dark");
        let mut empty_light = empty_base;
        empty_light.theme_name = String::from("light");

        let mut overview_dark = overview_base.clone();
        overview_dark.theme_name = String::from("dark");
        overview_dark.open_right_cards = vec![WorkbenchTab::Conversation];
        let mut overview_light = overview_base;
        overview_light.theme_name = String::from("light");
        overview_light.open_right_cards = vec![WorkbenchTab::Conversation];

        let mut snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
        let showcase_dir =
            std::env::var_os("LILIA_REDESIGN_SHOWCASE_DIR").map(std::path::PathBuf::from);
        let showcase_size = Size::new(1440, 900);

        let showcase_cases = [
            ("redesign-empty-dark.png", ThemeAppearance::Dark, empty_dark),
            (
                "redesign-empty-light.png",
                ThemeAppearance::Light,
                empty_light,
            ),
            (
                "redesign-overview-dark.png",
                ThemeAppearance::Dark,
                overview_dark,
            ),
            (
                "redesign-overview-light.png",
                ThemeAppearance::Light,
                overview_light,
            ),
            (
                "redesign-diff-wide-dark.png",
                ThemeAppearance::Dark,
                diff_wide_dark,
            ),
            (
                "redesign-files-wide-dark.png",
                ThemeAppearance::Dark,
                files_wide_dark,
            ),
            (
                "redesign-multi-cards-dark.png",
                ThemeAppearance::Dark,
                multi_cards_dark,
            ),
            (
                "redesign-settings-appearance-dark.png",
                ThemeAppearance::Dark,
                settings_appearance_dark,
            ),
            (
                "redesign-settings-providers-dark.png",
                ThemeAppearance::Dark,
                settings_providers_dark,
            ),
            (
                "redesign-plugins-dark.png",
                ThemeAppearance::Dark,
                plugins_dark,
            ),
        ];

        let mut showcase_frames: Vec<Vec<u8>> = Vec::with_capacity(showcase_cases.len());
        for (idx, (filename, appearance, store)) in showcase_cases.iter().enumerate() {
            let doc_id = DocumentId::new(1170 + idx as u64).expect("doc id");
            let mut document = RuntimeDocument::new(doc_id);
            document
                .context_mut()
                .set_theme_tokens(builtin_theme_arc(*appearance))
                .expect("theme");
            let mut shaper = NanaTextShaper::default();
            let (_mounted, _store) =
                mount_workbench_view(document.context_mut(), doc_id, store.clone()).expect("mount");
            let viewport =
                LayoutViewport::new(showcase_size.width as f32, showcase_size.height as f32);
            for _ in 0..3 {
                document.context_mut().flush_reactive().expect("flush");
                document.flush(viewport, &mut shaper).expect("layout");
            }

            let bg = document
                .context()
                .world()
                .style_model()
                .color(nana_ui::runtime::SemanticColorRole::Background);
            let clear = [bg.r, bg.g, bg.b, bg.a];

            if let Some(dir) = &showcase_dir {
                let written = nana_ui_devtools::offscreen::write_scene(
                    &mut snapshots,
                    dir,
                    filename,
                    document.scene(),
                    showcase_size,
                    clear,
                    None,
                    None,
                )
                .expect("write redesign showcase PNG");
                assert!(written.is_file());
            }

            let image = snapshots
                .paint_image(document.scene(), showcase_size, clear, None, None)
                .expect("paint 1440x900 redesign showcase");
            let pixels = image.pixels();
            assert_eq!(
                pixels.len(),
                (showcase_size.width * showcase_size.height * 4) as usize
            );
            let first = &pixels[..4];
            assert!(
                pixels.as_chunks::<4>().0.iter().any(|px| px != first),
                "{filename} produced uniform flat pixels"
            );
            showcase_frames.push(pixels.to_vec());
        }

        assert_ne!(
            showcase_frames[0], showcase_frames[1],
            "redesign empty Dark and Light snapshots must differ visually"
        );
        assert_ne!(
            showcase_frames[2], showcase_frames[3],
            "redesign overview Dark and Light snapshots must differ visually"
        );

        // Verify compact 960x600 light/dark parity as well.
        let compact_size = Size::new(960, 600);
        let mut compact_frames: Vec<Vec<u8>> = Vec::with_capacity(2);
        for (idx, (appearance, theme_name)) in [
            (ThemeAppearance::Light, "light"),
            (ThemeAppearance::Dark, "dark"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut store = showcase_cases[2].2.clone();
            store.theme_name = String::from(theme_name);
            store.active_tab = WorkbenchTab::Diff;
            store.inspector_width_px = crate::view::default_detail_width_for_viewport(960.0);

            let doc_id = DocumentId::new(1190 + idx as u64).expect("doc id");
            let mut document = RuntimeDocument::new(doc_id);
            document
                .context_mut()
                .set_theme_tokens(builtin_theme_arc(appearance))
                .expect("theme");
            let mut shaper = NanaTextShaper::default();
            let (_mounted, _store) =
                mount_workbench_view(document.context_mut(), doc_id, store).expect("mount");
            let viewport =
                LayoutViewport::new(compact_size.width as f32, compact_size.height as f32);
            for _ in 0..3 {
                document.context_mut().flush_reactive().expect("flush");
                document.flush(viewport, &mut shaper).expect("layout");
            }

            let bg = document
                .context()
                .world()
                .style_model()
                .color(nana_ui::runtime::SemanticColorRole::Background);
            let clear = [bg.r, bg.g, bg.b, bg.a];
            let image = snapshots
                .paint_image(document.scene(), compact_size, clear, None, None)
                .expect("paint 960x600 parity snapshot");
            let pixels = image.pixels();
            let first = &pixels[..4];
            assert!(
                pixels.as_chunks::<4>().0.iter().any(|px| px != first),
                "960x600 {appearance:?} snapshot produced uniform flat pixels"
            );
            compact_frames.push(pixels.to_vec());
        }
        assert_ne!(
            compact_frames[0], compact_frames[1],
            "960x600 Light and Dark snapshots must differ visually"
        );
    }

    #[test]
    fn desktop_ollama_preset_secret_save_clears_draft_and_manages_projects_and_window_state() {
        let home = tempfile::tempdir().expect("temp home");
        let runtime =
            LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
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
        crate::app::write_window_size_to_home(home.path(), 1536.0, 912.0)
            .expect("write window state");
        let restored = crate::app::read_window_size_from_home(home.path());
        assert_eq!(restored, (1536.0, 912.0));
    }
}
