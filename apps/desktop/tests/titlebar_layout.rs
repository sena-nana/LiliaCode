use lilia_harness::{LiliaHarnessRuntime, LiliaMode};
use liliacode_host::actions::ACTION_NEW_CONVERSATION;
use liliacode_host::app::LiliaDesktopApp;
use liliacode_host::messages::{DesktopMessage, ShellMsg};
use liliacode_host::store::{
    ConversationRow, ProjectRow, ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkbenchTab,
};
use liliacode_host::target_ids;
use liliacode_host::view::{compute_breadcrumb_items, mount_workbench_view_with_handles};
use nana_ui::runtime::host::RuntimeDocument;
use nana_ui::runtime::view::{StoreList, StorePath};
use nana_ui::runtime::{
    AppTitleBar, Breadcrumb, DocumentId, Entity, LayoutBox, LayoutViewport, NodeKind, StableNodeId,
    TITLE_BAR_HEIGHT, UiWorld, Workspace,
};
use nana_ui::theme::{ThemeAppearance, builtin_theme_arc};
use nana_ui::{NanaTextShaper, RegionId};
use nana_ui_devtools::offscreen::{OffscreenSnapshots, Size, gpu_probe, write_png};
use nana_ui_platform::WindowId;

fn sample_store(sidebar_visible: bool, sidebar_width_px: u32, tab: WorkbenchTab) -> WorkbenchStore {
    let mut store = WorkbenchStore::initial(LiliaMode::Code);
    store.shell.sidebar_visible = sidebar_visible;
    store.shell.sidebar_width_px = sidebar_width_px;
    store.shell.active_tab = tab;
    store.shell.projects = vec![ProjectRow {
        id: String::from("proj-1"),
        name: String::from("LiliaCode"),
        workspace_path: String::from("D:/LiliaCode"),
    }];
    store.shell.conversations = vec![ConversationRow {
        id: String::from("task-1"),
        project_id: String::from("proj-1"),
        title: String::from("将顶部面包屑改成对话左对齐并利用左上角空间展示补偿按钮与完整长标题"),
        run_state: lilia_harness::ConversationRunState::WaitingUser,
        updated_at_ms: 1_700_000_000_000,
        labels: Vec::new(),
        forked_from: None,
        of_workflow_run: false,
    }];
    store.shell.active_project_id = String::from("proj-1");
    store.shell.active_conversation_id = String::from("task-1");
    store
}

fn find_element_by_tag(world: &UiWorld, root: StableNodeId, tag: &str) -> Option<StableNodeId> {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if let Some(node) = world.node(id) {
            if matches!(&node.kind, NodeKind::Element { tag: t } if t.as_str() == tag) {
                return Some(id);
            }
            stack.extend(node.children.iter().copied());
        }
    }
    None
}

fn primary_region_box(
    doc: &RuntimeDocument,
    shell: Entity<nana_ui::runtime::DesktopShell>,
) -> LayoutBox {
    let workspace_id = doc
        .context()
        .read(shell, |s| s.workspace)
        .expect("read shell")
        .expect("shell workspace");
    let primary_content = doc
        .context()
        .read(Entity::<Workspace>::from_stable_id(workspace_id), |ws| {
            ws.slots
                .iter()
                .find(|slot| slot.id == RegionId::Primary)
                .and_then(|slot| slot.content)
        })
        .expect("read workspace")
        .expect("primary slot content");
    let world = doc.context().world();
    let region_node = world.parent_id(primary_content).unwrap_or(primary_content);
    world
        .layout_box(region_node)
        .or_else(|| world.layout_box(primary_content))
        .expect("primary region layout box")
}

#[test]
fn titlebar_expanded_sidebar_aligns_breadcrumb_with_primary_and_expands_dynamically() {
    let viewport = LayoutViewport::new(1280.0, 800.0);

    for (idx, width_px) in [240u32, 300u32].into_iter().enumerate() {
        let doc_id = DocumentId::new(9801 + idx as u64).expect("valid doc id");
        let mut document = RuntimeDocument::new(doc_id);
        let mut shaper = NanaTextShaper::default();
        let handles = mount_workbench_view_with_handles(
            document.context_mut(),
            doc_id,
            sample_store(true, width_px, WorkbenchTab::Conversation),
        )
        .expect("mount workbench");

        document.context_mut().flush_reactive().expect("flush");
        document.flush(viewport, &mut shaper).expect("layout flush");

        let title_bar_id = document
            .context()
            .read(handles.shell, |s| s.title_bar)
            .expect("read shell")
            .expect("title_bar mounted");
        let world = document.context().world();

        let center_id = find_element_by_tag(world, title_bar_id, "app-title-bar-center")
            .expect("center column exists");
        let center_layout = world.layout_node(center_id).expect("center layout");
        assert!(
            center_layout.intent.hidden,
            "sidebar width {width_px}: AppTitleBar center column must be hidden in content_only mode"
        );

        let leading_slot_id = find_element_by_tag(world, title_bar_id, "app-title-bar-leading")
            .expect("leading slot exists");
        let leading_slot_box = world.layout_box(leading_slot_id).expect("leading slot box");
        let title_leading_id = world
            .node(leading_slot_id)
            .and_then(|n| n.children.first().copied())
            .expect("title_leading child");
        let title_leading_box = world
            .layout_box(title_leading_id)
            .expect("title_leading box");
        let left_zone_id = world
            .node(title_leading_id)
            .and_then(|n| n.children.first().copied())
            .expect("left_zone child");
        let left_zone_box = world.layout_box(left_zone_id).expect("left_zone box");

        let breadcrumb_box = world
            .layout_box(handles.breadcrumb.stable_id())
            .expect("breadcrumb layout box");
        let primary_box = primary_region_box(&document, handles.shell);
        assert!(
            (breadcrumb_box.x - primary_box.x).abs() <= 1.5,
            "sidebar width {width_px}: breadcrumb left ({:.2}) must align with primary left ({:.2}); leading_slot={leading_slot_box:?}, title_leading={title_leading_box:?}, left_zone={left_zone_box:?}, breadcrumb={breadcrumb_box:?}",
            breadcrumb_box.x,
            primary_box.x
        );
        assert!(
            breadcrumb_box.width > 420.0,
            "sidebar width {width_px}: breadcrumb width ({:.2}) should expand beyond old 420px cap on 1280px viewport",
            breadcrumb_box.width
        );

        let more_panels_id = handles
            .targets
            .mounted_node_id(world, target_ids::TITLEBAR_MORE_PANELS)
            .expect("TITLEBAR_MORE_PANELS mounted");
        let more_panels_box = world
            .layout_box(more_panels_id)
            .expect("more_panels layout box");
        assert!(
            breadcrumb_box.x + breadcrumb_box.width <= more_panels_box.x + 0.5,
            "sidebar width {width_px}: breadcrumb ({breadcrumb_box:?}) must not overlap trailing tools ({more_panels_box:?})"
        );

        let bar_controls_id = document
            .context()
            .read(Entity::<AppTitleBar>::from_stable_id(title_bar_id), |bar| {
                bar.controls
            })
            .expect("read AppTitleBar")
            .expect("controls mounted");
        let controls_box = world
            .layout_box(bar_controls_id)
            .expect("controls layout box");
        assert!(
            more_panels_box.x + more_panels_box.width <= controls_box.x + 0.5,
            "trailing tools ({more_panels_box:?}) must not overlap window controls ({controls_box:?})"
        );

        assert!(
            handles
                .targets
                .mounted_node_id(world, target_ids::TITLEBAR_NEW_CONVERSATION)
                .is_none(),
            "expanded sidebar must not mount TITLEBAR_NEW_CONVERSATION"
        );
        assert!(
            handles
                .targets
                .mounted_node_id(world, target_ids::TITLEBAR_SETTINGS)
                .is_none(),
            "expanded sidebar must not mount TITLEBAR_SETTINGS"
        );
        assert!(
            handles
                .targets
                .mounted_node_id(world, target_ids::TITLEBAR_SETTINGS_BACK)
                .is_none(),
            "expanded sidebar must not mount TITLEBAR_SETTINGS_BACK"
        );
    }
}

#[test]
fn titlebar_collapsed_sidebar_shows_compensation_buttons_and_shifts_breadcrumb() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("create app");

    let doc_id = DocumentId::new(9803).expect("valid doc id");
    let mut document = RuntimeDocument::new(doc_id);
    let mut shaper = NanaTextShaper::default();
    let viewport = LayoutViewport::new(1280.0, 800.0);

    app.mount_window(WindowId::PRIMARY, document.context_mut(), doc_id)
        .expect("mount window");
    app.set_viewport_size(1280.0, 800.0);
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    // Collapse sidebar via real app method
    app.toggle_sidebar(WindowId::PRIMARY, document.context_mut())
        .expect("collapse sidebar");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let (new_conversation_id, settings_id, breadcrumb_id) = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(!session.store.shell().sidebar_visible().get_untracked());
        let world = document.context().world();

        let new_conversation_id = session
            .targets
            .mounted_node_id(world, target_ids::TITLEBAR_NEW_CONVERSATION)
            .expect("collapsed conversation must mount TITLEBAR_NEW_CONVERSATION");
        let settings_id = session
            .targets
            .mounted_node_id(world, target_ids::TITLEBAR_SETTINGS)
            .expect("collapsed conversation must mount TITLEBAR_SETTINGS");
        assert!(
            session
                .targets
                .mounted_node_id(world, target_ids::TITLEBAR_SETTINGS_BACK)
                .is_none(),
            "conversation tab must not mount TITLEBAR_SETTINGS_BACK"
        );

        let new_conversation_box = world.layout_box(new_conversation_id).expect("new task box");
        let settings_box = world.layout_box(settings_id).expect("settings box");
        let breadcrumb_id = session.breadcrumb.stable_id();
        let breadcrumb_box = world.layout_box(breadcrumb_id).expect("breadcrumb box");
        let more_panels_id = session
            .targets
            .mounted_node_id(world, target_ids::TITLEBAR_MORE_PANELS)
            .expect("more panels mounted");
        let more_panels_box = world.layout_box(more_panels_id).expect("more panels box");

        assert!(
            new_conversation_box.y >= 0.0
                && new_conversation_box.y + new_conversation_box.height <= TITLE_BAR_HEIGHT + 0.5,
            "TITLEBAR_NEW_CONVERSATION must sit in titlebar: {new_conversation_box:?}"
        );
        assert!(
            settings_box.y >= 0.0 && settings_box.y + settings_box.height <= TITLE_BAR_HEIGHT + 0.5,
            "TITLEBAR_SETTINGS must sit in titlebar: {settings_box:?}"
        );
        assert!(
            new_conversation_box.x + new_conversation_box.width <= settings_box.x + 0.5,
            "TITLEBAR_NEW_CONVERSATION ({new_conversation_box:?}) must sit to the left of TITLEBAR_SETTINGS ({settings_box:?})"
        );
        assert!(
            breadcrumb_box.x >= settings_box.x + settings_box.width + 4.0,
            "breadcrumb ({breadcrumb_box:?}) must sit to the right of TITLEBAR_SETTINGS ({settings_box:?}) with gap"
        );
        assert!(
            breadcrumb_box.x + breadcrumb_box.width <= more_panels_box.x + 0.5,
            "breadcrumb ({breadcrumb_box:?}) must not overlap trailing tools ({more_panels_box:?})"
        );

        (new_conversation_id, settings_id, breadcrumb_id)
    };

    // Activate TITLEBAR_NEW_CONVERSATION -> verify dispatched action & end-to-end conversation creation
    document
        .context_mut()
        .activate_node(new_conversation_id)
        .expect("activate TITLEBAR_NEW_CONVERSATION");
    let msgs = document.context_mut().take_program_messages();
    let new_conversation_action = msgs
        .into_iter()
        .filter_map(|boxed| boxed.downcast::<DesktopMessage>().ok())
        .find_map(|msg| match *msg {
            DesktopMessage::Shell(ShellMsg::DispatchAction(action))
                if action.as_str() == ACTION_NEW_CONVERSATION =>
            {
                Some(action)
            }
            _ => None,
        })
        .expect("activating TITLEBAR_NEW_CONVERSATION must dispatch ACTION_NEW_TASK");

    app.dispatch_window_action(
        WindowId::PRIMARY,
        document.context_mut(),
        &new_conversation_action,
    )
    .expect("execute ACTION_NEW_TASK");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert!(
            !session.store.shell().conversations().is_empty(),
            "ACTION_NEW_TASK must create a task"
        );
        let items = document
            .context()
            .read(Entity::<Breadcrumb>::from_stable_id(breadcrumb_id), |b| {
                b.items.clone()
            })
            .expect("read breadcrumb");
        assert!(!items.is_empty());
    }

    // Activate TITLEBAR_SETTINGS -> verify dispatched SelectTab(Settings)
    document
        .context_mut()
        .activate_node(settings_id)
        .expect("activate TITLEBAR_SETTINGS");
    let msgs = document.context_mut().take_program_messages();
    let target_tab = msgs
        .into_iter()
        .filter_map(|boxed| boxed.downcast::<DesktopMessage>().ok())
        .find_map(|msg| match *msg {
            DesktopMessage::Shell(ShellMsg::SelectTab(tab)) if tab == WorkbenchTab::Settings => {
                Some(tab)
            }
            _ => None,
        })
        .expect("activating TITLEBAR_SETTINGS must dispatch SelectTab(Settings)");

    app.select_tab(WindowId::PRIMARY, document.context_mut(), target_tab)
        .expect("switch to Settings");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");

    let back_id = {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.shell().active_tab().get_untracked(),
            WorkbenchTab::Settings
        );
        let world = document.context().world();
        assert!(
            session
                .targets
                .mounted_node_id(world, target_ids::TITLEBAR_NEW_CONVERSATION)
                .is_none(),
            "Settings tab must unmount TITLEBAR_NEW_CONVERSATION"
        );
        assert!(
            session
                .targets
                .mounted_node_id(world, target_ids::TITLEBAR_SETTINGS)
                .is_none(),
            "Settings tab must unmount TITLEBAR_SETTINGS"
        );
        let back_id = session
            .targets
            .mounted_node_id(world, target_ids::TITLEBAR_SETTINGS_BACK)
            .expect("collapsed Settings tab must mount TITLEBAR_SETTINGS_BACK");
        let back_box = world.layout_box(back_id).expect("back button box");
        let breadcrumb_box = world
            .layout_box(session.breadcrumb.stable_id())
            .expect("settings breadcrumb box");
        assert!(
            breadcrumb_box.x >= back_box.x + back_box.width + 4.0,
            "settings breadcrumb ({breadcrumb_box:?}) must sit to the right of TITLEBAR_SETTINGS_BACK ({back_box:?})"
        );
        back_id
    };

    // Activate TITLEBAR_SETTINGS_BACK -> verify dispatched SelectTab(Conversation)
    document
        .context_mut()
        .activate_node(back_id)
        .expect("activate TITLEBAR_SETTINGS_BACK");
    let msgs = document.context_mut().take_program_messages();
    let back_tab = msgs
        .into_iter()
        .filter_map(|boxed| boxed.downcast::<DesktopMessage>().ok())
        .find_map(|msg| match *msg {
            DesktopMessage::Shell(ShellMsg::SelectTab(tab))
                if tab == WorkbenchTab::Conversation =>
            {
                Some(tab)
            }
            _ => None,
        })
        .expect("activating TITLEBAR_SETTINGS_BACK must dispatch SelectTab(Conversation)");

    app.select_tab(WindowId::PRIMARY, document.context_mut(), back_tab)
        .expect("return to Conversation");
    document.context_mut().flush_reactive().expect("flush");
    document.flush(viewport, &mut shaper).expect("layout flush");
    {
        let session = app.window_session(WindowId::PRIMARY).expect("session");
        assert_eq!(
            session.store.shell().active_tab().get_untracked(),
            WorkbenchTab::Conversation
        );
    }
}

#[test]
fn titlebar_offscreen_snapshots_render_expanded_collapsed_and_settings() {
    let probe = gpu_probe();
    assert!(
        probe.available,
        "offscreen GPU adapter unavailable: {}",
        probe.reason.as_deref().unwrap_or("unknown reason")
    );

    let mut snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
    let size = Size::new(1280, 800);
    let dump_dir =
        std::env::var_os("LILIA_DUMP_TITLEBAR_SNAPSHOT_DIR").map(std::path::PathBuf::from);
    if let Some(ref dir) = dump_dir {
        std::fs::create_dir_all(dir).expect("create snapshot dump dir");
    }

    let cases = [
        (
            "dark_expanded",
            ThemeAppearance::Dark,
            sample_store(true, 240, WorkbenchTab::Conversation),
        ),
        (
            "dark_collapsed",
            ThemeAppearance::Dark,
            sample_store(false, 240, WorkbenchTab::Conversation),
        ),
        (
            "light_expanded",
            ThemeAppearance::Light,
            sample_store(true, 240, WorkbenchTab::Conversation),
        ),
        (
            "dark_settings_collapsed",
            ThemeAppearance::Dark,
            sample_store(false, 240, WorkbenchTab::Settings),
        ),
    ];

    let mut frames = Vec::with_capacity(cases.len());
    for (idx, (name, appearance, store_state)) in cases.into_iter().enumerate() {
        let doc_id = DocumentId::new(9850 + idx as u64).expect("valid doc id");
        let mut document = RuntimeDocument::new(doc_id);
        document
            .context_mut()
            .set_theme_tokens(builtin_theme_arc(appearance))
            .expect("install builtin theme");
        let mut shaper = NanaTextShaper::default();
        let handles =
            mount_workbench_view_with_handles(document.context_mut(), doc_id, store_state)
                .expect("mount workbench");
        let items = compute_breadcrumb_items(handles.store);
        document
            .context_mut()
            .set_breadcrumb_items(handles.breadcrumb, items)
            .expect("sync breadcrumb");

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
        let first = &pixels[..4];
        assert!(
            pixels.as_chunks::<4>().0.iter().any(|px| px != first),
            "{name} snapshot produced uniform flat pixels"
        );
        if let Some(ref dir) = dump_dir {
            let out_path = dir.join(format!("titlebar_{name}.png"));
            write_png(&out_path, size, pixels).expect("write titlebar snapshot png");
        }
        frames.push(pixels.to_vec());
    }

    assert_ne!(
        frames[0], frames[1],
        "expanded vs collapsed dark must differ"
    );
    assert_ne!(frames[0], frames[2], "dark vs light expanded must differ");
    assert_ne!(
        frames[1], frames[3],
        "conversation vs settings collapsed must differ"
    );
}
