use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, callout, dynamic, group_row_on_line, segmented,
    segmented_option, select, settings_group, settings_row, status_badge, switch, tag, text,
    text_input, when, widget,
};
use nana_ui::runtime::{
    Activate, Button, ControlSize, LengthSpec, SegmentedOptionChosen, SelectChanged, SelectOption,
    SemanticColorRole, Stack, StatusTone, TextArea, TextInput,
};
use nana_ui::theme::{SpacingRole, SpacingStep};

use crate::messages::{ConversationMsg, PendingConfirmAction, SettingsMsg, ShellMsg};
use crate::panels::outlined_item_card;
use crate::store::{
    ComposerSkillRowStoreFields, ConversationStoreStoreFields, HookRuleRowStoreFields,
    McpServerRowStoreFields, SettingsStoreStoreFields, UserPluginRowStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};

use super::{
    danger_small_button, is_http_url, is_valid_plugin_id, list_section_column,
    primary_small_button, reactive_tag, scope_label_zh, section_heading, settings_empty_card,
    settings_footer_bar, settings_form_footer, settings_item_header, settings_row_actions_bar,
    settings_section_column, subtle_small_button,
};

fn hook_event_label_zh(event: &str) -> &'static str {
    match event {
        "PreToolUse" | "pre_tool_use" => "工具调用前",
        "PostToolUse" | "post_tool_use" => "工具调用后",
        "PostToolUseFailure" | "post_tool_use_failure" => "工具调用失败",
        "SessionStart" | "session_start" => "会话开始时",
        "TurnEnd" | "turn_end" => "轮次结束时",
        _ => "未知事件",
    }
}

pub(super) fn build_mcp_management_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let list_section = widget(list_section_column()).children((
        section_heading("已配置的 MCP 服务"),
        settings_empty_card(
            move || settings.mcp_servers().is_empty(),
            "暂未配置 MCP 服务",
            "在下方添加本地命令或远程 HTTP 工具服务，保存后立即可在对话中调用。",
        ),
        settings
            .mcp_servers()
            .keyed(|row| format!("{}::{}", row.scope, row.name))
            .each(|row| {
                let name_val = row.name().get_untracked();
                let scope_val = row.scope().get_untracked();
                let toggle_name = name_val.clone();
                let toggle_scope = scope_val.clone();
                let reconnect_name = name_val.clone();
                let edit_name = name_val.clone();
                let edit_scope = scope_val.clone();
                let delete_name = name_val.clone();
                let delete_scope = scope_val.clone();

                let toggle_target =
                    format!("{}{}", target_ids::SETTINGS_MCP_TOGGLE_PREFIX, name_val);
                let reconnect_target =
                    format!("{}{}", target_ids::SETTINGS_MCP_RECONNECT_PREFIX, name_val);
                let edit_target = format!("{}{}", target_ids::SETTINGS_MCP_EDIT_PREFIX, name_val);
                let delete_target =
                    format!("{}{}", target_ids::SETTINGS_MCP_DELETE_PREFIX, name_val);

                widget(outlined_item_card(SpacingStep::Xs)).children((
                    widget(settings_item_header()).children((
                        text(row.name()).foreground(Some(SemanticColorRole::Text)),
                        widget(Stack::spacer()),
                        reactive_tag(move || {
                            let t = row.transport().get();
                            if t.eq_ignore_ascii_case("sse") {
                                String::from("SSE")
                            } else if t.eq_ignore_ascii_case("http") {
                                String::from("远程 HTTP")
                            } else {
                                String::from("本地命令")
                            }
                        }),
                        reactive_tag(move || scope_label_zh(&row.scope().get()).to_owned()),
                        when(move || row.has_auth_token().get(), || tag("已配令牌")),
                        when(move || row.requires_approval().get(), || tag("需确认")),
                        when(
                            move || !row.tool_names().get().is_empty(),
                            move || {
                                status_badge(move || {
                                    Arc::<str>::from(format!(
                                        "{} 个工具",
                                        row.tool_names().get().len()
                                    ))
                                })
                                .tone(StatusTone::Info)
                                .compact(true)
                            },
                        ),
                        status_badge(move || {
                            if !row.enabled().get() {
                                Arc::from("已停用")
                            } else if row.connected().get() {
                                Arc::from("已连接")
                            } else if !row.last_error().get().trim().is_empty() {
                                Arc::from("连接失败")
                            } else {
                                Arc::from("未连接")
                            }
                        })
                        .tone(move || {
                            if !row.enabled().get() {
                                StatusTone::Neutral
                            } else if row.connected().get() {
                                StatusTone::Success
                            } else if !row.last_error().get().trim().is_empty() {
                                StatusTone::Danger
                            } else {
                                StatusTone::Warning
                            }
                        })
                        .compact(true),
                    )),
                    text(row.target_summary()).foreground(Some(SemanticColorRole::Muted)),
                    when(
                        move || row.enabled().get() && !row.last_error().get().trim().is_empty(),
                        move || {
                            callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, move || {
                                row.last_error().get()
                            })
                            .quiet()
                        },
                    ),
                    dynamic(
                        move || row.tool_names().get(),
                        |tools| {
                            if tools.is_empty() {
                                return ().into_any();
                            }
                            let display_tools: Vec<String> =
                                tools.iter().take(12).cloned().collect();
                            let overflow = tools.len().saturating_sub(display_tools.len());
                            widget(
                                Stack::row(0.0)
                                    .gap_step(SpacingStep::Xs)
                                    .wrap(true)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .with(move |container| {
                                for name in display_tools {
                                    container.add(tag(name));
                                }
                                if overflow > 0 {
                                    container.add(tag(format!("+{overflow} 个工具")));
                                }
                            })
                            .into_any()
                        },
                    ),
                    widget(settings_row_actions_bar()).children((
                        when(
                            move || row.enabled().get(),
                            move || {
                                let reconnect_name = reconnect_name.clone();
                                bind_target_dynamic(
                                    widget(
                                        Button::new("")
                                            .kind(ButtonKind::Subtle)
                                            .size(ControlSize::Small),
                                    )
                                    .label(move || {
                                        if row.connected().get() {
                                            String::from("重连")
                                        } else {
                                            String::from("连接")
                                        }
                                    }),
                                    reconnect_target.clone(),
                                )
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                SettingsMsg::ReconnectMcpServer(
                                                    reconnect_name.clone(),
                                                ),
                                            ),
                                        );
                                    },
                                )
                            },
                        ),
                        bind_target_dynamic(
                            widget(
                                Button::new("")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .label(move || {
                                if row.enabled().get() {
                                    String::from("停用")
                                } else {
                                    String::from("启用")
                                }
                            }),
                            toggle_target,
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::ToggleMcpServer {
                                    name: toggle_name.clone(),
                                    scope: toggle_scope.clone(),
                                    enabled: !row.enabled().get_untracked(),
                                },
                            ));
                        }),
                        bind_target_dynamic(subtle_small_button("编辑"), edit_target).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::EditMcpServer {
                                        name: edit_name.clone(),
                                        scope: edit_scope.clone(),
                                    },
                                ));
                            },
                        ),
                        bind_target_dynamic(danger_small_button("删除"), delete_target).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ShellMsg::RequestConfirm(
                                        PendingConfirmAction::DeleteMcpServer {
                                            name: delete_name.clone(),
                                            scope: delete_scope.clone(),
                                        },
                                    ),
                                ));
                            },
                        ),
                    )),
                ))
            }),
    ));

    let form_card =
        dynamic(
            move || !settings.draft_mcp_editing_name().get().trim().is_empty(),
            move |is_editing| {
                let is_editing = *is_editing;
                let scope_pills = bind_target(
                    segmented().label("配置作用域").children((
                        segmented_option("全局")
                            .selected(move || settings.draft_mcp_scope().get() != "project")
                            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::SetDraftMcpScope("global"),
                                ));
                            }),
                        segmented_option("当前项目")
                            .selected(move || settings.draft_mcp_scope().get() == "project")
                            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::SetDraftMcpScope("project"),
                                ));
                            }),
                    )),
                    target_ids::SETTINGS_MCP_SCOPE,
                );
                let transport_pills = bind_target(
                    segmented().label("传输协议").children((
                        segmented_option("本地命令")
                            .selected(move || {
                                !matches!(
                                    settings.draft_mcp_transport().get().as_str(),
                                    "http" | "sse"
                                )
                            })
                            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::SetDraftMcpTransport("stdio"),
                                ));
                            }),
                        segmented_option("远程 HTTP")
                            .selected(move || settings.draft_mcp_transport().get() == "http")
                            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::SetDraftMcpTransport("http"),
                                ));
                            }),
                        segmented_option("SSE")
                            .selected(move || settings.draft_mcp_transport().get() == "sse")
                            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::SetDraftMcpTransport("sse"),
                                ));
                            }),
                    )),
                    target_ids::SETTINGS_MCP_TRANSPORT,
                );

                settings_group(
                    Some(String::from(if is_editing {
                        "编辑 MCP 服务"
                    } else {
                        "新增 MCP 服务"
                    })),
                    vec![
                    group_row_on_line(
                        settings_row("服务名称").stacked(true).control(bind_target(
                            text_input()
                                .placeholder("服务名称（如 filesystem）")
                                .model(settings.draft_mcp_name()),
                            target_ids::SETTINGS_MCP_NAME,
                        )),
                    ),
                    group_row_on_line(settings_row("配置作用域").control(scope_pills)),
                    group_row_on_line(settings_row("传输协议").control(transport_pills)),
                    group_row_on_line(
                        settings_row("启动命令").stacked(true).control(bind_target(
                            text_input()
                                .placeholder("可执行命令（如 npx 或 uvx）")
                                .model(settings.draft_mcp_command()),
                            target_ids::SETTINGS_MCP_COMMAND,
                        )),
                    )
                    .visible(move || {
                        !matches!(settings.draft_mcp_transport().get().as_str(), "http" | "sse")
                    }),
                    group_row_on_line(
                        settings_row("命令参数（可选）")
                            .hint("支持引号包裹含空格路径，如 \"C:\\Program Files\\tool\\app.exe\"")
                            .stacked(true)
                            .control(bind_target(
                            text_input()
                                .placeholder(
                                    "如 -y @modelcontextprotocol/server-filesystem .",
                                )
                                .model(settings.draft_mcp_args()),
                            target_ids::SETTINGS_MCP_ARGS,
                        )),
                    )
                    .visible(move || {
                        !matches!(settings.draft_mcp_transport().get().as_str(), "http" | "sse")
                    }),
                    group_row_on_line(
                        settings_row("工作目录（可选）")
                            .stacked(true)
                            .control(bind_target(
                                text_input()
                                    .placeholder("留空则继承当前工作区目录")
                                    .model(settings.draft_mcp_cwd()),
                                target_ids::SETTINGS_MCP_CWD,
                            )),
                    )
                    .visible(move || {
                        !matches!(settings.draft_mcp_transport().get().as_str(), "http" | "sse")
                    }),
                    group_row_on_line(
                        settings_row("环境变量（可选，每行 KEY=VALUE）")
                            .stacked(true)
                            .control(bind_target(
                                widget(TextArea::new("").auto_grow(2, 4))
                                    .placeholder("例如：NODE_ENV=production")
                                    .model(settings.draft_mcp_env()),
                                target_ids::SETTINGS_MCP_ENV,
                            )),
                    )
                    .visible(move || {
                        !matches!(settings.draft_mcp_transport().get().as_str(), "http" | "sse")
                    }),
                    group_row_on_line(
                        settings_row("服务地址")
                            .stacked(true)
                            .error(move || {
                                if !matches!(
                                    settings.draft_mcp_transport().get().as_str(),
                                    "http" | "sse"
                                ) {
                                    return None;
                                }
                                let raw = settings.draft_mcp_url().get();
                                let trimmed = raw.trim();
                                (!trimmed.is_empty() && !is_http_url(trimmed))
                                    .then(|| Arc::from("服务地址必须以 http:// 或 https:// 开头"))
                            })
                            .control(bind_target(
                                text_input()
                                    .placeholder("如 https://mcp.example.com/sse")
                                    .model(settings.draft_mcp_url()),
                                target_ids::SETTINGS_MCP_URL,
                            )),
                    )
                    .visible(move || {
                        matches!(settings.draft_mcp_transport().get().as_str(), "http" | "sse")
                    }),
                    group_row_on_line(
                        settings_row("自定义请求头（可选，每行 Key: Value）")
                            .stacked(true)
                            .control(bind_target(
                                widget(TextArea::new("").auto_grow(2, 4))
                                    .placeholder("例如：X-Workspace: default")
                                    .model(settings.draft_mcp_headers()),
                                target_ids::SETTINGS_MCP_HEADERS,
                            )),
                    )
                    .visible(move || {
                        matches!(settings.draft_mcp_transport().get().as_str(), "http" | "sse")
                    }),
                    group_row_on_line(
                        settings_row("认证令牌（可选）")
                            .hint("写入系统钥匙串，留空则保留现有令牌")
                            .stacked(true)
                            .control(bind_target(
                                widget(TextInput::new("").secure(true))
                                    .placeholder("输入认证令牌（可选）")
                                    .model(settings.draft_mcp_auth_token()),
                                target_ids::SETTINGS_MCP_AUTH_TOKEN,
                            )),
                    )
                    .visible(move || {
                        matches!(settings.draft_mcp_transport().get().as_str(), "http" | "sse")
                    }),
                    group_row_on_line(settings_row("调用前需用户确认").control(bind_target(
                        switch("").model(settings.draft_mcp_requires_approval()),
                        target_ids::SETTINGS_MCP_REQUIRES_APPROVAL,
                    ))),
                ],
                )
                .footer(settings_form_footer(
                    is_editing,
                    target_ids::SETTINGS_MCP_CANCEL_EDIT,
                    || SettingsMsg::CancelEditMcpServer.into(),
                    target_ids::SETTINGS_MCP_SAVE,
                    "保存 MCP 服务",
                    move || {
                        let name = settings.draft_mcp_name().get();
                        if name.trim().is_empty() {
                            return true;
                        }
                        if matches!(
                            settings.draft_mcp_transport().get().as_str(),
                            "http" | "sse"
                        ) {
                            !is_http_url(&settings.draft_mcp_url().get())
                        } else {
                            settings.draft_mcp_command().get().trim().is_empty()
                        }
                    },
                    || SettingsMsg::SaveMcpServer.into(),
                ))
            },
        );

    widget(settings_section_column()).children((list_section, form_card))
}

pub(super) fn build_skills_management_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    let settings = store.settings();
    let list_section = widget(list_section_column()).children((
        section_heading("已发现的技能"),
        settings_empty_card(
            move || conv.discovered_skills().is_empty(),
            "暂未发现可用技能",
            "在下方创建全局技能后，即可在对话输入框中通过 `/` 快捷调用。",
        ),
        conv.discovered_skills()
            .keyed(|skill| format!("{}::{}", skill.source, skill.name))
            .each(|skill| {
                let name_val = skill.name().get_untracked();
                let source_val = skill.source().get_untracked();
                let use_name = name_val.clone();
                let preview_name = name_val.clone();
                let preview_source = source_val.clone();
                let edit_name = name_val.clone();
                let delete_name = name_val.clone();

                let use_target = format!("{}{}", target_ids::SETTINGS_SKILL_USE_PREFIX, name_val);
                let preview_target = format!("lilia.settings.skill.preview.{name_val}");
                let edit_target = format!("{}{}", target_ids::SETTINGS_SKILL_EDIT_PREFIX, name_val);
                let delete_target =
                    format!("{}{}", target_ids::SETTINGS_SKILL_DELETE_PREFIX, name_val);

                widget(outlined_item_card(SpacingStep::Xs)).children((
                    widget(settings_item_header()).children((
                        text(move || format!("/{}", skill.name().get()))
                            .foreground(Some(SemanticColorRole::Text)),
                        widget(Stack::spacer()),
                        reactive_tag(move || format!("{}技能", skill.source().get())),
                    )),
                    when(
                        move || !skill.description().get().is_empty(),
                        move || {
                            text(skill.description()).foreground(Some(SemanticColorRole::Muted))
                        },
                    ),
                    widget(settings_row_actions_bar()).children((
                        bind_target_dynamic(subtle_small_button("在对话中使用"), use_target).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ConversationMsg::UseSkillInComposer(use_name.clone()),
                                ));
                            },
                        ),
                        {
                            let preview_name = preview_name.clone();
                            let preview_source = preview_source.clone();
                            bind_target_dynamic(
                                subtle_small_button("查看内容"),
                                preview_target.clone(),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::PreviewSkill {
                                        name: preview_name.clone(),
                                        source: preview_source.clone(),
                                    },
                                ));
                            })
                        },
                        when(
                            move || matches!(skill.source().get().as_str(), "全局" | "工作区"),
                            move || {
                                let edit_name = edit_name.clone();
                                let edit_source = source_val.clone();
                                let delete_name = delete_name.clone();
                                widget(Stack::row(0.0).gap_step(SpacingRole::Buttons).wrap(true))
                                    .children((
                                        bind_target_dynamic(
                                            subtle_small_button("编辑"),
                                            edit_target.clone(),
                                        )
                                        .on_cx(
                                            move |_, _: &Activate, cx| {
                                                cx.dispatch_program_all(
                                                    crate::messages::DesktopMessage::from(
                                                        SettingsMsg::EditSkill {
                                                            name: edit_name.clone(),
                                                            source: edit_source.clone(),
                                                        },
                                                    ),
                                                );
                                            },
                                        ),
                                        bind_target_dynamic(
                                            danger_small_button("删除"),
                                            delete_target.clone(),
                                        )
                                        .on_cx(
                                            move |_, _: &Activate, cx| {
                                                cx.dispatch_program_all(
                                                    crate::messages::DesktopMessage::from(
                                                        ShellMsg::RequestConfirm(
                                                            PendingConfirmAction::DeleteGlobalSkill(
                                                                delete_name.clone(),
                                                            ),
                                                        ),
                                                    ),
                                                );
                                            },
                                        ),
                                    ))
                            },
                        ),
                    )),
                ))
            }),
    ));

    let form_card = dynamic(
        move || !settings.draft_editing_skill_name().get().trim().is_empty(),
        move |is_editing| {
            let is_editing = *is_editing;
            let scope_pills = bind_target(
                segmented().label("技能作用域").children((
                    segmented_option("全局")
                        .selected(move || settings.draft_skill_scope().get() != "workspace")
                        .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::SetDraftSkillScope("global"),
                            ));
                        }),
                    segmented_option("工作区")
                        .selected(move || settings.draft_skill_scope().get() == "workspace")
                        .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::SetDraftSkillScope("workspace"),
                            ));
                        }),
                )),
                target_ids::SETTINGS_SKILL_SCOPE,
            );
            settings_group(
                Some(String::from(if is_editing {
                    "编辑技能"
                } else {
                    "新增技能"
                })),
                vec![
                    group_row_on_line(settings_row("技能作用域").control(scope_pills)),
                    group_row_on_line(
                        settings_row("技能名称")
                            .stacked(true)
                            .error(move || {
                                let raw = settings.draft_skill_name().get();
                                let trimmed = raw.trim();
                                (!trimmed.is_empty()
                                    && (trimmed.contains('/')
                                        || trimmed.contains('\\')
                                        || trimmed.contains(char::is_whitespace)))
                                .then(|| Arc::from("技能名称不能包含空白或路径分隔符"))
                            })
                            .control(bind_target(
                                text_input()
                                    .placeholder("英文短名称（如 code-review）")
                                    .model(settings.draft_skill_name()),
                                target_ids::SETTINGS_SKILL_NAME,
                            )),
                    ),
                    group_row_on_line(
                        settings_row("技能描述").stacked(true).control(bind_target(
                            text_input()
                                .placeholder("简短说明技能用途")
                                .model(settings.draft_skill_description()),
                            target_ids::SETTINGS_SKILL_DESCRIPTION,
                        )),
                    ),
                    group_row_on_line(
                        settings_row("技能提示词正文")
                            .stacked(true)
                            .control(bind_target(
                                widget(TextArea::new("").auto_grow(3, 6))
                                    .placeholder("输入触发该技能时注入的指令正文")
                                    .model(settings.draft_skill_body()),
                                target_ids::SETTINGS_SKILL_BODY,
                            )),
                    ),
                ],
            )
            .footer(settings_form_footer(
                is_editing,
                target_ids::SETTINGS_SKILL_CANCEL_EDIT,
                || SettingsMsg::CancelEditGlobalSkill.into(),
                target_ids::SETTINGS_SKILL_SAVE,
                "保存技能",
                move || {
                    let name = settings.draft_skill_name().get();
                    let trimmed = name.trim();
                    trimmed.is_empty()
                        || trimmed.contains('/')
                        || trimmed.contains('\\')
                        || trimmed.contains(char::is_whitespace)
                        || settings.draft_skill_body().get().trim().is_empty()
                },
                || SettingsMsg::CreateGlobalSkill.into(),
            ))
        },
    );

    let preview_card = when(
        move || !settings.preview_skill_name().get().trim().is_empty(),
        move || {
            widget(outlined_item_card(SpacingStep::Sm)).children((
                widget(settings_item_header()).children((
                    text(move || format!("技能内容预览：/{}", settings.preview_skill_name().get()))
                        .foreground(Some(SemanticColorRole::Text)),
                    widget(Stack::spacer()),
                    reactive_tag(move || {
                        format!("{}技能（只读）", settings.preview_skill_source().get())
                    }),
                )),
                when(
                    move || !settings.preview_skill_description().get().trim().is_empty(),
                    move || {
                        text(settings.preview_skill_description())
                            .foreground(Some(SemanticColorRole::Muted))
                    },
                ),
                widget(
                    TextArea::new("")
                        .read_only(true)
                        .auto_grow(4, 10)
                        .accessible_name("技能提示词只读预览"),
                )
                .value(settings.preview_skill_body()),
                widget(settings_footer_bar()).children((
                    subtle_small_button("在对话中使用").on_cx(move |_, _: &Activate, cx| {
                        let name = settings.preview_skill_name().get_untracked();
                        if !name.trim().is_empty() {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ConversationMsg::UseSkillInComposer(name),
                            ));
                        }
                    }),
                    bind_target_dynamic(
                        subtle_small_button("关闭预览"),
                        String::from("lilia.settings.skill.preview-close"),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            SettingsMsg::CloseSkillPreview,
                        ));
                    }),
                )),
            ))
        },
    );

    widget(settings_section_column()).children((list_section, preview_card, form_card))
}

pub(super) fn build_hooks_management_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let list_section = widget(list_section_column()).children((
        section_heading("已配置的钩子规则"),
        settings_empty_card(
            move || settings.hook_rules().is_empty(),
            "暂无钩子规则",
            "可在下方添加在工具调用或对话生命周期节点自动执行的脚本规则。",
        ),
        settings
            .hook_rules()
            .keyed(|rule| format!("{}::{}", rule.scope, rule.id))
            .each(|rule| {
                let id_val = rule.id().get_untracked();
                let scope_val = rule.scope().get_untracked();
                let toggle_id = id_val.clone();
                let toggle_scope = scope_val.clone();
                let edit_id = id_val.clone();
                let edit_scope = scope_val.clone();
                let delete_id = id_val.clone();
                let delete_scope = scope_val.clone();

                let toggle_target =
                    format!("{}{}", target_ids::SETTINGS_HOOK_TOGGLE_PREFIX, id_val);
                let edit_target = format!("{}{}", target_ids::SETTINGS_HOOK_EDIT_PREFIX, id_val);
                let delete_target =
                    format!("{}{}", target_ids::SETTINGS_HOOK_DELETE_PREFIX, id_val);

                widget(outlined_item_card(SpacingStep::Xs)).children((
                    widget(settings_item_header()).children((
                        text(rule.id()).foreground(Some(SemanticColorRole::Text)),
                        widget(Stack::spacer()),
                        reactive_tag(move || hook_event_label_zh(&rule.event().get()).to_owned()),
                        reactive_tag(move || scope_label_zh(&rule.scope().get()).to_owned()),
                        status_badge(move || {
                            if rule.enabled().get() {
                                Arc::from("已启用")
                            } else {
                                Arc::from("已停用")
                            }
                        })
                        .tone(move || {
                            if rule.enabled().get() {
                                StatusTone::Success
                            } else {
                                StatusTone::Neutral
                            }
                        })
                        .compact(true),
                    )),
                    text(move || {
                        let args = rule.args_text().get();
                        if args.is_empty() {
                            format!(
                                "匹配：{} · 命令：{}",
                                rule.matcher().get(),
                                rule.command().get()
                            )
                        } else {
                            format!(
                                "匹配：{} · 命令：{} {}",
                                rule.matcher().get(),
                                rule.command().get(),
                                args
                            )
                        }
                    })
                    .foreground(Some(SemanticColorRole::Muted)),
                    widget(settings_row_actions_bar()).children((
                        bind_target_dynamic(
                            widget(
                                Button::new("")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .label(move || {
                                if rule.enabled().get() {
                                    String::from("停用")
                                } else {
                                    String::from("启用")
                                }
                            }),
                            toggle_target,
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::ToggleHookRule {
                                    id: toggle_id.clone(),
                                    scope: toggle_scope.clone(),
                                    enabled: !rule.enabled().get_untracked(),
                                },
                            ));
                        }),
                        bind_target_dynamic(subtle_small_button("编辑"), edit_target).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::EditHookRule {
                                        id: edit_id.clone(),
                                        scope: edit_scope.clone(),
                                    },
                                ));
                            },
                        ),
                        bind_target_dynamic(danger_small_button("删除"), delete_target).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ShellMsg::RequestConfirm(
                                        PendingConfirmAction::DeleteHookRule {
                                            id: delete_id.clone(),
                                            scope: delete_scope.clone(),
                                        },
                                    ),
                                ));
                            },
                        ),
                    )),
                ))
            }),
    ));

    let form_card = dynamic(
        move || !settings.draft_editing_hook_id().get().trim().is_empty(),
        move |is_editing| {
            let is_editing = *is_editing;
            let scope_pills = bind_target(
                segmented().label("钩子作用域").children((
                    segmented_option("全局")
                        .selected(move || settings.draft_hook_scope().get() != "project")
                        .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::SetDraftHookScope("global"),
                            ));
                        }),
                    segmented_option("当前项目")
                        .selected(move || settings.draft_hook_scope().get() == "project")
                        .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::SetDraftHookScope("project"),
                            ));
                        }),
                )),
                target_ids::SETTINGS_HOOK_SCOPE,
            );
            let event_select = bind_target(
                select()
                    .label("触发事件")
                    .options(vec![
                        SelectOption::new("PreToolUse", "工具调用前"),
                        SelectOption::new("PostToolUse", "工具调用后"),
                        SelectOption::new("PostToolUseFailure", "工具调用失败"),
                        SelectOption::new("SessionStart", "会话开始时"),
                        SelectOption::new("TurnEnd", "轮次结束时"),
                    ])
                    .value(move || Some(Arc::from(settings.draft_hook_event().get())))
                    .on_cx(|_, event: &SelectChanged, cx| {
                        let static_ev = match event.value.as_ref() {
                            "PostToolUse" => "PostToolUse",
                            "PostToolUseFailure" => "PostToolUseFailure",
                            "SessionStart" => "SessionStart",
                            "TurnEnd" => "TurnEnd",
                            _ => "PreToolUse",
                        };
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            SettingsMsg::SetDraftHookEvent(static_ev),
                        ));
                    }),
                target_ids::SETTINGS_HOOK_EVENT,
            );

            settings_group(
                Some(String::from(if is_editing {
                    "编辑钩子规则"
                } else {
                    "新增钩子规则"
                })),
                vec![
                    group_row_on_line(settings_row("配置作用域").control(scope_pills)),
                    group_row_on_line(
                        settings_row("规则标识").stacked(true).control(bind_target(
                            text_input()
                                .placeholder("规则标识（如 block-force-push）")
                                .model(settings.draft_hook_id()),
                            target_ids::SETTINGS_HOOK_ID,
                        )),
                    ),
                    group_row_on_line(settings_row("触发事件").control(event_select)),
                    group_row_on_line(
                        settings_row("工具匹配规则")
                            .stacked(true)
                            .control(bind_target(
                                text_input()
                                    .placeholder("如 terminal.* 或 *")
                                    .model(settings.draft_hook_matcher()),
                                target_ids::SETTINGS_HOOK_MATCHER,
                            )),
                    ),
                    group_row_on_line(
                        settings_row("执行命令").stacked(true).control(bind_target(
                            text_input()
                                .placeholder("如 python 或脚本路径")
                                .model(settings.draft_hook_command()),
                            target_ids::SETTINGS_HOOK_COMMAND,
                        )),
                    ),
                    group_row_on_line(
                        settings_row("命令参数（可选）")
                            .stacked(true)
                            .control(bind_target(
                                text_input()
                                    .placeholder("空格分隔参数（可选）")
                                    .model(settings.draft_hook_args()),
                                target_ids::SETTINGS_HOOK_ARGS,
                            )),
                    ),
                ],
            )
            .footer(settings_form_footer(
                is_editing,
                target_ids::SETTINGS_HOOK_CANCEL_EDIT,
                || SettingsMsg::CancelEditHookRule.into(),
                target_ids::SETTINGS_HOOK_SAVE,
                "保存钩子规则",
                move || {
                    settings.draft_hook_id().get().trim().is_empty()
                        || settings.draft_hook_command().get().trim().is_empty()
                },
                || SettingsMsg::SaveHookRule.into(),
            ))
        },
    );

    widget(settings_section_column()).children((list_section, form_card))
}

pub(super) fn build_extensions_management_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let kind_pills = bind_target(
        segmented().label("运行方式").children((
            segmented_option("独立进程")
                .selected(move || settings.draft_plugin_kind().get() != "rust_crate")
                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        SettingsMsg::SetDraftPluginKind("process"),
                    ));
                }),
            segmented_option("原生模块")
                .selected(move || settings.draft_plugin_kind().get() == "rust_crate")
                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        SettingsMsg::SetDraftPluginKind("rust_crate"),
                    ));
                }),
        )),
        target_ids::PLUGINS_KIND,
    );

    let scaffold_card = settings_group(
        Some(String::from("创建本地扩展")),
        vec![
            group_row_on_line(
                settings_row("扩展标识")
                    .hint("2~48 个字符，支持小写字母、数字、连字符和下划线")
                    .stacked(true)
                    .error(move || {
                        let raw = settings.draft_plugin_id().get();
                        let trimmed = raw.trim();
                        (!trimmed.is_empty() && !is_valid_plugin_id(trimmed))
                            .then(|| Arc::from("扩展标识需为 2~48 位小写字母、数字、- 或 _"))
                    })
                    .control(bind_target(
                        text_input()
                            .placeholder("如 my-custom-tool")
                            .model(settings.draft_plugin_id()),
                        target_ids::PLUGINS_ID,
                    )),
            ),
            group_row_on_line(
                settings_row("扩展名称").stacked(true).control(bind_target(
                    text_input()
                        .placeholder("扩展显示名称")
                        .model(settings.draft_plugin_name()),
                    target_ids::PLUGINS_NAME,
                )),
            ),
            group_row_on_line(
                settings_row("扩展描述（可选）")
                    .stacked(true)
                    .control(bind_target(
                        text_input()
                            .placeholder("简要描述该扩展提供的能力")
                            .model(settings.draft_plugin_description()),
                        target_ids::PLUGINS_DESCRIPTION,
                    )),
            ),
            group_row_on_line(settings_row("运行方式").control(kind_pills)),
        ],
    )
    .footer(
        widget(settings_footer_bar()).children(
            bind_target(
                primary_small_button("创建扩展模板"),
                target_ids::PLUGINS_SCAFFOLD,
            )
            .disabled(move || {
                !is_valid_plugin_id(&settings.draft_plugin_id().get())
                    || settings.draft_plugin_name().get().trim().is_empty()
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::ScaffoldPlugin,
                ));
            }),
        ),
    );

    let list_section = widget(list_section_column()).children((
        section_heading("已安装的本地扩展"),
        settings_empty_card(
            move || settings.user_plugins().is_empty(),
            "暂无本地扩展",
            "可在上方创建扩展模板，或在主目录扩展目录下放置合规扩展包。",
        ),
        settings
            .user_plugins()
            .keyed(|plugin| plugin.plugin_id.clone())
            .each(|plugin| {
                let id_val = plugin.plugin_id().get_untracked();
                let validate_id = id_val.clone();
                let reload_id = id_val.clone();
                let unload_id = id_val.clone();
                let delete_id = id_val.clone();

                let validate_target = format!("{}{}", target_ids::PLUGINS_VALIDATE_PREFIX, id_val);
                let reload_target = format!("{}{}", target_ids::PLUGINS_RELOAD_PREFIX, id_val);
                let unload_target = format!("{}{}", target_ids::PLUGINS_UNLOAD_PREFIX, id_val);
                let delete_target = format!("{}{}", target_ids::PLUGINS_DELETE_PREFIX, id_val);

                widget(outlined_item_card(SpacingStep::Xs)).children((
                    widget(settings_item_header()).children((
                        text(plugin.name()).foreground(Some(SemanticColorRole::Text)),
                        widget(Stack::spacer()),
                        reactive_tag(move || format!("v{}", plugin.version().get())),
                        status_badge(move || {
                            if plugin.valid().get() {
                                Arc::from("已就绪")
                            } else {
                                Arc::from("校验未通过")
                            }
                        })
                        .tone(move || {
                            if plugin.valid().get() {
                                StatusTone::Success
                            } else {
                                StatusTone::Danger
                            }
                        })
                        .compact(true),
                    )),
                    text(move || nana_ui::path::display_path(plugin.path().get(), false))
                        .foreground(Some(SemanticColorRole::Muted)),
                    when(
                        move || !plugin.errors_summary().get().trim().is_empty(),
                        move || {
                            callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, move || {
                                plugin.errors_summary().get()
                            })
                            .quiet()
                        },
                    ),
                    widget(settings_row_actions_bar()).children((
                        bind_target_dynamic(subtle_small_button("校验"), validate_target).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::ValidatePlugin(validate_id.clone()),
                                ));
                            },
                        ),
                        bind_target_dynamic(subtle_small_button("热重载"), reload_target).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::ReloadPlugin(reload_id.clone()),
                                ));
                            },
                        ),
                        bind_target_dynamic(subtle_small_button("仅停用"), unload_target).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::UnloadPlugin(unload_id.clone()),
                                ));
                            },
                        ),
                        bind_target_dynamic(danger_small_button("删除"), delete_target).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ShellMsg::RequestConfirm(
                                        PendingConfirmAction::DeleteUserPlugin(delete_id.clone()),
                                    ),
                                ));
                            },
                        ),
                    )),
                ))
            }),
    ));

    widget(settings_section_column()).children((scaffold_card, list_section))
}
