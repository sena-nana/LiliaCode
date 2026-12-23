use lilia_harness::{
    ContextBudgetPlan, DiscoveredProviderModel, LiliaHarnessRuntime, LiliaMode, LiliaModelLimits,
};
use liliacode_host::LiliaDesktopApp;
use liliacode_host::store::{
    ConversationStoreStoreFields, DraftProviderModelRow, SettingsStoreStoreFields,
    TimelineStoreStoreFields, WorkbenchStoreStoreFields,
};
use nana_ui::NanaTextShaper;
use nana_ui::runtime::host::RuntimeDocument;
use nana_ui::runtime::view::StorePath;
use nana_ui::runtime::{DocumentId, LayoutViewport};
use nana_ui_platform::WindowId;

#[test]
fn saving_provider_model_limits_immediately_updates_context_telemetry() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    runtime
        .create_conversation(None, "Context Telemetry")
        .expect("create initial task");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(2001).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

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
            .set(String::from("local-ctx"));
        settings
            .draft_endpoint()
            .set(String::from("http://127.0.0.1:11434/v1"));
        settings.draft_provider_is_default().set(true);
        settings
            .draft_provider_model_rows()
            .set(vec![DraftProviderModelRow::new(
                String::from("custom-big-model"),
                true,
                LiliaModelLimits {
                    context_window: Some(262_144),
                    max_output_tokens: Some(16_384),
                },
            )]);
    }

    app.save_provider_profile(WindowId::PRIMARY, document.context_mut())
        .expect("save initial model limits");

    {
        let timeline = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .conversation()
            .timeline();
        let expected_plan = ContextBudgetPlan::for_limits(262_144, 16_384);
        assert_eq!(
            timeline.telemetry_context_window().get_untracked(),
            262_144
        );
        assert_eq!(
            timeline.telemetry_auto_compact_threshold().get_untracked(),
            expected_plan.auto_compact_threshold
        );
    }

    {
        let settings = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .settings();
        settings
            .editing_provider_id()
            .set(String::from("local-ctx"));
        settings
            .draft_provider_model_rows()
            .set(vec![DraftProviderModelRow::new(
                String::from("custom-big-model"),
                true,
                LiliaModelLimits {
                    context_window: Some(500_000),
                    max_output_tokens: Some(16_384),
                },
            )]);
    }

    app.save_provider_profile(WindowId::PRIMARY, document.context_mut())
        .expect("update model limits");

    {
        let timeline = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .conversation()
            .timeline();
        let expected_plan = ContextBudgetPlan::for_limits(500_000, 16_384);
        assert_eq!(
            timeline.telemetry_context_window().get_untracked(),
            500_000
        );
        assert_eq!(
            timeline.telemetry_auto_compact_threshold().get_untracked(),
            expected_plan.auto_compact_threshold
        );
    }
}

#[test]
fn provider_models_loaded_fills_discovered_limits_without_overwriting_user_values() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(2002).expect("valid document id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    {
        let settings = app
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .settings();
        settings.draft_provider_model_rows().set(vec![
            DraftProviderModelRow::new(
                String::from("model-custom"),
                true,
                LiliaModelLimits {
                    context_window: Some(300_000),
                    max_output_tokens: Some(12_000),
                },
            ),
            DraftProviderModelRow::new(
                String::from("model-empty"),
                false,
                LiliaModelLimits::default(),
            ),
        ]);
    }

    app.handle_provider_models_loaded(
        WindowId::PRIMARY,
        document.context_mut(),
        Ok(vec![
            DiscoveredProviderModel {
                id: String::from("model-custom"),
                limits: LiliaModelLimits {
                    context_window: Some(200_000),
                    max_output_tokens: Some(8_192),
                },
            },
            DiscoveredProviderModel {
                id: String::from("model-empty"),
                limits: LiliaModelLimits {
                    context_window: Some(1_048_576),
                    max_output_tokens: Some(65_536),
                },
            },
            DiscoveredProviderModel {
                id: String::from("model-new"),
                limits: LiliaModelLimits {
                    context_window: Some(256_000),
                    max_output_tokens: Some(16_384),
                },
            },
        ]),
    )
    .expect("handle discovered models");

    let rows = app
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .settings()
        .draft_provider_model_rows()
        .get_untracked();
    assert_eq!(rows.len(), 3);

    let custom = rows.iter().find(|r| r.id == "model-custom").expect("custom");
    assert_eq!(custom.context_window, "300000");
    assert_eq!(custom.max_output, "12000");

    let empty = rows.iter().find(|r| r.id == "model-empty").expect("empty");
    assert_eq!(empty.context_window, "1048576");
    assert_eq!(empty.max_output, "65536");

    let added = rows.iter().find(|r| r.id == "model-new").expect("new");
    assert_eq!(added.context_window, "256000");
    assert_eq!(added.max_output, "16384");
}
