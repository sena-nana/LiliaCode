use std::sync::{Arc, Mutex};

use nana_ui::runtime::view::{
    IntoView, Store, StorePath, group_row_on_line, node_ref, on_cleanup, on_mount, segmented,
    segmented_option, settings_group, settings_row, switch, tag, use_context, widget,
};
use nana_ui::runtime::{
    AppearanceSection, Entity, SegmentedOptionChosen, StableNodeId, ToggleChanged,
};
use nana_ui::settings::{AppearanceEvent, hosted_window_material_modes};
use nana_ui::theme::{ThemeAppearance, ThemeChoice, ThemeId};

use crate::messages::ShellMsg;
use crate::store::{
    ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
};
use crate::target_ids::{self, TargetRegistry, bind_target};

use super::settings_section_column;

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

pub(super) fn build_appearance_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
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
                    if let Some(id) = asm.theme_control {
                        items.push((target_ids::SETTINGS_APPEARANCE_THEME, id));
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
            .available_materials(hosted_window_material_modes()),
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
        AppearanceEvent::Theme(id) => {
            let pref = match id.as_str() {
                "lilia.system" => "system",
                "nana.light" => "light",
                _ => "dark",
            };
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                ShellMsg::SetThemePreference(String::from(pref)),
            ));
        }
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
                settings_row("右侧工作台面板")
                    .hint("控制右侧代码变更、文件与终端等工作台面板的默认显示")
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
                    .hint("设置右侧“代码变更”面板的默认对比布局")
                    .control(bind_target(
                        segmented().label("代码差异视图").children((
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

    const SHORTCUT_ITEMS: &[(&str, &str)] = &[
        ("打开命令 / 文件快速跳转面板", "Ctrl+K / Ctrl+P / Ctrl+Shift+P"),
        ("切换执行模式（询问 / 自动编辑 / 计划）", "Shift+Tab"),
        ("切换工作台面板（Diff / 文件 / 终端 / 子代理 / 浏览器）", "Ctrl+1 ~ Ctrl+5"),
        ("新建会话", "Ctrl+N"),
        ("打开本地项目", "Ctrl+O"),
        ("在对话中搜索", "Ctrl+F"),
        ("切换左侧会话栏", "Ctrl+B"),
        ("切换右侧工作台面板", "Ctrl+\\"),
        ("切换终端面板", "Ctrl+J"),
        ("打开设置", "Ctrl+,"),
        ("保存当前编辑的文件", "Ctrl+S"),
        ("终端复制 / 粘贴", "Ctrl+Shift+C / Ctrl+Shift+V"),
        ("粘贴剪贴板图片附件", "Ctrl+V"),
        ("发送消息 / 换行", "Enter / Shift+Enter"),
        ("批准待确认审批或提交交互", "Ctrl+Enter"),
        ("关闭浮层 / 退出设置 / 拒绝待确认 / 停止生成", "Escape"),
    ];
    let shortcuts_card = settings_group(
        Some(String::from("快捷键一览")),
        SHORTCUT_ITEMS
            .iter()
            .map(|&(action, keys)| group_row_on_line(settings_row(action).control(tag(keys))))
            .collect(),
    );

    widget(settings_section_column()).children((appearance_section, layout_card, shortcuts_card))
}
