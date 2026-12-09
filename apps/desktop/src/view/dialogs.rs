use std::sync::Arc;

use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    EntityRef, IntoView, Store, StorePath, button, callout, dynamic, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Checkbox, Dialog, DialogToggled, DiffHunk, DiffLayout, DiffReviewActions,
    DiffView, IconButton, JustifySpec, LengthSpec, MarkdownBlock, NativeMarkdown, NodeStyle,
    ScrollAxes, ScrollView, SemanticColorRole, Spinner, Stack, StatusTone, Text, ToggleChanged,
    WhiteSpaceSpec,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, SpacingRole, SpacingStep, TypeRole, type_scale};
use nana_ui::{ButtonKind, DialogSize};

use crate::messages::{CodingMsg, ConversationMsg, DesktopMessage};
use crate::store::{
    ConversationOverlaysStoreStoreFields, ConversationStoreStoreFields, SubagentsStoreStoreFields,
    ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
};
use crate::target_ids;

const CHECKPOINT_SUMMARY_MIN_HEIGHT_PX: f32 = 120.0;
const CHECKPOINT_SUMMARY_MAX_HEIGHT_PX: f32 = 360.0;
const DIAGRAM_DIALOG_MAX_HEIGHT_PX: f32 = 560.0;
const DIAGRAM_DIALOG_MIN_HEIGHT_PX: f32 = 160.0;

pub(super) fn build_markdown_diagram_dialog(
    store: Store<WorkbenchStore>,
    dialog_ref: EntityRef<Dialog>,
) -> impl IntoView {
    let conv_store = store.conversation();
    let markdown_diagram_body = {
        let mut md_style = NodeStyle::default();
        {
            let layout = md_style.layout_mut();
            layout.width = Some(LengthSpec::Fill);
            layout.min_width = Some(LengthSpec::Px(0.0));
        }
        let mut last_mermaid = String::new();
        widget(
            ScrollView::new(ScrollAxes::Both)
                .label("图表预览")
                .with_layout(|layout| {
                    layout.width = Some(LengthSpec::Fill);
                    layout.max_height = Some(LengthSpec::Px(DIAGRAM_DIALOG_MAX_HEIGHT_PX));
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.min_height = Some(LengthSpec::Px(DIAGRAM_DIALOG_MIN_HEIGHT_PX));
                }),
        )
        .children(
            widget(NativeMarkdown::new().style(md_style)).bind(move |md| {
                let next = conv_store.overlays().markdown_lightbox_mermaid().get();
                if next != last_mermaid {
                    *md = if next.trim().is_empty() {
                        NativeMarkdown::new().style(md.style.clone())
                    } else {
                        NativeMarkdown::from_blocks([MarkdownBlock::Mermaid(next.clone())])
                            .style(md.style.clone())
                    };
                    last_mermaid = next;
                }
            }),
        )
    };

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
                    if files.is_empty() {
                        String::from("将还原选定轮次及之后的工作区变更")
                    } else {
                        format!(
                            "将回退 {} 个轮次，共影响 {} 个文件：\n{}",
                            turns.len().max(1),
                            files.len(),
                            files.join("\n")
                        )
                    }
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
                let mut md_style = NodeStyle::default();
                md_style.layout_mut().width = Some(LengthSpec::Fill);
                widget(
                    NativeMarkdown::from_blocks([MarkdownBlock::Mermaid(source.clone())])
                        .style(md_style),
                )
                .into_any()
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
