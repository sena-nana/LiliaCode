use std::sync::{Arc, Mutex};

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::path::display_path;
use nana_ui::runtime::view::{
    IntoView, SettingsRowElExt, Store, StorePath, chord, group_row_on_line, node_ref, on_cleanup,
    on_mount, segmented_option, settings_group, settings_row, status_badge, switch, use_context,
    when, widget,
};
use nana_ui::runtime::{
    AboutMetadata, AboutSection, Activate, AlignSpec, AppearanceSection, Button, ControlSize,
    Entity, LengthSpec, NodeStyle, PathText, SegmentedOptionChosen, SemanticColorRole, SettingsRow,
    StableNodeId, Stack, StatusTone, Text, ToggleChanged,
};
use nana_ui::settings::{AppearanceEvent, hosted_window_material_modes};
use nana_ui::theme::{
    HAIRLINE, RadiusTier, SpacingRole, SpacingStep, ThemeAppearance, ThemeChoice, ThemeId,
    ThemeToken, TypeRole,
};

use crate::actions::shortcut_reference;
use crate::messages::{DesktopMessage, SettingsMsg, ShellMsg};
use crate::panels::conversation::message_markdown;
use crate::panels::single_line_segmented;
use crate::store::{
    MessageTextSize, SettingsStoreStoreFields, ShellStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields,
};
use crate::target_ids::{self, TargetRegistry, bind_target};

use super::{primary_small_button, settings_section_column, subtle_small_button};

fn shortcut_keycaps(keys: &str) -> impl IntoView {
    let parts: Vec<&str> = keys.split(" / ").collect();
    widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center),
    )
    .with(move |row| {
        for (idx, part) in parts.iter().enumerate() {
            if idx > 0 {
                row.add(
                    widget(
                        Text::new("/")
                            .role(TypeRole::Hint)
                            .color(SemanticColorRole::Muted)
                            .nowrap(true),
                    )
                    .flex_shrink(0.0),
                );
            }
            row.add(chord(part));
        }
    })
}

fn theme_choices() -> Vec<ThemeChoice> {
    vec![
        ThemeChoice {
            id: ThemeId::new("nana.light"),
            label: Arc::from("浅色"),
            appearance: ThemeAppearance::Light,
        },
        ThemeChoice {
            id: ThemeId::new("nana.dark"),
            label: Arc::from("深色"),
            appearance: ThemeAppearance::Dark,
        },
        ThemeChoice {
            id: ThemeId::new("lilia.system"),
            label: Arc::from("跟随系统"),
            appearance: ThemeAppearance::Dark,
        },
    ]
}

fn build_theme_and_text_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let themes =
        [("light", "浅色"), ("dark", "深色"), ("system", "跟随系统")].map(|(id, label)| {
            segmented_option(label)
                .selected(move || shell.theme_preference().get() == id)
                .on_cx(move |_, _: &SegmentedOptionChosen, cx| {
                    if shell.theme_preference().get_untracked() != id {
                        cx.dispatch_program_all(DesktopMessage::from(
                            ShellMsg::SetThemePreference(String::from(id)),
                        ));
                    }
                })
        });
    let size = shell.message_text_size();
    let sizes = MessageTextSize::ALL.map(|offered| {
        segmented_option(offered.label_zh())
            .selected(move || size.get() == offered)
            .on_cx(move |_, _: &SegmentedOptionChosen, cx| {
                if size.get_untracked() != offered {
                    cx.dispatch_program_all(DesktopMessage::from(ShellMsg::SetMessageTextSize(
                        offered,
                    )));
                }
            })
    });
    let example = move |size: MessageTextSize| {
        let mut style = NodeStyle::default();
        let layout = style.layout_mut();
        layout.width = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
        message_markdown(
            "全部测试通过，共 84 项。需要再看一次时，运行 `cargo test`。",
            size,
            style,
        )
    };
    let preview = widget(
        Stack::column(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .padding_step(SpacingStep::Lg, SpacingStep::Lg)
            .surface(SemanticColorRole::Background)
            .border(SemanticColorRole::BorderSoft, HAIRLINE)
            .radius(RadiusTier::Md),
    )
    .children(
        widget(example(size.get_untracked())).bind(move |shown| *shown = example(size.get())),
    );
    settings_group(
        None,
        vec![
            group_row_on_line(settings_row("主题").hint("选择应用配色，立即生效").control(
                bind_target(
                    single_line_segmented("主题").children(Vec::from(themes)),
                    target_ids::SETTINGS_APPEARANCE_THEME,
                ),
            )),
            group_row_on_line(
                widget(
                    Stack::column(0.0)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0))
                        .with_layout(|layout| {
                            layout.theme.padding_bottom =
                                Some(ThemeToken::Space(SpacingStep::Md).into());
                        }),
                )
                .children((
                    settings_row("会话文字大小")
                        .hint("只影响会话中的消息")
                        .control(bind_target(
                            single_line_segmented("会话文字大小").children(Vec::from(sizes)),
                            target_ids::SETTINGS_APPEARANCE_TEXT_SIZE,
                        )),
                    preview,
                )),
            ),
        ],
    )
}

pub(super) fn build_appearance_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let settings = store.settings();
    let initial_theme_id = match shell.theme_preference().get_untracked().as_str() {
        "system" => ThemeId::new("lilia.system"),
        "light" => ThemeId::new("nana.light"),
        _ => ThemeId::new("nana.dark"),
    };
    let initial_appearance = shell.appearance_settings().get_untracked();
    let section_ref = node_ref();
    let registered: Arc<Mutex<Vec<(&'static str, StableNodeId)>>> =
        Arc::new(Mutex::new(Vec::new()));
    if let Some(registry) = use_context::<TargetRegistry>() {
        let mount_reg = registry.clone();
        let mount_slot = Arc::clone(&registered);
        on_mount(move |cx| {
            if let Some(sec_id) = section_ref.get_untracked() {
                let mut items = vec![(target_ids::SETTINGS_APPEARANCE_SECTION, sec_id)];
                if let Ok(Some(asm)) = cx
                    .read(Entity::<AppearanceSection>::from_stable_id(sec_id), |sec| {
                        sec.assembly.clone()
                    })
                {
                    // The theme is chosen in the card above, together with the text size.
                    let row = |id| Entity::<SettingsRow>::from_stable_id(id);
                    if let Some(id) = asm.theme_row {
                        let _ = cx.update_component(row(id), |row, _| {
                            row.style.layout_mut().hidden = true;
                        });
                    }
                    if let Some(id) = asm.material_row {
                        let _ = cx.update_component(row(id), |row, _| {
                            row.style.layout_mut().theme.padding_top =
                                Some(ThemeToken::Space(SpacingStep::Xs).into());
                        });
                    }
                    if let Some(id) = asm.material_control {
                        items.push((target_ids::SETTINGS_APPEARANCE_MATERIAL, id));
                    }
                    if let Some(id) = asm.target_control {
                        items.push((target_ids::SETTINGS_APPEARANCE_TARGET, id));
                    }
                    if let Some(id) = asm.titlebar_switch {
                        items.push((target_ids::SETTINGS_APPEARANCE_TITLEBAR_FOLLOWS, id));
                    }
                    if let Some(id) = asm.opacity_range {
                        items.push((target_ids::SETTINGS_APPEARANCE_OPACITY, id));
                    }
                    if let Some(id) = asm.workspace_switch {
                        items.push((target_ids::SETTINGS_APPEARANCE_WORKSPACE_CORNERS, id));
                    }
                    if let Some(id) = asm.radius_range {
                        items.push((target_ids::SETTINGS_APPEARANCE_RADIUS, id));
                    }
                    if let Some(id) = asm.reset_button {
                        items.push((target_ids::SETTINGS_APPEARANCE_RESET, id));
                    }
                }
                for &(tid, node) in &items {
                    mount_reg.register(tid, node);
                }
                if let Ok(mut guard) = mount_slot.lock() {
                    *guard = items;
                }
            }
        });
        on_cleanup(move || {
            if let Ok(mut guard) = registered.lock() {
                for (tid, node) in guard.drain(..) {
                    registry.unregister(tid, node);
                }
            }
        });
    }

    let appearance_section = widget(
        AppearanceSection::from_theme_id(initial_theme_id.clone(), initial_appearance)
            .with_theme_options(initial_theme_id, theme_choices())
            .available_materials(hosted_window_material_modes())
            .raised(true),
    )
    .node_ref(section_ref)
    .bind(move |section| {
        section.theme_id = match shell.theme_preference().get().as_str() {
            "system" => ThemeId::new("lilia.system"),
            "light" => ThemeId::new("nana.light"),
            _ => ThemeId::new("nana.dark"),
        };
        section.appearance = shell.appearance_settings().get();
    })
    .on_cx(|_, event: &AppearanceEvent, cx| match event {
        AppearanceEvent::Theme(_) => {}
        _ => {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                ShellMsg::ApplyAppearanceEvent(event.clone()),
            ));
        }
    });

    let layout_card = settings_group(
        Some(String::from("工作区布局")),
        vec![
            group_row_on_line(
                settings_row("左侧会话栏")
                    .hint("控制项目树与历史会话侧边栏的显示")
                    .control(bind_target(
                        switch("")
                            .checked(move || shell.sidebar_visible().get())
                            .on_cx(move |_, event: &ToggleChanged, cx| {
                                if event.checked != shell.sidebar_visible().get_untracked() {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        ShellMsg::ToggleSidebar,
                                    ));
                                }
                            }),
                        target_ids::SETTINGS_LAYOUT_SIDEBAR,
                    )),
            ),
            group_row_on_line(
                settings_row("工作区工具面板")
                    .hint("默认展开右侧悬浮工具面板（代码变更、文件、终端等）")
                    .control(bind_target(
                        switch("")
                            .checked(move || shell.inspector_visible().get())
                            .on_cx(move |_, event: &ToggleChanged, cx| {
                                if event.checked != shell.inspector_visible().get_untracked() {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        ShellMsg::ToggleInspector,
                                    ));
                                }
                            }),
                        target_ids::SETTINGS_LAYOUT_INSPECTOR,
                    )),
            ),
            group_row_on_line(
                settings_row("代码差异视图")
                    .hint("设置“代码变更”面板的默认对比布局")
                    .control(bind_target(
                        single_line_segmented("代码差异视图").children((
                            segmented_option("统一")
                                .selected(move || !shell.diff_split_layout().get())
                                .on_cx(move |_, _: &SegmentedOptionChosen, cx| {
                                    if shell.diff_split_layout().get_untracked() {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                ShellMsg::ToggleDiffLayout,
                                            ),
                                        );
                                    }
                                }),
                            segmented_option("分栏")
                                .selected(move || shell.diff_split_layout().get())
                                .on_cx(move |_, _: &SegmentedOptionChosen, cx| {
                                    if !shell.diff_split_layout().get_untracked() {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                ShellMsg::ToggleDiffLayout,
                                            ),
                                        );
                                    }
                                }),
                        )),
                        target_ids::SETTINGS_LAYOUT_DIFF_SPLIT,
                    )),
            ),
            group_row_on_line(
                settings_row("关闭窗口时最小化到系统托盘")
                    .hint("点击窗口关闭按钮时隐藏到系统托盘，保持后台任务与远程控制在线")
                    .control(bind_target(
                        switch("")
                            .checked(move || shell.close_to_tray().get())
                            .on_cx(move |_, event: &ToggleChanged, cx| {
                                if event.checked != shell.close_to_tray().get_untracked() {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        ShellMsg::SetCloseToTray(event.checked),
                                    ));
                                }
                            }),
                        target_ids::SETTINGS_LAYOUT_CLOSE_TO_TRAY,
                    )),
            ),
        ],
    );

    let shortcuts_card = settings_group(
        Some(String::from("快捷键一览")),
        shortcut_reference()
            .into_iter()
            .map(|(action, keys)| {
                group_row_on_line(settings_row(action).control(shortcut_keycaps(&keys)))
            })
            .collect(),
    );

    let system_and_updates_card = settings_group(
        Some(String::from("系统与更新")),
        vec![
            group_row_on_line(
                settings_row("开机自动启动")
                    .hint("登录系统后自动在后台启动 LiliaCode")
                    .error(move || {
                        let err = settings.autostart_error().get();
                        (!err.trim().is_empty()).then(|| Arc::from(err))
                    })
                    .control(bind_target(
                        switch("")
                            .checked(move || settings.autostart_enabled().get())
                            .bind(move |sw| {
                                sw.invalid = !settings.autostart_error().get().trim().is_empty();
                            })
                            .on_cx(move |_, ev: &ToggleChanged, cx| {
                                if ev.checked != settings.autostart_enabled().get_untracked() {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        SettingsMsg::ToggleAutostart(ev.checked),
                                    ));
                                }
                            }),
                        target_ids::SETTINGS_SYSTEM_AUTOSTART,
                    )),
            ),
            group_row_on_line(
                settings_row("应用更新")
                    .hint(move || {
                        let msg = if settings.update_checking().get() {
                            String::from("正在向 GitHub Releases 查询最新版本...")
                        } else if !settings.update_error().get().trim().is_empty() {
                            format!("更新检查失败：{}", settings.update_error().get())
                        } else if settings.update_checked().get() {
                            if settings.update_available().get() {
                                format!(
                                    "发现新版本 v{}（当前 v{}）",
                                    settings.update_latest_version().get(),
                                    env!("CARGO_PKG_VERSION")
                                )
                            } else {
                                format!("当前已是最新版本 v{}", env!("CARGO_PKG_VERSION"))
                            }
                        } else {
                            format!(
                                "当前版本 v{}，点击检查是否有新版本",
                                env!("CARGO_PKG_VERSION")
                            )
                        };
                        Some(Arc::from(msg))
                    })
                    .stacked(true)
                    .control(
                        widget(
                            Stack::bar(0.0)
                                .gap_step(SpacingRole::Buttons)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            status_badge(move || {
                                if settings.update_checking().get() {
                                    Arc::from("检查中...")
                                } else if !settings.update_error().get().trim().is_empty() {
                                    Arc::from("检查失败")
                                } else if settings.update_checked().get()
                                    && settings.update_available().get()
                                {
                                    Arc::from(format!(
                                        "新版本 v{}",
                                        settings.update_latest_version().get()
                                    ))
                                } else if settings.update_checked().get() {
                                    Arc::from("已是最新")
                                } else {
                                    Arc::from(format!("v{}", env!("CARGO_PKG_VERSION")))
                                }
                            })
                            .tone(move || {
                                if settings.update_checking().get() {
                                    StatusTone::Info
                                } else if !settings.update_error().get().trim().is_empty() {
                                    StatusTone::Warning
                                } else if settings.update_checked().get()
                                    && settings.update_available().get()
                                {
                                    StatusTone::Info
                                } else if settings.update_checked().get() {
                                    StatusTone::Success
                                } else {
                                    StatusTone::Neutral
                                }
                            })
                            .compact(true),
                            widget(Stack::spacer()),
                            bind_target(
                                subtle_small_button("检查更新"),
                                target_ids::SETTINGS_SYSTEM_CHECK_UPDATES,
                            )
                            .disabled(move || settings.update_checking().get())
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::CheckForUpdates,
                                ));
                            }),
                            when(
                                move || {
                                    settings.update_available().get()
                                        && !settings.update_release_url().get().trim().is_empty()
                                },
                                move || {
                                    bind_target(
                                        primary_small_button("前往下载"),
                                        target_ids::SETTINGS_SYSTEM_OPEN_RELEASE,
                                    )
                                    .on_cx(
                                        move |_, _: &Activate, cx| {
                                            let url = settings.update_release_url().get_untracked();
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    SettingsMsg::OpenUpdateReleaseUrl(url),
                                                ),
                                            );
                                        },
                                    )
                                },
                            ),
                        )),
                    ),
            ),
        ],
    );

    let about_section = widget(
        AboutSection::new(
            AboutMetadata::new("LiliaCode", format!("v{}", env!("CARGO_PKG_VERSION")))
                .description("面向工程协作的本地原生智能编程桌面端"),
        )
        .raised(true),
    );

    let data_dir_card = settings_group(
        Some(String::from("数据与诊断目录")),
        vec![group_row_on_line(
            settings_row("本地数据目录")
                .hint("包含本地会话数据、扩展配置与运行日志")
                .stacked(true)
                .control(
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingRole::Buttons)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(PathText::new(""))
                            .value(move || {
                                let raw = settings.lilia_home_path().get();
                                if raw.trim().is_empty() {
                                    Arc::<str>::from("默认数据目录")
                                } else {
                                    Arc::<str>::from(display_path(&raw, false))
                                }
                            })
                            .flex_shrink(1.0)
                            .min_width(LengthSpec::Px(0.0)),
                        widget(Stack::spacer()),
                        bind_target(
                            widget(
                                Button::new("打开数据目录")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small)
                                    .icon(tabler::FOLDER_OPEN),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::OpenLiliaHomeDir,
                                ));
                            }),
                            target_ids::SETTINGS_ABOUT_OPEN_HOME,
                        ),
                    )),
                ),
        )],
    );

    widget(settings_section_column()).children((
        build_theme_and_text_card(store),
        appearance_section,
        layout_card,
        system_and_updates_card,
        shortcuts_card,
        about_section,
        data_dir_card,
    ))
}
