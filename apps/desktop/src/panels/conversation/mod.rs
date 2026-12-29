mod composer;
mod header;
mod home;
mod interaction_cards;
mod live_stream;
mod session_strip;
mod timeline;
mod timeline_primitives;
pub(crate) mod timeline_row;
mod turn_result;
mod undo_row;
mod usage;
mod used_memories;
mod workplace;

#[cfg(test)]
pub(crate) use composer::{reasoning_effort_to_step, step_to_reasoning_effort};
pub(crate) use timeline_primitives::message_markdown;
pub use timeline_row::build_timeline_row;
pub(crate) use workplace::build_workplace_menu;

use lilia_harness::{ConversationReadOnlyReason, ConversationRunState};
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, callout, dynamic, provide, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, Dock, DockEvent, JustifySpec, LengthSpec,
    NativeMarkdown, RichTextEvent, SemanticColorRole, Stack, StatusTone, Text, ViewContext,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, SpacingStep, TextWeight, TypeRole};

use crate::messages::{
    ConversationMsg, DesktopMessage, PendingConfirmAction, SettingsMsg, ShellMsg,
};
use crate::panels::{
    CHAT_CONTENT_MAX_WIDTH, beside_outputs, build_dock_tool_pane, build_project_page,
    build_settings_view,
};
use crate::store::{
    ConversationStoreStoreFields, InterruptedConversationRowStoreFields,
    LiveConversationStreamState, LiveStreamStoreStoreFields, LiveToolCallRow, SettingsSection,
    ShellStoreStoreFields, TimelineStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkbenchTab, active_conversation_capabilities,
};
use crate::target_ids::{self, bind_target};

use self::composer::build_composer_block;
use self::home::build_home;
use self::interaction_cards::{
    build_approval_section, build_ask_user_section, build_plan_review_section,
};
use self::timeline::{LeftAt, build_message_timeline};

pub(crate) fn is_active_conversation_generating(store: Store<WorkbenchStore>) -> bool {
    let active_conversation = store.shell().active_conversation_id().get();
    !active_conversation.is_empty()
        && store
            .conversation()
            .live()
            .generating_conversation_ids()
            .get()
            .iter()
            .any(|id| id == &active_conversation)
}

/// Also if another window, the phone or an automation runs it.
pub(crate) fn is_active_conversation_running(store: Store<WorkbenchStore>) -> bool {
    let active_conversation = store.shell().active_conversation_id().get();
    is_active_conversation_generating(store)
        || store.shell().conversations().with(|rows| {
            rows.iter().any(|row| {
                row.id == active_conversation && row.run_state == ConversationRunState::Running
            })
        })
}

pub(crate) fn active_live_stream(
    store: Store<WorkbenchStore>,
) -> Option<LiveConversationStreamState> {
    let active_conversation = store.shell().active_conversation_id().get();
    if active_conversation.is_empty() {
        return None;
    }
    store
        .conversation()
        .live()
        .live_streams()
        .get()
        .get(&active_conversation)
        .cloned()
}

pub(crate) fn is_active_stream_visible(store: Store<WorkbenchStore>) -> bool {
    let active_conversation = store.shell().active_conversation_id().get();
    if active_conversation.is_empty() {
        return false;
    }
    let conv = store.conversation();
    let generating = conv
        .live()
        .generating_conversation_ids()
        .get()
        .iter()
        .any(|id| id == &active_conversation);
    let handing_off = conv
        .live()
        .live_streams()
        .get()
        .get(&active_conversation)
        .is_some_and(|s| s.handing_off);
    generating || handing_off
}

pub(crate) fn active_live_tools(store: Store<WorkbenchStore>) -> Vec<LiveToolCallRow> {
    active_live_stream(store)
        .map(|s| s.live_tools)
        .unwrap_or_default()
}

pub(crate) fn artifact_kind_for_language(lang_label: &str) -> Option<&'static str> {
    match lang_label.trim().to_ascii_lowercase().as_str() {
        "html" | "htm" => Some("html"),
        "svg" => Some("svg"),
        "mermaid" => Some("mermaid"),
        _ => None,
    }
}

pub(crate) fn dispatch_markdown_event(
    ev: &RichTextEvent,
    cx: &mut ViewContext<'_, NativeMarkdown>,
) {
    match ev {
        RichTextEvent::LinkActivated(url) => {
            cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::ActivateMarkdownLink(
                url.to_string(),
            )));
        }
        RichTextEvent::ImageActivated(image) => {
            cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::OpenMarkdownImage {
                source: image.source.clone(),
                alt: image.alt.clone(),
            }));
        }
        RichTextEvent::DiagramActivated(diagram) => {
            cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::OpenMarkdownDiagram {
                source: diagram.source.to_string(),
            }));
        }
        RichTextEvent::CodeCopyRequested { source, .. } => {
            cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::CopyMarkdownCode(
                source.to_string(),
            )));
        }
        RichTextEvent::CodePreviewRequested {
            language, source, ..
        } => {
            let lang = language.as_deref().unwrap_or("");
            if let Some(kind) = artifact_kind_for_language(lang) {
                let msg = if kind == "mermaid" {
                    ConversationMsg::OpenArtifactPreview {
                        title: format!("{} 产物预览", kind.to_uppercase()),
                        kind: kind.to_owned(),
                        source: source.to_string(),
                    }
                } else {
                    ConversationMsg::OpenArtifactInBrowser {
                        kind: kind.to_owned(),
                        source: source.to_string(),
                    }
                };
                cx.dispatch_program_all(DesktopMessage::from(msg));
            }
        }
        RichTextEvent::SelectionChanged(_) => {}
    }
}

pub fn build_center_stage(store: Store<WorkbenchStore>) -> impl IntoView {
    provide(LeftAt::default());
    dynamic(
        move || {
            let tab = store.shell().active_tab().get();
            if tab.is_full_page() {
                tab
            } else {
                WorkbenchTab::Conversation
            }
        },
        move |page| match page {
            WorkbenchTab::Settings => build_settings_view(store).into_any(),
            WorkbenchTab::Tasks => build_project_page(store).into_any(),
            _ => beside_outputs(store, build_dock_workspace(store)).into_any(),
        },
    )
    .grow()
}

fn build_dock_workspace(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let mut dock = Dock::new(shell.dock_root().get_untracked())
        .primary("conversation")
        .hide_primary_title(true)
        .closable(true)
        .allow_float(false)
        .card_panes(true)
        .title("conversation", "对话")
        .title("diff", "变更")
        .title("files", "文件")
        .title("terminal", "终端")
        .title("subagents", "子代理")
        .title("browser", "浏览器")
        .title("plugin_panel", "扩展面板");
    dock.hidden = shell
        .dock_hidden()
        .get_untracked()
        .into_iter()
        .map(Into::into)
        .collect();
    dock.style.layout_mut().width = Some(LengthSpec::Fill);
    dock.style.layout_mut().height = Some(LengthSpec::Fill);
    dock.style.layout_mut().min_width = Some(LengthSpec::Px(0.0));
    dock.style.layout_mut().min_height = Some(LengthSpec::Px(0.0));
    dock.style.layout_mut().flex_grow = Some(1.0);

    let dock_slot = |key: &'static str, tab: WorkbenchTab| {
        widget(
            Stack::fill_column(0.0)
                .grow(1.0)
                .shrink(1.0)
                .min_width(LengthSpec::Px(0.0))
                .min_height(LengthSpec::Px(0.0)),
        )
        .children(build_dock_tool_pane(store, tab))
        .key(key)
    };

    widget(dock)
        .on_cx(|_, event: &DockEvent, cx| match event {
            DockEvent::Hidden(id) => {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::DockHidden(id.to_string())));
            }
            DockEvent::Activated(id) => {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::DockActivated(
                    id.to_string(),
                )));
            }
            DockEvent::LayoutChanged => {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::DockLayoutChanged));
            }
        })
        .children((
            widget(
                Stack::fill_column(0.0)
                    .grow(1.0)
                    .shrink(1.0)
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0)),
            )
            .children(build_conversation_canvas(store))
            .key("conversation"),
            dock_slot("diff", WorkbenchTab::Diff),
            dock_slot("files", WorkbenchTab::Files),
            dock_slot("terminal", WorkbenchTab::Terminal),
            dock_slot("subagents", WorkbenchTab::Subagents),
            dock_slot("browser", WorkbenchTab::Browser),
            dock_slot("plugin_panel", WorkbenchTab::PluginPanel),
        ))
}

fn is_unreadable(store: Store<WorkbenchStore>) -> bool {
    active_conversation_capabilities(store).read_only_reason
        == Some(ConversationReadOnlyReason::HistoryUnreadable)
}

fn build_conversation_canvas(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    let is_empty = move || {
        conv.timeline().timeline_entries().is_empty()
            && conv.undos().with(|undos| undos.undos.is_empty())
            && !is_active_stream_visible(store)
    };
    let shows_nothing = move || (is_empty(), is_unreadable(store));
    let top_stage_inner = dynamic(shows_nothing, move |(empty, unreadable)| {
        if *unreadable {
            ().into_any()
        } else if *empty {
            let v_spacer = |grow: f32| {
                widget(Stack::column(0.0).with_layout(move |l| {
                    l.height = Some(LengthSpec::Px(0.0));
                    l.min_height = Some(LengthSpec::Px(0.0));
                    l.flex_grow = Some(grow);
                    l.flex_shrink = Some(1.0);
                }))
            };
            widget(
                Stack::fill_column(0.0)
                    .grow(1.0)
                    .shrink(1.0)
                    .align(AlignSpec::Start)
                    .justify(JustifySpec::Start)
                    .width(LengthSpec::Percent(100.0))
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0)),
            )
            .children((v_spacer(1.0), build_home(store), v_spacer(2.2)))
            .into_any()
        } else {
            widget(
                Stack::fill_column(0.0)
                    .grow(1.0)
                    .shrink(1.0)
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0)),
            )
            .children(build_message_timeline(store))
            .into_any()
        }
    });

    let top_stage = widget(
        Stack::fill_column(0.0)
            .grow(1.0)
            .shrink(1.0)
            .width(LengthSpec::Percent(100.0))
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children(top_stage_inner);

    let shell = store.shell();
    let settings = store.settings();
    let interrupted_banner = when(
        move || !shell.interrupted_conversations().is_empty(),
        move || {
            let conversations_view = shell
                .interrupted_conversations()
                .keyed(|row| row.conversation_id.clone())
                .each(|row| {
                    let tid = row.conversation_id().get_untracked();
                    let resume_target = target_ids::interrupted_recovery_resume_target_id(&tid);
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Sm)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Text::new("")
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Text)
                                .truncating(),
                        )
                        .flex_shrink(1.0)
                        .min_width(LengthSpec::Px(0.0))
                        .value(row.title()),
                        widget(Stack::spacer()),
                        bind_target(
                            widget(
                                Button::new("继续恢复")
                                    .kind(ButtonKind::Primary)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    ShellMsg::ResumeInterruptedConversation(tid.clone()),
                                ));
                            }),
                            resume_target,
                        ),
                    ))
                })
                .container(widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Xs)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0)),
                ));

            let header = widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .align(AlignSpec::Center)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    Text::new("检测到上次中断未完成的会话")
                        .role(TypeRole::Hint)
                        .weight(TextWeight::Semibold)
                        .color(SemanticColorRole::Warning)
                        .truncating(),
                )
                .flex_shrink(1.0)
                .min_width(LengthSpec::Px(0.0)),
                widget(Stack::spacer()),
                bind_target(
                    widget(
                        Button::new("忽略")
                            .kind(ButtonKind::Text)
                            .size(ControlSize::Small),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            ShellMsg::DismissInterruptedConversationsBanner,
                        ));
                    }),
                    target_ids::INTERRUPTED_RECOVERY_DISMISS,
                ),
            ));

            bind_target(
                widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Sm)
                        .padding_step(SpacingStep::Md, SpacingStep::Sm)
                        .surface(SemanticColorRole::Subtle)
                        .border(SemanticColorRole::Warning, HAIRLINE)
                        .radius(RadiusTier::Md)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((header, conversations_view)),
                target_ids::INTERRUPTED_RECOVERY_BANNER,
            )
        },
    );

    let _ = settings;
    let provider_warning_banner = when(
        move || active_conversation_capabilities(store).show_provider_warning,
        move || {
            callout(
                tabler::ALERT_TRIANGLE,
                StatusTone::Warning,
                "尚未配置模型服务，无法继续发送或重试",
            )
            .trailing(bind_target(
                widget(
                    Button::new("前往设置")
                        .kind(ButtonKind::Primary)
                        .size(ControlSize::Small)
                        .icon(tabler::KEY),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        SettingsMsg::SelectSettingsSection(SettingsSection::Providers),
                    ));
                }),
                target_ids::PROVIDER_MISSING_BANNER_CTA,
            ))
        },
    );

    let unreadable_banner = when(
        move || is_unreadable(store),
        move || {
            callout(
                tabler::ALERT_TRIANGLE,
                StatusTone::Warning,
                ConversationReadOnlyReason::HistoryUnreadable.user_message(),
            )
            .trailing(bind_target(
                widget(
                    Button::new("删除会话")
                        .kind(ButtonKind::Danger)
                        .size(ControlSize::Small)
                        .icon(tabler::TRASH),
                )
                .on_cx(move |_, _: &Activate, cx| {
                    let conversation_id = store.shell().active_conversation_id().get_untracked();
                    cx.dispatch_program_all(DesktopMessage::from(ShellMsg::RequestConfirm(
                        PendingConfirmAction::DeleteConversation(conversation_id),
                    )));
                }),
                target_ids::CONVERSATION_UNREADABLE_DELETE,
            ))
        },
    );

    let blocking_interactions = when(
        move || active_conversation_capabilities(store).show_blocking_interactions,
        move || {
            widget(
                nana_ui::runtime::ScrollView::new(nana_ui::runtime::ScrollAxes::Vertical)
                    .label("待确认交互")
                    .with_layout(|layout| {
                        layout.width = Some(LengthSpec::Fill);
                        layout.min_width = Some(LengthSpec::Px(0.0));
                        layout.min_height = Some(LengthSpec::Px(0.0));
                        layout.max_height = Some(LengthSpec::Px(320.0));
                        layout.allow_shrink = true;
                    }),
            )
            .children(
                widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Md)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    build_approval_section(store),
                    session_strip::build_subagent_approvals(store),
                    build_plan_review_section(store),
                    build_ask_user_section(store),
                    dynamic(
                        move || store.shell().active_conversation_id().get(),
                        move |_| {
                            crate::panels::settings::capabilities::build_mcp_elicitation_section(
                                store,
                                target_ids::CENTER_MCP_ELICITATION_ACCEPT_PREFIX,
                                target_ids::CENTER_MCP_ELICITATION_DECLINE_PREFIX,
                                true,
                            )
                        },
                    ),
                )),
            )
        },
    );

    let body = widget(
        Stack::fill_column(0.0)
            .gap_step(SpacingStep::Md)
            .width(LengthSpec::Percent(100.0))
            .max_width(CHAT_CONTENT_MAX_WIDTH)
            .min_width(LengthSpec::Px(0.0))
            .with_layout(|layout| {
                layout.margin_left = Some(LengthSpec::Auto);
                layout.margin_right = Some(LengthSpec::Auto);
            }),
    )
    .children((
        interrupted_banner,
        provider_warning_banner,
        unreadable_banner,
        top_stage,
        blocking_interactions,
        build_composer_block(store),
    ));

    bind_target(
        widget(
            Stack::fill_column(0.0)
                .grow(1.0)
                .shrink(1.0)
                .padding_step(SpacingStep::PageTight, SpacingStep::Lg)
                .min_width(LengthSpec::Px(0.0))
                .hittable(),
        )
        .children((header::build_conversation_header(store), body)),
        target_ids::CHAT_DROP_ZONE,
    )
}
