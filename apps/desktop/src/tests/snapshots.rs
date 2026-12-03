use lilia_harness::LiliaMode;
use nana_ui::NanaTextShaper;
use nana_ui::runtime::host::RuntimeDocument;
use nana_ui::runtime::{DocumentId, LayoutViewport};
use nana_ui::theme::{ThemeAppearance, builtin_theme_arc};
use nana_ui_devtools::offscreen::{OffscreenSnapshots, Size, gpu_probe};

use crate::store::WorkbenchStore;
use crate::view::mount_workbench_view;

use super::populated_sample_store;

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
            let doc_id = DocumentId::new(1030 + (tab_idx * 10 + theme_idx) as u64).expect("doc id");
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

        let (_mounted, _store) =
            mount_workbench_view(document.context_mut(), doc_id, initial).expect("mount workbench");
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
            let doc_id = DocumentId::new(1070 + (tab_idx * 10 + theme_idx) as u64).expect("doc id");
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
                targets: Vec::new(),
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
        let (_mounted, _store) = mount_workbench_view(document.context_mut(), doc_id, themed_store)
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
    base.git_status_summary = String::from("Branch: main · 1 staged · 1 unstaged · 0 untracked");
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
fn offscreen_snapshots_render_whole_app_redesign_showcase() {
    use crate::store::{
        ContextProviderRow, DiffFileRow, DiffHunkRow, DiffLineRow, GitStatusEntryRow, ProjectRow,
        ProviderProfileRow, RuntimeScopeRow, RuntimeToolRow, SettingsSection, SubagentRow, TaskRow,
        TerminalRecordRow, UserPluginRow, WorkbenchTab, WorkspaceFileEntryRow,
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
        let viewport = LayoutViewport::new(showcase_size.width as f32, showcase_size.height as f32);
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
        let viewport = LayoutViewport::new(compact_size.width as f32, compact_size.height as f32);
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
fn offscreen_snapshots_render_m8_command_palette_composer_and_extension_views() {
    let probe = gpu_probe();
    assert!(
        probe.available,
        "offscreen GPU adapter unavailable: {}",
        probe.reason.as_deref().unwrap_or("unknown reason")
    );

    let mut snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
    let size = Size::new(1440, 900);
    let out_dir = std::env::var_os("LILIA_M8_SNAPSHOT_DIR").map(std::path::PathBuf::from);
    if let Some(dir) = &out_dir {
        std::fs::create_dir_all(dir).expect("create snapshot dir");
    }

    // Case 1: Conversation with Plan Mode, AskUser card, PlanReview card, Composer attachments & right rail
    let mut rich_conv = populated_sample_store();
    rich_conv.active_tab = crate::store::WorkbenchTab::Conversation;
    rich_conv.inspector_visible = true;
    rich_conv.plan_mode_enabled = true;
    rich_conv.approvals.clear();
    rich_conv.pending_approval_count = 0;
    rich_conv.draft_prompt = String::from("请结合 @src/app.rs 完善重构计划");
    rich_conv
        .composer_attachments
        .push(crate::store::ComposerAttachmentRow {
            id: String::from("att-1"),
            filename: String::from("architecture.png"),
            stored_path: String::from("/tmp/architecture.png"),
            mime_type: String::from("image/png"),
            size_bytes: 24_576,
            is_image: true,
            width: Some(1280),
            height: Some(720),
        });
    rich_conv
        .composer_attachments
        .push(crate::store::ComposerAttachmentRow {
            id: String::from("att-2"),
            filename: String::from("src/app.rs"),
            stored_path: String::from("/tmp/app.rs"),
            mime_type: String::from("text/plain"),
            size_bytes: 4_096,
            is_image: false,
            width: None,
            height: None,
        });
    rich_conv
        .pending_plan_reviews
        .push(crate::store::PlanReviewCardRow {
            session_id: String::from("sess-1"),
            turn_id: String::from("turn-1"),
            version: 1,
            interaction_id: String::from("plan-1"),
            title: String::from("M8 桌面端交互重构计划"),
            summary: String::from("在不影响现有事件流的前提下接入计划审批与多模态输入"),
            plan_markdown: String::from("## 实施计划\n\n- 更新附件持久化\n- 接入命令面板与快捷键"),
            steps: vec![
                crate::store::PlanStepRow {
                    title: String::from("更新输入框附件持久化管线"),
                    detail: String::from("支持拖拽、剪贴板粘贴与图片多模态发送"),
                },
                crate::store::PlanStepRow {
                    title: String::from("接入命令面板与全局快捷键"),
                    detail: String::from("Ctrl+K 快速检索并执行工作台动作"),
                },
            ],
            risks: vec![String::from("需确保弹窗遮罩不阻断正常焦点切换")],
        });
    rich_conv
        .pending_ask_users
        .push(crate::store::AskUserCardRow {
            session_id: String::from("sess-1"),
            turn_id: String::from("turn-2"),
            version: 1,
            interaction_id: String::from("ask-1"),
            prompt: String::from("联网搜索工具需要选择一个默认检索后端"),
            questions: vec![crate::store::AskUserQuestionRow {
                id: String::from("provider"),
                question: String::from("请选择默认搜索服务"),
                options: vec![
                    crate::store::AskUserOptionRow {
                        value: String::from("tavily"),
                        label: String::from("Tavily"),
                        description: String::from("面向 AI 的结构化网页摘要"),
                    },
                    crate::store::AskUserOptionRow {
                        value: String::from("brave"),
                        label: String::from("Brave Search"),
                        description: String::from("独立索引，低延迟"),
                    },
                ],
                multi_select: false,
                allow_free_text: true,
            }],
        });
    rich_conv
        .ask_user_selected
        .push(String::from("ask-1::provider::tavily"));

    // Case 2: Command Palette overlay open
    let mut palette_store = populated_sample_store();
    palette_store.command_palette_open = true;
    palette_store.command_palette_query = String::from("切换");
    palette_store.command_palette_selected = 1;

    // Case 3: Plugins view with MCP Servers, Skills & Hooks
    let mut plugins_store = populated_sample_store();
    plugins_store.active_tab = crate::store::WorkbenchTab::Plugins;
    plugins_store.mcp_servers.push(crate::store::McpServerRow {
        name: String::from("filesystem"),
        transport: String::from("stdio"),
        command: String::from("npx"),
        args_text: String::from("-y @modelcontextprotocol/server-filesystem"),
        url: String::new(),
        target_summary: String::from("npx -y @modelcontextprotocol/server-filesystem"),
        enabled: true,
        requires_approval: false,
        scope: String::from("global"),
        has_auth_token: false,
    });
    plugins_store.mcp_servers.push(crate::store::McpServerRow {
        name: String::from("github-remote"),
        transport: String::from("http"),
        command: String::new(),
        args_text: String::new(),
        url: String::from("https://mcp.github.example/v1"),
        target_summary: String::from("https://mcp.github.example/v1"),
        enabled: true,
        requires_approval: true,
        scope: String::from("project"),
        has_auth_token: true,
    });
    plugins_store
        .discovered_skills
        .push(crate::store::ComposerSkillRow {
            name: String::from("code-audit"),
            description: String::from("逐文件检查边界、安全与测试覆盖"),
            source: String::from("工作区"),
            path: String::from(".agents/skills/code-audit/SKILL.md"),
        });
    plugins_store.hook_rules.push(crate::store::HookRuleRow {
        id: String::from("guard-force-push"),
        event: String::from("PreToolUse"),
        matcher: String::from("terminal.*"),
        command: String::from("python"),
        args_text: String::from("scripts/check_git.py"),
        enabled: true,
        scope: String::from("global"),
    });

    // Case 4: Settings Web Search section
    let mut websearch_store = populated_sample_store();
    websearch_store.active_tab = crate::store::WorkbenchTab::Settings;
    websearch_store.active_settings_section = crate::store::SettingsSection::WebSearch;
    websearch_store.web_search_provider = String::from("tavily");
    websearch_store.web_search_endpoint = String::from("https://api.tavily.com/search");
    websearch_store.web_search_max_results = String::from("5");
    websearch_store.web_search_has_key = true;

    let cases = [
        ("m8-conversation-rich", rich_conv),
        ("m8-command-palette", palette_store),
        ("m8-plugins-extensions", plugins_store),
        ("m8-settings-websearch", websearch_store),
    ];

    for (case_idx, (prefix, store)) in cases.iter().enumerate() {
        let mut pair = Vec::new();
        for (theme_idx, (theme_name, appearance)) in [
            ("light", ThemeAppearance::Light),
            ("dark", ThemeAppearance::Dark),
        ]
        .into_iter()
        .enumerate()
        {
            let doc_id = DocumentId::new(1320 + (case_idx * 4 + theme_idx) as u64).expect("doc id");
            let mut document = RuntimeDocument::new(doc_id);
            document
                .context_mut()
                .set_theme_tokens(builtin_theme_arc(appearance))
                .expect("theme");
            let mut shaper = NanaTextShaper::default();
            let mut themed = store.clone();
            themed.theme_name = theme_name.to_owned();
            let (_mounted, _store) =
                mount_workbench_view(document.context_mut(), doc_id, themed).expect("mount");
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
            if let Some(dir) = &out_dir {
                let filename = format!("{prefix}-{theme_name}.png");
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
                .expect("write M8 snapshot PNG");
                assert!(written.is_file());
            }
            let image = snapshots
                .paint_image(document.scene(), size, clear, None, None)
                .expect("paint M8 offscreen snapshot");
            let pixels = image.pixels();
            assert_eq!(pixels.len(), (size.width * size.height * 4) as usize);
            let first = &pixels[..4];
            assert!(
                pixels.as_chunks::<4>().0.iter().any(|px| px != first),
                "{prefix}-{theme_name} produced uniform flat pixels"
            );
            pair.push(pixels.to_vec());
        }
        assert_ne!(
            pair[0], pair[1],
            "{prefix} Light and Dark snapshots must differ visually"
        );
    }
}

#[test]
fn offscreen_snapshots_render_m9_m10_workbench_views() {
    let probe = gpu_probe();
    assert!(
        probe.available,
        "offscreen GPU adapter unavailable: {}",
        probe.reason.as_deref().unwrap_or("unknown reason")
    );

    let mut snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
    let size = Size::new(1440, 900);
    let out_dir = std::env::var_os("LILIA_M9_SNAPSHOT_DIR").map(std::path::PathBuf::from);
    if let Some(dir) = &out_dir {
        std::fs::create_dir_all(dir).expect("create m9 snapshot dir");
    }

    // Case 1: M9 Files syntax-highlighted editor
    let mut files_store = populated_sample_store();
    files_store.active_tab = crate::store::WorkbenchTab::Conversation;
    files_store.inspector_visible = true;
    files_store.inspector_width_px = 680;
    files_store.open_right_cards = vec![crate::store::WorkbenchTab::Files];
    files_store.workspace_files = vec![
        crate::store::WorkspaceFileEntryRow {
            path: String::from("src"),
            name: String::from("src"),
            parent_path: String::new(),
            is_dir: true,
            depth: 0,
        },
        crate::store::WorkspaceFileEntryRow {
            path: String::from("src/lib.rs"),
            name: String::from("lib.rs"),
            parent_path: String::from("src"),
            is_dir: false,
            depth: 1,
        },
    ];
    files_store.selected_file_path = String::from("src/lib.rs");
    files_store.selected_file_language = String::from("rust");
    files_store.selected_file_dirty = true;
    files_store.selected_file_content =
        String::from("pub fn greet(name: &str) -> String {\n    format!(\"Hello, {name}!\")\n}\n");

    // Case 2: M9 Diff interactive hunk/file review & commit
    let mut diff_store = populated_sample_store();
    diff_store.active_tab = crate::store::WorkbenchTab::Conversation;
    diff_store.inspector_visible = true;
    diff_store.inspector_width_px = 680;
    diff_store.open_right_cards = vec![crate::store::WorkbenchTab::Diff];
    diff_store.git_is_repo = true;
    diff_store.git_branch = String::from("main");
    diff_store.git_status_summary = String::from("1 已暂存 · 1 未暂存");
    diff_store.draft_commit_message = String::from("feat: add hunk review controls");
    diff_store.git_entries = vec![
        crate::store::GitStatusEntryRow {
            id: String::from("staged:src/lib.rs"),
            bucket: String::from("Staged"),
            path: String::from("src/lib.rs"),
        },
        crate::store::GitStatusEntryRow {
            id: String::from("unstaged:src/app.rs"),
            bucket: String::from("Unstaged"),
            path: String::from("src/app.rs"),
        },
    ];
    diff_store.diff_files = vec![crate::store::DiffFileRow {
        path: String::from("src/app.rs"),
        is_binary: false,
        hunk_count: 1,
        hunks: vec![crate::store::DiffHunkRow {
            id: String::from("src/app.rs:0"),
            header: String::from("@@ -10,3 +10,3 @@"),
            lines: vec![
                crate::store::DiffLineRow {
                    id: String::from("l0"),
                    kind: String::from("context"),
                    prefix: String::from(" "),
                    text: String::from("fn run() {"),
                },
                crate::store::DiffLineRow {
                    id: String::from("l1"),
                    kind: String::from("removed"),
                    prefix: String::from("-"),
                    text: String::from("    old_call();"),
                },
                crate::store::DiffLineRow {
                    id: String::from("l2"),
                    kind: String::from("added"),
                    prefix: String::from("+"),
                    text: String::from("    new_call();"),
                },
            ],
        }],
    }];

    // Case 3: M9 Dual-Track Interactive PTY TerminalView
    let mut term_store = populated_sample_store();
    term_store.active_tab = crate::store::WorkbenchTab::Conversation;
    term_store.inspector_visible = true;
    term_store.inspector_width_px = 680;
    term_store.open_right_cards = vec![crate::store::WorkbenchTab::Terminal];
    term_store.terminal_subtab = String::from("interactive");
    term_store.pty_tabs = vec![crate::store::PtyTabRow {
        session_id: String::from("pty-1"),
        title: String::from("powershell #1"),
        cwd: String::from("G:\\LiliaCode"),
        shell: String::from("powershell.exe"),
        alive: true,
    }];
    term_store.active_pty_id = String::from("pty-1");
    term_store.pty_output_text = String::from(
        "PS G:\\LiliaCode> cargo test -p lilia-desktop\r\n\x1b[32mtest result: ok. 42 passed; 0 failed\x1b[0m\r\nPS G:\\LiliaCode> ",
    );

    // Case 4: M9 Browser navigation bar + real PNG snapshot viewport + Approve/Reject HostRequest
    let snap_dir = tempfile::tempdir().expect("temp snapshot dir");
    let snap_w: u32 = 320;
    let snap_h: u32 = 180;
    let mut snap_rgba = vec![0u8; (snap_w * snap_h * 4) as usize];
    for y in 0..snap_h {
        for x in 0..snap_w {
            let idx = ((y * snap_w + x) * 4) as usize;
            let header = y < 32;
            let card = (24..296).contains(&x) && (48..156).contains(&y);
            let (r, g, b) = if header {
                (38, 99, 235)
            } else if card {
                (244, 246, 250)
            } else {
                (226, 232, 240)
            };
            snap_rgba[idx] = r;
            snap_rgba[idx + 1] = g;
            snap_rgba[idx + 2] = b;
            snap_rgba[idx + 3] = 255;
        }
    }
    let sample_png_path = snap_dir.path().join("browser-preview.png");
    std::fs::write(
        &sample_png_path,
        crate::composer::encode_rgba_png(snap_w, snap_h, &snap_rgba).expect("encode preview png"),
    )
    .expect("write sample browser preview png");
    let sample_png_str = sample_png_path.to_string_lossy().into_owned();

    let mut browser_store = populated_sample_store();
    browser_store.active_tab = crate::store::WorkbenchTab::Conversation;
    browser_store.inspector_visible = true;
    browser_store.inspector_width_px = 680;
    browser_store.open_right_cards = vec![crate::store::WorkbenchTab::Browser];
    browser_store.browser_available = true;
    browser_store.browser_address_input = String::from("https://example.org/docs");
    browser_store.active_browser_tab_key = String::from("proj-1:task-1:tab-1");
    browser_store.browser_page_excerpt =
        String::from("Example Documentation — Native CDP Browser Session");
    browser_store.browser_viewport_screenshot = sample_png_str.clone();
    browser_store.browser_tabs = vec![crate::store::BrowserTabRow {
        key: String::from("proj-1:task-1:tab-1"),
        project_id: String::from("proj-1"),
        task_id: String::from("task-1"),
        tab_id: String::from("tab-1"),
        safe_url: String::from("https://example.org/docs"),
        title: String::from("Example Docs"),
        control_label: String::from("Agent"),
        is_human_control: false,
        lifecycle: 1,
        page_version: 2,
        target_count: 12,
        targets: Vec::new(),
        screenshot_artifact: sample_png_str,
    }];
    browser_store.browser_host_requests = vec![crate::store::BrowserHostRequestRow {
        id: 7,
        scope_label: String::from("proj-1:task-1:tab-1"),
        kind_label: String::from("Download"),
        detail: String::from("File: report.pdf"),
        lifecycle: 1,
        page_version: 2,
    }];

    // Case 5: M10 Settings -> Legacy Import Wizard + Migration History
    let mut import_store = populated_sample_store();
    import_store.active_tab = crate::store::WorkbenchTab::Settings;
    import_store.active_settings_section = crate::store::SettingsSection::DataImport;
    import_store.draft_legacy_db_path = String::from("C:\\Users\\demo\\.lilia\\db\\lilia.db");
    import_store.legacy_preview_ready = true;
    import_store.legacy_preview_summary = String::from(
        "检测到：3 个项目 · 14 个任务 · 14 个会话 · 128 条消息 · 9 条记忆 · 2 个自动化",
    );
    import_store.migration_runs = vec![crate::store::MigrationRunRow {
        run_id: String::from("mig-1"),
        source_path: String::from("C:\\Users\\demo\\.lilia\\db\\lilia.db"),
        status: String::from("completed"),
        summary: String::from("导入 3 项目 / 14 任务 / 9 记忆 / 2 自动化"),
        error: String::new(),
    }];

    // Case 6: M10 Settings -> Memories
    let mut mem_store = populated_sample_store();
    mem_store.active_tab = crate::store::WorkbenchTab::Settings;
    mem_store.active_settings_section = crate::store::SettingsSection::Memories;
    mem_store.memories = vec![crate::store::MemoryItemRow {
        id: String::from("mem-1"),
        scope: String::from("project"),
        title: String::from("NanaUI 布局约定"),
        content: String::from(
            "水平排列必须使用 Stack::row 或 Stack::bar，边框必须成对设置颜色与宽度",
        ),
        tags_text: String::from("nanaui, layout"),
        source: String::from("auto_extracted"),
    }];

    let mut auto_store = populated_sample_store();
    auto_store.active_tab = crate::store::WorkbenchTab::Settings;
    auto_store.active_settings_section = crate::store::SettingsSection::Automations;
    auto_store.automations = vec![crate::store::AutomationItemRow {
        id: String::from("auto-1"),
        name: String::from("每日依赖安全巡检"),
        prompt: String::from("检查 Cargo.lock 中过期或存在漏洞的依赖并输出摘要"),
        interval_secs: 3600,
        enabled: true,
        last_run_label: String::from("最近执行：2026-12-02 09:00 · 成功"),
    }];
    auto_store.automation_runs = vec![crate::store::AutomationRunRow {
        run_id: String::from("run-1"),
        automation_id: String::from("auto-1"),
        status: String::from("succeeded"),
        summary: String::from("未发现高危安全通告"),
        error: String::new(),
    }];

    let mut profiles_store = populated_sample_store();
    profiles_store.active_tab = crate::store::WorkbenchTab::Settings;
    profiles_store.active_settings_section = crate::store::SettingsSection::Profiles;
    profiles_store.active_profile_name = String::from("rust-reviewer");
    profiles_store.custom_profiles = vec![
        crate::store::CustomProfileRow {
            name: String::from("rust-reviewer"),
            base_mode: String::from("code"),
            model_id: String::from("gpt-4o-mini"),
            instruction_preview: String::from("优先审查所有权、并发安全与性能回归"),
            is_active: true,
        },
        crate::store::CustomProfileRow {
            name: String::from("docs-writer"),
            base_mode: String::from("standard"),
            model_id: String::new(),
            instruction_preview: String::from("保持技术文档简洁准确，输出中英双语要点"),
            is_active: false,
        },
    ];

    let cases = [
        ("m9-files-editor", files_store),
        ("m9-diff-review", diff_store),
        ("m9-terminal-pty", term_store),
        ("m9-browser-controls", browser_store),
        ("m10-settings-legacy-import", import_store),
        ("m10-settings-memories", mem_store),
        ("m10-settings-automations", auto_store),
        ("m10-settings-custom-profiles", profiles_store),
    ];

    for (case_idx, (prefix, store)) in cases.iter().enumerate() {
        let mut pair = Vec::new();
        for (theme_idx, (theme_name, appearance)) in [
            ("light", ThemeAppearance::Light),
            ("dark", ThemeAppearance::Dark),
        ]
        .into_iter()
        .enumerate()
        {
            let doc_id = DocumentId::new(1420 + (case_idx * 4 + theme_idx) as u64).expect("doc id");
            let mut document = RuntimeDocument::new(doc_id);
            document
                .context_mut()
                .set_theme_tokens(builtin_theme_arc(appearance))
                .expect("theme");
            let mut shaper = NanaTextShaper::default();
            let mut themed = store.clone();
            themed.theme_name = theme_name.to_owned();
            let (_mounted, _store) =
                mount_workbench_view(document.context_mut(), doc_id, themed).expect("mount");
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
            if let Some(dir) = &out_dir {
                let filename = format!("{prefix}-{theme_name}.png");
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
                .expect("write M9/M10 snapshot PNG");
                assert!(written.is_file());
            }
            let image = snapshots
                .paint_image(document.scene(), size, clear, None, None)
                .expect("paint M9/M10 snapshot");
            let pixels = image.pixels();
            assert_eq!(pixels.len(), (size.width * size.height * 4) as usize);
            let first = &pixels[..4];
            assert!(
                pixels.as_chunks::<4>().0.iter().any(|px| px != first),
                "{prefix}-{theme_name} produced uniform flat pixels"
            );
            pair.push(pixels.to_vec());
        }
        assert_ne!(
            pair[0], pair[1],
            "{prefix} Light and Dark snapshots must differ visually"
        );
    }
}
