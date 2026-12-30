use std::sync::Arc;

use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, EntityRef, IntoView, Store, StorePath, button, callout, dynamic, segmented_option,
    when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, Checkbox, ControlSize, DiagramView, Dialog, DialogToggled,
    DiffHunk, DiffLayout, DiffView, IconButton, JustifySpec, LengthSpec, NodeStyle, ScrollAxes,
    ScrollView, SegmentedOptionChosen, SemanticColorRole, Stack, StatusTone, Text, TextChanged,
    TextInput, ToggleChanged, WhiteSpaceSpec,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, SpacingRole, SpacingStep, TypeRole};
use nana_ui::{ButtonKind, DialogSize};

use crate::messages::{CodingMsg, ConversationMsg, DesktopMessage, ShellMsg};
use crate::panels::{horizontal_scroll_strip, single_line_segmented, truncating_text};
use crate::store::{
    ConversationOverlaysStoreStoreFields, ConversationStoreStoreFields, ShellStoreStoreFields,
    SubagentsStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    permission_mode_label_zh,
};
use crate::target_ids;

const DIAGRAM_DIALOG_MAX_HEIGHT_PX: f32 = 560.0;
const DIAGRAM_DIALOG_MIN_HEIGHT_PX: f32 = 160.0;

fn build_mermaid_diagram_content(source: &str, label: &'static str) -> AnyView {
    if source.trim().is_empty() {
        return ().into_any();
    }
    let mut diagram_style = NodeStyle::default();
    {
        let layout = diagram_style.layout_mut();
        layout.width = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
    }
    match DiagramView::mermaid(source) {
        Ok(diagram) => widget(diagram.label(label).style(diagram_style)).into_any(),
        Err(err) => {
            let mut raw_text = Text::new(source.to_owned())
                .role(TypeRole::Meta)
                .color(SemanticColorRole::Muted);
            {
                let layout = raw_text.style.layout_mut();
                layout.width = Some(LengthSpec::Fill);
                layout.white_space = WhiteSpaceSpec::PreWrap;
            }
            widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Sm)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                callout(
                    tabler::ALERT_TRIANGLE,
                    StatusTone::Warning,
                    format!("无法解析 Mermaid 图表：{err}"),
                ),
                widget(raw_text),
            ))
            .into_any()
        }
    }
}

pub(super) fn build_markdown_diagram_dialog(
    store: Store<WorkbenchStore>,
    dialog_ref: EntityRef<Dialog>,
) -> impl IntoView {
    let conv_store = store.conversation();
    let markdown_diagram_body = widget(
        ScrollView::new(ScrollAxes::Both)
            .label("图表预览")
            .with_layout(|layout| {
                layout.width = Some(LengthSpec::Fill);
                layout.max_height = Some(LengthSpec::Px(DIAGRAM_DIALOG_MAX_HEIGHT_PX));
                layout.min_width = Some(LengthSpec::Px(0.0));
                layout.min_height = Some(LengthSpec::Px(DIAGRAM_DIALOG_MIN_HEIGHT_PX));
            }),
    )
    .children(dynamic(
        move || conv_store.overlays().markdown_lightbox_mermaid().get(),
        |source| build_mermaid_diagram_content(source, "图表预览"),
    ));

    target_ids::bind_target(
        widget(Dialog::new("图表预览").size(DialogSize::Wide))
            .entity_ref(dialog_ref)
            .open(move || {
                conv_store.overlays().markdown_lightbox_open().get()
                    && !conv_store
                        .overlays()
                        .markdown_lightbox_mermaid()
                        .get()
                        .is_empty()
            })
            .body(markdown_diagram_body)
            .close_action(widget(IconButton::tool(tabler::X, "关闭")).on_cx(
                |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        ConversationMsg::CloseMarkdownLightbox,
                    ));
                },
            ))
            .footer(
                widget(
                    Stack::row(0.0)
                        .gap_step(SpacingRole::Buttons)
                        .justify(JustifySpec::End)
                        .align(AlignSpec::Center)
                        .width(LengthSpec::Fill),
                )
                .children(button("关闭").kind(ButtonKind::Primary).on_cx(
                    |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            ConversationMsg::CloseMarkdownLightbox,
                        ));
                    },
                )),
            )
            .on_cx(move |_, toggled: &DialogToggled, cx| {
                if !toggled.open
                    && conv_store
                        .overlays()
                        .markdown_lightbox_open()
                        .get_untracked()
                {
                    cx.dispatch_program_all(DesktopMessage::from(
                        ConversationMsg::MarkMarkdownLightboxClosed,
                    ));
                }
            }),
        target_ids::MARKDOWN_DIAGRAM_DIALOG,
    )
}

pub(super) fn build_subagent_worktree_diff_dialog(
    store: Store<WorkbenchStore>,
    dialog_ref: EntityRef<Dialog>,
) -> impl IntoView {
    let tools_store = store.tools();
    let subagent_worktree_diff_body = widget(
        ScrollView::new(ScrollAxes::Both)
            .label("子代理工作区变更")
            .with_layout(|layout| {
                layout.width = Some(LengthSpec::Fill);
                layout.max_height = Some(LengthSpec::Px(DIAGRAM_DIALOG_MAX_HEIGHT_PX));
                layout.min_width = Some(LengthSpec::Px(0.0));
                layout.min_height = Some(LengthSpec::Px(DIAGRAM_DIALOG_MIN_HEIGHT_PX));
                layout.allow_shrink = true;
            }),
    )
    .children(
        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Sm)
                .padding_step(SpacingStep::Md, SpacingStep::Sm)
                .surface(SemanticColorRole::Subtle)
                .border(SemanticColorRole::BorderSoft, HAIRLINE)
                .radius(RadiusTier::Sm)
                .width(LengthSpec::Fill)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            when(
                move || {
                    tools_store
                        .subagents()
                        .subagent_worktree_diff_truncated()
                        .get()
                },
                move || {
                    widget(
                        Text::new("变更内容较长，仅展示部分差异预览")
                            .role(TypeRole::Hint)
                            .color(SemanticColorRole::Warning),
                    )
                },
            ),
            dynamic(
                move || tools_store.subagents().subagent_worktree_diff_text().get(),
                move |text| {
                    let hunks = DiffHunk::parse_unified(text);
                    if hunks.is_empty() {
                        let label = if text.trim().is_empty() {
                            "工作区暂无文件差异"
                        } else {
                            text.as_str()
                        };
                        widget(
                            Text::new(label)
                                .role(TypeRole::Meta)
                                .color(SemanticColorRole::Muted),
                        )
                        .into_any()
                    } else {
                        widget(DiffView::new(hunks).layout(DiffLayout::Unified)).into_any()
                    }
                },
            ),
        )),
    );

    target_ids::bind_target(
        widget(Dialog::new("子代理工作区变更").size(DialogSize::Wide))
            .entity_ref(dialog_ref)
            .open(move || tools_store.subagents().subagent_worktree_diff_open().get())
            .bind(move |dialog| {
                let next_title = tools_store.subagents().subagent_worktree_diff_title().get();
                let resolved = if next_title.trim().is_empty() {
                    "子代理工作区变更"
                } else {
                    next_title.as_str()
                };
                if dialog.title.as_ref() != resolved {
                    dialog.title = Arc::from(resolved);
                }
            })
            .body(subagent_worktree_diff_body)
            .close_action(widget(IconButton::tool(tabler::X, "关闭")).on_cx(
                |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        CodingMsg::CloseSubagentWorktreeDiff,
                    ));
                },
            ))
            .footer(
                widget(
                    Stack::row(0.0)
                        .gap_step(SpacingRole::Buttons)
                        .justify(JustifySpec::End)
                        .align(AlignSpec::Center)
                        .width(LengthSpec::Fill),
                )
                .children(button("关闭").kind(ButtonKind::Primary).on_cx(
                    |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::CloseSubagentWorktreeDiff,
                        ));
                    },
                )),
            )
            .on_cx(move |_, toggled: &DialogToggled, cx| {
                if !toggled.open
                    && tools_store
                        .subagents()
                        .subagent_worktree_diff_open()
                        .get_untracked()
                {
                    cx.dispatch_program_all(DesktopMessage::from(
                        CodingMsg::CloseSubagentWorktreeDiff,
                    ));
                }
            }),
        target_ids::SUBAGENT_WORKTREE_DIFF_DIALOG,
    )
}

pub(super) fn build_artifact_preview_dialog(
    store: Store<WorkbenchStore>,
    dialog_ref: EntityRef<Dialog>,
) -> impl IntoView {
    let conv_store = store.conversation();
    let artifact_preview_body = widget(
        ScrollView::new(ScrollAxes::Both)
            .label("产物预览内容")
            .with_layout(|layout| {
                layout.width = Some(LengthSpec::Fill);
                layout.max_height = Some(LengthSpec::Px(DIAGRAM_DIALOG_MAX_HEIGHT_PX));
                layout.min_width = Some(LengthSpec::Px(0.0));
                layout.min_height = Some(LengthSpec::Px(DIAGRAM_DIALOG_MIN_HEIGHT_PX));
                layout.allow_shrink = true;
            }),
    )
    .children(dynamic(
        move || {
            (
                conv_store.overlays().artifact_preview_kind().get(),
                conv_store.overlays().artifact_preview_source().get(),
            )
        },
        move |(kind, source)| {
            if kind == "mermaid" {
                build_mermaid_diagram_content(source, "产物预览内容")
            } else {
                ().into_any()
            }
        },
    ));

    target_ids::bind_target(
        widget(Dialog::new("产物预览").size(DialogSize::Wide))
            .entity_ref(dialog_ref)
            .open(move || conv_store.overlays().artifact_preview_open().get())
            .bind(move |dialog| {
                let next_title = conv_store.overlays().artifact_preview_title().get();
                let resolved = if next_title.trim().is_empty() {
                    "产物预览"
                } else {
                    next_title.as_str()
                };
                if dialog.title.as_ref() != resolved {
                    dialog.title = Arc::from(resolved);
                }
            })
            .body(artifact_preview_body)
            .close_action(widget(IconButton::tool(tabler::X, "关闭")).on_cx(
                |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        ConversationMsg::CloseArtifactPreview,
                    ));
                },
            ))
            .footer(
                widget(
                    Stack::row(0.0)
                        .gap_step(SpacingRole::Buttons)
                        .justify(JustifySpec::End)
                        .align(AlignSpec::Center)
                        .width(LengthSpec::Fill),
                )
                .children((
                    button("复制源码").kind(ButtonKind::Subtle).on_cx(
                        move |_, _: &Activate, cx| {
                            let source = conv_store
                                .overlays()
                                .artifact_preview_source()
                                .get_untracked();
                            cx.dispatch_program_all(DesktopMessage::from(
                                ConversationMsg::CopyMarkdownCode(source),
                            ));
                        },
                    ),
                    button("关闭")
                        .kind(ButtonKind::Primary)
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                ConversationMsg::CloseArtifactPreview,
                            ));
                        }),
                )),
            )
            .on_cx(move |_, toggled: &DialogToggled, cx| {
                if !toggled.open
                    && conv_store
                        .overlays()
                        .artifact_preview_open()
                        .get_untracked()
                {
                    cx.dispatch_program_all(DesktopMessage::from(
                        ConversationMsg::MarkArtifactPreviewClosed,
                    ));
                }
            }),
        target_ids::ARTIFACT_PREVIEW_DIALOG,
    )
}

pub(super) fn build_workspace_settings_dialog(
    store: Store<WorkbenchStore>,
    dialog_ref: EntityRef<Dialog>,
) -> impl IntoView {
    let shell = store.shell();

    let field_label = |label: &'static str| {
        widget(
            Text::new(label)
                .role(TypeRole::Meta)
                .color(SemanticColorRole::Muted),
        )
    };

    let name_input = target_ids::bind_target(
        widget(TextInput::new("").placeholder("输入工作区显示名称"))
            .value(move || shell.workspace_settings_name().get())
            .on_cx(|_, ev: &TextChanged, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::SetWorkspaceSettingsName(
                    ev.value.to_string(),
                )));
            }),
        target_ids::WORKSPACE_SETTINGS_NAME_INPUT,
    );

    let path_row = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Sm)
            .padding_step(SpacingStep::Md, SpacingStep::Xs)
            .align(AlignSpec::Center)
            .surface(SemanticColorRole::Subtle)
            .border(SemanticColorRole::BorderSoft, HAIRLINE)
            .radius(RadiusTier::Sm)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Stack::row(0.0)
                .grow(1.0)
                .shrink(1.0)
                .width(LengthSpec::Px(0.0))
                .min_width(LengthSpec::Px(0.0)),
        )
        .children(truncating_text(move || {
            let path = shell.workspace_settings_path().get();
            if path.trim().is_empty() {
                String::from("未绑定本地目录")
            } else {
                path
            }
        })),
        target_ids::bind_target(
            widget(
                Button::new("打开目录")
                    .kind(ButtonKind::Subtle)
                    .size(ControlSize::Small),
            )
            .on_cx(move |_, _: &Activate, cx| {
                let pid = shell.workspace_settings_project_id().get_untracked();
                if !pid.is_empty() {
                    cx.dispatch_program_all(DesktopMessage::from(ShellMsg::OpenProjectDirectory(
                        pid,
                    )));
                }
            }),
            target_ids::WORKSPACE_SETTINGS_OPEN_DIR,
        ),
        target_ids::bind_target(
            widget(
                Button::new("复制路径")
                    .kind(ButtonKind::Subtle)
                    .size(ControlSize::Small),
            )
            .on_cx(move |_, _: &Activate, cx| {
                let pid = shell.workspace_settings_project_id().get_untracked();
                if !pid.is_empty() {
                    cx.dispatch_program_all(DesktopMessage::from(ShellMsg::CopyProjectPath(pid)));
                }
            }),
            target_ids::WORKSPACE_SETTINGS_COPY_PATH,
        ),
    ));

    let permission_modes: &[(&str, &str)] = &[
        ("", "跟随默认"),
        ("ask", permission_mode_label_zh("ask")),
        ("full", permission_mode_label_zh("full")),
        ("read_only", permission_mode_label_zh("read_only")),
        ("bypass", permission_mode_label_zh("bypass")),
    ];
    let permission_segmented = widget(horizontal_scroll_strip("新对话默认权限模式")).children(
        single_line_segmented("新对话默认权限模式").with(move |seg| {
            for &(mode_key, label) in permission_modes {
                let key_sel = mode_key.to_owned();
                let key_act = mode_key.to_owned();
                seg.add(target_ids::bind_target(
                    segmented_option(label)
                        .selected(move || {
                            shell.workspace_settings_permission_mode().get() == key_sel
                        })
                        .on_cx(move |_, _: &SegmentedOptionChosen, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                ShellMsg::SetWorkspaceSettingsPermissionMode(key_act.clone()),
                            ));
                        }),
                    target_ids::workspace_settings_permission_target_id(mode_key),
                ));
            }
        }),
    );

    let reasoning_efforts: &[(&str, &str)] = &[
        ("", "跟随默认"),
        ("auto", "自动"),
        ("low", "低"),
        ("medium", "中"),
        ("high", "高"),
    ];
    let reasoning_segmented = widget(horizontal_scroll_strip("新对话默认推理强度")).children(
        single_line_segmented("新对话默认推理强度").with(move |seg| {
            for &(effort_key, label) in reasoning_efforts {
                let key_sel = effort_key.to_owned();
                let key_act = effort_key.to_owned();
                seg.add(target_ids::bind_target(
                    segmented_option(label)
                        .selected(move || {
                            shell.workspace_settings_reasoning_effort().get() == key_sel
                        })
                        .on_cx(move |_, _: &SegmentedOptionChosen, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                ShellMsg::SetWorkspaceSettingsReasoningEffort(key_act.clone()),
                            ));
                        }),
                    target_ids::workspace_settings_reasoning_target_id(effort_key),
                ));
            }
        }),
    );

    let plan_mode_check = target_ids::bind_target(
        widget(Checkbox::new("新对话默认开启计划模式", false))
            .checked(move || shell.workspace_settings_plan_mode().get())
            .on_cx(|_, ev: &ToggleChanged, cx| {
                cx.dispatch_program_all(DesktopMessage::from(
                    ShellMsg::SetWorkspaceSettingsPlanMode(ev.checked),
                ));
            }),
        target_ids::WORKSPACE_SETTINGS_PLAN_MODE,
    );

    let body = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Md)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Xs)
                .width(LengthSpec::Fill)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((field_label("工作区名称"), name_input)),
        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Xs)
                .width(LengthSpec::Fill)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((field_label("工作区目录"), path_row)),
        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Xs)
                .width(LengthSpec::Fill)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((field_label("新对话默认权限模式"), permission_segmented)),
        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Xs)
                .width(LengthSpec::Fill)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((field_label("新对话默认推理强度"), reasoning_segmented)),
        plan_mode_check,
    ));

    target_ids::bind_target(
        widget(Dialog::new("工作区设置").size(DialogSize::Medium))
            .entity_ref(dialog_ref)
            .open(move || shell.workspace_settings_open().get())
            .body(body)
            .close_action(widget(IconButton::tool(tabler::X, "关闭")).on_cx(
                |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(ShellMsg::CloseWorkspaceSettings));
                },
            ))
            .footer(
                widget(
                    Stack::row(0.0)
                        .gap_step(SpacingRole::Buttons)
                        .justify(JustifySpec::End)
                        .align(AlignSpec::Center)
                        .width(LengthSpec::Fill),
                )
                .children((
                    target_ids::bind_target(
                        button("取消")
                            .kind(ButtonKind::Ghost)
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    ShellMsg::CloseWorkspaceSettings,
                                ));
                            }),
                        target_ids::WORKSPACE_SETTINGS_CANCEL,
                    ),
                    target_ids::bind_target(
                        button("保存")
                            .kind(ButtonKind::Primary)
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    ShellMsg::SaveWorkspaceSettings,
                                ));
                            }),
                        target_ids::WORKSPACE_SETTINGS_SAVE,
                    ),
                )),
            )
            .on_cx(move |_, toggled: &DialogToggled, cx| {
                if !toggled.open && shell.workspace_settings_open().get_untracked() {
                    cx.dispatch_program_all(DesktopMessage::from(ShellMsg::CloseWorkspaceSettings));
                }
            }),
        target_ids::WORKSPACE_SETTINGS_DIALOG,
    )
}
