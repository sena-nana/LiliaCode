use std::sync::{Arc, Mutex};

use lilia_harness::LiliaMode;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, callout, disclosure_toggle, dynamic, empty_state,
    entity_ref, node_ref, on_cleanup, on_mount, search_input, signal, status_badge, text,
    text_input, use_context, virtual_list_ref, watch_effect, when, widget,
};
use nana_ui::runtime::{
    ActionId, ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, Checkbox, Chip, ContentFit,
    ControlSize, DiffLayout, DiffReviewActions, DiffView, FormField, GpuTextureView, HostSurface,
    HostSurfaceEvent, Icon, IconButton, IconGlyph, InteractionRequestCard, JustifySpec, LengthSpec,
    MenuItemMark, NativeMarkdown, NodeStyle, PointerButton, PopoverPlacement, PositionSpec,
    RichTextEvent, ScrollAxes, ScrollView, SemanticColorRole, Spinner, StableNodeId, Stack,
    StatusTone, Text, TextArea, TextChanged, TextCompletion, TextCompletionAccepted,
    TextCompletionEdit, TextInput, TextSelection, TextSubmitted, ToggleChanged, UserScroll,
    VirtualAlignment, WhiteSpaceSpec,
};
use nana_ui::theme::{
    HAIRLINE, RadiusTier, SpacingStep, SquareSize, TextWeight, ThemeToken, TypeRole, UI_METRICS,
    type_scale,
};
use nana_ui::{ButtonKind, CardKind};

use crate::actions::action_id_for_mode;
use crate::composer::{
    active_mention_query, format_attachment_size, match_mcp_resource_mentions,
    match_workspace_mentions, matching_mcp_prompt_commands, matching_slash_commands,
};
use crate::messages::{ConversationMsg, SettingsMsg, ShellMsg};
use crate::panels::{
    CHAT_CONTENT_MAX_WIDTH, build_composer_status_bar, build_settings_view, build_timeline_row,
    composer_card, composer_send_button, flatten_composer_textarea, timeline_icon_disc,
    timeline_row::{render_markdown_content, row_action},
    vertical_fill_scroll, vertical_fill_scroll_gutter,
};
use crate::store::{
    ApprovalRowStoreFields, AskUserCardRowStoreFields, AskUserOptionRowStoreFields,
    AskUserQuestionRowStoreFields, ComposerAttachmentRowStoreFields, ComposerSkillRow,
    ConversationStoreStoreFields, DetectedEnvProviderRowStoreFields, InterruptedTaskRowStoreFields,
    LiveTaskStreamState, LiveToolCallRow, PlanReviewCardRowStoreFields,
    QueuedPromptItemStoreFields, SettingsSection, SettingsStoreStoreFields, ShellStoreStoreFields,
    ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
    WorkspaceFileEntryRow, has_blocking_interaction, mode_label_zh, permission_mode_label_zh,
};
use crate::target_ids::{self, TargetRegistry, bind_target, bind_target_dynamic};
use crate::view::DesktopDispatcher;

const STREAMING_REASONING_MAX_HEIGHT_PX: f32 = 140.0;
const PLAN_PREVIEW_MAX_HEIGHT_PX: f32 = 220.0;
const ASK_USER_BODY_MAX_HEIGHT_PX: f32 = 340.0;
const APPROVAL_DETAIL_MAX_HEIGHT_PX: f32 = 220.0;
const ATTACHMENT_CHIP_LABEL_MAX_WIDTH_PX: f32 = 240.0;

fn is_active_task_generating(store: Store<WorkbenchStore>) -> bool {
    let active_task = store.shell().active_task_id().get();
    !active_task.is_empty()
        && store
            .conversation()
            .generating_task_ids()
            .get()
            .iter()
            .any(|id| id == &active_task)
}

fn active_live_stream(store: Store<WorkbenchStore>) -> Option<LiveTaskStreamState> {
    let active_task = store.shell().active_task_id().get();
    if active_task.is_empty() {
        return None;
    }
    store
        .conversation()
        .live_streams()
        .get()
        .get(&active_task)
        .cloned()
}

fn is_active_stream_visible(store: Store<WorkbenchStore>) -> bool {
    let active_task = store.shell().active_task_id().get();
    if active_task.is_empty() {
        return false;
    }
    let conv = store.conversation();
    let generating = conv
        .generating_task_ids()
        .get()
        .iter()
        .any(|id| id == &active_task);
    let handing_off = conv
        .live_streams()
        .get()
        .get(&active_task)
        .is_some_and(|s| s.handing_off);
    generating || handing_off
}

fn active_live_tools(store: Store<WorkbenchStore>) -> Vec<LiveToolCallRow> {
    active_live_stream(store)
        .map(|s| s.live_tools)
        .unwrap_or_default()
}

pub fn build_center_stage(store: Store<WorkbenchStore>) -> impl IntoView {
    dynamic(
        move || store.shell().active_tab().get() == WorkbenchTab::Settings,
        move |is_settings| {
            if *is_settings {
                build_settings_view(store).into_any()
            } else {
                build_conversation_canvas(store).into_any()
            }
        },
    )
    .grow()
}

fn build_conversation_canvas(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    let top_stage = dynamic(
        move || conv.timeline_entries().is_empty() && !is_active_stream_visible(store),
        move |is_empty| {
            if *is_empty {
                widget(
                    Stack::fill_column(0.0)
                        .gap_step(SpacingStep::Xl)
                        .align(AlignSpec::Center)
                        .justify(JustifySpec::Center)
                        .width(LengthSpec::Percent(100.0))
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children(build_welcome_header(store))
                .into_any()
            } else {
                build_message_timeline(store).into_any()
            }
        },
    )
    .grow();

    let shell = store.shell();
    let settings = store.settings();
    let interrupted_banner = when(
        move || !shell.interrupted_tasks().is_empty(),
        move || {
            let tasks_view = shell
                .interrupted_tasks()
                .keyed(|row| row.task_id.clone())
                .each(|row| {
                    let tid = row.task_id().get_untracked();
                    let resume_target = target_ids::interrupted_recovery_resume_target_id(&tid);
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Sm)
                            .align(AlignSpec::Center)
                            .width(LengthSpec::Fill)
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
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ShellMsg::ResumeInterruptedTask(tid.clone()),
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
                        .color(SemanticColorRole::Warning),
                ),
                widget(Stack::spacer()),
                bind_target(
                    widget(
                        Button::new("忽略")
                            .kind(ButtonKind::Text)
                            .size(ControlSize::Small),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ShellMsg::DismissInterruptedTasksBanner,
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
                .children((header, tasks_view)),
                target_ids::INTERRUPTED_RECOVERY_BANNER,
            )
        },
    );

    let provider_warning_banner = when(
        move || {
            shell.providers_initialized().get()
                && !settings.provider_ready().get()
                && !conv.timeline_entries().is_empty()
        },
        move || {
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .align(AlignSpec::Center)
                    .padding_step(SpacingStep::Md, SpacingStep::Sm)
                    .surface(SemanticColorRole::Subtle)
                    .border(SemanticColorRole::Warning, HAIRLINE)
                    .radius(RadiusTier::Md)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    IconGlyph::new(tabler::ALERT_TRIANGLE)
                        .size_role(TypeRole::Hint)
                        .role(SemanticColorRole::Warning)
                        .decorative(),
                ),
                widget(
                    Text::new("尚未配置模型服务，无法继续发送或重试")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Text)
                        .truncating(),
                )
                .flex_shrink(1.0)
                .min_width(LengthSpec::Px(0.0)),
                widget(Stack::spacer()),
                bind_target(
                    widget(
                        Button::new("前往设置")
                            .kind(ButtonKind::Primary)
                            .size(ControlSize::Small)
                            .icon(tabler::KEY),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            SettingsMsg::SelectSettingsSection(SettingsSection::Providers),
                        ));
                    }),
                    target_ids::PROVIDER_MISSING_BANNER_CTA,
                ),
            ))
        },
    );

    let body = widget(
        Stack::fill_column(0.0)
            .gap_step(SpacingStep::Xl)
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
        top_stage,
        build_approval_section(store),
        build_plan_review_section(store),
        build_ask_user_section(store),
        crate::panels::settings::capabilities::build_mcp_elicitation_section(
            store,
            target_ids::CENTER_MCP_ELICITATION_ACCEPT_PREFIX,
            target_ids::CENTER_MCP_ELICITATION_DECLINE_PREFIX,
            true,
        ),
        build_composer_block(store),
    ));

    bind_target(
        widget(
            Stack::fill_column(0.0)
                .grow(1.0)
                .shrink(1.0)
                .padding_step(SpacingStep::PageTight, SpacingStep::Xxxl)
                .min_width(LengthSpec::Px(0.0))
                .hittable(),
        )
        .children(body),
        target_ids::CHAT_DROP_ZONE,
    )
}

fn build_welcome_header(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let conv = store.conversation();
    let settings = store.settings();
    let welcome_state = empty_state(move || {
        if let Some(project) = active_project_name(store) {
            Arc::<str>::from(format!("在 {project} 中开始新任务"))
        } else {
            Arc::<str>::from("今天想推进什么任务？")
        }
    })
    .message(move || {
        let active_profile = conv.active_profile_name().get();
        let mode = if active_profile.is_empty() {
            format!("{}模式", mode_label_zh(&conv.active_mode().get()))
        } else {
            format!("配置 {active_profile}")
        };
        if !shell.providers_initialized().get() {
            Some(Arc::<str>::from(format!(
                "{mode} · 正在初始化模型服务..."
            )))
        } else if !settings.provider_ready().get() {
            Some(Arc::<str>::from(format!(
                "{mode} · 请先配置模型服务后即可开始对话"
            )))
        } else if active_project_name(store).is_none() {
            Some(Arc::<str>::from(format!(
                "{mode} · 当前为无项目通用对话，也可随时打开本地项目文件夹"
            )))
        } else {
            Some(format!("{mode} · 输入 @ 引用文件，输入 / 使用命令").into())
        }
    });

    let open_project_btn = when(
        move || active_project_name(store).is_none(),
        move || {
            bind_target(
                widget(
                    Button::new("打开项目文件夹")
                        .kind(ButtonKind::Subtle)
                        .size(ControlSize::Small)
                        .icon(tabler::FOLDER_PLUS),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        ShellMsg::PickProjectFolder,
                    ));
                }),
                target_ids::WELCOME_OPEN_PROJECT,
            )
        },
    );

    let onboarding_cta = when(
        move || shell.providers_initialized().get() && !settings.provider_ready().get(),
        move || {
            bind_target(
                widget(
                    Button::new("配置模型服务")
                        .kind(ButtonKind::Primary)
                        .size(ControlSize::Small)
                        .icon(tabler::KEY),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        SettingsMsg::SelectSettingsSection(SettingsSection::Providers),
                    ));
                }),
                target_ids::WELCOME_CONFIGURE_PROVIDER,
            )
        },
    );

    let action_row = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .wrap(true)
            .justify(JustifySpec::Center),
    )
    .children((onboarding_cta, open_project_btn));

    let env_import_row = when(
        move || {
            shell.providers_initialized().get()
                && !settings.provider_ready().get()
                && !settings.detected_env_providers().is_empty()
        },
        move || {
            let chips = settings
                .detected_env_providers()
                .keyed(|row| row.env_var.clone())
                .each(|row| {
                    let env_var = row.env_var().get_untracked();
                    let label = row.label().get_untracked();
                    let target = target_ids::welcome_env_import_target_id(&env_var);
                    bind_target(
                        widget(
                            Button::new(format!("一键导入 {label} ({env_var})"))
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small)
                                .icon(tabler::SPARKLES),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::ImportEnvProvider(env_var.clone()),
                            ));
                        }),
                        target,
                    )
                })
                .container(widget(
                    Stack::row(0.0)
                        .gap_step(SpacingStep::Xs)
                        .wrap(true)
                        .justify(JustifySpec::Center),
                ));
            widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Xs)
                    .align(AlignSpec::Center),
            )
            .children((
                widget(
                    Text::new("检测到环境变量中的模型服务，可一键导入：")
                        .role(TypeRole::Meta)
                        .color(SemanticColorRole::Muted),
                ),
                chips,
            ))
        },
    );

    bind_target(
        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Md)
                .align(AlignSpec::Center)
                .width(LengthSpec::Percent(100.0))
                .min_width(LengthSpec::Px(0.0)),
        ),
        target_ids::TIMELINE,
    )
    .children((welcome_state, action_row, env_import_row))
}

fn dispatch_markdown_event(
    ev: &RichTextEvent,
    cx: &mut nana_ui::runtime::ViewContext<'_, NativeMarkdown>,
) {
    match ev {
        RichTextEvent::LinkActivated(url) => {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                ConversationMsg::ActivateMarkdownLink(url.to_string()),
            ));
        }
        RichTextEvent::ImageActivated(image) => {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                ConversationMsg::OpenMarkdownImage {
                    source: image.source.clone(),
                    alt: image.alt.clone(),
                },
            ));
        }
        RichTextEvent::DiagramActivated(diagram) => {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                ConversationMsg::OpenMarkdownDiagram {
                    source: diagram.source.to_string(),
                },
            ));
        }
        RichTextEvent::SelectionChanged(_) => {}
    }
}

fn build_live_streaming_row(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    when(
        move || is_active_stream_visible(store),
        move || {
            let reasoning_expanded = signal(false);

            let icon_disc = widget(timeline_icon_disc()).children(widget(
                IconGlyph::new(tabler::SPARKLES)
                    .size_role(TypeRole::Meta)
                    .role(SemanticColorRole::Accent)
                    .decorative(),
            ));

            let rail = widget(
                Stack::column(0.0)
                    .align(AlignSpec::Center)
                    .shrink(0.0)
                    .with_layout(|layout| {
                        layout.theme.width = Some(ThemeToken::Control(ControlSize::Small).into());
                    }),
            )
            .children(icon_disc);

            let status_line = when(
                move || {
                    is_active_task_generating(store)
                        && active_live_stream(store)
                            .is_some_and(|s| !s.status_label.trim().is_empty())
                },
                move || {
                    widget(
                        Stack::row(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Spinner::new("正在执行")
                                .label_visible(false)
                                .size(type_scale::HINT),
                        ),
                        text(move || {
                            active_live_stream(store)
                                .map(|s| s.status_label)
                                .unwrap_or_default()
                        })
                        .foreground(Some(SemanticColorRole::Muted)),
                    ))
                },
            );

            let live_tools_section = when(
                move || !active_live_tools(store).is_empty(),
                move || {
                    dynamic(
                        move || {
                            active_live_tools(store)
                                .into_iter()
                                .map(|t| t.call_id)
                                .collect::<Vec<String>>()
                        },
                        move |call_ids| {
                            let col = bind_target_dynamic(
                                widget(
                                    Stack::column(0.0)
                                        .gap_step(SpacingStep::Xxs)
                                        .width(LengthSpec::Fill)
                                        .min_width(LengthSpec::Px(0.0)),
                                ),
                                target_ids::STREAMING_TOOLS_LIST.to_owned(),
                            );
                            col.with(|stack| {
                                for call_id in call_ids {
                                    let cid_lookup = call_id.clone();
                                    let current_tool = move || {
                                        active_live_tools(store)
                                            .into_iter()
                                            .find(|t| t.call_id == cid_lookup)
                                    };
                                    let initial_tool = current_tool();
                                    let tool_name = initial_tool
                                        .as_ref()
                                        .map(|t| t.tool_name.clone())
                                        .unwrap_or_default();
                                    let is_terminal_tool = {
                                        let lower = tool_name.to_ascii_lowercase();
                                        lower.contains("terminal")
                                            || lower.contains("exec")
                                            || lower.contains("shell")
                                            || lower.contains("run")
                                    };
                                    let cid_status = call_id.clone();
                                    let leading = dynamic(
                                        move || {
                                            active_live_tools(store)
                                                .into_iter()
                                                .find(|t| t.call_id == cid_status)
                                                .map(|t| t.status)
                                                .unwrap_or_default()
                                        },
                                        move |status| {
                                            if status == "running" {
                                                widget(
                                                    Spinner::new("正在执行工具")
                                                        .label_visible(false)
                                                        .size(type_scale::META),
                                                )
                                                .into_any()
                                            } else if status == "failed" {
                                                widget(
                                                    IconGlyph::new(tabler::ALERT_CIRCLE)
                                                        .size_role(TypeRole::Meta)
                                                        .role(SemanticColorRole::Danger)
                                                        .decorative(),
                                                )
                                                .into_any()
                                            } else {
                                                widget(
                                                    IconGlyph::new(tabler::CHECK)
                                                        .size_role(TypeRole::Meta)
                                                        .role(SemanticColorRole::Success)
                                                        .decorative(),
                                                )
                                                .into_any()
                                            }
                                        },
                                    );
                                    let cid_title = call_id.clone();
                                    let mut title_txt = Text::new("")
                                        .role(TypeRole::Hint)
                                        .weight(TextWeight::Medium)
                                        .color(SemanticColorRole::Text)
                                        .truncating();
                                    {
                                        let layout = title_txt.style.layout_mut();
                                        layout.flex_shrink = Some(1.0);
                                        layout.min_width = Some(LengthSpec::Px(0.0));
                                    }
                                    let title_widget = widget(title_txt).value(move || {
                                        active_live_tools(store)
                                            .into_iter()
                                            .find(|t| t.call_id == cid_title)
                                            .map(|t| {
                                                if t.summary.trim().is_empty() {
                                                    t.tool_name
                                                } else {
                                                    t.summary
                                                }
                                            })
                                            .unwrap_or_else(|| tool_name.clone())
                                    });
                                    let expand_call_id = call_id.clone();
                                    let cid_exp_check = call_id.clone();
                                    let is_expanded_fn = move || {
                                        conv.expanded_live_tool_ids()
                                            .get()
                                            .iter()
                                            .any(|id| id == &cid_exp_check)
                                    };
                                    let expand_btn = bind_target_dynamic(
                                        widget(IconButton::tool(
                                            tabler::CHEVRON_DOWN,
                                            "展开详情",
                                        ))
                                        .bind(move |btn| {
                                            let exp = is_expanded_fn();
                                            btn.icon = if exp {
                                                tabler::CHEVRON_UP
                                            } else {
                                                tabler::CHEVRON_DOWN
                                            };
                                        })
                                        .on_cx(move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    ConversationMsg::ToggleLiveToolExpand(
                                                        expand_call_id.clone(),
                                                    ),
                                                ),
                                            );
                                        }),
                                        target_ids::streaming_tool_toggle_target_id(call_id),
                                    );
                                    let cid_jump = call_id.clone();
                                    let jump_btn = bind_target_dynamic(
                                        widget(IconButton::tool(
                                            tabler::LAYOUT_SIDEBAR_RIGHT,
                                            "在侧栏查看",
                                        ))
                                        .on_cx(move |_, _: &Activate, cx| {
                                            if let Some(t) = active_live_tools(store)
                                                .into_iter()
                                                .find(|row| row.call_id == cid_jump)
                                            {
                                                cx.dispatch_program_all(
                                                    crate::messages::DesktopMessage::from(
                                                        ConversationMsg::InspectLiveTool {
                                                            tool_name: t.tool_name,
                                                            summary: t.summary,
                                                            detail: t.detail,
                                                        },
                                                    ),
                                                );
                                            }
                                        }),
                                        target_ids::streaming_tool_jump_target_id(call_id),
                                    );
                                    let header_row = widget(
                                        Stack::row(0.0)
                                            .gap_step(SpacingStep::Xs)
                                            .align(AlignSpec::Center)
                                            .width(LengthSpec::Fill)
                                            .min_width(LengthSpec::Px(0.0)),
                                    )
                                    .children((
                                        leading,
                                        title_widget,
                                        widget(Stack::spacer()),
                                        jump_btn,
                                        expand_btn,
                                    ));
                                    let cid_detail = call_id.clone();
                                    let cid_vis = call_id.clone();
                                    let cid_vis_exp = call_id.clone();
                                    let detail_section = when(
                                        move || {
                                            let exp = conv
                                                .expanded_live_tool_ids()
                                                .get()
                                                .iter()
                                                .any(|id| id == &cid_vis_exp);
                                            let detail = active_live_tools(store)
                                                .into_iter()
                                                .find(|t| t.call_id == cid_vis)
                                                .map(|t| t.detail)
                                                .unwrap_or_default();
                                            exp || (is_terminal_tool && !detail.trim().is_empty())
                                        },
                                        move || {
                                            let cid_txt = cid_detail.clone();
                                            let mut detail_txt = Text::new("")
                                                .role(TypeRole::Meta)
                                                .color(SemanticColorRole::Muted);
                                            {
                                                let layout = detail_txt.style.layout_mut();
                                                layout.width = Some(LengthSpec::Fill);
                                                layout.min_width = Some(LengthSpec::Px(0.0));
                                                layout.white_space = WhiteSpaceSpec::Normal;
                                            }
                                            widget(
                                                ScrollView::new(ScrollAxes::Vertical)
                                                    .label("工具实时输出")
                                                    .follow_end(true)
                                                    .with_layout(|layout| {
                                                        layout.width = Some(LengthSpec::Fill);
                                                        layout.min_width = Some(LengthSpec::Px(0.0));
                                                        layout.min_height = Some(LengthSpec::Px(0.0));
                                                        layout.max_height = Some(LengthSpec::Px(112.0));
                                                        layout.allow_shrink = true;
                                                    }),
                                            )
                                            .children(widget(detail_txt).value(move || {
                                                let exp = conv
                                                    .expanded_live_tool_ids()
                                                    .get()
                                                    .iter()
                                                    .any(|id| id == &cid_txt);
                                                let t = active_live_tools(store)
                                                    .into_iter()
                                                    .find(|row| row.call_id == cid_txt);
                                                let Some(t) = t else {
                                                    return String::new();
                                                };
                                                if t.detail.trim().is_empty() {
                                                    format!("工具：{}\n摘要：{}", t.tool_name, t.summary)
                                                } else if !exp && is_terminal_tool {
                                                    let lines: Vec<&str> = t
                                                        .detail
                                                        .lines()
                                                        .filter(|l| !l.trim().is_empty())
                                                        .collect();
                                                    let start = lines.len().saturating_sub(6);
                                                    lines[start..].join("\n")
                                                } else {
                                                    t.detail
                                                }
                                            }))
                                        },
                                    );
                                    let card = bind_target_dynamic(
                                        widget(
                                            Stack::column(0.0)
                                                .gap_step(SpacingStep::Xxs)
                                                .padding_step(SpacingStep::Md, SpacingStep::Xs)
                                                .surface(SemanticColorRole::Subtle)
                                                .border(SemanticColorRole::BorderSoft, HAIRLINE)
                                                .radius(RadiusTier::Sm)
                                                .width(LengthSpec::Fill)
                                                .min_width(LengthSpec::Px(0.0)),
                                        )
                                        .children((header_row, detail_section)),
                                        target_ids::streaming_tool_card_target_id(call_id),
                                    );
                                    stack.add(card);
                                }
                            })
                        },
                    )
                },
            );

            let reasoning_block = when(
                move || {
                    active_live_stream(store).is_some_and(|s| !s.reasoning_text.trim().is_empty())
                },
                move || {
                    let toggle = disclosure_toggle(
                        move || {
                            let chars = active_live_stream(store)
                                .map(|s| s.reasoning_text.chars().count())
                                .unwrap_or(0);
                            Arc::<str>::from(format!("思考过程（{chars} 字）"))
                        },
                        move || reasoning_expanded.get(),
                    )
                    .on_toggle(move |next| {
                        reasoning_expanded.set_if_changed(next);
                    });

                    let reasoning_body = when(
                        move || reasoning_expanded.get(),
                        move || {
                            widget(
                                ScrollView::new(ScrollAxes::Vertical)
                                    .label("实时思考过程")
                                    .follow_end(true)
                                    .with_layout(|layout| {
                                        layout.width = Some(LengthSpec::Fill);
                                        layout.min_width = Some(LengthSpec::Px(0.0));
                                        layout.min_height = Some(LengthSpec::Px(0.0));
                                        layout.max_height =
                                            Some(LengthSpec::Px(STREAMING_REASONING_MAX_HEIGHT_PX));
                                        layout.allow_shrink = true;
                                    }),
                            )
                            .children(
                                widget({
                                    let mut t = Text::new("")
                                        .role(TypeRole::Hint)
                                        .color(SemanticColorRole::Muted);
                                    {
                                        let layout = t.style.layout_mut();
                                        layout.width = Some(LengthSpec::Fill);
                                        layout.white_space = WhiteSpaceSpec::Normal;
                                    }
                                    t
                                })
                                .value(move || {
                                    active_live_stream(store)
                                        .map(|s| s.reasoning_text)
                                        .unwrap_or_default()
                                }),
                            )
                        },
                    );

                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Xs)
                            .padding_step(SpacingStep::Md, SpacingStep::Sm)
                            .surface(SemanticColorRole::Subtle)
                            .border(SemanticColorRole::BorderSoft, HAIRLINE)
                            .radius(RadiusTier::Sm)
                            .width(LengthSpec::Fill)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((toggle, reasoning_body))
                },
            );

            let reply_text = when(
                move || active_live_stream(store).is_some_and(|s| !s.reply_text.is_empty()),
                move || {
                    let mut style = NodeStyle::default();
                    {
                        let layout = style.layout_mut();
                        layout.width = Some(LengthSpec::Fill);
                        layout.min_width = Some(LengthSpec::Px(0.0));
                    }
                    render_markdown_content(
                        move || {
                            active_live_stream(store)
                                .map(|s| s.reply_text)
                                .unwrap_or_default()
                        },
                        style,
                        Some(store),
                        "streaming",
                    )
                },
            );

            let body = widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Xs)
                    .grow(1.0)
                    .shrink(1.0)
                    .width(LengthSpec::Px(0.0))
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((status_line, live_tools_section, reasoning_block, reply_text));

            bind_target(
                widget(
                    Stack::row(0.0)
                        .align(AlignSpec::Start)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0))
                        .with_layout(|layout| {
                            layout.theme.padding_top =
                                Some(ThemeToken::Space(SpacingStep::Sm).into());
                            layout.theme.padding_bottom =
                                Some(ThemeToken::Space(SpacingStep::Sm).into());
                        }),
                ),
                target_ids::STREAMING_REPLY_ROW,
            )
            .children((rail, body))
        },
    )
}

fn build_conversation_search_bar(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    when(
        move || conv.search_open().get(),
        move || {
            let query_sig = signal(conv.search_query().get_untracked());
            let _sync_query = watch_effect(move || {
                let upstream = conv.search_query().get();
                query_sig.set_if_changed(upstream);
            });
            let input_ref = node_ref();
            if let Some(registry) = use_context::<TargetRegistry>() {
                let mount_reg = registry.clone();
                let mounted: Arc<Mutex<Option<StableNodeId>>> = Arc::new(Mutex::new(None));
                let mount_slot = Arc::clone(&mounted);
                on_mount(move |_| {
                    if let Some(id) = input_ref.get_untracked() {
                        if let Ok(mut guard) = mount_slot.lock() {
                            *guard = Some(id);
                        }
                        mount_reg.register(target_ids::CONVERSATION_SEARCH_INPUT, id);
                    }
                });
                on_cleanup(move || {
                    let id = mounted.lock().ok().and_then(|mut guard| guard.take());
                    if let Some(id) = id {
                        registry.unregister(target_ids::CONVERSATION_SEARCH_INPUT, id);
                    }
                });
            }
            let dispatcher = use_context::<DesktopDispatcher>();
            let submit_dispatcher = dispatcher.clone();
            let input = search_input(query_sig)
                .node_ref(input_ref)
                .placeholder("在当前对话中搜索...")
                .accessible_name("在当前对话中搜索")
                .clear_label("清空搜索")
                .size(ControlSize::Small)
                .on_change(move |next| {
                    if conv.search_query().get_untracked() != next
                        && let Some(disp) = dispatcher.as_ref()
                    {
                        disp.dispatch(ConversationMsg::SetConversationSearchQuery(next).into());
                    }
                })
                .on_submit(move |_| {
                    if let Some(disp) = submit_dispatcher.as_ref() {
                        disp.dispatch(ConversationMsg::NextConversationSearchMatch.into());
                    }
                });

            let input_wrap = widget(
                Stack::row(0.0)
                    .grow(1.0)
                    .shrink(1.0)
                    .width(LengthSpec::Px(0.0))
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(input);

            let count_label = widget(
                Text::new("")
                    .role(TypeRole::Hint)
                    .color(SemanticColorRole::Muted),
            )
            .value(move || {
                let query = conv.search_query().get();
                let matches = conv.search_match_ids().get();
                if query.trim().is_empty() {
                    String::new()
                } else if matches.is_empty() {
                    String::from("无匹配")
                } else {
                    let idx = conv.search_active_index().get() % matches.len();
                    format!("{}/{}", idx + 1, matches.len())
                }
            });

            let prev_btn = bind_target(
                widget(row_action(tabler::CHEVRON_UP, "上一个匹配")).on_cx(
                    |_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ConversationMsg::PrevConversationSearchMatch,
                        ));
                    },
                ),
                target_ids::CONVERSATION_SEARCH_PREV,
            );
            let next_btn = bind_target(
                widget(row_action(tabler::CHEVRON_DOWN, "下一个匹配")).on_cx(
                    |_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ConversationMsg::NextConversationSearchMatch,
                        ));
                    },
                ),
                target_ids::CONVERSATION_SEARCH_NEXT,
            );
            let close_btn = bind_target(
                widget(row_action(tabler::X, "关闭搜索")).on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        ConversationMsg::CloseConversationSearch,
                    ));
                }),
                target_ids::CONVERSATION_SEARCH_CLOSE,
            );

            bind_target(
                widget(
                    Stack::bar(0.0)
                        .gap_step(SpacingStep::Xs)
                        .align(AlignSpec::Center)
                        .padding_step(SpacingStep::Md, SpacingStep::Xs)
                        .surface(SemanticColorRole::Surface)
                        .border(SemanticColorRole::BorderSoft, HAIRLINE)
                        .radius(RadiusTier::Md)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0)),
                ),
                target_ids::CONVERSATION_SEARCH_BAR,
            )
            .children((input_wrap, count_label, prev_btn, next_btn, close_btn))
        },
    )
}

fn build_message_timeline(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let conv = store.conversation();
    let at_bottom = signal(true);
    let scroll_ref = entity_ref::<ScrollView>();
    let list_ref = virtual_list_ref::<u64>();
    let keyed_timeline = conv.timeline_entries().keyed(|row| row.id.clone());
    let _reset_scroll_on_task = watch_effect(move || {
        let _ = shell.active_task_id().get();
        at_bottom.set_if_changed(true);
    });
    let scroll_list_ref = list_ref.clone();
    let _scroll_to_search_match = watch_effect(move || {
        if !conv.search_open().get() {
            return;
        }
        let matches = conv.search_match_ids().get();
        if matches.is_empty() {
            return;
        }
        let idx = conv.search_active_index().get() % matches.len();
        if let Some(target_row_id) = matches.get(idx) {
            let row_key = keyed_timeline.at(target_row_id).id();
            at_bottom.set_if_changed(false);
            scroll_list_ref.scroll_to(&row_key, VirtualAlignment::Center);
        }
    });

    let list = keyed_timeline
        .each_virtual(64.0, build_timeline_row)
        .measured()
        .gap(0.0)
        .list_ref(list_ref)
        .within(scroll_ref.node_ref());

    let timeline_flow = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((list, build_live_streaming_row(store)));

    let scroller = widget(vertical_fill_scroll_gutter("对话时间线").follow_end(true))
        .entity_ref(scroll_ref)
        .bind(move |sv| {
            sv.follow_end = at_bottom.get();
        })
        .on(move |ev: &UserScroll| {
            at_bottom.set_if_changed(ev.at_end);
        })
        .children(timeline_flow);

    let jump_bottom = when(
        move || !at_bottom.get(),
        move || {
            let mut btn = Button::new("回到底部")
                .kind(ButtonKind::Subtle)
                .size(ControlSize::Small)
                .icon(tabler::ARROW_DOWN);
            btn.style = btn
                .style
                .clone()
                .surface(SemanticColorRole::Surface)
                .border(SemanticColorRole::Border, HAIRLINE)
                .radius(RadiusTier::Full);
            widget(Stack::row(0.0).with_layout(|layout| {
                layout.position = PositionSpec::Absolute;
                layout.theme.offset_bottom = Some(ThemeToken::Space(SpacingStep::Md).into());
                layout.theme.offset_right = Some(ThemeToken::Space(SpacingStep::Lg).into());
                layout.z_index = Some(10);
            }))
            .children(bind_target(
                widget(btn).on(move |_: &Activate| {
                    at_bottom.set(true);
                }),
                target_ids::TIMELINE_JUMP_BOTTOM,
            ))
        },
    );

    let timeline_stage = widget(
        Stack::fill_column(0.0)
            .grow(1.0)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0))
            .with_layout(|layout| {
                layout.position = PositionSpec::Relative;
            }),
    )
    .children((scroller, jump_bottom));

    bind_target(
        widget(
            Stack::fill_column(0.0)
                .gap_step(SpacingStep::Xs)
                .grow(1.0)
                .shrink(1.0)
                .min_width(LengthSpec::Px(0.0))
                .min_height(LengthSpec::Px(0.0)),
        ),
        target_ids::TIMELINE,
    )
    .children((build_conversation_search_bar(store), timeline_stage))
}

fn build_approval_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    when(
        move || !conv.approvals().is_empty(),
        move || {
            let header = widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .align(AlignSpec::Center)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    Text::new("待确认操作")
                        .role(TypeRole::Hint)
                        .weight(TextWeight::Semibold)
                        .color(SemanticColorRole::Warning),
                ),
                widget(Stack::spacer()),
                when(
                    move || conv.approvals().len() > 1,
                    move || {
                        bind_target(
                            widget(
                                Button::new("全部批准")
                                    .kind(ButtonKind::Primary)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ConversationMsg::ApproveAllPending,
                                ));
                            }),
                            target_ids::APPROVAL_APPROVE_ALL,
                        )
                    },
                ),
            ));

            widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Md)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                header,
                conv.approvals()
                    .keyed(|item| item.action_id.clone())
                    .each(move |item| {
                        let action_id = item.action_id().get_untracked();
                        let initial_tool = item.tool().get_untracked();

                        let prompt_view = widget(
                            Stack::bar(0.0)
                                .gap_step(SpacingStep::Xs)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            widget(
                                Text::new("请确认是否允许执行此工具操作")
                                    .role(TypeRole::Hint)
                                    .color(SemanticColorRole::Muted),
                            ),
                            widget(Stack::spacer()),
                            status_badge("等待批准")
                                .tone(StatusTone::Warning)
                                .compact(true),
                        ));

                        let detail_scroll = widget(
                            ScrollView::new(ScrollAxes::Vertical)
                                .label("审批详情")
                                .with_layout(|layout| {
                                    layout.width = Some(LengthSpec::Fill);
                                    layout.min_width = Some(LengthSpec::Px(0.0));
                                    layout.min_height = Some(LengthSpec::Px(0.0));
                                    layout.max_height =
                                        Some(LengthSpec::Px(APPROVAL_DETAIL_MAX_HEIGHT_PX));
                                    layout.allow_shrink = true;
                                }),
                        )
                        .children(dynamic(
                            move || item.summary().get(),
                            move |summary_text| {
                                let hunks =
                                    crate::app::turn::parse_unified_diff_to_hunks(summary_text);
                                if hunks.is_empty() {
                                    let formatted = serde_json::from_str::<serde_json::Value>(
                                        summary_text.trim(),
                                    )
                                    .ok()
                                    .and_then(|val| serde_json::to_string_pretty(&val).ok())
                                    .unwrap_or_else(|| summary_text.clone());
                                    widget({
                                        let mut t = Text::new(formatted)
                                            .role(TypeRole::Hint)
                                            .color(SemanticColorRole::Text);
                                        {
                                            let layout = t.style.layout_mut();
                                            layout.width = Some(LengthSpec::Fill);
                                            layout.white_space = WhiteSpaceSpec::Normal;
                                        }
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
                        ));

                        let reason_action_id = action_id.clone();
                        let reason_input = bind_target(
                            text_input()
                                .label("拒绝原因")
                                .placeholder("可选：填写拒绝原因或给代理的调整建议...")
                                .value(move || {
                                    conv.approval_rejection_reasons()
                                        .get()
                                        .get(&reason_action_id)
                                        .cloned()
                                        .unwrap_or_default()
                                })
                                .on_cx({
                                    let action_id = action_id.clone();
                                    move |_, ev: &TextChanged, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                ConversationMsg::SetApprovalRejectionReason {
                                                    action_id: action_id.clone(),
                                                    reason: ev.value.to_string(),
                                                },
                                            ),
                                        );
                                    }
                                }),
                            target_ids::approval_deny_reason_target_id(&action_id),
                        );

                        let detail_body = widget(
                            Stack::column(0.0)
                                .gap_step(SpacingStep::Sm)
                                .padding_step(SpacingStep::Md, SpacingStep::Sm)
                                .surface(SemanticColorRole::Subtle)
                                .border(SemanticColorRole::BorderSoft, HAIRLINE)
                                .radius(RadiusTier::Sm)
                                .width(LengthSpec::Fill)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((detail_scroll, reason_input));

                        let deny_reason_action_id = action_id.clone();
                        let deny_btn = bind_target(
                            widget(
                                Button::new("拒绝")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                let reason = conv
                                    .approval_rejection_reasons()
                                    .get_untracked()
                                    .get(&deny_reason_action_id)
                                    .map(|s| s.trim().to_owned())
                                    .filter(|s| !s.is_empty());
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ConversationMsg::ResolveApprovalWithReason {
                                        session_id: item.session_id().get_untracked(),
                                        turn_id: item.turn_id().get_untracked(),
                                        action_id: item.action_id().get_untracked(),
                                        version: item.version().get_untracked(),
                                        approved: false,
                                        reason,
                                    },
                                ));
                            }),
                            target_ids::approval_deny_target_id(&action_id),
                        );

                        let allow_session_btn = bind_target(
                            widget(
                                Button::new("本会话允许")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ConversationMsg::AllowToolForSession {
                                        session_id: item.session_id().get_untracked(),
                                        turn_id: item.turn_id().get_untracked(),
                                        action_id: item.action_id().get_untracked(),
                                        version: item.version().get_untracked(),
                                        tool: item.tool().get_untracked(),
                                    },
                                ));
                            }),
                            target_ids::approval_allow_session_target_id(&action_id),
                        );

                        let allow_durable_btn = bind_target(
                            widget(
                                Button::new("始终允许此类操作")
                                    .kind(ButtonKind::Text)
                                    .size(ControlSize::Small),
                            )
                            .label(move || {
                                let (cmd_prefix, path_glob) =
                                    crate::app::turn::extract_approval_rule_scope(
                                        &item.tool().get(),
                                        &item.summary().get(),
                                        None,
                                    );
                                match cmd_prefix.or(path_glob) {
                                    Some(scope) => format!("始终允许: {scope}"),
                                    None => String::from("始终允许此类操作"),
                                }
                            })
                            .on_cx(move |_, _: &Activate, cx| {
                                let tool_name = item.tool().get_untracked();
                                let summary = item.summary().get_untracked();
                                let (cmd_prefix, path_glob) =
                                    crate::app::turn::extract_approval_rule_scope(
                                        &tool_name, &summary, None,
                                    );
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ConversationMsg::AllowToolDurablyAndApprove {
                                        session_id: item.session_id().get_untracked(),
                                        turn_id: item.turn_id().get_untracked(),
                                        action_id: item.action_id().get_untracked(),
                                        version: item.version().get_untracked(),
                                        tool: tool_name,
                                        pattern: cmd_prefix.or(path_glob),
                                    },
                                ));
                            }),
                            target_ids::approval_allow_durable_target_id(&action_id),
                        );

                        let approve_btn = bind_target(
                            widget(
                                Button::new("批准")
                                    .kind(ButtonKind::Primary)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ConversationMsg::ResolveApproval {
                                        session_id: item.session_id().get_untracked(),
                                        turn_id: item.turn_id().get_untracked(),
                                        action_id: item.action_id().get_untracked(),
                                        version: item.version().get_untracked(),
                                        approved: true,
                                    },
                                ));
                            }),
                            target_ids::approval_approve_target_id(&action_id),
                        );

                        let actions_bar = widget(
                            Stack::bar(0.0)
                                .gap_step(SpacingStep::Xs)
                                .align(AlignSpec::Center)
                                .justify(JustifySpec::End)
                                .wrap(true)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            deny_btn,
                            allow_session_btn,
                            allow_durable_btn,
                            approve_btn,
                        ));

                        widget(
                            InteractionRequestCard::new(format!("需要审批 · {initial_tool}"))
                                .kind(CardKind::Outlined),
                        )
                        .bind(move |card| {
                            let next_title = format!("需要审批 · {}", item.tool().get());
                            if card.title.as_ref() != next_title {
                                card.title = Arc::from(next_title);
                            }
                        })
                        .slot(prompt_view, |card, id| card.prompt(id))
                        .slot(detail_body, |card, id| card.body(id))
                        .slot(actions_bar, |mut card, id| {
                            card.actions.push(id);
                            card
                        })
                    })
                    .container(widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Md)
                            .min_width(LengthSpec::Px(0.0)),
                    )),
            ))
        },
    )
}

fn build_plan_review_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    when(
        move || !conv.pending_plan_reviews().is_empty(),
        move || {
            conv.pending_plan_reviews()
                .keyed(|plan| plan.interaction_id.clone())
                .each(move |plan| {
                    let interaction_id = plan.interaction_id().get_untracked();
                    let feedback_get_id = interaction_id.clone();
                    let feedback_set_id = interaction_id.clone();
                    let feedback_disabled_id = interaction_id.clone();
                    let cancel_id = interaction_id.clone();
                    let revise_id = interaction_id.clone();
                    let approve_id = interaction_id.clone();
                    let initial_title = plan.title().get_untracked();
                    let initial_card_title = if initial_title.trim().is_empty() {
                        String::from("待确认计划")
                    } else {
                        format!("待确认计划 · {initial_title}")
                    };

                    let steps_view = when(
                        move || !plan.steps().get().is_empty(),
                        move || {
                            widget(
                                Stack::column(0.0)
                                    .gap_step(SpacingStep::Xs)
                                    .padding_step(SpacingStep::Lg, SpacingStep::Md)
                                    .surface(SemanticColorRole::Subtle)
                                    .border(SemanticColorRole::BorderSoft, HAIRLINE)
                                    .radius(RadiusTier::Sm)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children(dynamic(
                                move || plan.steps().get(),
                                |steps| {
                                    widget(
                                        Stack::column(0.0)
                                            .gap_step(SpacingStep::Xs)
                                            .min_width(LengthSpec::Px(0.0)),
                                    )
                                    .with(|step_col| {
                                        for (idx, step) in steps.iter().enumerate() {
                                            let line = if step.detail.trim().is_empty() {
                                                format!("{}. {}", idx + 1, step.title)
                                            } else {
                                                format!(
                                                    "{}. {} — {}",
                                                    idx + 1,
                                                    step.title,
                                                    step.detail
                                                )
                                            };
                                            step_col.add(widget(
                                                Text::new(line)
                                                    .role(TypeRole::Hint)
                                                    .color(SemanticColorRole::Text),
                                            ));
                                        }
                                    })
                                },
                            ))
                        },
                    );

                    let plan_md_view = when(
                        move || !plan.plan_markdown().get().trim().is_empty(),
                        move || {
                            let mut md_style = NodeStyle::default();
                            {
                                let layout = md_style.layout_mut();
                                layout.width = Some(LengthSpec::Fill);
                                layout.min_width = Some(LengthSpec::Px(0.0));
                            }
                            let initial_md = plan.plan_markdown().get_untracked();
                            let mut last_md = initial_md.clone();
                            widget(
                                Stack::fill_column(0.0)
                                    .grow(0.0)
                                    .shrink(1.0)
                                    .width(LengthSpec::Fill)
                                    .min_width(LengthSpec::Px(0.0))
                                    .with_layout(|layout| {
                                        layout.max_height =
                                            Some(LengthSpec::Px(PLAN_PREVIEW_MAX_HEIGHT_PX));
                                    }),
                            )
                            .children(
                                widget(vertical_fill_scroll("计划内容")).children(
                                    widget(NativeMarkdown::parse(&initial_md).style(md_style))
                                        .bind(move |md| {
                                            let next = plan.plan_markdown().get();
                                            if next != last_md {
                                                *md = NativeMarkdown::parse(&next)
                                                    .style(md.style.clone());
                                                last_md = next;
                                            }
                                        })
                                        .on_cx(|_, ev: &RichTextEvent, cx| {
                                            dispatch_markdown_event(ev, cx)
                                        }),
                                ),
                            )
                        },
                    );

                    let risks_view = when(
                        move || !plan.risks().get().is_empty(),
                        move || {
                            widget(
                                Stack::column(0.0)
                                    .gap_step(SpacingStep::Xxs)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
                                widget(
                                    Text::new("注意事项与风险")
                                        .role(TypeRole::Hint)
                                        .weight(TextWeight::Semibold)
                                        .color(SemanticColorRole::Warning),
                                ),
                                dynamic(
                                    move || plan.risks().get(),
                                    |risks| {
                                        widget(
                                            Stack::column(0.0)
                                                .gap_step(SpacingStep::Xxs)
                                                .min_width(LengthSpec::Px(0.0)),
                                        )
                                        .with(|risk_col| {
                                            for risk in risks {
                                                risk_col.add(widget(
                                                    Text::new(format!("• {risk}"))
                                                        .role(TypeRole::Hint)
                                                        .color(SemanticColorRole::Muted),
                                                ));
                                            }
                                        })
                                    },
                                ),
                            ))
                        },
                    );

                    let feedback_submit_id = interaction_id.clone();
                    let feedback_input = widget(
                        FormField::new("计划修改意见")
                            .hint("如需调整计划，请输入修改意见后按回车提交"),
                    )
                    .control(bind_target(
                        text_input()
                            .label("计划修改意见")
                            .placeholder("输入修改意见...")
                            .value(move || {
                                conv.plan_revision_feedbacks()
                                    .get()
                                    .get(&feedback_get_id)
                                    .cloned()
                                    .unwrap_or_default()
                            })
                            .on_cx(move |_, ev: &TextChanged, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ConversationMsg::SetPlanRevisionFeedback {
                                        interaction_id: feedback_set_id.clone(),
                                        value: ev.value.to_string(),
                                    },
                                ));
                            })
                            .on_cx(move |_, _: &TextSubmitted, cx| {
                                let has_feedback = conv
                                    .plan_revision_feedbacks()
                                    .get_untracked()
                                    .get(&feedback_submit_id)
                                    .is_some_and(|value| !value.trim().is_empty());
                                if has_feedback {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        ConversationMsg::RevisePlan {
                                            interaction_id: feedback_submit_id.clone(),
                                        },
                                    ));
                                }
                            }),
                        target_ids::plan_feedback_target_id(&interaction_id),
                    ));

                    let cancel_btn = bind_target(
                        widget(
                            Button::new("取消")
                                .kind(ButtonKind::Text)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ConversationMsg::CancelInteraction {
                                    interaction_id: cancel_id.clone(),
                                },
                            ));
                        }),
                        target_ids::plan_cancel_target_id(&interaction_id),
                    );

                    let revise_btn = bind_target(
                        widget(
                            Button::new("提交修改意见")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .disabled(move || {
                            conv.plan_revision_feedbacks()
                                .get()
                                .get(&feedback_disabled_id)
                                .is_none_or(|value| value.trim().is_empty())
                        })
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ConversationMsg::RevisePlan {
                                    interaction_id: revise_id.clone(),
                                },
                            ));
                        }),
                        target_ids::plan_revise_target_id(&interaction_id),
                    );

                    let approve_btn = bind_target(
                        widget(
                            Button::new("批准并执行")
                                .kind(ButtonKind::Primary)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ConversationMsg::ApprovePlan {
                                    interaction_id: approve_id.clone(),
                                },
                            ));
                        }),
                        target_ids::plan_approve_target_id(&interaction_id),
                    );

                    let actions_bar = widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .justify(JustifySpec::End)
                            .wrap(true)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((cancel_btn, revise_btn, approve_btn));

                    let prompt_view = widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            IconGlyph::new(tabler::LIST_NUMBERS)
                                .size_role(TypeRole::Heading)
                                .role(SemanticColorRole::Accent)
                                .decorative(),
                        ),
                        text(move || {
                            let summary = plan.summary().get();
                            if summary.trim().is_empty() {
                                String::from("请审阅以下执行步骤与风险提示")
                            } else {
                                summary
                            }
                        })
                        .foreground(Some(SemanticColorRole::Muted)),
                        widget(Stack::spacer()),
                        status_badge("待确认计划")
                            .tone(StatusTone::Warning)
                            .compact(true),
                    ));

                    let body_view = widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Sm)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        steps_view,
                        plan_md_view,
                        risks_view,
                        feedback_input,
                    ));

                    widget(InteractionRequestCard::new(initial_card_title).kind(CardKind::Outlined))
                        .bind(move |card| {
                            let next_title = plan.title().get();
                            let card_title = if next_title.trim().is_empty() {
                                String::from("待确认计划")
                            } else {
                                format!("待确认计划 · {next_title}")
                            };
                            if card.title.as_ref() != card_title {
                                card.title = Arc::from(card_title);
                            }
                        })
                        .slot(prompt_view, |card, id| card.prompt(id))
                        .slot(body_view, |card, id| card.body(id))
                        .slot(actions_bar, |mut card, id| {
                            card.actions.push(id);
                            card
                        })
                })
                .container(widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Md)
                        .min_width(LengthSpec::Px(0.0)),
                ))
        },
    )
}

fn build_ask_user_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    when(
        move || !conv.pending_ask_users().is_empty(),
        move || {
            conv.pending_ask_users()
                .keyed(|form| form.interaction_id.clone())
                .each(move |form| {
                    let interaction_id = form.interaction_id().get_untracked();
                    let submit_id = interaction_id.clone();
                    let submit_disabled_id = interaction_id.clone();
                    let cancel_id = interaction_id.clone();
                    let initial_prompt = form.prompt().get_untracked();
                    let prompt_title = if initial_prompt.trim().is_empty() {
                        String::from("需要你的确认")
                    } else {
                        initial_prompt
                    };

                    let prompt_view = widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            IconGlyph::new(tabler::HELP_CIRCLE)
                                .size_role(TypeRole::Heading)
                                .role(SemanticColorRole::Accent)
                                .decorative(),
                        ),
                        widget(
                            Text::new("请回答以下问题后提交")
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Muted),
                        ),
                        widget(Stack::spacer()),
                        status_badge("等待回答")
                            .tone(StatusTone::Info)
                            .compact(true),
                    ));

                    let questions_interaction_id = interaction_id.clone();
                    let questions_col = form
                        .questions()
                        .keyed(|q| q.id.clone())
                        .each(move |q| {
                            let q_id = q.id().get_untracked();
                            let q_title = if q.multi_select().get_untracked() {
                                format!("{}（可多选）", q.question().get_untracked())
                            } else {
                                q.question().get_untracked()
                            };
                            let opt_inter_id = questions_interaction_id.clone();
                            let opt_q_id = q_id.clone();

                            let opts_row = when(
                                move || !q.options().get().is_empty(),
                                move || {
                                    let opt_inter_id = opt_inter_id.clone();
                                    let opt_q_id = opt_q_id.clone();
                                    q.options()
                                        .keyed(|opt| opt.value.clone())
                                        .each(move |opt| {
                                            let opt_val = opt.value().get_untracked();
                                            let key = format!(
                                                "{opt_inter_id}::{opt_q_id}::{opt_val}"
                                            );
                                            let target =
                                                target_ids::ask_user_option_target_id(&key);
                                            let opt_label = opt.label().get_untracked();
                                            let opt_desc = opt.description().get_untracked();
                                            let label = if opt_desc.trim().is_empty() {
                                                opt_label
                                            } else {
                                                format!("{opt_label} · {opt_desc}")
                                            };
                                            let inter_id = opt_inter_id.clone();
                                            let q_id_msg = opt_q_id.clone();
                                            let multi = q.multi_select().get_untracked();

                                            if multi {
                                                let key_checked = key.clone();
                                                bind_target(
                                                    widget(Checkbox::new(label, false))
                                                        .checked(move || {
                                                            conv.ask_user_selected()
                                                                .get()
                                                                .iter()
                                                                .any(|s| s == &key_checked)
                                                        })
                                                        .on_cx(move |_, _: &ToggleChanged, cx| {
                                                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::ToggleAskUserOption {
                                                                    interaction_id: inter_id
                                                                        .clone(),
                                                                    question_id: q_id_msg.clone(),
                                                                    value: opt_val.clone(),
                                                                    multi_select: true,
                                                                }));
                                                        }),
                                                    target,
                                                )
                                                .into_any()
                                            } else {
                                                let key_selected = key.clone();
                                                bind_target(
                                                    widget(
                                                        Chip::new(label)
                                                            .size(ControlSize::Small),
                                                    )
                                                    .selected(move || {
                                                        conv.ask_user_selected()
                                                            .get()
                                                            .iter()
                                                            .any(|s| s == &key_selected)
                                                    })
                                                    .on_cx(move |_, _: &Activate, cx| {
                                                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::ToggleAskUserOption {
                                                                interaction_id: inter_id.clone(),
                                                                question_id: q_id_msg.clone(),
                                                                value: opt_val.clone(),
                                                                multi_select: false,
                                                            }));
                                                    }),
                                                    target,
                                                )
                                                .into_any()
                                            }
                                        })
                                        .container(widget(
                                            Stack::row(0.0)
                                                .gap_step(SpacingStep::Xs)
                                                .wrap(true)
                                                .min_width(LengthSpec::Px(0.0)),
                                        ))
                                },
                            );

                            let free_text_key = format!("{questions_interaction_id}::{q_id}");
                            let free_text_submit_inter_id = questions_interaction_id.clone();
                            let q_free_input = when(
                                move || q.allow_free_text().get(),
                                move || {
                                    let value_key = free_text_key.clone();
                                    let change_key = free_text_key.clone();
                                    let submit_inter_id = free_text_submit_inter_id.clone();
                                    bind_target(
                                        widget(
                                            TextInput::new("")
                                                .accessible_name("补充说明或自定义回答"),
                                        )
                                        .placeholder("输入补充说明或自定义回答（回车提交）...")
                                        .value(move || {
                                            conv.ask_user_free_texts()
                                                .get()
                                                .get(&value_key)
                                                .cloned()
                                                .unwrap_or_default()
                                        })
                                        .on_cx(move |_, ev: &TextChanged, cx| {
                                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::SetAskUserFreeText {
                                                    key: change_key.clone(),
                                                    value: ev.value.to_string(),
                                                }));
                                        })
                                        .on_cx(move |_, _: &TextSubmitted, cx| {
                                            let questions = form.questions().get_untracked();
                                            let selected = conv.ask_user_selected().get_untracked();
                                            let free_texts =
                                                conv.ask_user_free_texts().get_untracked();
                                            let ready = !questions.is_empty()
                                                && questions.iter().all(|qq| {
                                                    let opt_prefix = format!(
                                                        "{submit_inter_id}::{}::",
                                                        qq.id
                                                    );
                                                    let has_opt = selected
                                                        .iter()
                                                        .any(|s| s.starts_with(&opt_prefix));
                                                    let free_key =
                                                        format!("{submit_inter_id}::{}", qq.id);
                                                    let has_free = qq.allow_free_text
                                                        && free_texts
                                                            .get(&free_key)
                                                            .is_some_and(|v| !v.trim().is_empty());
                                                    has_opt || has_free
                                                });
                                            if ready {
                                                cx.dispatch_program_all(
                                                    crate::messages::DesktopMessage::from(
                                                        ConversationMsg::SubmitAskUser {
                                                            interaction_id: submit_inter_id.clone(),
                                                        },
                                                    ),
                                                );
                                            }
                                        }),
                                        target_ids::ask_user_free_text_target_id(&free_text_key),
                                    )
                                },
                            );

                            let control_stack = widget(
                                Stack::column(0.0)
                                    .gap_step(SpacingStep::Xs)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((opts_row, q_free_input));

                            widget(FormField::new(q_title)).control(control_stack)
                        })
                        .container(widget(
                            Stack::column(0.0)
                                .gap_step(SpacingStep::Md)
                                .min_width(LengthSpec::Px(0.0)),
                        ));

                    let questions_scroll = widget(
                        ScrollView::new(ScrollAxes::Vertical)
                            .label("问题列表")
                            .with_layout(|layout| {
                                layout.width = Some(LengthSpec::Fill);
                                layout.min_width = Some(LengthSpec::Px(0.0));
                                layout.min_height = Some(LengthSpec::Px(0.0));
                                layout.max_height = Some(LengthSpec::Px(ASK_USER_BODY_MAX_HEIGHT_PX));
                                layout.allow_shrink = true;
                            }),
                    )
                    .children(questions_col);

                    let cancel_btn = bind_target(
                        widget(
                            Button::new("取消")
                                .kind(ButtonKind::Text)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ConversationMsg::CancelInteraction {
                                    interaction_id: cancel_id.clone(),
                                },
                            ));
                        }),
                        target_ids::ask_user_cancel_target_id(&interaction_id),
                    );

                    let submit_btn = bind_target(
                        widget(
                            Button::new("提交回答")
                                .kind(ButtonKind::Primary)
                                .size(ControlSize::Small),
                        )
                        .disabled(move || {
                            let questions = form.questions().get();
                            if questions.is_empty() {
                                return true;
                            }
                            let selected = conv.ask_user_selected().get();
                            let free_texts = conv.ask_user_free_texts().get();
                            !questions.iter().all(|q| {
                                let opt_prefix = format!("{submit_disabled_id}::{}::", q.id);
                                let has_opt = selected.iter().any(|s| s.starts_with(&opt_prefix));
                                let free_key = format!("{submit_disabled_id}::{}", q.id);
                                let has_free = q.allow_free_text
                                    && free_texts
                                        .get(&free_key)
                                        .is_some_and(|v| !v.trim().is_empty());
                                has_opt || has_free
                            })
                        })
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ConversationMsg::SubmitAskUser {
                                    interaction_id: submit_id.clone(),
                                },
                            ));
                        }),
                        target_ids::ask_user_submit_target_id(&interaction_id),
                    );

                    let actions_bar = widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .justify(JustifySpec::End)
                            .wrap(true)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((cancel_btn, submit_btn));

                    widget(InteractionRequestCard::new(prompt_title).kind(CardKind::Outlined))
                        .bind(move |card| {
                            let next_prompt = form.prompt().get();
                            let next_title = if next_prompt.trim().is_empty() {
                                "需要你的确认"
                            } else {
                                next_prompt.as_str()
                            };
                            if card.title.as_ref() != next_title {
                                card.title = Arc::from(next_title);
                            }
                        })
                        .slot(prompt_view, |card, id| card.prompt(id))
                        .slot(questions_scroll, |card, id| card.body(id))
                        .slot(actions_bar, |mut card, id| {
                            card.actions.push(id);
                            card
                        })
                })
                .container(widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Md)
                        .min_width(LengthSpec::Px(0.0)),
                ))
        },
    )
}

fn active_project_name(store: Store<WorkbenchStore>) -> Option<String> {
    let shell = store.shell();
    let project_id = shell.active_project_id().get();
    if project_id.is_empty() {
        return None;
    }
    shell
        .projects()
        .get()
        .into_iter()
        .find(|row| row.id == project_id)
        .map(|row| row.name)
}

fn mode_icon(mode: LiliaMode) -> Icon {
    match mode {
        LiliaMode::Standard => tabler::MESSAGE_CIRCLE,
        LiliaMode::Code => tabler::CODE,
        LiliaMode::Minimal => tabler::BOLT,
        LiliaMode::Creator => tabler::PALETTE,
    }
}

fn mode_hint_zh(mode: LiliaMode) -> &'static str {
    match mode {
        LiliaMode::Standard => "通用问答与任务推进",
        LiliaMode::Code => "代码、Git 差异与终端工具",
        LiliaMode::Minimal => "轻量快速响应",
        LiliaMode::Creator => "创意策划与内容构建",
    }
}

fn model_chip_label(store: Store<WorkbenchStore>) -> String {
    let conv = store.conversation();
    let override_provider = conv
        .task_provider_override()
        .get()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let override_model = conv
        .task_model_override()
        .get()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    if let Some(model) = override_model {
        return model;
    }
    let shell = store.shell();
    let settings = store.settings();
    if !shell.providers_initialized().get() && !settings.provider_ready().get() {
        return String::from("初始化中...");
    }
    if !settings.provider_ready().get() {
        return String::from("配置模型");
    }
    let providers = settings.providers().get();
    let model = override_provider
        .as_deref()
        .and_then(|pid| providers.iter().find(|p| p.id == pid))
        .or_else(|| providers.iter().find(|provider| provider.is_default))
        .or_else(|| providers.first())
        .map(|provider| provider.model.trim().to_owned())
        .filter(|model| !model.is_empty());
    model.unwrap_or_else(|| String::from("模型就绪"))
}

fn build_quick_action_menu() -> impl IntoView {
    bind_target(
        widget(
            ActionMenu::new()
                .trigger_icon(tabler::PLUS, "附件与会话操作")
                .bare_trigger(true)
                .compact_trigger(true)
                .placement(PopoverPlacement::Top),
        )
        .children((
            bind_target(
                widget(ActionMenuItem::new("添加文件或图片附件").leading(tabler::PAPERCLIP)).on_cx(
                    |_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ConversationMsg::PickComposerAttachments,
                        ));
                    },
                ),
                target_ids::COMPOSER_ATTACH_FILES,
            ),
            bind_target(
                widget(ActionMenuItem::new("粘贴剪贴板图片").leading(tabler::CLIPBOARD)).on_cx(
                    |_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ConversationMsg::PasteClipboardAttachments,
                        ));
                    },
                ),
                target_ids::COMPOSER_PASTE_IMAGE,
            ),
            bind_target(
                widget(ActionMenuItem::new("压缩上下文").leading(tabler::PACKAGE)).on_cx(
                    |_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ConversationMsg::CompactActiveSession,
                        ));
                    },
                ),
                target_ids::COMPOSER_COMPACT,
            ),
            bind_target(
                widget(ActionMenuItem::new("分叉会话").leading(tabler::GIT_BRANCH)).on_cx(
                    |_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ConversationMsg::ForkActiveSession,
                        ));
                    },
                ),
                target_ids::COMPOSER_FORK,
            ),
            bind_target(
                widget(ActionMenuItem::new("导出对话为 Markdown").leading(tabler::DOWNLOAD)).on_cx(
                    |_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ConversationMsg::ExportConversationMarkdown,
                        ));
                    },
                ),
                target_ids::COMPOSER_EXPORT_MARKDOWN,
            ),
        )),
        target_ids::COMPOSER_QUICK_ACTIONS,
    )
}

fn build_mode_picker_menu(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    dynamic(
        move || conv.custom_profiles().get(),
        move |profiles| {
            let profiles = profiles.clone();
            let mut trigger_text = Text::new("")
                .role(TypeRole::Hint)
                .color(SemanticColorRole::Text)
                .truncating();
            {
                let layout = trigger_text.style.layout_mut();
                layout.flex_shrink = Some(1.0);
                layout.min_width = Some(LengthSpec::Px(0.0));
            }
            let trigger_view = widget(
                Stack::row(0.0)
                    .gap_step(SpacingStep::Xxs)
                    .align(AlignSpec::Center)
                    .shrink(1.0)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(trigger_text).value(move || {
                    let active_profile = conv.active_profile_name().get();
                    if active_profile.is_empty() {
                        mode_label_zh(&conv.active_mode().get()).to_owned()
                    } else {
                        active_profile
                    }
                }),
                widget(
                    IconGlyph::new(tabler::CHEVRON_DOWN)
                        .size_role(TypeRole::Hint)
                        .role(SemanticColorRole::Muted)
                        .decorative(),
                ),
            ));
            let mut trigger_style = NodeStyle::default();
            {
                let layout = trigger_style.layout_mut();
                layout.min_width = Some(LengthSpec::Px(0.0));
                layout.flex_shrink = Some(1.0);
            }
            bind_target(
                widget(
                    ActionMenu::new()
                        .bare_trigger(true)
                        .placement(PopoverPlacement::Top)
                        .trigger_style(trigger_style),
                )
                .label(move || {
                    let active_profile = conv.active_profile_name().get();
                    if active_profile.is_empty() {
                        Arc::<str>::from(mode_label_zh(&conv.active_mode().get()))
                    } else {
                        Arc::<str>::from(active_profile)
                    }
                })
                .trigger(trigger_view)
                .with(move |menu| {
                    for mode in LiliaMode::ALL {
                        let action_id = ActionId::new(action_id_for_mode(mode));
                        let mode_id = mode.as_str();
                        let label = mode_label_zh(mode_id);
                        menu.add(bind_target(
                            widget(
                                ActionMenuItem::new(label)
                                    .leading(mode_icon(mode))
                                    .hint(mode_hint_zh(mode)),
                            )
                            .bind(move |item| {
                                let is_selected = conv.active_profile_name().get().is_empty()
                                    && conv.active_mode().get() == mode_id;
                                item.mark = MenuItemMark::Radio(is_selected);
                            })
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ShellMsg::DispatchAction(action_id.clone()),
                                ));
                            }),
                            target_ids::mode_target_id(mode),
                        ));
                    }

                    for profile in &profiles {
                        let profile_name = profile.name.clone();
                        let activate_name = profile_name.clone();
                        let profile_target = target_ids::composer_profile_target_id(&profile_name);
                        let base_label = mode_label_zh(&profile.base_mode);
                        let hint = if profile.instruction_preview.trim().is_empty() {
                            format!("基于{base_label}模式")
                        } else {
                            format!("基于{base_label} · {}", profile.instruction_preview)
                        };
                        menu.add(bind_target(
                            widget(
                                ActionMenuItem::new(profile_name.clone())
                                    .leading(tabler::ADJUSTMENTS)
                                    .hint(hint),
                            )
                            .bind(move |item| {
                                item.mark = MenuItemMark::Radio(
                                    conv.active_profile_name().get() == profile_name,
                                );
                            })
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::ActivateCustomProfile(activate_name.clone()),
                                ));
                            }),
                            profile_target,
                        ));
                    }

                    menu.add(bind_target(
                        widget(ActionMenuItem::new("管理自定义配置...").leading(tabler::SETTINGS))
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::SetAdvancedSubtab("profiles"),
                                ));
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::SelectSettingsSection(SettingsSection::Advanced),
                                ));
                            }),
                        target_ids::COMPOSER_MODE_MANAGE,
                    ));
                }),
                target_ids::COMPOSER_MODE_MENU,
            )
        },
    )
}

fn build_permission_mode_menu(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    let mut trigger_text = Text::new("")
        .role(TypeRole::Hint)
        .color(SemanticColorRole::Muted)
        .truncating();
    {
        let layout = trigger_text.style.layout_mut();
        layout.flex_shrink = Some(1.0);
        layout.min_width = Some(LengthSpec::Px(0.0));
    }
    let trigger_view = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xxs)
            .align(AlignSpec::Center)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            IconGlyph::new(tabler::SHIELD_CHECK)
                .size_role(TypeRole::Hint)
                .role(SemanticColorRole::Muted)
                .decorative(),
        )
        .icon(move || {
            if conv.plan_mode_enabled().get() {
                tabler::LIST_NUMBERS
            } else {
                match conv.permission_mode().get().as_str() {
                    "full" => tabler::SHIELD_BOLT,
                    "bypass" => tabler::BOLT,
                    "read_only" => tabler::EYE,
                    _ => tabler::SHIELD_CHECK,
                }
            }
        }),
        widget(trigger_text).value(move || {
            if conv.plan_mode_enabled().get() {
                String::from("计划模式")
            } else {
                permission_mode_label_zh(&conv.permission_mode().get()).to_owned()
            }
        }),
        widget(
            IconGlyph::new(tabler::CHEVRON_DOWN)
                .size_role(TypeRole::Hint)
                .role(SemanticColorRole::Muted)
                .decorative(),
        ),
    ));

    let mut trigger_style = NodeStyle::default();
    {
        let layout = trigger_style.layout_mut();
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.flex_shrink = Some(1.0);
    }

    const PERMISSION_OPTIONS: [(&str, &str, Icon, &str); 4] = [
        (
            "ask",
            "询问",
            tabler::SHIELD_CHECK,
            "修改文件与执行命令前请求确认",
        ),
        (
            "full",
            "自动编辑",
            tabler::SHIELD_BOLT,
            "自动批准工作区编辑与命令执行",
        ),
        (
            "bypass",
            "全部自动",
            tabler::BOLT,
            "跳过所有工具权限确认，直接执行",
        ),
        (
            "read_only",
            "只读",
            tabler::EYE,
            "仅允许读取分析，禁止修改与执行写入",
        ),
    ];

    bind_target(
        widget(
            ActionMenu::new()
                .bare_trigger(true)
                .placement(PopoverPlacement::Top)
                .trigger_style(trigger_style),
        )
        .label(move || {
            if conv.plan_mode_enabled().get() {
                Arc::<str>::from("执行模式：计划模式")
            } else {
                Arc::<str>::from(format!(
                    "执行模式：{}",
                    permission_mode_label_zh(&conv.permission_mode().get())
                ))
            }
        })
        .trigger(trigger_view)
        .with(move |menu| {
            for (key, label, icon, hint) in PERMISSION_OPTIONS {
                if key == "read_only" {
                    menu.add(bind_target(
                        widget(
                            ActionMenuItem::new("计划模式")
                                .leading(tabler::LIST_NUMBERS)
                                .hint("先只读分析并制定计划，批准后再执行修改"),
                        )
                        .bind(move |item| {
                            item.mark = MenuItemMark::Radio(conv.plan_mode_enabled().get());
                        })
                        .on_cx(move |_, _: &Activate, cx| {
                            if !conv.plan_mode_enabled().get_untracked() {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ConversationMsg::TogglePlanMode,
                                ));
                            }
                        }),
                        target_ids::COMPOSER_PLAN_TOGGLE,
                    ));
                }
                let target = target_ids::composer_permission_target_id(key);
                menu.add(bind_target(
                    widget(ActionMenuItem::new(label).leading(icon).hint(hint))
                        .bind(move |item| {
                            item.mark = MenuItemMark::Radio(
                                !conv.plan_mode_enabled().get()
                                    && conv.permission_mode().get() == key,
                            );
                        })
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ConversationMsg::SetTaskPermissionMode(key.to_owned()),
                            ));
                        }),
                    target,
                ));
            }
        }),
        target_ids::COMPOSER_PERMISSION_MENU,
    )
}

fn build_reasoning_effort_menu(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    let mut trigger_text = Text::new("")
        .role(TypeRole::Hint)
        .color(SemanticColorRole::Muted)
        .truncating();
    {
        let layout = trigger_text.style.layout_mut();
        layout.flex_shrink = Some(1.0);
        layout.min_width = Some(LengthSpec::Px(0.0));
    }
    let effort_label = |key: &str| -> &'static str {
        match key {
            "low" => "思考: 低",
            "medium" => "思考: 中",
            "high" => "思考: 高",
            _ => "思考: 自动",
        }
    };
    let trigger_view = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xxs)
            .align(AlignSpec::Center)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(trigger_text)
            .value(move || effort_label(&conv.task_reasoning_effort().get()).to_owned()),
        widget(
            IconGlyph::new(tabler::CHEVRON_DOWN)
                .size_role(TypeRole::Hint)
                .role(SemanticColorRole::Muted)
                .decorative(),
        ),
    ));
    let mut trigger_style = NodeStyle::default();
    {
        let layout = trigger_style.layout_mut();
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.flex_shrink = Some(1.0);
    }
    const EFFORTS: [(&str, &str, &str); 4] = [
        ("auto", "自动", "按模型与任务复杂度自适应"),
        ("low", "低", "更快响应，轻量推理"),
        ("medium", "中", "平衡响应速度与推理深度"),
        ("high", "高", "深度推理，适合复杂排障与架构设计"),
    ];
    bind_target(
        widget(
            ActionMenu::new()
                .bare_trigger(true)
                .placement(PopoverPlacement::Top)
                .trigger_style(trigger_style),
        )
        .label(move || Arc::<str>::from(effort_label(&conv.task_reasoning_effort().get())))
        .trigger(trigger_view)
        .with(move |menu| {
            for (key, label, hint) in EFFORTS {
                let target = target_ids::composer_reasoning_target_id(key);
                menu.add(bind_target(
                    widget(
                        ActionMenuItem::new(label)
                            .leading(tabler::SPARKLES)
                            .hint(hint),
                    )
                    .bind(move |item| {
                        item.mark = MenuItemMark::Radio(conv.task_reasoning_effort().get() == key);
                    })
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ConversationMsg::SetTaskReasoningEffort(key.to_owned()),
                        ));
                    }),
                    target,
                ));
            }
        }),
        target_ids::COMPOSER_REASONING_MENU,
    )
}

fn build_model_picker_control(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let settings = store.settings();
    let conv = store.conversation();
    dynamic(
        move || {
            (
                shell.providers_initialized().get(),
                settings.providers().get(),
                conv.provider_models().get(),
                conv.task_provider_override().get(),
                conv.task_model_override().get(),
            )
        },
        move |(initialized, providers, provider_models, active_provider_override, active_override)| {
            if providers.is_empty() {
                if !initialized {
                    return widget(
                        Text::new("加载模型...")
                            .role(TypeRole::Hint)
                            .color(SemanticColorRole::Muted),
                    )
                    .into_any();
                }
                bind_target(
                    widget(
                        Button::new("配置模型")
                            .kind(ButtonKind::Warning)
                            .size(ControlSize::Small)
                            .icon(tabler::KEY),
                    )
                    .visible(move || {
                        !conv.timeline_entries().is_empty() || is_active_stream_visible(store)
                    })
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            SettingsMsg::SelectSettingsSection(SettingsSection::Providers),
                        ));
                    }),
                    target_ids::COMPOSER_MODEL_CONFIGURE,
                )
                .into_any()
            } else {
                let mut trigger_text = Text::new("")
                    .role(TypeRole::Hint)
                    .color(SemanticColorRole::Text)
                    .truncating();
                {
                    let layout = trigger_text.style.layout_mut();
                    layout.flex_shrink = Some(1.0);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                }
                let trigger_view = widget(
                    Stack::row(0.0)
                        .gap_step(SpacingStep::Xxs)
                        .align(AlignSpec::Center)
                        .shrink(1.0)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    widget(trigger_text).value(move || model_chip_label(store)),
                    widget(
                        IconGlyph::new(tabler::CHEVRON_DOWN)
                            .size_role(TypeRole::Hint)
                            .role(SemanticColorRole::Muted)
                            .decorative(),
                    ),
                ));
                let mut trigger_style = NodeStyle::default();
                {
                    let layout = trigger_style.layout_mut();
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.flex_shrink = Some(1.0);
                }
                let has_override = active_override
                    .as_deref()
                    .is_some_and(|m| !m.trim().is_empty())
                    || active_provider_override
                        .as_deref()
                        .is_some_and(|p| !p.trim().is_empty());
                bind_target(
                    widget(
                        ActionMenu::new()
                            .bare_trigger(true)
                            .placement(PopoverPlacement::Top)
                            .trigger_style(trigger_style),
                    )
                    .label(move || Arc::<str>::from(model_chip_label(store)))
                    .trigger(trigger_view)
                    .with(|menu| {
                        if has_override {
                            menu.add(
                                widget(
                                    ActionMenuItem::new("恢复全局默认模型")
                                        .leading(tabler::REFRESH)
                                        .hint("清除当前会话的模型覆盖"),
                                )
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        ConversationMsg::SetTaskModelOverride {
                                            provider_id: None,
                                            model: None,
                                        },
                                    ));
                                }),
                            );
                        }
                        for provider in providers {
                            let id = provider.id.clone();
                            let models = provider_models
                                .get(&id)
                                .cloned()
                                .filter(|list| !list.is_empty())
                                .unwrap_or_else(|| vec![provider.model.clone()]);
                            for (idx, model_name) in models.into_iter().enumerate() {
                                let pid = id.clone();
                                let item_target = if idx == 0 {
                                    target_ids::composer_model_item_target_id(&id)
                                } else {
                                    target_ids::composer_model_item_target_id(&format!(
                                        "{id}::{model_name}"
                                    ))
                                };
                                let label = format!("{} · {}", provider.label, model_name);
                                let hint = if idx == 0 {
                                    provider.endpoint.clone()
                                } else {
                                    format!("{}（备选模型）", provider.label)
                                };
                                let provider_selected = match active_provider_override.as_deref() {
                                    Some(pid) if !pid.trim().is_empty() => pid.trim() == provider.id,
                                    _ => provider.is_default,
                                };
                                let is_selected = match active_override.as_deref() {
                                    Some(ov) if !ov.trim().is_empty() => {
                                        provider_selected && ov.trim() == model_name
                                    }
                                    _ => provider_selected && model_name == provider.model,
                                };
                                let model_msg = model_name.clone();
                                menu.add(bind_target(
                                    widget(
                                        ActionMenuItem::new(label).leading(tabler::CPU).hint(hint),
                                    )
                                    .bind(move |item| {
                                        item.mark = MenuItemMark::Radio(is_selected);
                                    })
                                    .on_cx(
                                        move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    ConversationMsg::SetTaskModelOverride {
                                                        provider_id: Some(pid.clone()),
                                                        model: Some(model_msg.clone()),
                                                    },
                                                ),
                                            );
                                        },
                                    ),
                                    item_target,
                                ));
                            }
                        }
                        menu.add(bind_target(
                            widget(
                                ActionMenuItem::new("管理模型服务...").leading(tabler::SETTINGS),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::SelectSettingsSection(SettingsSection::Providers),
                                ));
                            }),
                            target_ids::COMPOSER_MODEL_MANAGE,
                        ));
                    }),
                    target_ids::COMPOSER_MODEL_MENU,
                )
                .into_any()
            }
        },
    )
}

fn attachment_icon(filename: &str, mime_type: &str, is_image: bool) -> (Icon, SemanticColorRole) {
    if is_image || mime_type.starts_with("image/") {
        return (tabler::PHOTO, SemanticColorRole::Accent);
    }
    let ext = filename
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "c" | "cpp" | "h" | "java" | "kt"
        | "json" | "toml" | "yaml" | "yml" | "xml" | "html" | "css" | "sh" | "ps1" | "sql" => {
            (tabler::FILE_CODE, SemanticColorRole::Muted)
        }
        "md" | "txt" | "csv" | "log" | "pdf" => (tabler::FILE_TEXT, SemanticColorRole::Muted),
        _ => (tabler::FILE, SemanticColorRole::Muted),
    }
}

fn build_composer_attachments_row(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    when(
        move || !conv.composer_attachments().is_empty(),
        move || {
            widget(
                Stack::row(0.0)
                    .gap_step(SpacingStep::Xs)
                    .wrap(true)
                    .align(AlignSpec::Center)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(
                conv.composer_attachments()
                    .keyed(|item| item.id.clone())
                    .each(move |item| {
                        let remove_id = item.id().get_untracked();
                        let remove_target =
                            target_ids::composer_attachment_remove_target_id(&remove_id);
                        let path = item.stored_path().get_untracked();
                        let filename = item.filename().get_untracked();
                        let mime_type = item.mime_type().get_untracked();
                        let is_image = item.is_image().get_untracked();
                        let size_text = format_attachment_size(item.size_bytes().get_untracked());
                        let (icon, icon_color) = attachment_icon(&filename, &mime_type, is_image);
                        let dims =
                            match (item.width().get_untracked(), item.height().get_untracked()) {
                                (Some(w), Some(h)) if is_image => format!(" · {w}×{h}"),
                                _ => String::new(),
                            };
                        let label_text = format!("{filename}{dims} · {size_text}");
                        let mut text_widget = Text::new(label_text)
                            .role(TypeRole::Hint)
                            .color(SemanticColorRole::Text)
                            .truncating();
                        text_widget.style.layout_mut().max_width =
                            Some(LengthSpec::Px(ATTACHMENT_CHIP_LABEL_MAX_WIDTH_PX));

                        let thumb_path = path.clone();
                        let preview_path = path.clone();
                        let preview_title = filename.clone();
                        let leading = dynamic(
                            move || {
                                is_image
                                    .then(|| {
                                        conv.composer_attachment_slots()
                                            .get()
                                            .get(&thumb_path)
                                            .cloned()
                                    })
                                    .flatten()
                            },
                            move |slot_opt| {
                                if let Some((slot, _, _)) = slot_opt {
                                    let mut thumb_style =
                                        NodeStyle::default().square(SquareSize::IconButton);
                                    thumb_style.layout_mut().flex_shrink = Some(0.0);
                                    let click_path = preview_path.clone();
                                    let click_title = preview_title.clone();
                                    let tex = GpuTextureView::new(slot.clone())
                                        .with_corner_radius(UI_METRICS.radius_sm)
                                        .style(thumb_style);
                                    widget(HostSurface::from_texture(tex).fit(ContentFit::Cover))
                                        .on_cx(move |_, ev: &HostSurfaceEvent, cx| {
                                            if matches!(
                                                ev,
                                                HostSurfaceEvent::PointerUp {
                                                    button: PointerButton::Primary,
                                                    ..
                                                }
                                            ) {
                                                cx.dispatch_program_all(
                                                    crate::messages::DesktopMessage::from(
                                                        ConversationMsg::OpenAttachmentPreview {
                                                            path: click_path.clone(),
                                                            title: click_title.clone(),
                                                        },
                                                    ),
                                                );
                                            }
                                        })
                                        .into_any()
                                } else {
                                    widget(
                                        IconGlyph::new(icon)
                                            .size_role(TypeRole::Hint)
                                            .role(icon_color)
                                            .decorative(),
                                    )
                                    .into_any()
                                }
                            },
                        );

                        let preview_cond_path = path.clone();
                        let preview_btn_path = path;
                        let preview_btn_title = filename;
                        let preview_btn = when(
                            move || is_image && !preview_cond_path.is_empty(),
                            move || {
                                let p = preview_btn_path.clone();
                                let t = preview_btn_title.clone();
                                widget(
                                    IconButton::tool(tabler::EYE, "预览图片")
                                        .kind(ButtonKind::Text)
                                        .size(ControlSize::Small),
                                )
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                ConversationMsg::OpenAttachmentPreview {
                                                    path: p.clone(),
                                                    title: t.clone(),
                                                },
                                            ),
                                        );
                                    },
                                )
                            },
                        );

                        let remove_btn = bind_target(
                            widget(
                                IconButton::tool(tabler::X, "移除附件")
                                    .kind(ButtonKind::Text)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ConversationMsg::RemoveComposerAttachment(remove_id.clone()),
                                ));
                            }),
                            remove_target,
                        );

                        widget(
                            Stack::row(0.0)
                                .gap_step(SpacingStep::Xs)
                                .align(AlignSpec::Center)
                                .padding_step(SpacingStep::Sm, SpacingStep::Xxs)
                                .surface(SemanticColorRole::Subtle)
                                .border(SemanticColorRole::BorderSoft, HAIRLINE)
                                .radius(RadiusTier::Sm),
                        )
                        .children((
                            leading,
                            widget(text_widget),
                            preview_btn,
                            remove_btn,
                        ))
                    }),
            )
        },
    )
}

fn build_composer_completions(
    source: &Arc<str>,
    selection: TextSelection,
    skills: &[ComposerSkillRow],
    files: &[WorkspaceFileEntryRow],
    mcp_extras: &std::collections::BTreeMap<String, crate::store::McpServerExtra>,
) -> Arc<[TextCompletion]> {
    if selection.anchor != selection.focus {
        return Arc::from([]);
    }
    let caret = selection.focus;
    if caret > source.len() || !source.is_char_boundary(caret) {
        return Arc::from([]);
    }
    let prefix = &source[..caret];
    let mut slash_matches = matching_slash_commands(prefix, skills, 8);
    let mcp_slash = matching_mcp_prompt_commands(prefix, mcp_extras, 4);
    if !mcp_slash.is_empty() {
        if prefix.starts_with("/mcp:") {
            slash_matches = mcp_slash;
        } else {
            slash_matches.extend(mcp_slash);
            slash_matches.truncate(10);
        }
    }
    if !slash_matches.is_empty() {
        let items: Vec<TextCompletion> = slash_matches
            .into_iter()
            .map(|cmd| {
                let needs_trailing_space = matches!(cmd.category.as_str(), "技能" | "MCP");
                let insert_text = if needs_trailing_space {
                    format!("{} ", cmd.command)
                } else {
                    cmd.command.clone()
                };
                let edit = TextCompletionEdit {
                    snippet: None,
                    variables: Default::default(),
                    source: Arc::clone(source),
                    caret,
                    range: 0..caret,
                    text: insert_text,
                    additional: Vec::new(),
                    stops: Vec::new(),
                };
                let mut item = TextCompletion::new(cmd.command, cmd.category);
                item.detail = cmd.description;
                item.edit = Some(edit);
                item
            })
            .collect();
        return Arc::from(items);
    }

    if let Some(mention) = active_mention_query(prefix) {
        let mut items: Vec<TextCompletion> = Vec::new();
        if mention.query.starts_with("mcp:") {
            let mcp_res = match_mcp_resource_mentions(mcp_extras, &mention.query, 8);
            for cand in mcp_res {
                let edit = TextCompletionEdit {
                    snippet: None,
                    variables: Default::default(),
                    source: Arc::clone(source),
                    caret,
                    range: mention.start_byte..caret,
                    text: format!("{} ", crate::composer::format_mention_token(&cand.token)),
                    additional: Vec::new(),
                    stops: Vec::new(),
                };
                let mut item = TextCompletion::new(cand.name, format!("MCP:{}", cand.server_name));
                item.detail = cand.uri;
                item.edit = Some(edit);
                items.push(item);
            }
            if !items.is_empty() {
                return Arc::from(items);
            }
        }
        let candidates = match_workspace_mentions(files, &mention.query, 8);
        if !candidates.is_empty() {
            items.extend(candidates.into_iter().map(|cand| {
                let edit = TextCompletionEdit {
                    snippet: None,
                    variables: Default::default(),
                    source: Arc::clone(source),
                    caret,
                    range: mention.start_byte..caret,
                    text: format!("{} ", crate::composer::format_mention_token(&cand.path)),
                    additional: Vec::new(),
                    stops: Vec::new(),
                };
                let mut item = TextCompletion::new(cand.name, "文件");
                item.detail = if cand.parent_path.is_empty() {
                    cand.path
                } else {
                    cand.parent_path
                };
                item.edit = Some(edit);
                item
            }));
            return Arc::from(items);
        }
    }

    Arc::from([])
}

fn build_queued_prompts_strip(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    when(
        move || !conv.queued_prompts().is_empty(),
        move || {
            bind_target(
                widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Xxs)
                        .padding_step(SpacingStep::Md, SpacingStep::Sm)
                        .surface(SemanticColorRole::Subtle)
                        .border(SemanticColorRole::BorderSoft, HAIRLINE)
                        .radius(RadiusTier::Md)
                        .width(LengthSpec::Percent(100.0))
                        .min_width(LengthSpec::Px(0.0)),
                ),
                target_ids::COMPOSER_QUEUE_STRIP,
            )
            .children(conv.queued_prompts().keyed(|item| item.id.clone()).each(
                |item| {
                    let item_id = item.id().get_untracked();
                    let steer_id = item_id.clone();
                    let edit_id = item_id.clone();
                    let cancel_id = item_id.clone();
                    let steer_target = target_ids::composer_queue_steer_target_id(&item_id);
                    let edit_target = target_ids::composer_queue_edit_target_id(&item_id);
                    let cancel_target = target_ids::composer_queue_cancel_target_id(&item_id);

                    let mut preview_text = Text::new("")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Text)
                        .truncating();
                    {
                        let layout = preview_text.style.layout_mut();
                        layout.flex_grow = Some(1.0);
                        layout.flex_shrink = Some(1.0);
                        layout.min_width = Some(LengthSpec::Px(0.0));
                    }

                    let preview = widget(preview_text).value(move || {
                        let prompt = item.prompt().get();
                        let first_line = prompt
                            .lines()
                            .map(str::trim)
                            .find(|line| !line.is_empty())
                            .unwrap_or("");
                        let att_count = item.attachments().len();
                        match (first_line.is_empty(), att_count) {
                            (true, 0) => String::from("空消息"),
                            (true, n) => format!("{n} 个附件"),
                            (false, 0) => first_line.to_owned(),
                            (false, n) => format!("{first_line} · {n} 个附件"),
                        }
                    });

                    let leading = widget(
                        Stack::row(0.0)
                            .gap_step(SpacingStep::Xxs)
                            .align(AlignSpec::Center)
                            .shrink(0.0),
                    )
                    .children((
                        widget(
                            IconGlyph::new(tabler::CLOCK)
                                .size_role(TypeRole::Hint)
                                .role(SemanticColorRole::Muted)
                                .decorative(),
                        ),
                        widget(
                            Text::new("待发送")
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Muted),
                        ),
                    ));

                    let steer_btn = bind_target(
                        widget(
                            Button::new("立即发送")
                                .kind(ButtonKind::Text)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ConversationMsg::SteerQueuedPrompt(steer_id.clone()),
                            ));
                        }),
                        steer_target,
                    );

                    let edit_btn = bind_target(
                        widget(
                            Button::new("编辑")
                                .kind(ButtonKind::Text)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ConversationMsg::EditQueuedPrompt(edit_id.clone()),
                            ));
                        }),
                        edit_target,
                    );

                    let cancel_btn = bind_target(
                        widget(
                            Button::new("取消")
                                .kind(ButtonKind::Text)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ConversationMsg::CancelQueuedPrompt(cancel_id.clone()),
                            ));
                        }),
                        cancel_target,
                    );

                    let actions = widget(
                        Stack::row(0.0)
                            .gap_step(SpacingStep::Xxs)
                            .align(AlignSpec::Center)
                            .shrink(0.0),
                    )
                    .children((steer_btn, edit_btn, cancel_btn));

                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Sm)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((leading, preview, actions))
                },
            ))
        },
    )
}

fn build_composer_block(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let conv = store.conversation();
    let tools = store.tools();
    let drop_banner = when(
        move || conv.file_drag_hovering().get(),
        move || {
            callout(
                tabler::UPLOAD,
                StatusTone::Info,
                "松开鼠标以添加文件或图片附件",
            )
        },
    );

    let edit_banner = when(
        move || conv.editing_user_turn_index().get().is_some(),
        move || {
            callout(
                tabler::PENCIL,
                StatusTone::Info,
                "正在编辑历史消息，发送后将从此处重新生成",
            )
            .trailing(bind_target(
                widget(
                    Button::new("取消")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        ConversationMsg::CancelEditUserMessage,
                    ));
                }),
                target_ids::COMPOSER_EDIT_CANCEL,
            ))
        },
    );

    let blocking_banner = when(
        move || has_blocking_interaction(store),
        move || {
            callout(
                tabler::ALERT_CIRCLE,
                StatusTone::Warning,
                "请先处理上方待确认项后再发送新消息",
            )
        },
    );

    let background_running_banner = when(
        move || {
            let active_task = shell.active_task_id().get();
            conv.generating_task_ids()
                .get()
                .iter()
                .any(|id| id != &active_task)
        },
        move || {
            let banner_text = {
                let active_task = shell.active_task_id().get_untracked();
                let count = conv
                    .generating_task_ids()
                    .get_untracked()
                    .into_iter()
                    .filter(|id| id != &active_task)
                    .count();
                if count <= 1 {
                    String::from("有会话正在后台生成回复，可在当前会话继续独立对话")
                } else {
                    format!("后台有 {count} 个会话正在生成回复，可在当前会话继续独立对话")
                }
            };
            callout(tabler::LOADER_2, StatusTone::Info, banner_text).trailing(bind_target(
                widget(
                    Button::new("查看运行中会话")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small),
                )
                .on_cx(move |_, _: &Activate, cx| {
                    let active_task = shell.active_task_id().get_untracked();
                    if let Some(target_task) = conv
                        .generating_task_ids()
                        .get_untracked()
                        .into_iter()
                        .find(|id| id != &active_task)
                    {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ShellMsg::SelectTask(target_task),
                        ));
                    }
                }),
                target_ids::COMPOSER_JUMP_RUNNING_TASK,
            ))
        },
    );

    let attachments_row = build_composer_attachments_row(store);

    let initial_prompt = conv.draft_prompt().get_untracked();
    let prompt_area = bind_target(
        widget(flatten_composer_textarea(
            TextArea::new(initial_prompt)
                .accessible_name("任务描述输入框")
                .auto_grow(2, 6)
                .submit_on_enter(true),
        )),
        target_ids::COMPOSER_INPUT,
    )
    .placeholder("向 LiliaCode 描述任务（输入 @ 引用文件，输入 / 使用命令，Ctrl+V 可粘贴图片）...")
    .bind(move |ta| {
        let draft = conv.draft_prompt().get();
        let skills = conv.discovered_skills().get();
        let files = tools.workspace_files().get();
        let mcp_extras = store.settings().mcp_extras().get();
        let (source, selection) = if ta.state.value.as_str() == draft.as_str() {
            (Arc::from(ta.state.value.as_str()), ta.state.selection)
        } else {
            (Arc::from(draft.as_str()), TextSelection::caret(draft.len()))
        };
        ta.completions = build_composer_completions(&source, selection, &skills, &files, &mcp_extras);
    })
    .model(conv.draft_prompt())
    .on_cx(move |_, _: &TextChanged, cx| {
        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
            ConversationMsg::ResetPromptHistoryCursor,
        ));
    })
    .on_cx(move |_, ev: &TextCompletionAccepted, cx| {
        if crate::store::has_blocking_interaction_untracked(store) {
            return;
        }
        // Skills and MCP prompts insert `/<name> ` so the user can supply arguments before submitting.
        if ev.item.label.starts_with('/') && !matches!(ev.item.kind_label.as_str(), "技能" | "MCP") {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                ConversationMsg::ExecuteSlashCommand(ev.item.label.clone()),
            ));
        }
    })
    .on_cx(move |_, _: &TextSubmitted, cx| {
        if !crate::store::has_blocking_interaction_untracked(store) {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                ConversationMsg::SubmitPrompt,
            ));
        }
    });

    let left_controls = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xxs)
            .align(AlignSpec::Center)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        build_quick_action_menu(),
        build_mode_picker_menu(store),
        build_permission_mode_menu(store),
    ));

    let model_chip = build_model_picker_control(store);
    let effort_chip = build_reasoning_effort_menu(store);

    let action_button = dynamic(
        move || is_active_task_generating(store),
        move |generating| {
            if *generating {
                let stop_btn = bind_target(
                    widget(
                        Button::new("停止")
                            .kind(ButtonKind::Danger)
                            .size(ControlSize::Small)
                            .icon(tabler::PLAYER_STOP),
                    )
                    .flex_shrink(0.0),
                    target_ids::COMPOSER_STOP,
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        ConversationMsg::StopGeneration,
                    ));
                });

                let enqueue_btn = bind_target(
                    widget(composer_send_button()).flex_shrink(0.0),
                    target_ids::COMPOSER_SEND,
                )
                .tooltip(move || {
                    Some(Arc::<str>::from(if has_blocking_interaction(store) {
                        "请先处理上方待确认项"
                    } else {
                        "加入待发送队列（当前回复完成后自动发送）"
                    }))
                })
                .disabled(move || {
                    has_blocking_interaction(store)
                        || (conv.draft_prompt().get().trim().is_empty()
                            && conv.composer_attachments().is_empty())
                })
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        ConversationMsg::SubmitPrompt,
                    ));
                });

                widget(
                    Stack::row(0.0)
                        .gap_step(SpacingStep::Xs)
                        .align(AlignSpec::Center)
                        .shrink(0.0),
                )
                .children((stop_btn, enqueue_btn))
                .into_any()
            } else {
                bind_target(
                    widget(composer_send_button()).flex_shrink(0.0),
                    target_ids::COMPOSER_SEND,
                )
                .tooltip(move || {
                    Some(Arc::<str>::from(if has_blocking_interaction(store) {
                        "请先处理上方待确认项"
                    } else {
                        "发送"
                    }))
                })
                .disabled(move || {
                    has_blocking_interaction(store)
                        || (conv.draft_prompt().get().trim().is_empty()
                            && conv.composer_attachments().is_empty())
                })
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        ConversationMsg::SubmitPrompt,
                    ));
                })
                .into_any()
            }
        },
    );

    let right_controls = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((effort_chip, model_chip, action_button));

    let toolbar = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center)
            .justify(JustifySpec::SpaceBetween)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((left_controls, widget(Stack::spacer()), right_controls));

    let card = widget(composer_card())
        .bind(move |card| {
            card.style.border = Some(if conv.file_drag_hovering().get() {
                SemanticColorRole::Accent
            } else {
                SemanticColorRole::BorderSoft
            });
        })
        .children((
            drop_banner,
            edit_banner,
            blocking_banner,
            background_running_banner,
            attachments_row,
            prompt_area,
            toolbar,
        ));

    let queued_strip = build_queued_prompts_strip(store);

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .width(LengthSpec::Percent(100.0))
            .min_width(LengthSpec::Px(0.0))
            .shrink(0.0),
    )
    .children((queued_strip, card, build_composer_status_bar(store)))
}
