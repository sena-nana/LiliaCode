use super::*;

use crate::panels::attention_mark;
use crate::store::{ConversationAttention, conversation_attention};

pub(super) fn build_conversation_row(
    store: Store<WorkbenchStore>,
    conversation: ConversationRow,
    depth: u16,
) -> impl IntoView {
    let shell = store.shell();
    let conv = store.conversation();
    let conversation_item = shell
        .conversations()
        .keyed(|t| t.id.clone())
        .at(&conversation.id);
    let conversation_id = conversation.id.clone();
    let rename_check_id = conversation.id.clone();
    let active_id = conversation.id.clone();
    let title = conversation.title;
    let outer_indent = (sidebar_row_depth_inset(depth) - space::MD).max(0.0);

    dynamic(
        move || shell.renaming_conversation_id().get() == rename_check_id,
        move |is_renaming| {
            if *is_renaming {
                let fallback_title = title.clone();
                let rename_field = build_inline_rename(
                    move || {
                        let next_title = conversation_item.title().get();
                        if next_title.is_empty() {
                            Arc::from(fallback_title.clone())
                        } else {
                            Arc::from(next_title)
                        }
                    },
                    "重命名会话",
                    "输入会话名称",
                );
                if outer_indent > 0.0 {
                    widget(
                        Stack::row(0.0)
                            .width(LengthSpec::Fill)
                            .min_width(LengthSpec::Px(0.0))
                            .with_layout(move |layout| {
                                layout.padding_left = Some(LengthSpec::Px(outer_indent));
                            }),
                    )
                    .children(rename_field)
                    .into_any()
                } else {
                    rename_field.into_any()
                }
            } else {
                let select_id = conversation_id.clone();
                let active_id = active_id.clone();
                let attention_id = conversation_id.clone();
                let stop_id = conversation_id.clone();
                let worktree_id = conversation_id.clone();
                let stop_check_id = conversation_id.clone();

                let row_target = target_ids::conversation_target_id(&conversation_id);
                let stop_target = target_ids::conversation_stop_target_id(&conversation_id);
                let quick_archive_target =
                    target_ids::conversation_quick_archive_target_id(&conversation_id);
                let quick_archive_id = conversation_id.clone();
                let unread_target = target_ids::conversation_unread_dot_target_id(&conversation_id);
                let menu_target = target_ids::conversation_menu_target_id(&conversation_id);
                let menu_conversation_id = conversation_id.clone();
                let right_click_conversation_id = conversation_id.clone();
                let keep_tools_conversation_id = conversation_id.clone();

                let menu = bind_target(
                    widget(sidebar_row_tool_button(tabler::DOTS, "会话操作")).on_cx(
                        move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ShellMsg::OpenSidebarContextMenu {
                                    kind: SidebarMenuKind::Conversation,
                                    target_id: menu_conversation_id.clone(),
                                    anchor: None,
                                },
                            ));
                        },
                    ),
                    menu_target,
                );

                let attention = computed(move || {
                    conversation_attention(
                        store,
                        &attention_id,
                        conversation_item.run_state().get(),
                    )
                });
                let running_spinner = when(
                    move || attention.get() == ConversationAttention::Running,
                    || attention_mark(ConversationAttention::Running, ""),
                );
                let unread_dot = when(
                    move || attention.get() == ConversationAttention::Unread,
                    move || {
                        bind_target(
                            widget(Stack::row(0.0).align(AlignSpec::Center).shrink(0.0))
                                .children(attention_mark(ConversationAttention::Unread, "")),
                            unread_target.clone(),
                        )
                    },
                );

                let worktree_mark = when(
                    move || {
                        shell
                            .worktree_conversation_ids()
                            .get()
                            .contains(&worktree_id)
                    },
                    || {
                        widget(
                            IconGlyph::new(tabler::GIT_BRANCH)
                                .size_role(TypeRole::Hint)
                                .role(SemanticColorRole::Faint)
                                .decorative(),
                        )
                    },
                );

                let mut time_text = Text::new("")
                    .role(TypeRole::Hint)
                    .color(SemanticColorRole::Faint)
                    .nowrap(true);
                time_text.style.layout_mut().flex_shrink = Some(0.0);
                let trailing_time = widget(time_text)
                    .visible(move || conversation_item.updated_at_ms().get() > 0)
                    .value(move || {
                        format_relative_time_compact(
                            conversation_item.updated_at_ms().get(),
                            shell.now_unix_ms().get(),
                        )
                    });

                let trailing = widget(
                    Stack::row(0.0)
                        .gap_step(SpacingStep::Xxs)
                        .align(AlignSpec::Center)
                        .shrink(0.0),
                )
                .children((
                    worktree_mark,
                    running_spinner,
                    unread_dot,
                    trailing_time,
                ));

                let stop_btn = bind_target(
                    widget(sidebar_row_tool_button(tabler::PLAYER_STOP, "停止该会话"))
                        .visible(move || {
                            conv.live()
                                .generating_conversation_ids()
                                .get()
                                .iter()
                                .any(|id| id == &stop_check_id)
                        })
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ConversationMsg::StopConversationGeneration(stop_id.clone()),
                            ));
                        }),
                    stop_target,
                );

                let quick_archive_btn = bind_target(
                    widget(sidebar_row_tool_button(tabler::ARCHIVE, "归档会话")).on_cx(
                        move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ShellMsg::ToggleArchiveConversation(quick_archive_id.clone()),
                            ));
                        },
                    ),
                    quick_archive_target,
                );

                let tools = widget(
                    Stack::row(0.0)
                        .gap_step(SpacingRole::IconTools)
                        .align(AlignSpec::Center)
                        .shrink(0.0),
                )
                .children((stop_btn, quick_archive_btn, menu));

                let snippet_conversation_id = select_id.clone();
                let snippet_view = when(
                    move || {
                        !shell.sidebar_search().get().trim().is_empty()
                            && shell
                                .sidebar_message_matches()
                                .get()
                                .contains_key(&snippet_conversation_id)
                    },
                    {
                        let snippet_conversation_id = select_id.clone();
                        move || {
                            let tid = snippet_conversation_id.clone();
                            widget(
                                Stack::row(0.0)
                                    .padding_step(SpacingStep::Md, SpacingStep::Xxs)
                                    .with_layout(move |layout| {
                                        if outer_indent > 0.0 {
                                            layout.padding_left =
                                                Some(LengthSpec::Px(space::MD + outer_indent));
                                        }
                                    })
                                    .width(LengthSpec::Fill)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children(
                                widget(
                                    Text::new("")
                                        .role(TypeRole::Meta)
                                        .color(SemanticColorRole::Muted)
                                        .truncating(),
                                )
                                .flex_shrink(1.0)
                                .min_width(LengthSpec::Px(0.0))
                                .value(move || {
                                    shell
                                        .sidebar_message_matches()
                                        .get()
                                        .get(&tid)
                                        .cloned()
                                        .unwrap_or_default()
                                }),
                            )
                        }
                    },
                );

                let row_view = bind_target(
                    widget(
                        SidebarRow::new(title.clone())
                            .depth(depth)
                            .tools_rest(RowToolsRest::Yield),
                    )
                    .trailing(trailing)
                    .tools(tools)
                    .bind(move |row| {
                        let next_title = conversation_item.title().get();
                        if !next_title.is_empty() && row.label.as_ref() != next_title {
                            row.label = Arc::from(next_title);
                        }
                        row.tone = if matches!(
                            attention.get(),
                            ConversationAttention::NeedsYou | ConversationAttention::Stalled
                        ) {
                            SidebarRowTone::Warning
                        } else {
                            SidebarRowTone::Default
                        };
                        row.state = if shell.active_conversation_id().get() == active_id
                            && shell.active_tab().get() != WorkbenchTab::Tasks
                        {
                            SidebarRowState::Active
                        } else {
                            SidebarRowState::Idle
                        };
                        row.keep_tools = shell.sidebar_menu_kind().get()
                            == SidebarMenuKind::Conversation
                            && shell.sidebar_menu_target_id().get() == keep_tools_conversation_id;
                    })
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ShellMsg::SelectConversation(select_id.clone()),
                        ));
                    })
                    .on_cx(move |_, press: &SecondaryPress, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ShellMsg::OpenSidebarContextMenu {
                                kind: SidebarMenuKind::Conversation,
                                target_id: right_click_conversation_id.clone(),
                                anchor: Some((press.x, press.y)),
                            },
                        ));
                    }),
                    row_target,
                );
                widget(
                    Stack::column(0.0)
                        .gap(0.0)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((row_view, snippet_view))
                .into_any()
            }
        },
    )
}
