use std::sync::Arc;

use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, EntityRef, IntoView, Store, StorePath, button, callout, dynamic, segmented_option,
    when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, Checkbox, ControlSize, DiagramView, Dialog, DialogToggled,
    DiffHunk, DiffLayout, DiffReviewActions, DiffView, IconButton, JustifySpec, LengthSpec,
    NodeStyle, ScrollAxes, ScrollView, SegmentedOptionChosen, SemanticColorRole, Spinner, Stack,
    StatusTone, Text, TextChanged, TextInput, ToggleChanged, WhiteSpaceSpec,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, SpacingRole, SpacingStep, TypeRole, type_scale};
use nana_ui::{ButtonKind, DialogSize};

use crate::messages::{CodingMsg, ConversationMsg, DesktopMessage, ShellMsg};
use crate::panels::{horizontal_scroll_strip, single_line_segmented, truncating_text};
use crate::store::{
    ConversationOverlaysStoreStoreFields, ConversationStoreStoreFields, ShellStoreStoreFields,
    SubagentsStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
};
use crate::target_ids;

const CHECKPOINT_SUMMARY_MIN_HEIGHT_PX: f32 = 120.0;
const CHECKPOINT_SUMMARY_MAX_HEIGHT_PX: f32 = 360.0;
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

pub(super) fn build_checkpoint_restore_dialog(
    store: Store<WorkbenchStore>,
    dialog_ref: EntityRef<Dialog>,
) -> impl IntoView {
    let conv_store = store.conversation();
    let checkpoint_restore_body = {
        let loading_view = when(
            move || conv_store.overlays().checkpoint_restore_loading().get(),
            move || {
                widget(
                    Stack::row(0.0)
                        .gap_step(SpacingStep::Xs)
                        .align(AlignSpec::Center),
                )
                .children((
                    widget(
                        Spinner::new("加载检查点预览")
                            .label_visible(false)
                            .size(type_scale::HINT),
                    ),
                    widget(
                        Text::new("正在计算受影响文件与变更预览...")
                            .role(TypeRole::Hint)
                            .color(SemanticColorRole::Muted),
                    ),
                ))
            },
        );

        let error_view = when(
            move || {
                !conv_store
                    .overlays()
                    .checkpoint_restore_error()
                    .get()
                    .trim()
                    .is_empty()
            },
            move || {
                callout(tabler::ALERT_TRIANGLE, StatusTone::Danger, move || {
                    conv_store.overlays().checkpoint_restore_error().get()
                })
            },
        );

        let summary_scroll = widget(
            ScrollView::new(ScrollAxes::Vertical)
                .label("检查点变更预览")
                .with_layout(|layout| {
                    layout.width = Some(LengthSpec::Fill);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.min_height = Some(LengthSpec::Px(CHECKPOINT_SUMMARY_MIN_HEIGHT_PX));
                    layout.max_height = Some(LengthSpec::Px(CHECKPOINT_SUMMARY_MAX_HEIGHT_PX));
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
                widget({
                    let mut t = Text::new("")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Muted);
                    t.style.layout_mut().width = Some(LengthSpec::Fill);
                    t.style.layout_mut().white_space = WhiteSpaceSpec::Normal;
                    t
                })
                .value(move || {
                    let turns = conv_store
                        .overlays()
                        .checkpoint_restore_reverted_turns()
                        .get();
                    let files = conv_store.overlays().checkpoint_restore_files().get();
                    let mut text = if files.is_empty() {
                        String::from("将还原选定轮次及之后的工作区变更")
                    } else {
                        format!(
                            "将回退 {} 个轮次，共影响 {} 个文件：\n{}",
                            turns.len().max(1),
                            files.len(),
                            files.join("\n")
                        )
                    };
                    let kept = conv_store.overlays().checkpoint_restore_kept().get();
                    if !kept.is_empty() {
                        text.push_str("\n\n以下内容无法还原，因此对话记录也不能一起回退：\n");
                        text.push_str(&kept.join("\n"));
                    }
                    text
                }),
                when(
                    move || {
                        !conv_store
                            .overlays()
                            .checkpoint_restore_diff_summary()
                            .get()
                            .trim()
                            .is_empty()
                    },
                    move || {
                        dynamic(
                            move || {
                                conv_store
                                    .overlays()
                                    .checkpoint_restore_diff_summary()
                                    .get()
                            },
                            move |diff_raw| {
                                let hunks = crate::app::turn::parse_unified_diff_to_hunks(diff_raw);
                                if hunks.is_empty() {
                                    widget({
                                        let mut t = Text::new(diff_raw.clone())
                                            .role(TypeRole::Meta)
                                            .color(SemanticColorRole::Text);
                                        t.style.layout_mut().width = Some(LengthSpec::Fill);
                                        t.style.layout_mut().white_space = WhiteSpaceSpec::PreWrap;
                                        t
                                    })
                                    .into_any()
                                } else {
                                    widget(
                                        DiffView::new(hunks)
                                            .review_actions(DiffReviewActions::None)
                                            .layout(DiffLayout::Unified),
                                    )
                                    .into_any()
                                }
                            },
                        )
                    },
                ),
            )),
        );

        let rewind_checkbox = target_ids::bind_target(
            widget(Checkbox::new("同时回退该轮次之后的对话记录", false))
                .checked(move || {
                    conv_store
                        .overlays()
                        .checkpoint_restore_rewind_conversation()
                        .get()
                })
                .on_cx(|_, ev: &ToggleChanged, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        ConversationMsg::SetCheckpointRewindConversation(ev.checked),
                    ));
                }),
            target_ids::CHECKPOINT_RESTORE_REWIND_CHECK,
        );

        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Md)
                .width(LengthSpec::Fill)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            widget(
                Text::new(
                    "确认将工作区恢复到该轮次执行前的状态？当前未提交的对应修改将被覆盖或移除。",
                )
                .role(TypeRole::Body)
                .color(SemanticColorRole::Text),
            ),
            loading_view,
            error_view,
            summary_scroll,
            rewind_checkbox,
        ))
    };

    target_ids::bind_target(
        widget(
            Dialog::new("恢复代码检查点")
                .size(DialogSize::Wide)
                .danger(true),
        )
        .entity_ref(dialog_ref)
        .open(move || conv_store.overlays().checkpoint_restore_open().get())
        .body(checkpoint_restore_body)
        .close_action(
            widget(IconButton::tool(tabler::X, "取消")).on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(
                    ConversationMsg::CloseCheckpointRestoreDialog,
                ));
            }),
        )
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
                                ConversationMsg::CloseCheckpointRestoreDialog,
                            ));
                        }),
                    target_ids::CHECKPOINT_RESTORE_CANCEL,
                ),
                target_ids::bind_target(
                    button("确认恢复")
                        .kind(ButtonKind::Danger)
                        .disabled(move || conv_store.overlays().checkpoint_restore_loading().get())
                        .on_cx(move |_, _: &Activate, cx| {
                            let turn_id = conv_store
                                .overlays()
                                .checkpoint_restore_turn_id()
                                .get_untracked();
                            let rewind = conv_store
                                .overlays()
                                .checkpoint_restore_rewind_conversation()
                                .get_untracked();
                            if !turn_id.is_empty() {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    ConversationMsg::ConfirmRestoreCodeCheckpoint {
                                        turn_id,
                                        rewind_conversation: rewind,
                                    },
                                ));
                            }
                        }),
                    target_ids::CHECKPOINT_RESTORE_CONFIRM,
                ),
            )),
        )
        .on_cx(move |_, toggled: &DialogToggled, cx| {
            if !toggled.open
                && conv_store
                    .overlays()
                    .checkpoint_restore_open()
                    .get_untracked()
            {
                cx.dispatch_program_all(DesktopMessage::from(
                    ConversationMsg::MarkCheckpointRestoreDialogClosed,
                ));
            }
        }),
        target_ids::CHECKPOINT_RESTORE_DIALOG,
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
        ("ask", "默认询问"),
        ("full", "自动编辑"),
        ("read_only", "只读"),
        ("bypass", "跳过确认"),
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
