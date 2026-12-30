use lilia_harness::LiliaMode;
use nana_ui::NanaTextShaper;
use nana_ui::runtime::{DocumentId, LayoutViewport};
use nana_ui::theme::{ThemeAppearance, builtin_theme_arc};
use nana_ui_devtools::offscreen::{OffscreenSnapshots, Size, gpu_probe};

use crate::pictures::{Image, Picture};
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
        let mut document = super::open_document(doc_id);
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
            let mut document = super::open_document(doc_id);
            document
                .context_mut()
                .set_theme_tokens(builtin_theme_arc(appearance))
                .expect("install builtin theme");
            let mut shaper = NanaTextShaper::default();
            let mut initial = populated_sample_store();
            initial.shell.active_tab = tab;
            initial.tools.git.git_is_repo = true;
            initial.tools.git.git_branch = String::from("main");
            initial.tools.git.git_status_summary =
                String::from("Branch: main · 0 staged · 1 unstaged · 0 untracked");
            initial
                .tools
                .git
                .git_entries
                .push(crate::store::GitStatusEntryRow {
                    id: String::from("unstaged:src/lib.rs"),
                    bucket: String::from("Unstaged"),
                    path: String::from("src/lib.rs"),
                });
            initial
                .tools
                .git
                .diff_files
                .push(crate::store::DiffFileRow {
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
            initial
                .settings
                .providers
                .push(crate::store::ProviderProfileRow {
                    id: String::from("openai-main"),
                    label: String::from("OpenAI Main"),
                    protocol_family: String::from("openai.chat-completions"),
                    endpoint: String::from("https://api.openai.com/v1"),
                    model: String::from("gpt-4o-mini"),
                    models: vec![String::from("gpt-4o-mini")],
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
        let mut document = super::open_document(doc_id);
        document
            .context_mut()
            .set_theme_tokens(builtin_theme_arc(appearance))
            .expect("install builtin theme");
        let mut shaper = NanaTextShaper::default();
        let mut initial = populated_sample_store();
        initial.shell.active_tab = crate::store::WorkbenchTab::Settings;
        initial.settings.active_settings_section = crate::store::SettingsSection::Advanced;
        initial.settings.advanced_subtab = String::from("extensions");
        initial.settings.runtime_active_mode = String::from("creator");
        initial.settings.runtime_scopes = vec![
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
        initial.settings.runtime_tools = vec![
            crate::store::RuntimeToolRow {
                name: String::from("creator.inspect_runtime"),
            },
            crate::store::RuntimeToolRow {
                name: String::from("creator.scaffold_plugin"),
            },
        ];
        initial.settings.runtime_context_providers = vec![crate::store::ContextProviderRow {
            id: String::from("lilia.context.plugins"),
        }];
        initial.settings.user_plugins = vec![
            crate::store::UserPluginRow {
                plugin_id: String::from("demo-helper"),
                name: String::from("Demo Helper"),
                version: String::from("0.1.0"),
                path: String::from("~/.lilia/plugins/demo-helper"),
                valid: true,
                errors_summary: String::new(),
                disabled: false,
                start: None,
                consent: lilia_harness::PluginConsent::Allowed,
                contents: Default::default(),
            },
            crate::store::UserPluginRow {
                plugin_id: String::from("bad-plugin"),
                name: String::from("Bad Plugin"),
                version: String::from("0.1.0"),
                path: String::from("~/.lilia/plugins/bad-plugin"),
                valid: false,
                errors_summary: String::from("forbidden JS/TS/web files detected: index.js"),
                disabled: false,
                start: None,
                consent: lilia_harness::PluginConsent::Allowed,
                contents: Default::default(),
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
            let mut document = super::open_document(doc_id);
            document
                .context_mut()
                .set_theme_tokens(builtin_theme_arc(appearance))
                .expect("install builtin theme");
            let mut shaper = NanaTextShaper::default();
            let mut initial = populated_sample_store();
            initial.shell.active_tab = tab;
            initial.tools.browser.browser_available = false;
            initial.tools.browser.browser_tabs = vec![crate::store::BrowserTabRow {
                key: String::from("proj-demo:task-demo:tab-1"),
                project_id: String::from("proj-demo"),
                conversation_id: String::from("task-demo"),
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
            initial.tools.browser.browser_host_requests =
                vec![crate::store::BrowserHostRequestRow {
                    id: 7,
                    scope_label: String::from("proj-demo:task-demo:tab-1"),
                    kind_label: String::from("下载"),
                    detail: String::from("文件: report.pdf"),
                    lifecycle: 1,
                    page_version: 3,
                }];
            initial.shell.remote_host_enabled = true;
            initial.shell.remote_state_label = String::from("pairing");
            initial.shell.remote_pc_name = String::from("Lilia Workstation");
            initial.shell.remote_pairing_uri = String::from(
                "lilia-remote://pair?v=1&ticket=t1&endpoint=ep1&name=Lilia&bridge=http%3A%2F%2F127.0.0.1%3A41478",
            );
            initial.shell.remote_devices = vec![crate::store::RemoteDeviceRow {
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
    let mut document = super::open_document(doc_id);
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
    store.shell.active_project_id = String::from("proj-sig");
    store.shell.active_conversation_id = String::from("task-sig");
    store.settings.provider_ready = true;
    store.conversation.timeline.timeline_entries = vec![
        TimelineEntryRow::user(
            "sig-user-1",
            "请帮我检查 `apps/desktop` 的对话时间线布局，确保气泡、步骤轨和 Markdown 渲染清晰。",
        ),
        TimelineEntryRow {
            id: String::from("sig-group-1"),
            role: TimelineRole::Group,
            tone: TimelineTone::Settled,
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
            turn_id: None,
            checkpoint_turn_id: None,
            checkpoint_file_count: 0,
            attached_files: Vec::new(),
            plugin_card: None,
            recalled_memories: Vec::new(),
            used_principles: Vec::new(),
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
        themed_store.shell.theme_name = String::from(theme_name);

        let doc_id = DocumentId::new(1130 + index as u64).expect("valid document id");
        let mut document = super::open_document(doc_id);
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
    base.shell.inspector_visible = true;
    base.tools.git.git_is_repo = true;
    base.tools.git.git_branch = String::from("main");
    base.tools.git.git_status_summary =
        String::from("Branch: main · 1 staged · 1 unstaged · 0 untracked");
    base.tools.git.git_entries = vec![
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
    base.tools.git.diff_files = vec![crate::store::DiffFileRow {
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
                        "    .visible(move || !store.shell().active_tab().get().is_full_page())",
                    ),
                },
            ],
        }],
    }];
    base.tools.terminal.terminal_records = vec![crate::store::TerminalRecordRow {
        id: String::from("term-msg-1"),
        call_summary: String::from("terminal.exec (cargo check -p lilia-desktop)"),
        exit_label: String::from("exit 0"),
        is_error: false,
        stdout: String::from("Finished `dev` profile in 3.8s"),
        stderr: String::new(),
        duration_label: String::from("3812 ms"),
    }];
    base.tools.subagents.subagents = vec![crate::store::SubagentRow {
        subagent_id: String::from("agent-verify-ui"),
        name: String::from("验证桌面布局"),
        status: String::from("completed"),
        summary: String::new(),
        end_cause: None,
        overview: lilia_harness::SubagentOverview::default(),
    }];
    base.settings.runtime_tools = vec![
        crate::store::RuntimeToolRow {
            name: String::from("workspace.read_file"),
        },
        crate::store::RuntimeToolRow {
            name: String::from("coding.git_diff"),
        },
    ];
    base.conversation.timeline.timeline_entries = vec![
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
            "已完成贴边单工作台重构：右侧按需展开单一工程面板，点击任一改动文件或时间线步骤即可直接查看详情。",
        ),
    ];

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
            crate::store::WorkbenchTab::Settings,
            460,
            "settings-center-dark",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut store = base.clone();
        store.shell.theme_name = String::from(theme_name);
        store.shell.active_tab = tab;
        store.shell.inspector_width_px = width;
        if tab == crate::store::WorkbenchTab::Diff {
            store.shell.activity_focus_id = String::from("apps/desktop/src/view.rs");
        }

        let doc_id = DocumentId::new(1150 + idx as u64).expect("doc id");
        let mut document = super::open_document(doc_id);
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
        ContextProviderRow, ConversationRow, DiffFileRow, DiffHunkRow, DiffLineRow,
        GitStatusEntryRow, ProjectRow, ProviderProfileRow, RuntimeScopeRow, RuntimeToolRow,
        SettingsSection, SubagentRow, TerminalRecordRow, UserPluginRow, WorkbenchTab,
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
    overview_base.shell.active_project_id = String::from("proj-lilia");
    overview_base.shell.active_conversation_id = String::from("task-layout");
    overview_base.shell.projects = vec![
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
    overview_base.shell.conversations = vec![
        ConversationRow {
            id: String::from("task-layout"),
            project_id: String::from("proj-lilia"),
            title: String::from("全应用布局与信息架构重构"),
            run_state: lilia_harness::ConversationRunState::Running,
            updated_at_ms: 0,
            labels: Vec::new(),
            forked_from: None,
            of_workflow_run: false,
        },
        ConversationRow {
            id: String::from("task-diff"),
            project_id: String::from("proj-lilia"),
            title: String::from("接入原生 DiffView 分栏对比"),
            run_state: lilia_harness::ConversationRunState::Idle,
            updated_at_ms: 0,
            labels: Vec::new(),
            forked_from: None,
            of_workflow_run: false,
        },
        ConversationRow {
            id: String::from("task-tree"),
            project_id: String::from("proj-nana"),
            title: String::from("优化 TreeView 折叠节点间距"),
            run_state: lilia_harness::ConversationRunState::Idle,
            updated_at_ms: 0,
            labels: Vec::new(),
            forked_from: None,
            of_workflow_run: false,
        },
    ];
    overview_base.settings.providers = vec![
        ProviderProfileRow {
            id: String::from("openai-main"),
            label: String::from("OpenAI Main"),
            protocol_family: String::from("openai.chat-completions"),
            endpoint: String::from("https://api.openai.com/v1"),
            model: String::from("gpt-4o-mini"),
            models: vec![String::from("gpt-4o-mini")],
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
            models: vec![String::from("claude-sonnet-4-20250514")],
            credential_key: String::from("provider.anthropic-main"),
            is_default: false,
            has_credential: true,
            is_local_keyless: false,
        },
    ];
    overview_base.shell.inspector_visible = true;
    overview_base.shell.inspector_width_px = 320;
    overview_base.tools.git.git_is_repo = true;
    overview_base.tools.git.git_branch = String::from("feat/whole-app-redesign");
    overview_base.tools.git.git_status_summary =
        String::from("feat/whole-app-redesign · 1 个暂存 · 2 个未暂存 · 0 个未跟踪");
    overview_base.tools.git.git_entries = vec![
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
    overview_base.tools.git.diff_files = vec![DiffFileRow {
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
    overview_base.tools.files.workspace_files = vec![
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
    overview_base.tools.files.selected_file_path = String::from("apps/desktop/src/view.rs");
    overview_base.tools.files.selected_file_content = String::from(
        "pub(crate) fn default_detail_width_for_viewport(viewport_width_px: f32) -> u32 {\n    (viewport_width_px * 0.44).clamp(380.0, 640.0).round() as u32\n}\n",
    );
    overview_base.tools.terminal.terminal_records = vec![TerminalRecordRow {
        id: String::from("term-1"),
        call_summary: String::from("cargo check -p lilia-desktop"),
        exit_label: String::from("exit 0"),
        is_error: false,
        stdout: String::from("Finished `dev` profile in 4.1s"),
        stderr: String::new(),
        duration_label: String::from("4120 ms"),
    }];
    overview_base.tools.subagents.subagents = vec![SubagentRow {
        subagent_id: String::from("redesign-work-surface"),
        name: String::from("装配文件浏览器"),
        status: String::from("completed"),
        summary: String::new(),
        end_cause: None,
        overview: lilia_harness::SubagentOverview::default(),
    }];
    overview_base.settings.runtime_tools = vec![
        RuntimeToolRow {
            name: String::from("workspace.read_file"),
        },
        RuntimeToolRow {
            name: String::from("coding.git_diff"),
        },
    ];
    overview_base.conversation.timeline.timeline_entries = vec![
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
    overview_base.shell.toast_visible = true;
    overview_base.shell.toast_tone = String::from("success");
    overview_base.shell.toast_message = String::from("已打开项目 LiliaCode");

    let mut diff_wide_dark = overview_base.clone();
    diff_wide_dark.shell.theme_name = String::from("dark");
    diff_wide_dark.shell.active_tab = WorkbenchTab::Diff;
    diff_wide_dark.shell.active_right_panel = WorkbenchTab::Diff;
    diff_wide_dark.shell.inspector_width_px = 634;
    diff_wide_dark.shell.diff_split_layout = false;
    diff_wide_dark.shell.activity_focus_id = String::from("apps/desktop/src/view.rs");
    diff_wide_dark.shell.toast_visible = false;

    let mut files_wide_dark = overview_base.clone();
    files_wide_dark.shell.theme_name = String::from("dark");
    files_wide_dark.shell.active_tab = WorkbenchTab::Files;
    files_wide_dark.shell.active_right_panel = WorkbenchTab::Files;
    files_wide_dark.shell.inspector_width_px = 634;
    files_wide_dark.shell.toast_visible = false;

    let mut multi_cards_dark = overview_base.clone();
    multi_cards_dark.shell.theme_name = String::from("dark");
    multi_cards_dark.shell.active_tab = WorkbenchTab::Terminal;
    multi_cards_dark.shell.active_right_panel = WorkbenchTab::Terminal;
    multi_cards_dark.shell.inspector_width_px = 634;
    multi_cards_dark.shell.diff_split_layout = false;
    multi_cards_dark.shell.toast_visible = false;

    let mut settings_appearance_dark = overview_base.clone();
    settings_appearance_dark.shell.theme_name = String::from("dark");
    settings_appearance_dark.shell.active_tab = WorkbenchTab::Settings;
    settings_appearance_dark.settings.active_settings_section = SettingsSection::Appearance;
    settings_appearance_dark.shell.inspector_visible = false;
    settings_appearance_dark.shell.toast_visible = false;

    let mut settings_providers_dark = overview_base.clone();
    settings_providers_dark.shell.theme_name = String::from("dark");
    settings_providers_dark.shell.active_tab = WorkbenchTab::Settings;
    settings_providers_dark.settings.active_settings_section = SettingsSection::Providers;
    settings_providers_dark.shell.inspector_visible = false;
    settings_providers_dark.shell.toast_visible = false;
    settings_providers_dark.settings.draft_provider_id = String::from("openai-main");
    settings_providers_dark.settings.editing_provider_id = String::from("openai-main");
    settings_providers_dark.settings.draft_provider_label = String::from("OpenAI");
    settings_providers_dark.settings.draft_protocol_family =
        String::from("openai.chat-completions");
    settings_providers_dark.settings.draft_endpoint = String::from("https://api.openai.com/v1");
    settings_providers_dark.settings.provider_draft_open = true;
    settings_providers_dark.settings.draft_provider_model_rows = vec![
        crate::store::DraftProviderModelRow::new(
            String::from("gpt-4o"),
            true,
            lilia_harness::LiliaModelLimits {
                context_window: Some(128_000),
                max_output_tokens: Some(16_000),
            },
        ),
        crate::store::DraftProviderModelRow::new(
            String::from("gpt-4o-mini"),
            true,
            lilia_harness::LiliaModelLimits::default(),
        ),
        crate::store::DraftProviderModelRow::new(
            String::from("gpt-4.1"),
            false,
            lilia_harness::LiliaModelLimits::default(),
        ),
    ];

    let mut provider_catalog_dark = settings_providers_dark.clone();
    provider_catalog_dark.settings.provider_catalog_open = true;

    let mut plugins_dark = overview_base.clone();
    plugins_dark.shell.theme_name = String::from("dark");
    plugins_dark.shell.active_tab = WorkbenchTab::Settings;
    plugins_dark.settings.active_settings_section = SettingsSection::Advanced;
    plugins_dark.settings.advanced_subtab = String::from("extensions");
    plugins_dark.shell.inspector_visible = false;
    plugins_dark.shell.toast_visible = false;
    plugins_dark.settings.runtime_active_mode = String::from("creator");
    plugins_dark.settings.runtime_scopes = vec![RuntimeScopeRow {
        scope_id: String::from("scope-workspace"),
        plugin_id: String::from("lilia-plugin-workspace"),
        generation: 2,
        state: String::from("active"),
    }];
    plugins_dark.settings.runtime_context_providers = vec![ContextProviderRow {
        id: String::from("lilia.context.plugins"),
    }];
    plugins_dark.settings.user_plugins = vec![
        UserPluginRow {
            plugin_id: String::from("rust-workspace-helper"),
            name: String::from("Rust Workspace Helper"),
            version: String::from("0.2.0"),
            path: String::from("~/.lilia/plugins/rust-workspace-helper"),
            valid: true,
            errors_summary: String::new(),
            disabled: false,
            start: None,
            consent: lilia_harness::PluginConsent::Allowed,
            contents: Default::default(),
        },
        UserPluginRow {
            plugin_id: String::from("git-commit-reviewer"),
            name: String::from("Git Commit Reviewer"),
            version: String::from("0.1.4"),
            path: String::from("~/.lilia/plugins/git-commit-reviewer"),
            valid: true,
            errors_summary: String::new(),
            disabled: false,
            start: None,
            consent: lilia_harness::PluginConsent::Allowed,
            contents: Default::default(),
        },
    ];

    let mut empty_dark = empty_base.clone();
    empty_dark.shell.theme_name = String::from("dark");
    let mut empty_light = empty_base;
    empty_light.shell.theme_name = String::from("light");

    let mut home_base = overview_base.clone();
    home_base.conversation = empty_dark.conversation.clone();
    home_base.shell.providers_initialized = true;
    home_base.settings.provider_ready = true;
    home_base.shell.dock_hidden = crate::store::default_dock_hidden();
    home_base.shell.active_conversation_id = String::from("task-new");
    let now = home_base.shell.now_unix_ms;
    let row = |id: &str, project: &str, title: &str, minutes: i64| ConversationRow {
        id: id.to_owned(),
        project_id: project.to_owned(),
        title: title.to_owned(),
        run_state: lilia_harness::ConversationRunState::Idle,
        updated_at_ms: now - minutes * 60_000,
        labels: Vec::new(),
        forked_from: None,
        of_workflow_run: false,
    };
    home_base.shell.conversations = vec![
        row(
            "task-new",
            "proj-lilia",
            lilia_harness::DEFAULT_CONVERSATION_TITLE,
            0,
        ),
        row("task-1", "proj-lilia", "全应用布局与信息架构重构", 4),
        row("task-2", "proj-lilia", "接入原生 DiffView 分栏对比", 35),
        row("task-3", "proj-lilia", "修复终端滚动后选区错位", 180),
        row("task-4", "proj-lilia", "整理发布说明", 60 * 26),
        row(
            "task-5",
            "proj-lilia",
            "升级 NanaUI 依赖并核对控件变化",
            60 * 50,
        ),
        row("task-6", "proj-lilia", "导入旧版会话", 60 * 24 * 9),
        row("task-7", "proj-lilia", "调查启动变慢", 60 * 24 * 40),
        row("task-8", "proj-nana", "优化 TreeView 折叠节点间距", 12),
    ];
    home_base.conversation.live.generating_conversation_ids = vec![String::from("task-1")];
    home_base.conversation.live.unread_conversation_ids = vec![String::from("task-2")];
    home_base.shell.global_pending_interactions = vec![crate::store::GlobalPendingInteractionRow {
        conversation_id: String::from("task-8"),
        conversation_title: String::from("优化 TreeView 折叠节点间距"),
        kind_label: String::from("待审批 1"),
        count: 1,
    }];
    let mut home_dark = home_base.clone();
    home_dark.shell.theme_name = String::from("dark");
    let mut home_light = home_base;
    home_light.shell.theme_name = String::from("light");

    let mut overview_dark = overview_base.clone();
    overview_dark.shell.theme_name = String::from("dark");
    overview_dark.shell.active_right_panel = WorkbenchTab::Diff;
    let mut overview_light = overview_base;
    overview_light.shell.theme_name = String::from("light");
    overview_light.shell.active_right_panel = WorkbenchTab::Diff;

    let mut session_dark = overview_dark.clone();
    session_dark.conversation.interactions = crate::store::InteractionsStore::initial();
    session_dark.shell.active_right_panel = WorkbenchTab::Terminal;
    session_dark.tools.terminal.terminal_subtab = String::from("agent");
    let todo = |content: &str, status| lilia_harness::TodoItem {
        content: content.to_owned(),
        status,
    };
    session_dark.conversation.session.todos = vec![
        todo("梳理首屏布局", lilia_harness::TodoStatus::Completed),
        todo("接入分栏对比", lilia_harness::TodoStatus::InProgress),
        todo("补充键盘导航测试", lilia_harness::TodoStatus::Pending),
    ];
    session_dark.conversation.session.todos_expanded = true;
    session_dark.conversation.session.subagent_approvals =
        vec![crate::store::SubagentApprovalRow {
            id: 1,
            conversation_id: session_dark.shell.active_conversation_id.clone(),
            tool: String::from("terminal.exec"),
            detail: String::from("cargo test --workspace\ncwd: apps/desktop"),
        }];
    session_dark.conversation.session.processes = vec![
        crate::store::AgentProcessRow {
            process_id: String::from("proc-1"),
            title: String::from("开发服务器"),
            running: true,
            stopped: false,
            exit_code: None,
            output: String::from("ready on http://localhost:3000\n"),
        },
        crate::store::AgentProcessRow {
            process_id: String::from("proc-2"),
            title: String::from("cargo watch -x check"),
            running: false,
            stopped: false,
            exit_code: Some(101),
            output: String::new(),
        },
    ];
    let mut permissions_dark = settings_providers_dark.clone();
    permissions_dark.settings.active_settings_section = SettingsSection::Permissions;
    permissions_dark.settings.isolation_enabled = true;
    permissions_dark.settings.draft_isolation_writable_paths = String::from("/home/me/.cargo");
    let mut provider_advanced_dark = settings_providers_dark.clone();
    provider_advanced_dark.settings.provider_advanced_open = true;
    let mut hook_editor_dark = settings_providers_dark.clone();
    hook_editor_dark.settings.active_settings_section = SettingsSection::Advanced;
    hook_editor_dark.settings.advanced_subtab = String::from("hooks");
    hook_editor_dark.settings.active_editor = crate::store::SettingsEditor::Hook;
    hook_editor_dark.settings.draft_hook_kind = String::from("prompt");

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
        ("redesign-home-dark.png", ThemeAppearance::Dark, home_dark),
        (
            "redesign-home-light.png",
            ThemeAppearance::Light,
            home_light,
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
            "redesign-settings-provider-catalog-dark.png",
            ThemeAppearance::Dark,
            provider_catalog_dark,
        ),
        (
            "redesign-plugins-dark.png",
            ThemeAppearance::Dark,
            plugins_dark,
        ),
        (
            "redesign-session-activity-dark.png",
            ThemeAppearance::Dark,
            session_dark,
        ),
        (
            "redesign-settings-permissions-dark.png",
            ThemeAppearance::Dark,
            permissions_dark,
        ),
        (
            "redesign-settings-provider-advanced-dark.png",
            ThemeAppearance::Dark,
            provider_advanced_dark,
        ),
        (
            "redesign-settings-hook-editor-dark.png",
            ThemeAppearance::Dark,
            hook_editor_dark,
        ),
    ];

    let mut showcase_frames: Vec<Vec<u8>> = Vec::with_capacity(showcase_cases.len());
    for (idx, (filename, appearance, store)) in showcase_cases.iter().enumerate() {
        let doc_id = DocumentId::new(1170 + idx as u64).expect("doc id");
        let mut document = super::open_document(doc_id);
        document
            .context_mut()
            .set_theme_tokens(builtin_theme_arc(*appearance))
            .expect("theme");
        let mut shaper = NanaTextShaper::default();
        let (_mounted, _store) =
            mount_workbench_view(document.context_mut(), doc_id, store.clone()).expect("mount");
        let viewport = LayoutViewport::new(showcase_size.width as f32, showcase_size.height as f32);
        for step in 0..3 {
            document.context_mut().flush_reactive().expect("flush");
            document.flush(viewport, &mut shaper).expect("layout");
            if step == 1 {
                document
                    .context_mut()
                    .advance_animations(std::time::Duration::from_secs(1));
            }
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
        store.shell.theme_name = String::from(theme_name);
        store.shell.active_tab = WorkbenchTab::Diff;
        store.shell.inspector_width_px = crate::view::default_detail_width_for_viewport(960.0);

        let doc_id = DocumentId::new(1190 + idx as u64).expect("doc id");
        let mut document = super::open_document(doc_id);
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
    rich_conv.shell.active_tab = crate::store::WorkbenchTab::Conversation;
    rich_conv.shell.inspector_visible = true;
    rich_conv.conversation.composer.plan_mode_enabled = true;
    rich_conv.conversation.interactions.approvals.clear();
    rich_conv.conversation.interactions.pending_approval_count = 0;
    rich_conv.conversation.composer.draft_prompt = String::from("请结合 @src/app.rs 完善重构计划");
    rich_conv.conversation.composer.composer_attachments.push(
        crate::store::ComposerAttachmentRow {
            id: String::from("att-1"),
            filename: String::from("architecture.png"),
            stored_path: String::from("/tmp/architecture.png"),
            mime_type: String::from("image/png"),
            size_bytes: 24_576,
            is_image: true,
            width: Some(1280),
            height: Some(720),
        },
    );
    rich_conv.conversation.composer.composer_attachments.push(
        crate::store::ComposerAttachmentRow {
            id: String::from("att-2"),
            filename: String::from("src/app.rs"),
            stored_path: String::from("/tmp/app.rs"),
            mime_type: String::from("text/plain"),
            size_bytes: 4_096,
            is_image: false,
            width: None,
            height: None,
        },
    );
    rich_conv
        .conversation
        .interactions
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
        .conversation
        .interactions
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
        .conversation
        .interactions
        .ask_user_selected
        .push(String::from("ask-1::provider::tavily"));

    // Case 2: Settings -> MCP Servers section
    let mut mcp_store = populated_sample_store();
    mcp_store.shell.active_tab = crate::store::WorkbenchTab::Settings;
    mcp_store.settings.active_settings_section = crate::store::SettingsSection::Capabilities;
    mcp_store.settings.capabilities_subtab = String::from("mcp");
    mcp_store
        .settings
        .mcp_servers
        .push(crate::store::McpServerRow {
            shown: None,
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
            connected: true,
            allowed: true,
            sign_in_readable: false,
            tool_names: vec![String::from("read_file"), String::from("list_directory")],
            last_error: String::new(),
        });
    mcp_store
        .settings
        .mcp_servers
        .push(crate::store::McpServerRow {
            shown: None,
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
            connected: false,
            allowed: true,
            sign_in_readable: false,
            tool_names: Vec::new(),
            last_error: String::new(),
        });

    mcp_store
        .settings
        .mcp_servers
        .push(crate::store::McpServerRow {
            shown: None,
            name: String::from("office-tools"),
            transport: String::from("http"),
            command: String::new(),
            args_text: String::new(),
            url: String::from("http://192.168.1.20:8080/mcp"),
            target_summary: String::from("http://192.168.1.20:8080/mcp"),
            enabled: true,
            requires_approval: true,
            scope: String::from("global"),
            has_auth_token: true,
            connected: true,
            allowed: true,
            sign_in_readable: true,
            tool_names: Vec::new(),
            last_error: String::new(),
        });
    let mut mcp_form_store = mcp_store.clone();
    let form = &mut mcp_form_store.settings;
    form.active_editor = crate::store::SettingsEditor::Mcp;
    form.draft_mcp_name = String::from("office-tools");
    form.draft_mcp_editing_name = form.draft_mcp_name.clone();
    form.draft_mcp_editing_scope = String::from("global");
    form.draft_mcp_transport = String::from("http");
    form.draft_mcp_url = String::from("http://192.168.1.20:8080/mcp");

    // Case 3: Settings -> Skills section
    let mut skills_store = populated_sample_store();
    skills_store.shell.active_tab = crate::store::WorkbenchTab::Settings;
    skills_store.settings.active_settings_section = crate::store::SettingsSection::Capabilities;
    skills_store.settings.capabilities_subtab = String::from("skills");
    skills_store
        .conversation
        .composer
        .discovered_skills
        .push(crate::store::ComposerSkillRow {
            name: String::from("code-audit"),
            description: String::from("逐文件检查边界、安全与测试覆盖"),
            source: String::from("工作区"),
            path: String::from(".agents/skills/code-audit/SKILL.md"),
        });
    skills_store
        .settings
        .hook_rules
        .push(crate::store::HookRuleRow {
            shown: None,
            id: String::from("guard-force-push"),
            event: String::from("PreToolUse"),
            matcher: String::from("terminal.*"),
            command: String::from("python"),
            args_text: String::from("scripts/check_git.py"),
            allowed: true,
            enabled: true,
            scope: String::from("global"),
        });

    // Case 4: Settings Web Search section
    let mut websearch_store = populated_sample_store();
    websearch_store.shell.active_tab = crate::store::WorkbenchTab::Settings;
    websearch_store.settings.active_settings_section = crate::store::SettingsSection::Capabilities;
    websearch_store.settings.capabilities_subtab = String::from("web_search");
    websearch_store.settings.web_search_provider = String::from("tavily");
    websearch_store.settings.web_search_endpoint = String::from("https://api.tavily.com/search");
    websearch_store.settings.web_search_max_results = String::from("5");
    websearch_store.settings.web_search_has_key = Some(true);

    let cases = [
        ("m8-conversation-rich", rich_conv),
        ("m8-settings-mcp", mcp_store),
        ("m8-settings-mcp-form", mcp_form_store),
        ("m8-settings-skills", skills_store),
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
            let mut document = super::open_document(doc_id);
            document
                .context_mut()
                .set_theme_tokens(builtin_theme_arc(appearance))
                .expect("theme");
            let mut shaper = NanaTextShaper::default();
            let mut themed = store.clone();
            themed.shell.theme_name = theme_name.to_owned();
            let (_mounted, _store) =
                mount_workbench_view(document.context_mut(), doc_id, themed).expect("mount");
            let viewport = LayoutViewport::new(size.width as f32, size.height as f32);
            for step in 0..3 {
                document.context_mut().flush_reactive().expect("flush");
                document.flush(viewport, &mut shaper).expect("layout");
                if step == 1 {
                    document
                        .context_mut()
                        .advance_animations(std::time::Duration::from_secs(1));
                }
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
    files_store.shell.active_tab = crate::store::WorkbenchTab::Files;
    files_store.shell.inspector_visible = true;
    files_store.shell.inspector_width_px = 680;
    files_store.shell.active_right_panel = crate::store::WorkbenchTab::Files;
    files_store.tools.files.workspace_files = vec![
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
    files_store.tools.files.selected_file_path = String::from("src/lib.rs");
    files_store.tools.files.selected_file_language = String::from("rust");
    files_store.tools.files.selected_file_dirty = true;
    files_store.tools.files.selected_file_content =
        String::from("pub fn greet(name: &str) -> String {\n    format!(\"Hello, {name}!\")\n}\n");

    // Case 2: M9 Diff interactive hunk/file review & commit
    let mut diff_store = populated_sample_store();
    diff_store.shell.active_tab = crate::store::WorkbenchTab::Diff;
    diff_store.shell.inspector_visible = true;
    diff_store.shell.inspector_width_px = 680;
    diff_store.shell.active_right_panel = crate::store::WorkbenchTab::Diff;
    diff_store.tools.git.git_is_repo = true;
    diff_store.tools.git.git_branch = String::from("main");
    diff_store.tools.git.git_status_summary = String::from("1 已暂存 · 1 未暂存");
    diff_store.tools.git.draft_commit_message = String::from("feat: add hunk review controls");
    diff_store.tools.git.git_entries = vec![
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
    diff_store.tools.git.diff_files = vec![crate::store::DiffFileRow {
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
    term_store.shell.active_tab = crate::store::WorkbenchTab::Terminal;
    term_store.shell.inspector_visible = true;
    term_store.shell.inspector_width_px = 680;
    term_store.shell.active_right_panel = crate::store::WorkbenchTab::Terminal;
    term_store.tools.terminal.terminal_subtab = String::from("interactive");
    term_store.tools.terminal.pty_tabs = vec![crate::store::PtyTabRow {
        session_id: String::from("pty-1"),
        title: String::from("powershell #1"),
        cwd: String::from("G:\\LiliaCode"),
        shell: String::from("powershell.exe"),
        alive: true,
        exit_code: None,
    }];
    term_store.tools.terminal.active_pty_id = String::from("pty-1");
    term_store.tools.terminal.pty_screen = super::sample_grid_snapshot(
        80,
        24,
        &[
            (
                0,
                0,
                "PS G:\\LiliaCode> cargo test -p lilia-desktop",
                lilia_contracts::TerminalCellColor::Default,
            ),
            (
                1,
                0,
                "test result: ok. 42 passed; 0 failed",
                lilia_contracts::TerminalCellColor::Indexed(2),
            ),
            (
                2,
                0,
                "PS G:\\LiliaCode> ",
                lilia_contracts::TerminalCellColor::Default,
            ),
        ],
    );

    // Case 4: M9 Browser navigation bar + real HostTexture RGBA8 snapshot viewport + Approve/Reject HostRequest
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
    super::write_sample_png(&sample_png_path, snap_w, snap_h, &snap_rgba);
    let sample_png_str = sample_png_path.to_string_lossy().into_owned();
    let m9_host_textures = nana_ui::HostTextureRegistry::new();
    let m9_gpu_renderers = snapshots.default_gpu_renderers();
    let m9_picture = Picture::new(&m9_host_textures, [snap_w, snap_h]);
    snapshots
        .upload_rgba8_texture(
            &m9_host_textures,
            m9_picture.slot(),
            snap_w,
            snap_h,
            nana_ui::HostTextureRgba8Format::SrgbStraight,
            &snap_rgba,
        )
        .expect("upload m9 browser rgba8");

    let mut browser_store = populated_sample_store();
    browser_store.shell.active_tab = crate::store::WorkbenchTab::Browser;
    browser_store.shell.inspector_visible = true;
    browser_store.shell.inspector_width_px = 680;
    browser_store.shell.active_right_panel = crate::store::WorkbenchTab::Browser;
    browser_store.tools.browser.browser_available = true;
    browser_store.tools.browser.browser_address_input = String::from("https://example.org/docs");
    browser_store.tools.browser.active_browser_tab_key = String::from("proj-1:task-1:tab-1");
    browser_store.tools.browser.browser_page_excerpt =
        String::from("Example Documentation — Native CDP Browser Session");
    browser_store.tools.browser.browser_viewport = Some(crate::store::BrowserView {
        picture: m9_picture,
        image: Image {
            size: [snap_w, snap_h],
            rgba: snap_rgba.into(),
        },
    });
    browser_store.tools.browser.browser_tabs = vec![crate::store::BrowserTabRow {
        key: String::from("proj-1:task-1:tab-1"),
        project_id: String::from("proj-1"),
        conversation_id: String::from("task-1"),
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
    browser_store.tools.browser.browser_host_requests = vec![crate::store::BrowserHostRequestRow {
        id: 7,
        scope_label: String::from("proj-1:task-1:tab-1"),
        kind_label: String::from("下载"),
        detail: String::from("文件: report.pdf"),
        lifecycle: 1,
        page_version: 2,
    }];

    // Case 5: M10 Settings -> Legacy Import Wizard + Migration History
    let mut import_store = populated_sample_store();
    import_store.shell.active_tab = crate::store::WorkbenchTab::Settings;
    import_store.settings.active_settings_section = crate::store::SettingsSection::Advanced;
    import_store.settings.advanced_subtab = String::from("data_import");
    import_store.settings.draft_legacy_db_path =
        String::from("C:\\Users\\demo\\.lilia\\db\\lilia.db");
    import_store.settings.legacy_preview_ready = true;
    import_store.settings.legacy_preview_summary = String::from(
        "检测到：3 个项目 · 14 个任务 · 14 个会话 · 128 条消息 · 9 条记忆 · 2 个自动化",
    );
    import_store.settings.migration_runs = vec![crate::store::MigrationRunRow {
        run_id: String::from("mig-1"),
        source_path: String::from("C:\\Users\\demo\\.lilia\\db\\lilia.db"),
        status: String::from("completed"),
        summary: String::from("导入 3 项目 / 14 任务 / 9 记忆 / 2 自动化"),
        error: String::new(),
    }];

    let mut profiles_store = populated_sample_store();
    profiles_store.shell.active_tab = crate::store::WorkbenchTab::Settings;
    profiles_store.settings.active_settings_section = crate::store::SettingsSection::Advanced;
    profiles_store.settings.advanced_subtab = String::from("profiles");
    profiles_store.conversation.composer.active_profile_name = String::from("rust-reviewer");
    profiles_store.conversation.composer.custom_profiles = vec![
        crate::store::CustomProfileRow {
            name: String::from("rust-reviewer"),
            label: String::from("Rust 审查"),
            base_mode: String::from("code"),
            model_id: String::from("gpt-4o-mini"),
            permission_mode: None,
            instruction_preview: String::from("优先审查所有权、并发安全与性能回归"),
            is_active: true,
        },
        crate::store::CustomProfileRow {
            name: String::from("docs-writer"),
            label: String::from("docs-writer"),
            base_mode: String::from("standard"),
            model_id: String::new(),
            permission_mode: None,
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
            let mut document = super::open_document(doc_id);
            document
                .context_mut()
                .set_theme_tokens(builtin_theme_arc(appearance))
                .expect("theme");
            let mut shaper = NanaTextShaper::default();
            let mut themed = store.clone();
            themed.shell.theme_name = theme_name.to_owned();
            let (_mounted, _store) =
                mount_workbench_view(document.context_mut(), doc_id, themed).expect("mount");
            let viewport = LayoutViewport::new(size.width as f32, size.height as f32);
            for step in 0..3 {
                document.context_mut().flush_reactive().expect("flush");
                document.flush(viewport, &mut shaper).expect("layout");
                if step == 1 {
                    document
                        .context_mut()
                        .advance_animations(std::time::Duration::from_secs(1));
                }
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
                    Some(&m9_host_textures),
                    Some(&m9_gpu_renderers),
                )
                .expect("write M9/M10 snapshot PNG");
                assert!(written.is_file());
            }
            let image = snapshots
                .paint_image(
                    document.scene(),
                    size,
                    clear,
                    Some(&m9_host_textures),
                    Some(&m9_gpu_renderers),
                )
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

pub(super) type Host =
    nana_ui_devtools::headless::HeadlessHost<nana_ui::RuntimeApplication<IsolatedDesktopApp>>;

thread_local! {
    /// The application that the next host shows instead of an empty one.
    static PREPARED: std::cell::RefCell<Option<crate::app::LiliaDesktopApp>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn host_of(app: crate::app::LiliaDesktopApp) -> Host {
    use nana_ui_devtools::headless::{HeadlessOptions, headless_geometry};
    PREPARED.set(Some(app));
    let snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
    let host = Host::new(
        snapshots.gpu,
        nana_ui::WindowDescriptor::new("LiliaCode"),
        headless_geometry((1280.0, 800.0), 1.0),
        HeadlessOptions::default(),
    );
    host.expect("create headless host")
}

pub(super) struct IsolatedDesktopApp {
    _home: Option<tempfile::TempDir>,
    pub(super) inner: crate::app::LiliaDesktopApp,
}

impl nana_ui::ApplicationState for IsolatedDesktopApp {
    type Message = crate::view::DesktopMessage;
    type Error = crate::app::DesktopError;

    fn initialize(
        _context: &nana_ui::RuntimeProgramContext<Self::Message>,
    ) -> Result<Self, Self::Error> {
        if let Some(inner) = PREPARED.take() {
            return Ok(Self { _home: None, inner });
        }
        let home = tempfile::tempdir().expect("isolated temp home");
        let runtime = super::open_runtime(home.path(), LiliaMode::Standard)?;
        let inner = crate::app::LiliaDesktopApp::from_harness(runtime)?;
        Ok(Self {
            _home: Some(home),
            inner,
        })
    }

    fn window_closed(&mut self, id: nana_ui_platform::WindowId) {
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

    #[cfg(debug_assertions)]
    fn presented(
        &mut self,
        window: &mut nana_ui::ApplicationWindow,
        context: &nana_ui::RuntimeProgramContext<Self::Message>,
    ) -> nana_ui::RuntimeProgramUpdate {
        self.inner.presented(window, context)
    }

    fn window_event(
        &mut self,
        event: &nana_ui_platform::WindowEvent,
        context: &nana_ui::RuntimeProgramContext<Self::Message>,
    ) -> nana_ui::RuntimeProgramUpdate {
        self.inner.window_event(event, context)
    }

    fn claim_input(
        &mut self,
        id: nana_ui_platform::WindowId,
        probe: nana_ui::InputProbe<'_>,
        windows: &mut std::collections::HashMap<
            nana_ui_platform::WindowId,
            nana_ui::ApplicationWindow,
        >,
        context: &nana_ui::RuntimeProgramContext<Self::Message>,
    ) -> nana_ui::InputClaim {
        self.inner.claim_input(id, probe, windows, context)
    }

    fn input_event(
        &mut self,
        id: nana_ui_platform::WindowId,
        input: nana_ui::RoutedInput<'_>,
        windows: &mut std::collections::HashMap<
            nana_ui_platform::WindowId,
            nana_ui::ApplicationWindow,
        >,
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
        windows: &mut std::collections::HashMap<
            nana_ui_platform::WindowId,
            nana_ui::ApplicationWindow,
        >,
        context: &nana_ui::RuntimeProgramContext<Self::Message>,
    ) -> nana_ui::RuntimeProgramUpdate {
        self.inner.wake(now, windows, context)
    }

    fn close_requested(
        &mut self,
        id: nana_ui_platform::WindowId,
        windows: &mut std::collections::HashMap<
            nana_ui_platform::WindowId,
            nana_ui::ApplicationWindow,
        >,
        context: &nana_ui::RuntimeProgramContext<Self::Message>,
    ) -> nana_ui::RuntimeProgramUpdate {
        self.inner.close_requested(id, windows, context)
    }

    fn update(
        &mut self,
        message: Self::Message,
        windows: &mut std::collections::HashMap<
            nana_ui_platform::WindowId,
            nana_ui::ApplicationWindow,
        >,
        context: &nana_ui::RuntimeProgramContext<Self::Message>,
    ) -> nana_ui::RuntimeProgramUpdate {
        self.inner.update(message, windows, context)
    }
}

#[test]
fn file_dialog_outcomes_resolve_pending_requests() {
    use std::time::Duration;

    use nana_ui::FileDialogError;
    use nana_ui::runtime::view::StorePath;
    use nana_ui_devtools::headless::{HeadlessFileDialog, HeadlessOptions, headless_geometry};
    use nana_ui_platform::WindowId;

    use crate::messages::{SettingsMsg, ShellMsg};
    use crate::store::{
        SettingsStoreStoreFields, ShellStoreStoreFields, WorkbenchStoreStoreFields,
    };

    let probe = gpu_probe();
    assert!(
        probe.available,
        "offscreen GPU adapter unavailable: {}",
        probe.reason.as_deref().unwrap_or("unknown reason")
    );
    let snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
    let mut host = Host::new(
        snapshots.gpu,
        nana_ui::WindowDescriptor::new("LiliaCode"),
        headless_geometry((1280.0, 800.0), 1.0),
        HeadlessOptions::default(),
    )
    .expect("create headless host");
    let settle = |host: &mut Host| {
        host.turn_until_quiescent(Duration::from_millis(16), 12);
    };
    let pending = |host: &Host| host.program().state.inner.pending_file_dialog_count();
    let store = |host: &Host| {
        host.program()
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("primary session")
            .store
    };
    settle(&mut host);

    host.set_file_dialog(HeadlessFileDialog::Fail(FileDialogError::Unavailable));
    host.update(ShellMsg::PickProjectFolder.into());
    settle(&mut host);
    assert_eq!(pending(&host), 0, "a failed dialog must not stay pending");
    assert_eq!(store(&host).shell().toast_tone().get_untracked(), "warning");

    host.update(SettingsMsg::PickLegacyDbFile.into());
    settle(&mut host);
    assert_eq!(
        pending(&host),
        0,
        "a cancelled dialog must not stay pending"
    );
    assert_eq!(
        store(&host)
            .settings()
            .draft_legacy_db_path()
            .get_untracked(),
        ""
    );

    let legacy_home = tempfile::tempdir().expect("legacy db dir");
    let legacy_db = legacy_home.path().join("lilia.db");
    std::fs::write(&legacy_db, b"").expect("write legacy db placeholder");
    host.set_file_dialog(HeadlessFileDialog::Select(vec![legacy_db.clone()]));
    host.update(SettingsMsg::PickLegacyDbFile.into());
    settle(&mut host);
    assert_eq!(pending(&host), 0);
    assert_eq!(
        store(&host)
            .settings()
            .draft_legacy_db_path()
            .get_untracked(),
        legacy_db.to_string_lossy()
    );
}

#[test]
fn offscreen_interactive_operations_render_and_verify_ui() {
    use std::path::Path;
    use std::process::Command;
    use std::time::Duration;

    use nana_ui::RuntimeProgramUpdate;
    use nana_ui::runtime::SemanticColorRole;
    use nana_ui::runtime::view::{StoreList, StorePath};
    use nana_ui_devtools::agent::Target;
    use nana_ui_devtools::agent::pixels::{pixel_diff, pixel_stats};
    use nana_ui_devtools::agent::protocol::PixelStats;
    use nana_ui_devtools::headless::{HeadlessHost, HeadlessOptions, headless_geometry};
    use nana_ui_devtools::offscreen::write_painter_png;
    use nana_ui_platform::{InputModifiers, KeyState, WindowId};

    use crate::store::{
        BrowserStoreStoreFields, ComposerStoreStoreFields, ConversationStoreStoreFields,
        FilesStoreStoreFields, ShellStoreStoreFields, TerminalStoreStoreFields,
        ToolsStoreStoreFields, WorkbenchStoreStoreFields, WorkbenchTab,
    };
    use crate::target_ids;
    use crate::view::PendingConfirmAction;

    let probe = gpu_probe();
    assert!(
        probe.available,
        "offscreen GPU adapter unavailable: {}",
        probe.reason.as_deref().unwrap_or("unknown reason")
    );

    // 1. Seed temporary Git repository with committed README.md + src/lib.rs and an unstaged hunk
    let workspace = tempfile::tempdir().expect("temp git workspace");
    std::fs::create_dir_all(workspace.path().join("src")).expect("mkdir src");
    std::fs::write(
        workspace.path().join("README.md"),
        "# LiliaCode Offscreen Demo\n\nVerification repository.\n",
    )
    .expect("write README.md");
    std::fs::write(
        workspace.path().join("src/lib.rs"),
        "pub fn greet() -> &'static str {\n    \"hello\"\n}\n",
    )
    .expect("write initial src/lib.rs");

    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(workspace.path())
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init"]);
    run_git(&["config", "user.email", "offscreen@liliacode.local"]);
    run_git(&["config", "user.name", "Lilia Offscreen"]);
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "initial commit"]);
    std::fs::write(
        workspace.path().join("src/lib.rs"),
        "pub fn greet() -> &'static str {\n    \"hello lilia offscreen\"\n}\n\npub fn answer() -> u32 {\n    42\n}\n",
    )
    .expect("modify src/lib.rs for unstaged diff");

    let env_dir = std::env::var_os("LILIA_OFFSCREEN_OPS_DIR")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from);
    let temp_out_dir = if env_dir.is_none() {
        Some(tempfile::tempdir().expect("temp out dir"))
    } else {
        None
    };
    let out_dir = env_dir.unwrap_or_else(|| {
        temp_out_dir
            .as_ref()
            .expect("temp out dir")
            .path()
            .to_path_buf()
    });
    std::fs::create_dir_all(&out_dir).expect("create out dir");

    let snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
    let mut host = HeadlessHost::<nana_ui::RuntimeApplication<IsolatedDesktopApp>>::new(
        snapshots.gpu,
        nana_ui::WindowDescriptor::new("LiliaCode"),
        headless_geometry((1280.0, 800.0), 1.0),
        HeadlessOptions::default(),
    )
    .expect("create headless host");

    fn settle_host(
        host: &mut HeadlessHost<nana_ui::RuntimeApplication<IsolatedDesktopApp>>,
        max_steps: usize,
    ) {
        host.apply_update(RuntimeProgramUpdate::redraw(WindowId::PRIMARY));
        host.turn_until_quiescent(Duration::from_millis(16), max_steps);
        host.present(WindowId::PRIMARY);
    }

    /// For what a background thread brings, however long it takes.
    fn wait_until(
        host: &mut HeadlessHost<nana_ui::RuntimeApplication<IsolatedDesktopApp>>,
        what: &str,
        ready: impl Fn(nana_ui::runtime::view::Store<WorkbenchStore>) -> bool,
    ) {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            let app = &host.program().state.inner;
            let session = app.window_session(WindowId::PRIMARY);
            if ready(session.expect("primary session").store) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "waited for {what}");
            std::thread::sleep(Duration::from_millis(10));
            settle_host(host, 4);
        }
    }

    fn wait_for_project_and_files(
        host: &mut HeadlessHost<nana_ui::RuntimeApplication<IsolatedDesktopApp>>,
    ) {
        wait_until(host, "the files of the project", |store| {
            let project = store.shell().active_project_id().get_untracked();
            !project.trim().is_empty()
                && !lilia_harness::is_default_workspace_project_id(&project)
                && !store.tools().files().workspace_files().is_empty()
        });
    }

    fn clear_color(
        host: &HeadlessHost<nana_ui::RuntimeApplication<IsolatedDesktopApp>>,
    ) -> [f32; 4] {
        use nana_ui::ApplicationState;
        if let Ok(Some(color)) = host.with_document(WindowId::PRIMARY, |document| {
            let bg = document
                .context()
                .world()
                .style_model()
                .color(SemanticColorRole::Background);
            [bg.r, bg.g, bg.b, bg.a]
        }) {
            return color;
        }
        let bg = host.program().state.theme().palette().background;
        [bg.r, bg.g, bg.b, bg.a]
    }

    fn capture_step(
        host: &mut HeadlessHost<nana_ui::RuntimeApplication<IsolatedDesktopApp>>,
        out_dir: &Path,
        filename: &str,
    ) -> (Size<u32>, Vec<u8>, PixelStats) {
        settle_host(host, 12);
        let clear = clear_color(host);
        let (size, pixels) = host
            .screenshot(WindowId::PRIMARY, clear)
            .unwrap_or_else(|e| panic!("screenshot {filename} failed: {e:?}"));
        let out_path = out_dir.join(filename);
        write_painter_png(&out_path, size, &pixels)
            .unwrap_or_else(|e| panic!("write png {}: {e:?}", out_path.display()));
        let stats = pixel_stats(size, &pixels, clear);
        assert!(
            stats.unique_colors > 10,
            "{filename} produced too few unique colors ({})",
            stats.unique_colors
        );
        (size, pixels, stats)
    }

    fn click_registered_target(
        host: &mut HeadlessHost<nana_ui::RuntimeApplication<IsolatedDesktopApp>>,
        target_id: &str,
    ) {
        let target = registered_target(host, target_id);
        host.click_target(WindowId::PRIMARY, &target)
            .unwrap_or_else(|e| panic!("click registered target `{target_id}` failed: {e:?}"));
    }

    fn hover_registered_target(
        host: &mut HeadlessHost<nana_ui::RuntimeApplication<IsolatedDesktopApp>>,
        target_id: &str,
    ) {
        let target = registered_target(host, target_id);
        host.hover_target(WindowId::PRIMARY, &target)
            .unwrap_or_else(|e| panic!("hover registered target `{target_id}` failed: {e:?}"));
    }

    fn registered_target(
        host: &HeadlessHost<nana_ui::RuntimeApplication<IsolatedDesktopApp>>,
        target_id: &str,
    ) -> Target {
        let node = {
            let program = host.program();
            let session = program
                .state
                .inner
                .window_session(WindowId::PRIMARY)
                .expect("primary session");
            let window = program
                .windows
                .get(&WindowId::PRIMARY)
                .expect("primary window");
            session
                .targets
                .mounted_node_id(window.document.context().world(), target_id)
                .unwrap_or_else(|| panic!("target `{target_id}` must be mounted"))
        };
        Target {
            node: Some(node.get()),
            ..Default::default()
        }
    }

    fn send_key(
        host: &mut HeadlessHost<nana_ui::RuntimeApplication<IsolatedDesktopApp>>,
        logical: &str,
        physical: &str,
    ) {
        host.key(
            WindowId::PRIMARY,
            (logical, physical),
            KeyState::Pressed,
            false,
            InputModifiers::default(),
            None,
        )
        .unwrap_or_else(|e| panic!("key press {logical} failed: {e:?}"));
        host.key(
            WindowId::PRIMARY,
            (logical, physical),
            KeyState::Released,
            false,
            InputModifiers::default(),
            None,
        )
        .unwrap_or_else(|e| panic!("key release {logical} failed: {e:?}"));
    }

    settle_host(&mut host, 12);

    // Open the temporary Git workspace and create a second conversation so DeleteConversation has a clean target
    let workspace_str = workspace.path().display().to_string();
    {
        let program = host.program_mut();
        let window = program
            .windows
            .get_mut(&WindowId::PRIMARY)
            .expect("primary window");
        program
            .state
            .inner
            .open_project_folder(
                WindowId::PRIMARY,
                window.document.context_mut(),
                &workspace_str,
            )
            .expect("open temp project folder");
    }
    wait_for_project_and_files(&mut host);
    {
        let program = host.program_mut();
        let project_id = program
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .active_project_id()
            .get_untracked();
        assert!(
            !project_id.trim().is_empty(),
            "open_project_folder must set active_project_id before creating project task"
        );
        let window = program
            .windows
            .get_mut(&WindowId::PRIMARY)
            .expect("primary window");
        program
            .state
            .inner
            .new_conversation_in_project(
                WindowId::PRIMARY,
                window.document.context_mut(),
                &project_id,
            )
            .expect("create initial task");
        // Name the first session so the next one is a separate conversation, not a reuse.
        let store = program
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store;
        let first_conversation_id = store.shell().active_conversation_id().get_untracked();
        store
            .shell()
            .renaming_conversation_id()
            .set(first_conversation_id);
        store.shell().rename_draft().set(String::from("准备工作区"));
        program
            .state
            .inner
            .commit_rename(WindowId::PRIMARY, window.document.context_mut())
            .expect("name initial task");
    }
    settle_host(&mut host, 8);
    click_registered_target(&mut host, target_ids::NEW_CONVERSATION);
    {
        let program = host.program_mut();
        let window = program
            .windows
            .get_mut(&WindowId::PRIMARY)
            .expect("primary window");
        program
            .state
            .inner
            .dismiss_toast(WindowId::PRIMARY, window.document.context_mut())
            .expect("clear setup toasts");
    }
    settle_host(&mut host, 6);

    // a. 01-initial-workspace.png + accessibility validation + sidebar label text check
    let (size_01, pixels_01, _stats_01) =
        capture_step(&mut host, &out_dir, "01-initial-workspace.png");
    let a11y_nodes = host
        .validate_accessibility(WindowId::PRIMARY)
        .expect("accessibility tree on initial workspace must satisfy NanaUI contract");
    assert!(
        !a11y_nodes.is_empty(),
        "accessibility tree should not be empty"
    );
    {
        let project_label = workspace
            .path()
            .file_name()
            .and_then(|name| name.to_str())
            .expect("workspace dir name")
            .to_owned();
        let program = host.program();
        let session = program
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        let window = program
            .windows
            .get(&WindowId::PRIMARY)
            .expect("primary window");
        let world = window.document.context().world();
        let mut stack = vec![session.shell.stable_id()];
        let mut found_project_text = false;
        let mut found_conversation_text = false;
        while let Some(id) = stack.pop() {
            if let Some(node) = world.node(id) {
                if let Some(a11y) = world.accessibility(id) {
                    if a11y.label.as_deref() == Some(project_label.as_str()) {
                        assert_eq!(
                            world.text(id),
                            Some(project_label.as_str()),
                            "sidebar project row must keep visible text label"
                        );
                        found_project_text = true;
                    }
                    if a11y.label.as_deref() == Some("新会话") {
                        assert_eq!(
                            world.text(id),
                            Some("新会话"),
                            "sidebar task row must keep visible text label"
                        );
                        found_conversation_text = true;
                    }
                }
                stack.extend(node.children.iter().copied());
            }
        }
        assert!(
            found_project_text,
            "expected sidebar project row text for {project_label}"
        );
        assert!(
            found_conversation_text,
            "expected sidebar task row text for 新会话"
        );
    }

    // b. Composer `/` slash command & `@lib` mention via native TextArea::completions
    click_registered_target(&mut host, target_ids::COMPOSER_INPUT);
    host.type_text(WindowId::PRIMARY, "/").expect("type slash");
    settle_host(&mut host, 12);
    {
        let session = host
            .program()
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        assert!(
            session
                .store
                .conversation()
                .composer()
                .draft_prompt()
                .get_untracked()
                .starts_with('/')
        );
    }
    let (size_02, pixels_02, _) = capture_step(&mut host, &out_dir, "02-composer-slash-popup.png");
    let diff_02 = pixel_diff(size_01, &pixels_01, &pixels_02, 2).expect("diff 02 vs 01");
    assert!(
        diff_02.changed_pixels > 0,
        "slash popup must visually render"
    );
    host.validate_accessibility(WindowId::PRIMARY)
        .expect("accessibility tree on slash popup must satisfy NanaUI contract");

    send_key(&mut host, "Escape", "Escape");
    settle_host(&mut host, 8);

    // Clear `/` via real Backspace key, ensure workspace files ready, then type `@lib`
    send_key(&mut host, "Backspace", "Backspace");
    wait_for_project_and_files(&mut host);
    host.type_text(WindowId::PRIMARY, "@lib")
        .expect("type @lib");
    settle_host(&mut host, 12);
    {
        let session = host
            .program()
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        assert_eq!(
            session
                .store
                .conversation()
                .composer()
                .draft_prompt()
                .get_untracked(),
            "@lib"
        );
    }
    let (_, pixels_03, _) = capture_step(&mut host, &out_dir, "03-composer-mention-popup.png");
    let diff_03 = pixel_diff(size_01, &pixels_01, &pixels_03, 2).expect("diff 03 vs 01");
    assert!(
        diff_03.changed_pixels > 0,
        "mention popup must visually render"
    );
    host.validate_accessibility(WindowId::PRIMARY)
        .expect("accessibility tree on mention popup must satisfy NanaUI contract");

    // Accept `@lib` completion via Tab key
    send_key(&mut host, "Tab", "Tab");
    settle_host(&mut host, 12);
    {
        let session = host
            .program()
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        assert!(
            session
                .store
                .conversation()
                .composer()
                .draft_prompt()
                .get_untracked()
                .contains("@src/lib.rs"),
            "accepting lib.rs completion should insert @src/lib.rs into draft_prompt"
        );
    }

    // c. Native ToastStack show -> manual dismiss -> simulated clock auto-dismiss
    click_registered_target(&mut host, target_ids::COMPOSER_MODE_MENU);
    settle_host(&mut host, 8);
    host.click_target(
        WindowId::PRIMARY,
        &Target {
            label: Some(String::from("计划模式")),
            ..Default::default()
        },
    )
    .expect("select 计划模式 from the menu");
    settle_host(&mut host, 12);
    {
        let program = host.program();
        let session = program
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        assert!(
            session
                .store
                .conversation()
                .composer()
                .plan_mode_enabled()
                .get_untracked()
        );
        assert!(session.store.shell().toast_visible().get_untracked());
        assert_eq!(session.active_toasts.len(), 1);
    }
    let (_, pixels_04, _) = capture_step(&mut host, &out_dir, "04-toast-visible.png");
    host.validate_accessibility(WindowId::PRIMARY)
        .expect("accessibility tree with visible toast must satisfy NanaUI contract");

    host.click_target(
        WindowId::PRIMARY,
        &Target {
            role: Some(String::from("button")),
            label: Some(String::from("关闭提示")),
            ..Default::default()
        },
    )
    .expect("click toast close button");
    settle_host(&mut host, 12);
    {
        let program = host.program();
        let session = program
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        assert!(!session.store.shell().toast_visible().get_untracked());
        assert!(session.active_toasts.is_empty());
    }
    let (_, pixels_05, _) = capture_step(&mut host, &out_dir, "05-toast-dismissed.png");
    let diff_05 = pixel_diff(size_02, &pixels_04, &pixels_05, 2).expect("diff 05 vs 04");
    assert!(
        diff_05.changed_pixels > 0,
        "dismissing toast must change frame pixels"
    );

    // Trigger toast again (`计划模式` -> `默认询问`) and test native simulated clock auto-dismiss
    click_registered_target(&mut host, target_ids::COMPOSER_MODE_MENU);
    settle_host(&mut host, 8);
    host.click_target(
        WindowId::PRIMARY,
        &Target {
            label: Some(String::from("默认询问")),
            ..Default::default()
        },
    )
    .expect("select 默认询问 to toggle plan mode off");
    settle_host(&mut host, 12);
    assert!(
        host.program()
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .toast_visible()
            .get_untracked()
    );
    host.advance_clock(Duration::from_secs(5));
    host.turn_until_quiescent(Duration::from_millis(16), 24);
    host.present(WindowId::PRIMARY);
    {
        let program = host.program();
        let session = program
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        assert!(
            !session.store.shell().toast_visible().get_untracked(),
            "toast should auto-dismiss after simulated clock advance"
        );
        assert!(session.active_toasts.is_empty());
    }

    // d. ConfirmDialog: RequestConfirm(DeleteConversation) -> Escape cancel -> re-open -> click CONFIRM
    let (conversation_to_delete, initial_task_count) = {
        let session = host
            .program()
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        (
            session
                .store
                .shell()
                .active_conversation_id()
                .get_untracked(),
            session.store.shell().conversations().len(),
        )
    };
    assert!(initial_task_count >= 2);
    {
        let program = host.program_mut();
        let window = program
            .windows
            .get_mut(&WindowId::PRIMARY)
            .expect("primary window");
        program
            .state
            .inner
            .request_confirm(
                WindowId::PRIMARY,
                window.document.context_mut(),
                PendingConfirmAction::DeleteConversation(conversation_to_delete.clone()),
            )
            .expect("request confirm delete task");
    }
    settle_host(&mut host, 12);
    let (_, pixels_06, _) = capture_step(&mut host, &out_dir, "06-confirm-dialog.png");
    let diff_06 = pixel_diff(size_01, &pixels_05, &pixels_06, 2).expect("diff 06 vs 05");
    assert!(
        diff_06.changed_pixels > 0,
        "ConfirmDialog must visibly render"
    );
    host.validate_accessibility(WindowId::PRIMARY)
        .expect("accessibility tree with ConfirmDialog open must satisfy NanaUI contract");

    send_key(&mut host, "Escape", "Escape");
    settle_host(&mut host, 12);
    {
        let session = host
            .program()
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        assert!(!session.store.shell().confirm_open().get_untracked());
        assert_eq!(
            session.store.shell().conversations().len(),
            initial_task_count
        );
    }

    {
        let program = host.program_mut();
        let window = program
            .windows
            .get_mut(&WindowId::PRIMARY)
            .expect("primary window");
        program
            .state
            .inner
            .request_confirm(
                WindowId::PRIMARY,
                window.document.context_mut(),
                PendingConfirmAction::DeleteConversation(conversation_to_delete),
            )
            .expect("re-open confirm delete task");
    }
    settle_host(&mut host, 12);
    host.click_target(
        WindowId::PRIMARY,
        &Target {
            role: Some(String::from("button")),
            label: Some(String::from("删除会话")),
            ..Default::default()
        },
    )
    .expect("click 删除会话 confirm button");
    settle_host(&mut host, 12);
    {
        let session = host
            .program()
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        assert!(!session.store.shell().confirm_open().get_untracked());
        assert_eq!(
            session.store.shell().conversations().len(),
            initial_task_count - 1
        );
    }
    let (_, _pixels_07, _) = capture_step(&mut host, &out_dir, "07-after-confirm-delete.png");
    host.advance_clock(Duration::from_secs(5));
    host.turn_until_quiescent(Duration::from_millis(16), 24);
    host.present(WindowId::PRIMARY);
    {
        let program = host.program();
        let session = program
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        assert!(
            !session.store.shell().toast_visible().get_untracked(),
            "subsequent toast (DeleteTask) must also auto-dismiss after simulated clock advance"
        );
        assert!(
            session.active_toasts.is_empty(),
            "ToastStack must clear after subsequent toast auto-dismiss"
        );
    }

    // d2. Sidebar quick archive: single click archives immediately and shows Undo toast
    let archive_conversation = host
        .program()
        .state
        .inner
        .window_session(WindowId::PRIMARY)
        .expect("session")
        .store
        .shell()
        .active_conversation_id()
        .get_untracked();
    let conversation_row_target = target_ids::conversation_target_id(&archive_conversation);
    let quick_archive_target =
        target_ids::conversation_quick_archive_target_id(&archive_conversation);
    let is_archived = |host: &HeadlessHost<nana_ui::RuntimeApplication<IsolatedDesktopApp>>| {
        host.program()
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .archived_conversation_ids()
            .get_untracked()
            .iter()
            .any(|id| id == &archive_conversation)
    };
    hover_registered_target(&mut host, &conversation_row_target);
    settle_host(&mut host, 6);
    click_registered_target(&mut host, &quick_archive_target);
    settle_host(&mut host, 12);
    assert!(
        is_archived(&host),
        "single quick-archive click must archive a non-running task immediately"
    );
    {
        let program = host.program();
        let session = program
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        let window = program
            .windows
            .get(&WindowId::PRIMARY)
            .expect("primary window");
        assert!(session.store.shell().toast_visible().get_untracked());
        assert!(
            session
                .targets
                .mounted_node_id(window.document.context().world(), target_ids::TOAST_ACTION)
                .is_some(),
            "archive toast must expose Undo action target"
        );
    }
    host.validate_accessibility(WindowId::PRIMARY)
        .expect("archive undo toast must satisfy NanaUI contract");
    click_registered_target(&mut host, target_ids::TOAST_ACTION);
    settle_host(&mut host, 12);
    assert!(
        !is_archived(&host),
        "clicking toast Undo action must restore archived task"
    );
    hover_registered_target(&mut host, target_ids::TAB_DIFF);
    settle_host(&mut host, 2);
    host.advance_clock(Duration::from_secs(5));
    host.turn_until_quiescent(Duration::from_millis(16), 24);
    host.present(WindowId::PRIMARY);

    // e. Inspector Diff -> click 分栏 (Split diff mode)
    click_registered_target(&mut host, target_ids::TAB_DIFF);
    settle_host(&mut host, 12);
    {
        let session = host
            .program()
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        assert!(session.store.shell().inspector_visible().get_untracked());
        assert_eq!(
            session.store.shell().active_tab().get_untracked(),
            WorkbenchTab::Diff
        );
        assert!(!session.store.shell().diff_split_layout().get_untracked());
    }
    click_registered_target(&mut host, target_ids::DIFF_SCOPE_REPOSITORY);
    settle_host(&mut host, 12);
    let (_, pixels_08, _) = capture_step(&mut host, &out_dir, "08-inspector-diff.png");
    host.validate_accessibility(WindowId::PRIMARY)
        .expect("accessibility tree on Diff inspector must satisfy NanaUI contract");

    host.click_target(
        WindowId::PRIMARY,
        &Target {
            label: Some(String::from("分栏")),
            ..Default::default()
        },
    )
    .expect("click 分栏 button");
    settle_host(&mut host, 12);
    {
        let session = host
            .program()
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        assert!(
            session.store.shell().diff_split_layout().get_untracked(),
            "clicking 分栏 should enable diff_split_layout"
        );
    }
    let (_, pixels_09, _) = capture_step(&mut host, &out_dir, "09-inspector-diff-split.png");
    let diff_09 = pixel_diff(size_01, &pixels_08, &pixels_09, 2).expect("diff 09 vs 08");
    assert!(
        diff_09.changed_pixels > 0,
        "split diff toggle must visibly update frame"
    );
    {
        let program = host.program();
        let session = program
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        let window = program
            .windows
            .get(&WindowId::PRIMARY)
            .expect("primary window");
        let world = window.document.context().world();
        let inspector_id = session
            .targets
            .mounted_node_id(world, target_ids::INSPECTOR)
            .expect("INSPECTOR must be mounted");
        let inspector_box = world
            .layout_box(inspector_id)
            .expect("INSPECTOR layout box");
        let mut stack = vec![inspector_id];
        let mut checked_split_node = false;
        while let Some(id) = stack.pop() {
            if let Some(node) = world.node(id) {
                if let nana_ui::runtime::NodeKind::Element { tag } = &node.kind
                    && tag == "diff"
                    && let Some(bounds) = world.layout_box(id)
                {
                    assert!(
                        bounds.width <= inspector_box.width + 1.0,
                        "split DiffView width ({:.1}) must fit within Inspector ({:.1})",
                        bounds.width,
                        inspector_box.width
                    );
                    checked_split_node = true;
                }
                stack.extend(node.children.iter().copied());
            }
        }
        assert!(
            checked_split_node,
            "expected mounted diff-view in split Diff inspector"
        );
    }

    // f. Inspector Files directly via titlebar toggle -> `工作区文件` -> click README.md
    host.click_target(
        WindowId::PRIMARY,
        &Target {
            label: Some(String::from("工作区文件")),
            ..Default::default()
        },
    )
    .expect("click 工作区文件 titlebar button");
    settle_host(&mut host, 12);
    host.click_target(
        WindowId::PRIMARY,
        &Target {
            label: Some(String::from("README.md")),
            ..Default::default()
        },
    )
    .expect("click README.md in workspace tree");
    wait_until(&mut host, "README.md to open", |store| {
        let files = store.tools().files();
        files.selected_file_path().get_untracked() == "README.md"
    });
    settle_host(&mut host, 12);
    let (_, _pixels_10, _) = capture_step(&mut host, &out_dir, "10-inspector-files-editor.png");
    host.validate_accessibility(WindowId::PRIMARY)
        .expect("accessibility tree on Files inspector must satisfy NanaUI contract");

    // Expand FindReplaceBar in Files and highlight matches
    host.click_target(
        WindowId::PRIMARY,
        &Target {
            role: Some(String::from("button")),
            label: Some(String::from("查找替换")),
            ..Default::default()
        },
    )
    .expect("click 查找替换 toggle");
    settle_host(&mut host, 8);
    {
        let program = host.program_mut();
        let session = program
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        let window = program
            .windows
            .get_mut(&WindowId::PRIMARY)
            .expect("primary window");
        let find_bar_id = session
            .targets
            .mounted_node_id(
                window.document.context().world(),
                target_ids::FILES_FIND_REPLACE,
            )
            .expect("FILES_FIND_REPLACE mounted");
        let find_bar = nana_ui::runtime::Entity::<nana_ui::runtime::FindReplaceBar>::from_stable_id(
            find_bar_id,
        );
        window
            .document
            .context_mut()
            .update_component(find_bar, |_, cx| {
                cx.emit(nana_ui::runtime::FindReplaceEvent::QueryChanged(
                    String::from("LiliaCode"),
                ));
            })
            .expect("emit FindReplaceEvent::QueryChanged");
    }
    settle_host(&mut host, 10);
    let (_, _pixels_10b, _) =
        capture_step(&mut host, &out_dir, "10b-inspector-files-find-replace.png");
    host.validate_accessibility(WindowId::PRIMARY)
        .expect("accessibility tree on Files FindReplaceBar must satisfy NanaUI contract");

    // g. Inspector Terminal -> spawn PTY -> verify -> close PTY cleanly
    click_registered_target(&mut host, target_ids::TAB_TERMINAL);
    settle_host(&mut host, 12);
    host.click_target(
        WindowId::PRIMARY,
        &Target {
            role: Some(String::from("button")),
            label: Some(String::from("新建终端")),
            ..Default::default()
        },
    )
    .expect("click 新建终端");
    settle_host(&mut host, 12);
    let spawned_pty_id = {
        let session = host
            .program()
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        assert!(
            !session.store.tools().terminal().pty_tabs().is_empty(),
            "clicking 新建终端 should create a PTY tab"
        );
        assert!(
            !session
                .store
                .shell()
                .toast_message()
                .get_untracked()
                .contains("cmd.exe"),
            "terminal toast should not expose system executable path"
        );
        session.store.tools().terminal().pty_tabs().get_untracked()[0]
            .session_id
            .clone()
    };
    let (_, _pixels_11, _) = capture_step(&mut host, &out_dir, "11-inspector-terminal-pty.png");
    host.validate_accessibility(WindowId::PRIMARY)
        .expect("accessibility tree on Terminal inspector must satisfy NanaUI contract");
    {
        let program = host.program();
        let session = program
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        let window = program
            .windows
            .get(&WindowId::PRIMARY)
            .expect("primary window");
        let world = window.document.context().world();
        let inspector_id = session
            .targets
            .mounted_node_id(world, target_ids::INSPECTOR)
            .expect("INSPECTOR must be mounted");
        let inspector_box = world
            .layout_box(inspector_id)
            .expect("INSPECTOR layout box");
        let toast_entity = session
            .active_toasts
            .last()
            .copied()
            .expect("visible toast in ToastStack");
        let toast_box = world
            .layout_box(toast_entity.stable_id())
            .expect("visible toast must have layout box");
        assert!(
            toast_box.x >= 0.0
                && toast_box.x + toast_box.width <= 1280.0
                && toast_box.y >= nana_ui::runtime::TITLE_BAR_HEIGHT,
            "toast ({:.1}..{:.1}, y={:.1}) must sit inside the window top-right corner below titlebar",
            toast_box.x,
            toast_box.x + toast_box.width,
            toast_box.y
        );
        assert!(inspector_box.width > 0.0);
    }
    host.advance_clock(Duration::from_secs(5));
    host.turn_until_quiescent(Duration::from_millis(16), 24);
    host.present(WindowId::PRIMARY);
    assert!(
        !host
            .program()
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .toast_visible()
            .get_untracked(),
        "PTY toast must auto-dismiss before opening Settings"
    );

    {
        let program = host.program_mut();
        let window = program
            .windows
            .get_mut(&WindowId::PRIMARY)
            .expect("primary window");
        program
            .state
            .inner
            .pty_close_tab(
                WindowId::PRIMARY,
                window.document.context_mut(),
                &spawned_pty_id,
            )
            .expect("close spawned PTY tab");
    }
    settle_host(&mut host, 8);

    // g2. Inspector Browser (live HostTexture screenshot + ImageViewer zoom) & Subagents via `+ 面板` menu
    host.click_target(
        WindowId::PRIMARY,
        &Target {
            label: Some(String::from("更多面板")),
            ..Default::default()
        },
    )
    .expect("open 更多面板 menu for Browser");
    settle_host(&mut host, 8);
    click_registered_target(&mut host, target_ids::TAB_BROWSER);
    settle_host(&mut host, 8);
    {
        let bw: u32 = 320;
        let bh: u32 = 180;
        let mut browser_rgba = vec![0u8; (bw * bh * 4) as usize];
        for y in 0..bh {
            for x in 0..bw {
                let idx = ((y * bw + x) * 4) as usize;
                let header = y < 34;
                let card = (24..296).contains(&x) && (50..158).contains(&y);
                let (r, g, b) = if header {
                    (38, 99, 235)
                } else if card {
                    (244, 246, 250)
                } else {
                    (226, 232, 240)
                };
                browser_rgba[idx] = r;
                browser_rgba[idx + 1] = g;
                browser_rgba[idx + 2] = b;
                browser_rgba[idx + 3] = 255;
            }
        }
        let browser_png_path = workspace.path().join(".lilia-browser-live.png");
        super::write_sample_png(&browser_png_path, bw, bh, &browser_rgba);
        let artifact_str = browser_png_path.to_string_lossy().into_owned();
        let tab_key = String::from("proj-1:task-1:tab-1");

        let program = host.program_mut();
        let window = program
            .windows
            .get_mut(&WindowId::PRIMARY)
            .expect("primary window");
        let session = program
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        session
            .store
            .tools()
            .browser()
            .browser_available()
            .set(true);
        session
            .store
            .tools()
            .browser()
            .browser_tabs()
            .set(vec![crate::store::BrowserTabRow {
                key: tab_key.clone(),
                project_id: String::from("proj-1"),
                conversation_id: String::from("task-1"),
                tab_id: String::from("tab-1"),
                safe_url: String::from("https://example.org/docs"),
                title: String::from("Example Docs"),
                control_label: String::from("Agent"),
                is_human_control: false,
                lifecycle: 1,
                page_version: 1,
                target_count: 4,
                targets: Vec::new(),
                screenshot_artifact: artifact_str.clone(),
            }]);
        session
            .store
            .tools()
            .browser()
            .active_browser_tab_key()
            .set(tab_key.clone());
        session
            .store
            .tools()
            .browser()
            .browser_address_input()
            .set(String::from("https://example.org/docs"));
        session
            .store
            .tools()
            .browser()
            .browser_page_excerpt()
            .set(String::from(
                "Example Documentation — Native CDP Browser Session",
            ));
        program
            .state
            .inner
            .process_desktop_message(
                WindowId::PRIMARY,
                window.document.context_mut(),
                None,
                crate::messages::TerminalBrowserMsg::BrowserSnapshotDecoded {
                    tab_key,
                    artifact_path: artifact_str,
                    page_version: 1,
                    image: Some(Image {
                        size: [bw, bh],
                        rgba: browser_rgba.into(),
                    }),
                }
                .into(),
            )
            .expect("upload browser HostTexture screenshot");
    }
    settle_host(&mut host, 12);
    let (size_11b, pixels_11b, _) = capture_step(&mut host, &out_dir, "11b-inspector-browser.png");
    assert!(
        host.program()
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tools()
            .browser()
            .browser_viewport()
            .get_untracked()
            .is_some(),
        "Browser viewport HostTexture slot must be populated"
    );
    host.validate_accessibility(WindowId::PRIMARY)
        .expect("accessibility tree on Browser inspector must satisfy NanaUI contract");

    click_registered_target(&mut host, target_ids::BROWSER_IMAGE_ZOOM);
    settle_host(&mut host, 12);
    assert!(
        host.program()
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .tools()
            .browser()
            .browser_image_preview_open()
            .get_untracked(),
        "ImageViewer overlay must open when clicking BROWSER_IMAGE_ZOOM"
    );
    let (_, pixels_11b2, _) = capture_step(&mut host, &out_dir, "11b2-inspector-browser-zoom.png");
    let diff_11b2 = pixel_diff(size_11b, &pixels_11b, &pixels_11b2, 2).expect("diff 11b2 vs 11b");
    assert!(
        diff_11b2.changed_pixels > 500,
        "Opening ImageViewer zoom overlay must visibly change rendered pixels"
    );
    host.validate_accessibility(WindowId::PRIMARY)
        .expect("accessibility tree on Browser ImageViewer zoom must satisfy NanaUI contract");

    {
        let program = host.program_mut();
        let window = program
            .windows
            .get_mut(&WindowId::PRIMARY)
            .expect("primary window");
        program
            .state
            .inner
            .close_browser_image_preview(WindowId::PRIMARY, window.document.context_mut())
            .expect("close browser image preview");
    }
    settle_host(&mut host, 8);

    host.click_target(
        WindowId::PRIMARY,
        &Target {
            label: Some(String::from("更多面板")),
            ..Default::default()
        },
    )
    .expect("open 更多面板 menu for Subagents");
    settle_host(&mut host, 8);
    click_registered_target(&mut host, target_ids::TAB_SUBAGENTS);
    settle_host(&mut host, 12);
    let (_, _pixels_11c, _) = capture_step(&mut host, &out_dir, "11c-inspector-subagents.png");
    host.validate_accessibility(WindowId::PRIMARY)
        .expect("accessibility tree on Subagents inspector must satisfy NanaUI contract");

    click_registered_target(&mut host, target_ids::SUBAGENTS_SUBTAB_TRAJECTORY);
    settle_host(&mut host, 12);
    let (_, _pixels_11d, _) = capture_step(
        &mut host,
        &out_dir,
        "11d-inspector-subagents-trajectory.png",
    );
    host.validate_accessibility(WindowId::PRIMARY)
        .expect("accessibility tree on Subagents trajectory must satisfy NanaUI contract");

    // h. Settings (Dark -> 外观 -> 浅色 Light theme)
    host.click_target(
        WindowId::PRIMARY,
        &Target {
            label: Some(String::from("设置")),
            ..Default::default()
        },
    )
    .expect("click 设置");
    settle_host(&mut host, 12);
    {
        let program = host.program();
        let session = program
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        assert_eq!(
            session.store.shell().active_tab().get_untracked(),
            WorkbenchTab::Settings
        );
        let window = program
            .windows
            .get(&WindowId::PRIMARY)
            .expect("primary window");
        let inspector_region_present = window
            .document
            .context()
            .read(session.shell, |shell| {
                shell
                    .model
                    .layout()
                    .region(&nana_ui::RegionId::Inspector)
                    .is_some()
            })
            .expect("read shell");
        assert!(
            !inspector_region_present,
            "DesktopShell must not define a permanent RegionId::Inspector right rail"
        );
        assert!(
            session
                .targets
                .mounted_node_id(window.document.context().world(), target_ids::INSPECTOR)
                .is_none(),
            "INSPECTOR target must not report mounted while Settings hides it"
        );
    }
    let (_, pixels_12, stats_12) = capture_step(&mut host, &out_dir, "12-settings-dark.png");
    host.validate_accessibility(WindowId::PRIMARY)
        .expect("accessibility tree on Settings page must satisfy NanaUI contract");

    host.click_target(
        WindowId::PRIMARY,
        &Target {
            label: Some(String::from("外观与通用")),
            nth: Some(0),
            ..Default::default()
        },
    )
    .expect("click 外观与通用 settings section");
    settle_host(&mut host, 12);
    host.click_target(
        WindowId::PRIMARY,
        &Target {
            label: Some(String::from("浅色")),
            ..Default::default()
        },
    )
    .expect("click 浅色 theme option");
    settle_host(&mut host, 12);
    {
        let session = host
            .program()
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        assert_eq!(session.store.shell().theme_name().get_untracked(), "light");
    }
    let (_, pixels_13, stats_13) = capture_step(&mut host, &out_dir, "13-settings-light.png");
    host.validate_accessibility(WindowId::PRIMARY)
        .expect("accessibility tree on Light Settings page must satisfy NanaUI contract");
    let diff_theme = pixel_diff(size_01, &pixels_12, &pixels_13, 2).expect("diff 13 vs 12");
    assert!(
        diff_theme.changed_pixels > 0,
        "theme switch must visibly update frame"
    );
    assert!(
        stats_13.mean_luma > stats_12.mean_luma + 0.15,
        "Light theme mean_luma ({:.3}) should be significantly brighter than Dark theme ({:.3})",
        stats_13.mean_luma,
        stats_12.mean_luma
    );
}

#[test]
fn offscreen_snapshots_stage1_components_in_light_and_dark_themes() {
    let probe = gpu_probe();
    assert!(
        probe.available,
        "offscreen GPU adapter unavailable: {}",
        probe.reason.as_deref().unwrap_or("unknown reason")
    );

    let mut snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
    let size = Size::new(1280, 800);
    let out_dir = std::env::var_os("LILIA_STAGE1_SNAPSHOT_DIR").map(std::path::PathBuf::from);
    if let Some(dir) = &out_dir {
        std::fs::create_dir_all(dir).expect("create stage1 snapshot dir");
    }

    // Case 1: Long Diff inside DiffView without nested ScrollView
    let mut long_diff_store = populated_sample_store();
    long_diff_store.shell.active_tab = crate::store::WorkbenchTab::Diff;
    long_diff_store.shell.inspector_visible = true;
    long_diff_store.shell.inspector_width_px = 640;
    long_diff_store.shell.active_right_panel = crate::store::WorkbenchTab::Diff;
    long_diff_store.tools.git.git_is_repo = true;
    long_diff_store.tools.git.git_branch = String::from("feat/stage1");
    long_diff_store.tools.git.git_entries = vec![crate::store::GitStatusEntryRow {
        id: String::from("unstaged:src/diff_target.rs"),
        bucket: String::from("Unstaged"),
        path: String::from("src/diff_target.rs"),
    }];
    let hunk1_lines: Vec<crate::store::DiffLineRow> = (1..=45)
        .map(|i| crate::store::DiffLineRow {
            id: format!("h1-{i}"),
            kind: if i % 3 == 0 {
                String::from("added")
            } else if i % 5 == 0 {
                String::from("removed")
            } else {
                String::from("context")
            },
            prefix: String::from(if i % 3 == 0 {
                "+"
            } else if i % 5 == 0 {
                "-"
            } else {
                " "
            }),
            text: format!("let stage1_line_{i} = process_item({i});"),
        })
        .collect();
    let hunk2_lines: Vec<crate::store::DiffLineRow> = (46..=85)
        .map(|i| crate::store::DiffLineRow {
            id: format!("h2-{i}"),
            kind: if i % 2 == 0 {
                String::from("added")
            } else {
                String::from("context")
            },
            prefix: String::from(if i % 2 == 0 { "+" } else { " " }),
            text: format!("verify_invariant({i});"),
        })
        .collect();
    long_diff_store.tools.git.diff_files = vec![crate::store::DiffFileRow {
        path: String::from("src/diff_target.rs"),
        is_binary: false,
        hunk_count: 2,
        hunks: vec![
            crate::store::DiffHunkRow {
                id: String::from("h1"),
                header: String::from("@@ -1,45 +1,45 @@"),
                lines: hunk1_lines,
            },
            crate::store::DiffHunkRow {
                id: String::from("h2"),
                header: String::from("@@ -60,40 +60,40 @@"),
                lines: hunk2_lines,
            },
        ],
    }];

    // Case 2: Files readonly/truncated TextArea + LSP Diagnostics
    let mut files_diag_store = populated_sample_store();
    files_diag_store.shell.active_tab = crate::store::WorkbenchTab::Files;
    files_diag_store.shell.inspector_visible = true;
    files_diag_store.shell.inspector_width_px = 640;
    files_diag_store.shell.active_right_panel = crate::store::WorkbenchTab::Files;
    files_diag_store.tools.files.workspace_files = vec![crate::store::WorkspaceFileEntryRow {
        path: String::from("src/main.rs"),
        name: String::from("main.rs"),
        parent_path: String::new(),
        is_dir: false,
        depth: 0,
    }];
    files_diag_store.tools.files.selected_file_path = String::from("src/main.rs");
    files_diag_store.tools.files.selected_file_language = String::from("rust");
    files_diag_store.tools.files.selected_file_readonly = true;
    files_diag_store.tools.files.selected_file_truncated = true;
    files_diag_store.tools.files.selected_file_content = String::from(
        "fn main() {\n    let broken_symbol = missing_fn();\n    let warning_val = 42;\n}\n",
    );
    files_diag_store.tools.files.lsp_diagnostics = vec![
        crate::store::LspDiagnosticRow {
            path: String::from("src/main.rs"),
            line: 2,
            character: 25,
            end_line: 2,
            end_character: 35,
            severity: String::from("错误"),
            message: String::from("cannot find function `missing_fn`"),
        },
        crate::store::LspDiagnosticRow {
            path: String::from("src/main.rs"),
            line: 3,
            character: 9,
            end_line: 3,
            end_character: 20,
            severity: String::from("警告"),
            message: String::from("unused variable: `warning_val`"),
        },
    ];

    // Case 3: AskUser + Streaming NativeMarkdown + Composer Autocomplete Popover
    let mut conv_store = populated_sample_store();
    conv_store.conversation.live.generating_conversation_ids = vec![String::from("task-demo")];
    conv_store.conversation.live.live_streams.insert(
        String::from("task-demo"),
        crate::store::LiveConversationStreamState {
            conversation_id: String::from("task-demo"),
            reply_text: String::from(
                "## 正在生成方案\n\n- 保持 `NativeMarkdown` 节点稳定\n- 选择下方选项继续",
            ),
            ..crate::store::LiveConversationStreamState::empty("task-demo")
        },
    );
    conv_store.conversation.composer.draft_prompt = String::from("/");
    conv_store.conversation.interactions.pending_ask_users = vec![crate::store::AskUserCardRow {
        session_id: String::from("sess-1"),
        turn_id: String::from("turn-1"),
        version: 1,
        interaction_id: String::from("ask-stage1"),
        prompt: String::from("确认 Stage 1 构建选项"),
        questions: vec![crate::store::AskUserQuestionRow {
            id: String::from("q1"),
            question: String::from("目标运行模式"),
            options: vec![
                crate::store::AskUserOptionRow {
                    label: String::from("快速检查"),
                    description: String::from("cargo check"),
                    value: String::from("check"),
                },
                crate::store::AskUserOptionRow {
                    label: String::from("完整测试"),
                    description: String::from("cargo test"),
                    value: String::from("test"),
                },
            ],
            multi_select: false,
            allow_free_text: true,
        }],
    }];
    conv_store.conversation.interactions.ask_user_selected =
        vec![String::from("ask-stage1::q1::check")];

    // Case 4: Terminal ANSI 16 colors in Light & Dark themes
    let mut term_ansi_store = populated_sample_store();
    term_ansi_store.shell.active_tab = crate::store::WorkbenchTab::Terminal;
    term_ansi_store.shell.inspector_visible = true;
    term_ansi_store.shell.inspector_width_px = 640;
    term_ansi_store.shell.active_right_panel = crate::store::WorkbenchTab::Terminal;
    term_ansi_store.tools.terminal.terminal_subtab = String::from("interactive");
    term_ansi_store.tools.terminal.pty_tabs = vec![crate::store::PtyTabRow {
        session_id: String::from("pty-ansi"),
        title: String::from("ansi-palette"),
        cwd: String::from("G:\\LiliaCode"),
        shell: String::from("pwsh.exe"),
        alive: true,
        exit_code: None,
    }];
    term_ansi_store.tools.terminal.active_pty_id = String::from("pty-ansi");
    term_ansi_store.tools.terminal.pty_screen = super::sample_grid_snapshot(
        80,
        24,
        &[
            (0, 0, "BLK ", lilia_contracts::TerminalCellColor::Indexed(0)),
            (0, 4, "RED ", lilia_contracts::TerminalCellColor::Indexed(1)),
            (0, 8, "GRN ", lilia_contracts::TerminalCellColor::Indexed(2)),
            (
                0,
                12,
                "YLW ",
                lilia_contracts::TerminalCellColor::Indexed(3),
            ),
            (
                0,
                16,
                "BLU ",
                lilia_contracts::TerminalCellColor::Indexed(4),
            ),
            (
                0,
                20,
                "MAG ",
                lilia_contracts::TerminalCellColor::Indexed(5),
            ),
            (
                0,
                24,
                "CYN ",
                lilia_contracts::TerminalCellColor::Indexed(6),
            ),
            (0, 28, "WHT", lilia_contracts::TerminalCellColor::Indexed(7)),
            (
                1,
                0,
                "BBLK ",
                lilia_contracts::TerminalCellColor::Indexed(8),
            ),
            (
                1,
                5,
                "BRED ",
                lilia_contracts::TerminalCellColor::Indexed(9),
            ),
            (
                1,
                10,
                "BGRN ",
                lilia_contracts::TerminalCellColor::Indexed(10),
            ),
            (
                1,
                15,
                "BYLW ",
                lilia_contracts::TerminalCellColor::Indexed(11),
            ),
            (
                1,
                20,
                "BBLU ",
                lilia_contracts::TerminalCellColor::Indexed(12),
            ),
            (
                1,
                25,
                "BMAG ",
                lilia_contracts::TerminalCellColor::Indexed(13),
            ),
            (
                1,
                30,
                "BCYN ",
                lilia_contracts::TerminalCellColor::Indexed(14),
            ),
            (
                1,
                35,
                "BWHT",
                lilia_contracts::TerminalCellColor::Indexed(15),
            ),
        ],
    );

    let cases = [
        ("stage1-diff-long", long_diff_store),
        ("stage1-files-readonly-diag", files_diag_store),
        ("stage1-ask-stream-autocomplete", conv_store),
        ("stage1-terminal-ansi16", term_ansi_store),
    ];

    for (case_idx, (prefix, base_store)) in cases.iter().enumerate() {
        let mut pair = Vec::new();
        for (theme_idx, (theme_name, appearance)) in [
            ("light", ThemeAppearance::Light),
            ("dark", ThemeAppearance::Dark),
        ]
        .into_iter()
        .enumerate()
        {
            let doc_id = DocumentId::new(1520 + (case_idx * 4 + theme_idx) as u64).expect("doc id");
            let mut document = super::open_document(doc_id);
            document
                .context_mut()
                .set_theme_tokens(builtin_theme_arc(appearance))
                .expect("install theme");
            let mut shaper = NanaTextShaper::default();
            let mut themed = base_store.clone();
            themed.shell.theme_name = theme_name.to_owned();
            let (_mounted, _store) =
                mount_workbench_view(document.context_mut(), doc_id, themed).expect("mount");
            let viewport = LayoutViewport::new(size.width as f32, size.height as f32);
            for step in 0..3 {
                document.context_mut().flush_reactive().expect("flush");
                document.flush(viewport, &mut shaper).expect("layout");
                if step == 1 {
                    document
                        .context_mut()
                        .advance_animations(std::time::Duration::from_secs(1));
                }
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
                .expect("write Stage 1 snapshot PNG");
                assert!(written.is_file());
            }
            let image = snapshots
                .paint_image(document.scene(), size, clear, None, None)
                .expect("paint Stage 1 snapshot");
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
fn stage2_offscreen_snapshots_light_and_dark_all_pass() {
    use nana_ui::theme::builtin_theme_arc;

    let probe = gpu_probe();
    assert!(
        probe.available,
        "offscreen GPU adapter unavailable: {}",
        probe.reason.as_deref().unwrap_or("unknown reason")
    );

    let out_dir = std::env::var_os("LILIA_STAGE2_SNAPSHOT_DIR").map(std::path::PathBuf::from);
    if let Some(dir) = &out_dir {
        std::fs::create_dir_all(dir).expect("create stage2 snapshot dir");
    }
    let mut snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots renderer");
    let size = Size::new(1280, 800);

    // Case 1: Settings WebSearch (Select control + SettingsGroup::footer)
    let mut web_search_store = populated_sample_store();
    web_search_store.shell.active_tab = crate::store::WorkbenchTab::Settings;
    web_search_store.settings.active_settings_section = crate::store::SettingsSection::Capabilities;
    web_search_store.settings.capabilities_subtab = String::from("web_search");
    web_search_store.settings.web_search_provider = String::from("tavily");

    // Case 2: Active Conversation in Sidebar (parent project stays Idle) + Flat Composer TextArea + InteractionRequestCard
    let mut conv_stage2 = populated_sample_store();
    conv_stage2.shell.sidebar_visible = true;
    conv_stage2.shell.projects = vec![crate::store::ProjectRow {
        id: String::from("proj-demo"),
        name: String::from("LiliaCode"),
        workspace_path: String::from("G:\\LiliaCode"),
    }];
    conv_stage2.shell.conversations = vec![crate::store::ConversationRow {
        id: String::from("task-demo"),
        project_id: String::from("proj-demo"),
        title: String::from("Stage 2 Alignment"),
        run_state: lilia_harness::ConversationRunState::Idle,
        updated_at_ms: 0,
        labels: Vec::new(),
        forked_from: None,
        of_workflow_run: false,
    }];
    conv_stage2.shell.active_project_id = String::from("proj-demo");
    conv_stage2.shell.active_conversation_id = String::from("task-demo");
    conv_stage2.conversation.composer.draft_prompt =
        String::from("检查扁平化输入框与无重复标题卡片");

    // Case 3: ConfirmDialog + Toast visible
    let mut modal_store = populated_sample_store();
    modal_store.shell.confirm_open = true;
    modal_store.shell.confirm_title = String::from("确认删除会话");
    modal_store.shell.confirm_message = String::from("删除后将移除本地会话记录。");
    modal_store.shell.confirm_action_label = String::from("删除会话");
    modal_store.shell.confirm_danger = true;
    modal_store.shell.toast_visible = true;
    modal_store.shell.toast_tone = String::from("warning");
    modal_store.shell.toast_message = String::from("请确认危险操作");

    let cases = [
        ("stage2-settings-websearch", web_search_store),
        ("stage2-sidebar-composer-card", conv_stage2),
        ("stage2-confirm-and-toast", modal_store),
    ];

    for (case_idx, (prefix, base_store)) in cases.iter().enumerate() {
        let mut pair = Vec::new();
        for (theme_idx, (theme_name, appearance)) in [
            ("light", ThemeAppearance::Light),
            ("dark", ThemeAppearance::Dark),
        ]
        .into_iter()
        .enumerate()
        {
            let doc_id = DocumentId::new(1560 + (case_idx * 4 + theme_idx) as u64).expect("doc id");
            let mut document = super::open_document(doc_id);
            document
                .context_mut()
                .set_theme_tokens(builtin_theme_arc(appearance))
                .expect("install theme");
            let mut shaper = NanaTextShaper::default();
            let mut themed = base_store.clone();
            themed.shell.theme_name = theme_name.to_owned();
            let (_mounted, _store) =
                mount_workbench_view(document.context_mut(), doc_id, themed).expect("mount");
            let viewport = LayoutViewport::new(size.width as f32, size.height as f32);
            for step in 0..3 {
                document.context_mut().flush_reactive().expect("flush");
                document.flush(viewport, &mut shaper).expect("layout");
                if step == 1 {
                    document
                        .context_mut()
                        .advance_animations(std::time::Duration::from_secs(1));
                }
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
                .expect("write Stage 2 snapshot PNG");
                assert!(written.is_file());
            }
            let image = snapshots
                .paint_image(document.scene(), size, clear, None, None)
                .expect("paint Stage 2 snapshot");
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
fn stage3_offscreen_snapshots_light_and_dark_all_pass() {
    let probe = gpu_probe();
    assert!(
        probe.available,
        "offscreen GPU adapter unavailable: {}",
        probe.reason.as_deref().unwrap_or("unknown reason")
    );

    let mut snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots renderer");
    let size = Size::new(1280, 800);
    let out_dir = std::env::var_os("LILIA_STAGE3_SNAPSHOT_DIR").map(std::path::PathBuf::from);
    if let Some(dir) = &out_dir {
        std::fs::create_dir_all(dir).expect("create Stage 3 snapshot directory");
    }

    let snap_dir = tempfile::tempdir().expect("temp stage3 png dir");
    let sample_png_path = snap_dir.path().join("stage3-browser-preview.png");
    let sample_png_str = sample_png_path.to_string_lossy().into_owned();
    let snap_w: u32 = 160;
    let snap_h: u32 = 96;
    let mut snap_rgba = vec![0u8; (snap_w * snap_h * 4) as usize];
    for y in 0..snap_h {
        for x in 0..snap_w {
            let idx = ((y * snap_w + x) * 4) as usize;
            let (r, g, b) = if y < 20 {
                (44, 118, 224)
            } else {
                (236, 240, 246)
            };
            snap_rgba[idx] = r;
            snap_rgba[idx + 1] = g;
            snap_rgba[idx + 2] = b;
            snap_rgba[idx + 3] = 255;
        }
    }
    super::write_sample_png(&sample_png_path, snap_w, snap_h, &snap_rgba);
    let stage3_host_textures = nana_ui::HostTextureRegistry::new();
    let stage3_gpu_renderers = snapshots.default_gpu_renderers();
    let stage3_picture = Picture::new(&stage3_host_textures, [snap_w, snap_h]);
    snapshots
        .upload_rgba8_texture(
            &stage3_host_textures,
            stage3_picture.slot(),
            snap_w,
            snap_h,
            nana_ui::HostTextureRgba8Format::SrgbStraight,
            &snap_rgba,
        )
        .expect("upload stage3 browser rgba8");

    // Case 1: CommandPalette active over populated workbench
    let mut palette_store = populated_sample_store();
    palette_store.shell.command_palette_open = true;

    // Case 2: Browser view with snapshot preview + Chinese host request
    let mut browser_store = populated_sample_store();
    browser_store.shell.active_tab = crate::store::WorkbenchTab::Browser;
    browser_store.shell.inspector_visible = true;
    browser_store.shell.inspector_width_px = 680;
    browser_store.shell.active_right_panel = crate::store::WorkbenchTab::Browser;
    browser_store.tools.browser.browser_available = true;
    browser_store.tools.browser.browser_address_input = String::from("https://example.org/docs");
    browser_store.tools.browser.active_browser_tab_key = String::from("proj-demo:task-demo:tab-1");
    browser_store.tools.browser.browser_page_excerpt = String::from("示例页面正文摘录");
    browser_store.tools.browser.browser_viewport = Some(crate::store::BrowserView {
        picture: stage3_picture,
        image: Image {
            size: [snap_w, snap_h],
            rgba: snap_rgba.into(),
        },
    });
    browser_store.tools.browser.browser_tabs = vec![crate::store::BrowserTabRow {
        key: String::from("proj-demo:task-demo:tab-1"),
        project_id: String::from("proj-demo"),
        conversation_id: String::from("task-demo"),
        tab_id: String::from("tab-1"),
        control_label: String::from("Agent"),
        is_human_control: false,
        title: String::from("Lilia Docs"),
        safe_url: String::from("https://example.org/docs"),
        lifecycle: 1,
        page_version: 2,
        target_count: 2,
        targets: Vec::new(),
        screenshot_artifact: sample_png_str,
    }];
    browser_store.tools.browser.browser_host_requests = vec![crate::store::BrowserHostRequestRow {
        id: 1,
        scope_label: String::from("proj-demo:task-demo:tab-1"),
        kind_label: String::from("下载"),
        detail: String::from("文件: release-notes.pdf"),
        lifecycle: 1,
        page_version: 2,
    }];

    let cases = [
        ("stage3-command-palette", true, palette_store),
        ("stage3-browser-view", false, browser_store),
    ];

    for (case_idx, (prefix, open_palette, base_store)) in cases.iter().enumerate() {
        let mut pair = Vec::new();
        for (theme_idx, (theme_name, appearance)) in [
            ("light", ThemeAppearance::Light),
            ("dark", ThemeAppearance::Dark),
        ]
        .into_iter()
        .enumerate()
        {
            let doc_id = DocumentId::new(1660 + (case_idx * 4 + theme_idx) as u64).expect("doc id");
            let mut document = super::open_document(doc_id);
            document
                .context_mut()
                .set_theme_tokens(builtin_theme_arc(appearance))
                .expect("install theme");
            let mut shaper = NanaTextShaper::default();
            let mut themed = base_store.clone();
            themed.shell.theme_name = theme_name.to_owned();
            let handles = crate::view::mount_workbench_view_with_handles(
                document.context_mut(),
                doc_id,
                themed,
            )
            .expect("mount");
            let viewport = LayoutViewport::new(size.width as f32, size.height as f32);
            document.context_mut().flush_reactive().expect("flush");
            document.flush(viewport, &mut shaper).expect("layout");

            if *open_palette {
                let overlay_id = document
                    .context()
                    .read(handles.shell, |s| s.overlay)
                    .expect("read shell")
                    .expect("overlay host");
                let registry = crate::actions::build_action_registry();
                let keymap = crate::actions::build_action_keymap();
                let items = registry.palette_items(
                    "",
                    &nana_ui::runtime::KeyContext::new(["workbench"]),
                    Some(&keymap),
                );
                document
                    .context_mut()
                    .update_component(handles.command_palette, |palette, _| {
                        palette.items = items;
                        palette.filtered_items = true;
                    })
                    .expect("populate command palette");
                document
                    .context_mut()
                    .activate_overlay(
                        nana_ui::runtime::Entity::<nana_ui::runtime::OverlayHost>::from_stable_id(
                            overlay_id,
                        ),
                        handles.command_palette,
                    )
                    .expect("activate command palette");
            }
            for step in 0..3 {
                document.context_mut().flush_reactive().expect("flush");
                document.flush(viewport, &mut shaper).expect("layout");
                if step == 1 {
                    document
                        .context_mut()
                        .advance_animations(std::time::Duration::from_secs(1));
                }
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
                    Some(&stage3_host_textures),
                    Some(&stage3_gpu_renderers),
                )
                .expect("write Stage 3 snapshot PNG");
                assert!(written.is_file());
            }
            let image = snapshots
                .paint_image(
                    document.scene(),
                    size,
                    clear,
                    Some(&stage3_host_textures),
                    Some(&stage3_gpu_renderers),
                )
                .expect("paint Stage 3 snapshot");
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

thread_local! {
    static TEST_HOME_OVERRIDE: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

struct PreseededDesktopApp {
    inner: crate::app::LiliaDesktopApp,
}

impl nana_ui::ApplicationState for PreseededDesktopApp {
    type Message = crate::view::DesktopMessage;
    type Error = crate::app::DesktopError;

    fn initialize(
        _context: &nana_ui::RuntimeProgramContext<Self::Message>,
    ) -> Result<Self, Self::Error> {
        let home = TEST_HOME_OVERRIDE
            .with(|slot| slot.borrow_mut().take())
            .expect("TEST_HOME_OVERRIDE must be set");
        let runtime = super::open_runtime(&home, LiliaMode::Standard)?;
        let inner = crate::app::LiliaDesktopApp::from_harness(runtime)?;
        Ok(Self { inner })
    }

    fn window_closed(&mut self, id: nana_ui_platform::WindowId) {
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

    #[cfg(debug_assertions)]
    fn presented(
        &mut self,
        window: &mut nana_ui::ApplicationWindow,
        context: &nana_ui::RuntimeProgramContext<Self::Message>,
    ) -> nana_ui::RuntimeProgramUpdate {
        self.inner.presented(window, context)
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
        id: nana_ui_platform::WindowId,
        input: nana_ui::RoutedInput<'_>,
        windows: &mut std::collections::HashMap<
            nana_ui_platform::WindowId,
            nana_ui::ApplicationWindow,
        >,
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
        windows: &mut std::collections::HashMap<
            nana_ui_platform::WindowId,
            nana_ui::ApplicationWindow,
        >,
        context: &nana_ui::RuntimeProgramContext<Self::Message>,
    ) -> nana_ui::RuntimeProgramUpdate {
        self.inner.wake(now, windows, context)
    }

    fn close_requested(
        &mut self,
        id: nana_ui_platform::WindowId,
        windows: &mut std::collections::HashMap<
            nana_ui_platform::WindowId,
            nana_ui::ApplicationWindow,
        >,
        context: &nana_ui::RuntimeProgramContext<Self::Message>,
    ) -> nana_ui::RuntimeProgramUpdate {
        self.inner.close_requested(id, windows, context)
    }

    fn update(
        &mut self,
        message: Self::Message,
        windows: &mut std::collections::HashMap<
            nana_ui_platform::WindowId,
            nana_ui::ApplicationWindow,
        >,
        context: &nana_ui::RuntimeProgramContext<Self::Message>,
    ) -> nana_ui::RuntimeProgramUpdate {
        self.inner.update(message, windows, context)
    }
}

#[test]
fn p0_2_resume_interrupted_conversation_works_for_one_turn_and_two_turn_conversations() {
    use std::io::{Read, Write};
    use std::time::{Duration, Instant};

    use nana_ui::runtime::view::{StoreList, StorePath};
    use nana_ui_devtools::headless::{HeadlessHost, HeadlessOptions, headless_geometry};
    use nana_ui_platform::WindowId;

    use crate::messages::ShellMsg;
    use crate::store::{
        ConversationStoreStoreFields, LiveStreamStoreStoreFields, ShellStoreStoreFields,
        WorkbenchStoreStoreFields,
    };

    let probe = gpu_probe();
    assert!(
        probe.available,
        "offscreen GPU adapter unavailable: {}",
        probe.reason.as_deref().unwrap_or("unknown reason")
    );

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock server");
    let addr = listener.local_addr().expect("local addr");
    let server_handle = std::thread::spawn(move || {
        for idx in 0..5 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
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
                "id": format!("chatcmpl-p02-{idx}"),
                "object": "chat.completion",
                "model": "mock-model",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": format!("assistant reply {idx}") },
                    "finish_reason": "stop"
                }],
                "usage": { "prompt_tokens": 5, "completion_tokens": 4, "total_tokens": 9 }
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    let home = tempfile::tempdir().expect("temp home");
    let conversation_one_id;
    let conversation_two_id;
    {
        let runtime = super::open_runtime(home.path(), LiliaMode::Standard).expect("open preseed");
        runtime
            .save_provider_profile_with_secret(
                lilia_harness::LiliaProviderProfile {
                    id: String::from("mock-p02"),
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

        let t1 = runtime
            .create_conversation(None, "One Turn Interrupted")
            .expect("t1");
        runtime
            .run_conversation_prompt(&t1.id, "single turn prompt")
            .expect("t1 turn 1");
        let t2 = runtime
            .create_conversation(None, "Two Turn Interrupted")
            .expect("t2");
        runtime
            .run_conversation_prompt(&t2.id, "first turn prompt")
            .expect("t2 turn 1");
        runtime
            .run_conversation_prompt(&t2.id, "second turn prompt")
            .expect("t2 turn 2");

        for tid in [&t1.id, &t2.id] {
            let mut conversation = runtime
                .product_store()
                .get_conversation(tid)
                .expect("get task");
            let expected = conversation.revision.into();
            conversation.interrupted_at = Some(1);
            runtime
                .product_store()
                .update_conversation(conversation, expected)
                .expect("mark interrupted");
        }
        conversation_one_id = t1.id;
        conversation_two_id = t2.id;
    }

    TEST_HOME_OVERRIDE.with(|slot| {
        *slot.borrow_mut() = Some(home.path().to_path_buf());
    });
    let snapshots = OffscreenSnapshots::new().expect("offscreen snapshots");
    type Host = HeadlessHost<nana_ui::RuntimeApplication<PreseededDesktopApp>>;
    let mut host = Host::new(
        snapshots.gpu,
        nana_ui::WindowDescriptor::new("LiliaCode"),
        headless_geometry((1280.0, 800.0), 1.0),
        HeadlessOptions::default(),
    )
    .expect("create headless host");
    host.turn_until_quiescent(Duration::from_millis(16), 24);

    let store = host
        .program()
        .state
        .inner
        .window_session(WindowId::PRIMARY)
        .expect("primary session")
        .store;
    assert_eq!(store.shell().interrupted_conversations().len(), 2);

    let wait_until_idle = |host: &mut Host, tid: &lilia_harness::ConversationId| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            host.turn_until_quiescent(Duration::from_millis(16), 8);
            let generating = store
                .conversation()
                .live()
                .generating_conversation_ids()
                .get_untracked()
                .iter()
                .any(|id| id == tid.as_str());
            if !generating {
                let msgs = host
                    .program()
                    .state
                    .inner
                    .harness_read()
                    .conversation_messages(tid)
                    .expect("task_messages");
                if msgs
                    .last()
                    .is_some_and(|m| m.content.contains("assistant reply"))
                {
                    return msgs;
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("timed out waiting for resumed task {}", tid.as_str());
    };

    host.update(
        ShellMsg::ResumeInterruptedConversation(conversation_one_id.as_str().to_owned()).into(),
    );
    let t1_msgs = wait_until_idle(&mut host, &conversation_one_id);
    assert_eq!(
        t1_msgs.len(),
        2,
        "1-turn resumed task must keep [User1, Assistant1]"
    );
    assert_eq!(t1_msgs[0].content, "single turn prompt");
    assert_eq!(t1_msgs[1].content, "assistant reply 3");
    assert!(
        host.program()
            .state
            .inner
            .harness_read()
            .list_interrupted_conversations()
            .expect("list interrupted")
            .iter()
            .all(|t| t.id != conversation_one_id)
    );

    host.update(
        ShellMsg::ResumeInterruptedConversation(conversation_two_id.as_str().to_owned()).into(),
    );
    let t2_msgs = wait_until_idle(&mut host, &conversation_two_id);
    assert_eq!(
        t2_msgs.len(),
        4,
        "2-turn resumed task must keep [User1, Assistant1, User2, Assistant2] (no double prepare_regenerate_session)"
    );
    assert_eq!(t2_msgs[0].content, "first turn prompt");
    assert_eq!(t2_msgs[2].content, "second turn prompt");
    assert_eq!(t2_msgs[3].content, "assistant reply 4");
    assert!(
        host.program()
            .state
            .inner
            .harness_read()
            .list_interrupted_conversations()
            .expect("list interrupted")
            .is_empty()
    );

    drop(host);
    let _ = server_handle.join();
}

#[test]
fn a_failed_message_comes_back_without_the_editor_files_taken_off_it() {
    use std::time::{Duration, Instant};

    use nana_ui::runtime::view::StorePath;
    use nana_ui_devtools::headless::{HeadlessHost, HeadlessOptions, headless_geometry};
    use nana_ui_platform::WindowId;

    use crate::messages::{CodingMsg, ConversationMsg};
    use crate::store::{
        ComposerStoreStoreFields, ConversationStoreStoreFields, FilesStoreStoreFields,
        ToolsStoreStoreFields, WorkbenchStoreStoreFields, composer_editor_files_untracked,
    };

    let refusing = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = refusing.local_addr().unwrap();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for stream in refusing.incoming().flatten() {
            let mut stream = stream;
            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
            let mut chunk = [0u8; 4096];
            while matches!(stream.read(&mut chunk), Ok(read) if read > 0) {}
            let _ = stream.write_all(
                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });
    let home = tempfile::tempdir().unwrap();
    let runtime = super::open_runtime(home.path(), LiliaMode::Standard).unwrap();
    std::fs::write(runtime.default_workspace_dir().join("a.rs"), "one\n").unwrap();
    runtime
        .save_provider_profile_with_secret(
            lilia_harness::LiliaProviderProfile {
                id: String::from("refusing"),
                label: String::from("Refusing"),
                protocol_family: String::from("openai.chat-completions"),
                endpoint: format!("http://{addr}/v1"),
                model: String::from("mock-model"),
                is_default: true,
                ..Default::default()
            },
            None,
        )
        .unwrap();
    drop(runtime);
    TEST_HOME_OVERRIDE.with(|slot| *slot.borrow_mut() = Some(home.path().to_path_buf()));
    let snapshots = OffscreenSnapshots::new().unwrap();
    type Host = HeadlessHost<nana_ui::RuntimeApplication<PreseededDesktopApp>>;
    let mut host = Host::new(
        snapshots.gpu,
        nana_ui::WindowDescriptor::new("LiliaCode"),
        headless_geometry((1280.0, 800.0), 1.0),
        HeadlessOptions::default(),
    )
    .unwrap();
    host.turn_until_quiescent(Duration::from_millis(16), 24);
    let app = &host.program().state.inner;
    let store = app.window_session(WindowId::PRIMARY).unwrap().store;
    let composer = store.conversation().composer();
    let wait = |host: &mut Host, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "timed out");
            host.turn_until_quiescent(Duration::from_millis(16), 8);
            std::thread::sleep(Duration::from_millis(25));
        }
    };

    host.update(CodingMsg::SelectWorkspaceFile(String::from("a.rs")).into());
    wait(&mut host, &|| {
        !store
            .tools()
            .files()
            .open_files()
            .get_untracked()
            .is_empty()
    });
    super::editor::type_into_store(store, "two\n");
    host.update(CodingMsg::MarkWorkspaceFileDirty.into());
    wait(&mut host, &|| {
        !composer_editor_files_untracked(store).is_empty()
    });
    host.update(ConversationMsg::SkipEditorFile(String::from("a.rs")).into());
    host.update(ConversationMsg::DraftPromptChanged(String::from("看看")).into());
    host.update(ConversationMsg::SubmitPrompt.into());
    assert_eq!(composer.draft_prompt().get_untracked(), "");
    assert!(composer.skipped_editor_files().get_untracked().is_empty());

    wait(&mut host, &|| {
        !composer.draft_prompt().get_untracked().is_empty()
    });
    assert_eq!(composer_editor_files_untracked(store), []);
}

#[test]
fn offscreen_snapshots_render_empty_usage_overview_in_light_and_dark_themes() {
    let probe = gpu_probe();
    assert!(
        probe.available,
        "offscreen GPU adapter unavailable: {}",
        probe.reason.as_deref().unwrap_or("unknown reason")
    );

    let mut snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
    let size = Size::new(1280, 800);
    let dump_dir = std::env::var_os("LILIA_DUMP_USAGE_SNAPSHOTS_DIR").map(std::path::PathBuf::from);
    if let Some(ref dir) = dump_dir {
        let _ = std::fs::create_dir_all(dir);
    }

    let base_grid = crate::store::GlobalUsageOverview::empty_grid_now();
    let populated_days: Vec<crate::store::UsageHeatmapDayRow> = base_grid
        .all
        .heatmap_days
        .iter()
        .enumerate()
        .map(|(idx, d)| {
            let level = if d.is_future {
                0
            } else {
                match idx % 7 {
                    0 | 3 => 1,
                    1 | 5 => 3,
                    2 => 4,
                    4 => 2,
                    _ => 0,
                }
            };
            crate::store::UsageHeatmapDayRow {
                date_label: d.date_label.clone(),
                month: d.month,
                day: d.day,
                weekday: d.weekday,
                tokens: u64::from(level) * 18_500,
                sessions: if level > 0 { u32::from(level) } else { 0 },
                level,
                is_future: d.is_future,
            }
        })
        .collect();
    let populated_models = vec![
        crate::store::ModelUsageRow {
            model_id: String::from("claude-sonnet-4"),
            total_tokens: 1_240_000,
            input_tokens: 960_000,
            output_tokens: 280_000,
            cache_read_tokens: 720_000,
            sessions: 19,
            share_percent: 67,
            estimated_cost_label: String::from("$4.65"),
        },
        crate::store::ModelUsageRow {
            model_id: String::from("deepseek-chat"),
            total_tokens: 600_000,
            input_tokens: 460_000,
            output_tokens: 140_000,
            cache_read_tokens: 260_000,
            sessions: 9,
            share_percent: 33,
            estimated_cost_label: String::from("$2.20"),
        },
    ];
    let populated_range = crate::store::UsageRangeOverview {
        total_tokens: 1_840_000,
        input_tokens: 1_420_000,
        output_tokens: 420_000,
        cache_read_tokens: 980_000,
        cache_hit_label: String::from("69.0%"),
        estimated_cost_label: String::from("$6.85"),
        total_sessions: 28,
        total_messages: 412,
        active_days: 16,
        current_streak_days: 5,
        peak_hour_label: String::from("14:00"),
        favorite_model: String::from("claude-sonnet-4"),
        models: populated_models,
        heatmap_days: populated_days,
    };
    let populated_usage = crate::store::GlobalUsageOverview {
        heatmap_weeks: base_grid.heatmap_weeks,
        all: populated_range.clone(),
        days_30: populated_range.clone(),
        days_7: populated_range,
    };

    let mut frames = Vec::new();
    for (variant_name, usage) in [("populated", populated_usage), ("empty", base_grid)] {
        for (theme_idx, appearance) in [ThemeAppearance::Light, ThemeAppearance::Dark]
            .into_iter()
            .enumerate()
        {
            let doc_id = DocumentId::new(1090 + (frames.len() + theme_idx) as u64).expect("doc id");
            let mut document = super::open_document(doc_id);
            let theme_def = crate::theme::build_lilia_theme_definition(
                appearance,
                nana_ui::settings::AppearanceSettings::default(),
            );
            nana_ui::theme::install_theme_definition(document.context_mut(), &theme_def)
                .expect("install lilia product theme");
            let mut shaper = NanaTextShaper::default();
            let mut initial = WorkbenchStore::initial(LiliaMode::Code);
            initial.shell.providers_initialized = true;
            initial.settings.provider_ready = true;
            initial.settings.global_usage = usage.clone();

            let (_mounted, _store) = mount_workbench_view(document.context_mut(), doc_id, initial)
                .expect("mount empty usage workbench");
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
                "{variant_name} {appearance:?} snapshot produced uniform flat pixels"
            );
            if let Some(ref dir) = dump_dir {
                let tag = match appearance {
                    ThemeAppearance::Light => "light",
                    ThemeAppearance::Dark => "dark",
                    _ => "custom",
                };
                let out_path = dir.join(format!("usage_{variant_name}_{tag}.png"));
                nana_ui_devtools::offscreen::write_png(&out_path, size, pixels)
                    .expect("write usage snapshot png");
            }
            frames.push(pixels.to_vec());
        }
    }

    assert_ne!(frames[0], frames[1], "populated Light vs Dark must differ");
    assert_ne!(frames[0], frames[2], "populated vs empty Light must differ");
    assert_ne!(frames[1], frames[3], "populated vs empty Dark must differ");
}

#[test]
fn offscreen_snapshots_render_footer_menus_and_context_ring() {
    let size = Size::new(1280, 800);
    let mut snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
    let dump_dir = std::env::var_os("LILIA_DUMP_SNAPSHOT_DIR").map(std::path::PathBuf::from);
    if let Some(ref dir) = dump_dir {
        std::fs::create_dir_all(dir).expect("create snapshot dump dir");
    }

    let mut base_store = WorkbenchStore::initial(LiliaMode::Code);
    base_store.shell.providers_initialized = true;
    base_store.settings.provider_ready = true;
    base_store.shell.projects = vec![
        crate::store::ProjectRow {
            id: String::from("p1"),
            name: String::from("LiliaCode"),
            workspace_path: String::from("D:/LiliaCode"),
        },
        crate::store::ProjectRow {
            id: String::from("p2"),
            name: String::from("NanaUI"),
            workspace_path: String::from("D:/NanaUI"),
        },
    ];
    base_store.shell.active_project_id = String::from("p1");
    let session = |id: &str, project: &str, title: &str| crate::store::ConversationRow {
        id: id.to_owned(),
        project_id: project.to_owned(),
        title: title.to_owned(),
        run_state: lilia_harness::ConversationRunState::Idle,
        updated_at_ms: 0,
        labels: Vec::new(),
        forked_from: None,
        of_workflow_run: false,
    };
    base_store.shell.conversations = vec![
        session("c1", "p1", "修复登录回调"),
        session("c2", "p1", "整理设置页文案"),
        session("c3", "p2", "菜单滚动性能"),
    ];
    base_store.shell.active_conversation_id = String::from("c1");
    base_store.conversation.workplace.started = true;
    base_store.conversation.live.generating_conversation_ids = vec![String::from("c2")];
    base_store.shell.global_pending_interactions =
        vec![crate::store::GlobalPendingInteractionRow {
            conversation_id: String::from("c3"),
            conversation_title: String::from("菜单滚动性能"),
            kind_label: String::from("待审批 1"),
            count: 1,
        }];
    base_store.tools.git.git_is_repo = true;
    base_store.tools.git.git_branch = String::from("main");
    base_store.settings.providers = vec![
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
    ];
    base_store.conversation.composer.provider_models = std::collections::BTreeMap::from([(
        String::from("deepseek"),
        vec![
            String::from("deepseek-v4"),
            String::from("deepseek-reasoner"),
        ],
    )]);
    base_store.conversation.timeline.telemetry_context_window = 128_000;
    base_store
        .conversation
        .timeline
        .telemetry_context_used_tokens = 48_000;
    base_store.conversation.timeline.telemetry_context_percent = Some(38);
    base_store.settings.cache_hit_label = String::from("82%");
    base_store.conversation.timeline.telemetry_cost_label = String::from("$0.04");
    base_store
        .conversation
        .composer
        .conversation_reasoning_effort = String::from("high");

    let mut theme_pixels = Vec::new();
    for (theme_idx, (theme_name, appearance)) in [
        ("light", ThemeAppearance::Light),
        ("dark", ThemeAppearance::Dark),
    ]
    .into_iter()
    .enumerate()
    {
        let doc_id = DocumentId::new(1700 + theme_idx as u64).expect("doc id");
        let mut document = super::open_document(doc_id);
        let theme_def = crate::theme::build_lilia_theme_definition(
            appearance,
            nana_ui::settings::AppearanceSettings::default(),
        );
        nana_ui::theme::install_theme_definition(document.context_mut(), &theme_def)
            .expect("install lilia theme");
        let mut shaper = NanaTextShaper::default();
        let mut themed = base_store.clone();
        themed.shell.theme_name = theme_name.to_owned();
        let handles =
            crate::view::mount_workbench_view_with_handles(document.context_mut(), doc_id, themed)
                .expect("mount");
        let registry = handles.targets.clone();
        let viewport = LayoutViewport::new(size.width as f32, size.height as f32);
        document.context_mut().flush_reactive().expect("flush");
        document.flush(viewport, &mut shaper).expect("layout");

        // Open model + reasoning slider popover
        if let Some(model_node) = registry.mounted_node_id(
            document.context().world(),
            crate::target_ids::COMPOSER_MODEL_MENU,
        ) {
            let _ = document.context_mut().activate_node(model_node);
        }
        document.context_mut().flush_reactive().expect("flush");
        document.flush(viewport, &mut shaper).expect("layout");
        document
            .context_mut()
            .advance_animations(std::time::Duration::from_millis(500));
        document.flush(viewport, &mut shaper).expect("layout");

        let image = snapshots
            .paint_image(document.scene(), size, [0.0, 0.0, 0.0, 1.0], None, None)
            .expect("paint footer menu snapshot");
        let pixels = image.pixels();
        assert_eq!(pixels.len(), (size.width * size.height * 4) as usize);
        if let Some(ref dir) = dump_dir {
            let out_path = dir.join(format!("footer_model_popover_{theme_name}.png"));
            nana_ui_devtools::offscreen::write_png(&out_path, size, pixels)
                .expect("write footer model popover png");
        }
        theme_pixels.push(pixels.to_vec());

        // Also capture permission menu and context ring popover in dark theme when dumping
        if theme_name == "dark"
            && let Some(dir) = dump_dir.as_ref()
        {
            for (extra_idx, (target_id, filename)) in [
                (
                    crate::target_ids::COMPOSER_MODE_MENU,
                    "footer_mode_popover_dark.png",
                ),
                (
                    crate::target_ids::STATUS_CONTEXT_RING,
                    "footer_context_ring_popover_dark.png",
                ),
            ]
            .into_iter()
            .enumerate()
            {
                let sub_doc_id = DocumentId::new(1720 + extra_idx as u64).expect("doc id");
                let mut sub_doc = super::open_document(sub_doc_id);
                let sub_theme = crate::theme::build_lilia_theme_definition(
                    ThemeAppearance::Dark,
                    nana_ui::settings::AppearanceSettings::default(),
                );
                nana_ui::theme::install_theme_definition(sub_doc.context_mut(), &sub_theme)
                    .expect("install theme");
                let mut sub_shaper = NanaTextShaper::default();
                let mut sub_store = base_store.clone();
                sub_store.shell.theme_name = String::from("dark");
                let sub_handles = crate::view::mount_workbench_view_with_handles(
                    sub_doc.context_mut(),
                    sub_doc_id,
                    sub_store,
                )
                .expect("mount");
                sub_doc.context_mut().flush_reactive().expect("flush");
                sub_doc.flush(viewport, &mut sub_shaper).expect("layout");
                let node = sub_handles
                    .targets
                    .mounted_node_id(sub_doc.context().world(), target_id)
                    .expect("mounted footer target");
                let _ = sub_doc.context_mut().activate_node(node);
                sub_doc.context_mut().flush_reactive().expect("flush");
                sub_doc.flush(viewport, &mut sub_shaper).expect("layout");
                sub_doc
                    .context_mut()
                    .advance_animations(std::time::Duration::from_millis(500));
                sub_doc.flush(viewport, &mut sub_shaper).expect("layout");
                let img = snapshots
                    .paint_image(sub_doc.scene(), size, [0.0, 0.0, 0.0, 1.0], None, None)
                    .expect("paint popover snapshot");
                nana_ui_devtools::offscreen::write_png(&dir.join(filename), size, img.pixels())
                    .expect("write popover png");
            }
        }
    }

    assert_ne!(
        theme_pixels[0], theme_pixels[1],
        "footer model popover light vs dark must differ"
    );
}

#[test]
fn offscreen_headless_sidebar_right_click_menu_persists_on_mouse_leave_and_renders_light_and_dark()
{
    use std::time::Duration;

    use nana_ui::RuntimeProgramUpdate;
    use nana_ui::runtime::view::StorePath;
    use nana_ui::runtime::{Entity, SemanticColorRole, SidebarRow};
    use nana_ui_devtools::agent::Target;
    use nana_ui_devtools::agent::pixels::pixel_stats;
    use nana_ui_devtools::headless::{HeadlessHost, HeadlessOptions, headless_geometry};
    use nana_ui_platform::{InputModifiers, KeyState, PointerPhase, WindowId};

    use crate::store::{ShellStoreStoreFields, SidebarMenuKind, WorkbenchStoreStoreFields};
    use crate::target_ids;

    let probe = gpu_probe();
    assert!(
        probe.available,
        "offscreen GPU adapter unavailable: {}",
        probe.reason.as_deref().unwrap_or("unknown reason")
    );

    let workspace = tempfile::tempdir().expect("temp workspace");
    let snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
    let mut host = HeadlessHost::<nana_ui::RuntimeApplication<IsolatedDesktopApp>>::new(
        snapshots.gpu,
        nana_ui::WindowDescriptor::new("LiliaCode"),
        headless_geometry((1280.0, 800.0), 1.0),
        HeadlessOptions::default(),
    )
    .expect("create headless host");

    let settle_host = |host: &mut HeadlessHost<nana_ui::RuntimeApplication<IsolatedDesktopApp>>,
                       steps: usize| {
        host.apply_update(RuntimeProgramUpdate::redraw(WindowId::PRIMARY));
        host.turn_until_quiescent(Duration::from_millis(16), steps);
        host.present(WindowId::PRIMARY);
    };
    let target_for = |host: &HeadlessHost<nana_ui::RuntimeApplication<IsolatedDesktopApp>>,
                      target_id: &str| {
        let program = host.program();
        let session = program
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("primary session");
        let window = program
            .windows
            .get(&WindowId::PRIMARY)
            .expect("primary window");
        let node = session
            .targets
            .mounted_node_id(window.document.context().world(), target_id)
            .unwrap_or_else(|| panic!("target `{target_id}` must be mounted"));
        Target {
            node: Some(node.get()),
            ..Default::default()
        }
    };

    settle_host(&mut host, 12);

    let workspace_str = workspace.path().display().to_string();
    let (project_id, conversation_id) = {
        let program = host.program_mut();
        let window = program
            .windows
            .get_mut(&WindowId::PRIMARY)
            .expect("primary window");
        program
            .state
            .inner
            .open_project_folder(
                WindowId::PRIMARY,
                window.document.context_mut(),
                &workspace_str,
            )
            .expect("open project folder");
        let pid = program
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .active_project_id()
            .get_untracked();
        let window = program
            .windows
            .get_mut(&WindowId::PRIMARY)
            .expect("primary window");
        program
            .state
            .inner
            .new_conversation_in_project(WindowId::PRIMARY, window.document.context_mut(), &pid)
            .expect("create task");
        let tid = program
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session")
            .store
            .shell()
            .active_conversation_id()
            .get_untracked();
        (pid, tid)
    };
    settle_host(&mut host, 12);

    let project_row_target = target_ids::project_target_id(&project_id);
    let conversation_row_target = target_ids::conversation_target_id(&conversation_id);
    let conversation_menu_target = target_ids::conversation_menu_target_id(&conversation_id);

    // 1. Right-click project row and move pointer far outside the row: menu MUST stay open.
    let proj_point = host
        .target_point(WindowId::PRIMARY, &target_for(&host, &project_row_target))
        .expect("project row point");
    host.click_button(WindowId::PRIMARY, proj_point, 2)
        .expect("right-click project row");
    settle_host(&mut host, 10);
    // Move pointer away from the sidebar row into the center canvas without clicking.
    host.mouse(
        WindowId::PRIMARY,
        PointerPhase::Move,
        (720.0, 420.0),
        -1,
        0,
        InputModifiers::default(),
    )
    .expect("move pointer away from project row");
    settle_host(&mut host, 10);

    {
        let program = host.program();
        let session = program
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        assert_eq!(
            session.store.shell().sidebar_menu_kind().get_untracked(),
            SidebarMenuKind::Project
        );
        assert_eq!(
            session
                .store
                .shell()
                .sidebar_menu_target_id()
                .get_untracked(),
            project_id
        );
        let window = program
            .windows
            .get(&WindowId::PRIMARY)
            .expect("primary window");
        let menu_open = window
            .document
            .context()
            .read(session.sidebar_context_menu, |m| m.open)
            .expect("read menu");
        assert!(
            menu_open,
            "project right-click menu must remain open after pointer leaves row"
        );
        let proj_node = session
            .targets
            .mounted_node_id(window.document.context().world(), &project_row_target)
            .expect("project row node");
        let keep_tools = window
            .document
            .context()
            .read(Entity::<SidebarRow>::from_stable_id(proj_node), |r| {
                r.keep_tools
            })
            .expect("read keep_tools");
        assert!(keep_tools);
    }

    // Escape closes the open context menu cleanly.
    host.key(
        WindowId::PRIMARY,
        ("Escape", "Escape"),
        KeyState::Pressed,
        false,
        InputModifiers::default(),
        None,
    )
    .expect("escape press");
    host.key(
        WindowId::PRIMARY,
        ("Escape", "Escape"),
        KeyState::Released,
        false,
        InputModifiers::default(),
        None,
    )
    .expect("escape release");
    settle_host(&mut host, 10);
    {
        let program = host.program();
        let session = program
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        assert_eq!(
            session.store.shell().sidebar_menu_kind().get_untracked(),
            SidebarMenuKind::None
        );
    }

    // 2. Hover conversation row and click its `...` button, then leave row: menu MUST stay open.
    host.hover_target(
        WindowId::PRIMARY,
        &target_for(&host, &conversation_row_target),
    )
    .expect("hover task row");
    settle_host(&mut host, 8);
    let dots_target = target_for(&host, &conversation_menu_target);
    host.click_target(WindowId::PRIMARY, &dots_target)
        .expect("click task ... menu trigger");
    settle_host(&mut host, 10);
    host.mouse(
        WindowId::PRIMARY,
        PointerPhase::Move,
        (720.0, 420.0),
        -1,
        0,
        InputModifiers::default(),
    )
    .expect("move pointer away from task row");
    settle_host(&mut host, 10);
    {
        let program = host.program();
        let session = program
            .state
            .inner
            .window_session(WindowId::PRIMARY)
            .expect("session");
        let window = program
            .windows
            .get(&WindowId::PRIMARY)
            .expect("primary window");
        assert_eq!(
            session.store.shell().sidebar_menu_kind().get_untracked(),
            SidebarMenuKind::Conversation
        );
        assert!(
            window
                .document
                .context()
                .read(session.sidebar_context_menu, |m| m.open)
                .expect("read menu"),
            "task ... menu must remain open after pointer leaves row"
        );
    }

    // Dismiss and verify right-clicking conversation row in Dark and Light themes renders cleanly and passes accessibility.
    host.click(WindowId::PRIMARY, (720.0, 420.0))
        .expect("click outside to dismiss menu");
    settle_host(&mut host, 10);

    let mut theme_frames = Vec::new();
    for appearance in [
        nana_ui::theme::ThemeAppearance::Dark,
        nana_ui::theme::ThemeAppearance::Light,
    ] {
        {
            let program = host.program_mut();
            let window = program
                .windows
                .get_mut(&WindowId::PRIMARY)
                .expect("primary window");
            program
                .state
                .inner
                .set_theme(WindowId::PRIMARY, window.document.context_mut(), appearance)
                .expect("set theme");
        }
        settle_host(&mut host, 10);

        let conversation_point = host
            .target_point(
                WindowId::PRIMARY,
                &target_for(&host, &conversation_row_target),
            )
            .expect("task row point");
        host.click_button(WindowId::PRIMARY, conversation_point, 2)
            .expect("right-click task row");
        settle_host(&mut host, 10);

        host.validate_accessibility(WindowId::PRIMARY)
            .expect("open task context menu must satisfy NanaUI accessibility");

        let clear = host
            .with_document(WindowId::PRIMARY, |doc| {
                let bg = doc
                    .context()
                    .world()
                    .style_model()
                    .color(SemanticColorRole::Background);
                [bg.r, bg.g, bg.b, bg.a]
            })
            .expect("with_document")
            .unwrap_or([0.0, 0.0, 0.0, 1.0]);
        let (size, pixels) = host
            .screenshot(WindowId::PRIMARY, clear)
            .expect("screenshot open context menu");
        let stats = pixel_stats(size, &pixels, clear);
        assert!(stats.unique_colors > 10);
        theme_frames.push(pixels);

        host.click(WindowId::PRIMARY, (720.0, 420.0))
            .expect("click outside to dismiss");
        settle_host(&mut host, 8);
    }

    assert_ne!(
        theme_frames[0], theme_frames[1],
        "open sidebar context menu Dark vs Light snapshots must differ"
    );
}

#[test]
fn the_texture_of_a_picture_goes_with_the_last_one_that_shows_it() {
    assert!(gpu_probe().available);
    let snapshots = OffscreenSnapshots::new().expect("create offscreen snapshots");
    let textures = nana_ui::HostTextureRegistry::new();
    let shown = Picture::new(&textures, [1, 1]);
    snapshots
        .upload_rgba8_texture(
            &textures,
            shown.slot(),
            1,
            1,
            nana_ui::HostTextureRgba8Format::SrgbStraight,
            &[255; 4],
        )
        .expect("upload");
    let also_shown = shown.clone();
    drop(shown);
    assert_eq!(textures.len(), 1);
    drop(also_shown);
    assert!(textures.is_empty());
}
