use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::CardKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, IntoView, Store, StoreList, StorePath, callout, dynamic, group_row_on_line,
    segmented_option, select, settings_group, settings_row, status_badge, switch, tag, text,
    text_input, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, InteractionRequestCard, LengthSpec,
    SegmentedOptionChosen, SelectChanged, SelectOption, SemanticColorRole, Stack, StatusTone,
    TextArea, TextInput,
};
use nana_ui::theme::{SpacingRole, SpacingStep};

use crate::messages::{ConversationMsg, PendingConfirmAction, SettingsMsg, ShellMsg};
use crate::panels::project_command::{command_text, kind_label};
use crate::panels::{single_line_segmented, surface_item_card, truncating_text};
use crate::store::{
    HookRuleRowStoreFields, McpElicitationRowStoreFields, McpServerRowStoreFields, SettingsEditor,
    SettingsStoreStoreFields, ShellStoreStoreFields, SkillDetailRowStoreFields,
    SkillParseWarningRowStoreFields, UserPluginRowStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, draft_hook_action_missing,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};

use super::{
    danger_small_button, drawer_form_section, ghost_small_button, is_http_url, is_valid_plugin_id,
    list_section_column, primary_small_button, reactive_tag, scope_label_zh,
    section_header_with_add, section_heading, settings_empty_action_card, settings_empty_card,
    settings_footer_bar, settings_item_header, settings_row_actions_bar, settings_section_column,
    subtle_small_button,
};

pub(crate) fn hook_event_label_zh(event: &str) -> &'static str {
    match event {
        "PreToolUse" | "pre_tool_use" => "工具调用前",
        "PostToolUse" | "post_tool_use" => "工具调用后",
        "PostToolUseFailure" | "post_tool_use_failure" => "工具调用失败",
        "SessionStart" | "session_start" => "会话开始时",
        "TurnEnd" | "turn_end" => "轮次结束时",
        "UserPromptSubmit" | "user_prompt_submit" => "用户提交提示词",
        "Stop" | "stop" => "停止生成时",
        "SubagentStart" | "subagent_start" => "子代理启动时",
        "SubagentStop" | "subagent_stop" => "子代理结束时",
        "Notification" | "notification" => "系统通知时",
        "PreCompact" | "pre_compact" => "上下文压缩前",
        "PermissionRequest" | "permission_request" => "权限请求时",
        _ => "未知事件",
    }
}

pub(crate) fn hook_matcher_kind_label_zh(kind: &str) -> &'static str {
    match kind {
        "exact" => "精确匹配",
        "regex" => "正则匹配",
        _ => "通配匹配",
    }
}

/// A project may use the names of the user, whose rows are there as well then.
fn row_target(name: String, scope: &str) -> String {
    if scope == "project" {
        format!("project.{name}")
    } else {
        name
    }
}

fn validate_hook_regex_error(matcher: &str, matcher_kind: &str) -> Option<String> {
    let trimmed = matcher.trim();
    if trimmed.is_empty() || trimmed == "*" {
        return None;
    }
    let kind = if matcher_kind == "regex" || trimmed.starts_with("regex:") {
        lilia_harness::HookMatcherKind::Regex
    } else if matcher_kind == "exact" {
        lilia_harness::HookMatcherKind::Exact
    } else {
        lilia_harness::HookMatcherKind::Glob
    };
    if kind != lilia_harness::HookMatcherKind::Regex {
        return None;
    }
    let probe = lilia_harness::HookRule {
        id: String::from("validate"),
        event: lilia_harness::HookEvent::PreToolUse,
        matcher: Some(trimmed.to_owned()),
        matcher_kind: kind,
        command: String::from("true"),
        args: Vec::new(),
        timeout_ms: lilia_harness::DEFAULT_HOOK_TIMEOUT_MS,
        enabled: true,
        env: std::collections::BTreeMap::new(),
        cwd: None,
        scope: lilia_harness::HookScope::Global,
        ..Default::default()
    };
    probe
        .normalized()
        .err()
        .map(|err| format!("正则表达式无效：{err}"))
}

pub(crate) fn build_mcp_elicitation_section(
    store: Store<WorkbenchStore>,
    accept_prefix: &'static str,
    decline_prefix: &'static str,
    only_active_conversation: bool,
) -> impl IntoView {
    let settings = store.settings();
    let shell = store.shell();
    when(
        move || {
            let active_conversation = shell.active_conversation_id().get();
            settings.mcp_elicitations().with(|rows| {
                rows.iter().any(|row| {
                    !only_active_conversation
                        || row.concerns(&active_conversation, &active_conversation)
                })
            })
        },
        move || {
            widget(list_section_column()).children((
                section_heading("待处理的 MCP 交互请求"),
                settings
                    .mcp_elicitations()
                    .keyed(|row| row.key.clone())
                    .each(move |row| {
                        let active_conversation = shell.active_conversation_id().get_untracked();
                        let visible = !only_active_conversation
                            || row
                                .get_untracked()
                                .concerns(&active_conversation, &active_conversation);
                        if !visible {
                            return None;
                        }
                        let key_val = row.key().get_untracked();
                        let server_val = row.server_name().get_untracked();
                        let req_id_val = row.request_id_json().get_untracked();
                        let fields = row.fields().get_untracked();
                        let key_input = key_val.clone();
                        let key_read = key_val.clone();
                        let key_accept = key_val.clone();
                        let srv_accept = server_val.clone();
                        let id_accept = req_id_val.clone();
                        let key_decline = key_val.clone();
                        let srv_decline = server_val.clone();
                        let id_decline = req_id_val.clone();
                        let key_cancel = key_val.clone();
                        let srv_cancel = server_val.clone();
                        let id_cancel = req_id_val.clone();
                        let accept_target = format!("{accept_prefix}{key_val}");
                        let decline_target = format!("{decline_prefix}{key_val}");
                        let has_fields = !fields.is_empty();
                        let field_views: Vec<_> = fields
                            .into_iter()
                            .map(|field| {
                                let field_name = field.name.clone();
                                let req_label = if field.required { " *" } else { "" };
                                let label_text = format!("{}{}", field.title, req_label);
                                let key_for_field = key_val.clone();
                                let fname_read = field_name.clone();
                                let fname_write = field_name.clone();
                                let default_val = field.default_value.clone();
                                let control = if !field.enum_options.is_empty() {
                                    let option_buttons: Vec<_> = field
                                        .enum_options
                                        .into_iter()
                                        .map(|opt| {
                                            let key_opt = key_for_field.clone();
                                            let key_opt_write = key_for_field.clone();
                                            let fname_opt = field_name.clone();
                                            let fname_selected = field_name.clone();
                                            let opt_label = opt.clone();
                                            let opt_val = opt.clone();
                                            let opt_cmp = opt.clone();
                                            let def_cmp = default_val.clone();
                                            segmented_option(opt_label)
                                                .selected(move || {
                                                    settings.mcp_elicitation_field_values().with(
                                                        |all| {
                                                            all.get(&key_opt)
                                                                .and_then(|m| {
                                                                    m.get(&fname_selected)
                                                                })
                                                                .map(|v| v == &opt_cmp)
                                                                .unwrap_or_else(|| {
                                                                    def_cmp == opt_cmp
                                                                })
                                                        },
                                                    )
                                                })
                                                .on_cx(move |_, _: &SegmentedOptionChosen, cx| {
                                                    cx.dispatch_program_all(
                                                        crate::messages::DesktopMessage::from(
                                                            SettingsMsg::SetMcpElicitationField {
                                                                key: key_opt_write.clone(),
                                                                field: fname_opt.clone(),
                                                                value: opt_val.clone(),
                                                            },
                                                        ),
                                                    );
                                                })
                                        })
                                        .collect();
                                    single_line_segmented(field.title.clone())
                                        .children(option_buttons)
                                        .into_any()
                                } else if field.field_type == "boolean" {
                                    let key_true = key_for_field.clone();
                                    let key_true_sel = key_for_field.clone();
                                    let fname_true = field_name.clone();
                                    let fname_true_sel = field_name.clone();
                                    let def_true = default_val.clone();
                                    let key_false = key_for_field.clone();
                                    let key_false_sel = key_for_field.clone();
                                    let fname_false = field_name.clone();
                                    let fname_false_sel = field_name.clone();
                                    let def_false = default_val.clone();
                                    single_line_segmented(field.title.clone())
                                        .children((
                                            segmented_option("是")
                                                .selected(move || {
                                                    settings.mcp_elicitation_field_values().with(
                                                        |all| {
                                                            all.get(&key_true_sel)
                                                                .and_then(|m| {
                                                                    m.get(&fname_true_sel)
                                                                })
                                                                .map(|v| v == "true")
                                                                .unwrap_or_else(|| {
                                                                    def_true == "true"
                                                                })
                                                        },
                                                    )
                                                })
                                                .on_cx(move |_, _: &SegmentedOptionChosen, cx| {
                                                    cx.dispatch_program_all(
                                                        crate::messages::DesktopMessage::from(
                                                            SettingsMsg::SetMcpElicitationField {
                                                                key: key_true.clone(),
                                                                field: fname_true.clone(),
                                                                value: String::from("true"),
                                                            },
                                                        ),
                                                    );
                                                }),
                                            segmented_option("否")
                                                .selected(move || {
                                                    settings.mcp_elicitation_field_values().with(
                                                        |all| {
                                                            all.get(&key_false_sel)
                                                                .and_then(|m| {
                                                                    m.get(&fname_false_sel)
                                                                })
                                                                .map(|v| v == "false")
                                                                .unwrap_or_else(|| {
                                                                    def_false == "false"
                                                                })
                                                        },
                                                    )
                                                })
                                                .on_cx(move |_, _: &SegmentedOptionChosen, cx| {
                                                    cx.dispatch_program_all(
                                                        crate::messages::DesktopMessage::from(
                                                            SettingsMsg::SetMcpElicitationField {
                                                                key: key_false.clone(),
                                                                field: fname_false.clone(),
                                                                value: String::from("false"),
                                                            },
                                                        ),
                                                    );
                                                }),
                                        ))
                                        .into_any()
                                } else {
                                    let placeholder = if field.description.is_empty() {
                                        format!("输入 {} ({})", field.title, field.field_type)
                                    } else {
                                        field.description.clone()
                                    };
                                    let key_text = key_for_field.clone();
                                    let key_write = key_for_field.clone();
                                    let def_text = default_val.clone();
                                    widget(TextInput::new("").placeholder(placeholder))
                                        .value(move || {
                                            settings.mcp_elicitation_field_values().with(|all| {
                                                all.get(&key_text)
                                                    .and_then(|m| m.get(&fname_read))
                                                    .cloned()
                                                    .unwrap_or_else(|| def_text.clone())
                                            })
                                        })
                                        .on_cx(move |_, ev: &nana_ui::runtime::TextChanged, cx| {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    SettingsMsg::SetMcpElicitationField {
                                                        key: key_write.clone(),
                                                        field: fname_write.clone(),
                                                        value: ev.value.to_string(),
                                                    },
                                                ),
                                            );
                                        })
                                        .into_any()
                                };
                                widget(Stack::column(0.0).gap_step(SpacingStep::Xxs)).children((
                                    text(label_text).foreground(Some(SemanticColorRole::Text)),
                                    control,
                                ))
                            })
                            .collect();
                        let srv_title = row.server_name().get_untracked();
                        let prompt_view =
                            text(row.message()).foreground(Some(SemanticColorRole::Muted));
                        let body_view =
                            widget(
                                Stack::column(0.0)
                                    .gap_step(SpacingStep::Xs)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
                                (!has_fields).then(|| {
                                    when(
                                        move || !row.schema_preview().get().trim().is_empty(),
                                        move || {
                                            widget(
                                                TextArea::new("")
                                                    .read_only(true)
                                                    .auto_grow(2, 5)
                                                    .accessible_name("MCP 请求结构"),
                                            )
                                            .value(row.schema_preview())
                                        },
                                    )
                                }),
                                has_fields.then(|| {
                                    widget(Stack::column(0.0).gap_step(SpacingStep::Xs))
                                        .children(field_views)
                                }),
                                (!has_fields).then(|| {
                                    widget(TextInput::new("").placeholder(
                                        "可选响应内容（JSON 对象或文本，留空直接确认）",
                                    ))
                                    .value(move || {
                                        settings
                                            .mcp_elicitation_inputs()
                                            .with(|m| m.get(&key_read).cloned().unwrap_or_default())
                                    })
                                    .on_cx(
                                        move |_, ev: &nana_ui::runtime::TextChanged, cx| {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    SettingsMsg::SetMcpElicitationInput {
                                                        key: key_input.clone(),
                                                        value: ev.value.to_string(),
                                                    },
                                                ),
                                            );
                                        },
                                    )
                                }),
                            ));
                        let actions_view = widget(settings_row_actions_bar()).children((
                            bind_target_dynamic(primary_small_button("同意并提交"), accept_target)
                                .on_cx(move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        SettingsMsg::RespondMcpElicitation {
                                            key: key_accept.clone(),
                                            server_name: srv_accept.clone(),
                                            request_id_json: id_accept.clone(),
                                            action: String::from("accept"),
                                        },
                                    ));
                                }),
                            bind_target_dynamic(danger_small_button("拒绝"), decline_target).on_cx(
                                move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        SettingsMsg::RespondMcpElicitation {
                                            key: key_decline.clone(),
                                            server_name: srv_decline.clone(),
                                            request_id_json: id_decline.clone(),
                                            action: String::from("decline"),
                                        },
                                    ));
                                },
                            ),
                            widget(
                                Button::new("取消")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::RespondMcpElicitation {
                                        key: key_cancel.clone(),
                                        server_name: srv_cancel.clone(),
                                        request_id_json: id_cancel.clone(),
                                        action: String::from("cancel"),
                                    },
                                ));
                            }),
                        ));
                        Some(
                            widget(
                                InteractionRequestCard::new(format!("MCP 请求 · {srv_title}"))
                                    .kind(CardKind::Outlined),
                            )
                            .bind(move |card| {
                                let next_title = format!("MCP 请求 · {}", row.server_name().get());
                                if card.title.as_ref() != next_title {
                                    card.title = Arc::from(next_title);
                                }
                            })
                            .slot(prompt_view, |card, id| card.prompt(id))
                            .slot(body_view, |card, id| card.body(id))
                            .slot(actions_view, |mut card, id| {
                                card.actions.push(id);
                                card
                            }),
                        )
                    }),
            ))
        },
    )
}

pub(super) fn build_mcp_management_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let elicitation_section = build_mcp_elicitation_section(
        store,
        target_ids::SETTINGS_MCP_ELICITATION_ACCEPT_PREFIX,
        target_ids::SETTINGS_MCP_ELICITATION_DECLINE_PREFIX,
        false,
    );

    let import_card = settings_group(
        Some(String::from("导入外部 MCP 配置")),
        vec![group_row_on_line(
            settings_row("Claude Desktop 配置文件")
                .hint("导入至当前配置作用域，路径留空时自动探测系统默认配置")
                .stacked(true)
                .control(
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingRole::Buttons)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Stack::row(0.0)
                                .width(LengthSpec::Px(0.0))
                                .grow(1.0)
                                .shrink(1.0)
                                .min_width(LengthSpec::Px(0.0))
                                .with_layout(|l| {
                                    l.allow_shrink = true;
                                }),
                        )
                        .children(bind_target(
                            text_input()
                                .placeholder("可选自定义 Claude Desktop 配置文件路径")
                                .model(settings.draft_mcp_import_path()),
                            target_ids::SETTINGS_MCP_IMPORT_PATH,
                        )),
                        bind_target(
                            subtle_small_button("导入 Claude Desktop 配置"),
                            target_ids::SETTINGS_MCP_IMPORT_CLAUDE,
                        )
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::ImportClaudeDesktopMcp,
                            ));
                        }),
                    )),
                ),
        )],
    );

    let list_section = widget(list_section_column()).children((
        section_header_with_add(
            "已配置的 MCP 服务",
            "新增 MCP 服务",
            target_ids::SETTINGS_MCP_NEW,
            SettingsEditor::Mcp,
        ),
        settings_empty_action_card(
            move || settings.mcp_servers().is_empty(),
            "暂未配置 MCP 服务",
            "添加本地命令或远程 HTTP 工具服务，保存后立即可在对话中调用。",
            "新增 MCP 服务",
            SettingsEditor::Mcp,
        ),
        settings
            .mcp_servers()
            .keyed(|row| format!("{}::{}", row.scope, row.name))
            .each(move |row| {
                let awaits_consent = move || !row.connected().get() && !row.allowed().get();
                let name_val = row.name().get_untracked();
                let scope_val = row.scope().get_untracked();
                let extra_key = format!("{scope_val}::{name_val}");
                let extra_key_res = extra_key.clone();
                let extra_key_prompt = extra_key.clone();
                let extra_key_catalog_check = extra_key.clone();
                let extra_key_catalog_view = extra_key.clone();
                let extra_key_catalog_btn = extra_key.clone();
                let extra_key_stderr_check = extra_key.clone();
                let extra_key_stderr_view = extra_key.clone();
                let extra_key_stderr_btn = extra_key.clone();
                let extra_key_oauth = extra_key.clone();
                let extra_key_oauth_btn = extra_key.clone();

                let toggle_name = name_val.clone();
                let toggle_scope = scope_val.clone();
                let reconnect_name = name_val.clone();
                let reconnect_scope = scope_val.clone();
                let oauth_name = name_val.clone();
                let oauth_scope = scope_val.clone();
                let edit_name = name_val.clone();
                let edit_scope = scope_val.clone();
                let delete_name = name_val.clone();
                let delete_scope = scope_val.clone();

                let name_val = row_target(name_val, &scope_val);
                let toggle_target =
                    format!("{}{}", target_ids::SETTINGS_MCP_TOGGLE_PREFIX, name_val);
                let reconnect_target =
                    format!("{}{}", target_ids::SETTINGS_MCP_RECONNECT_PREFIX, name_val);
                let oauth_target = format!(
                    "{}{}",
                    target_ids::SETTINGS_MCP_OAUTH_LOGIN_PREFIX,
                    name_val
                );
                let edit_target = format!("{}{}", target_ids::SETTINGS_MCP_EDIT_PREFIX, name_val);
                let delete_target =
                    format!("{}{}", target_ids::SETTINGS_MCP_DELETE_PREFIX, name_val);
                let catalog_target =
                    format!("{}{}", target_ids::SETTINGS_MCP_CATALOG_PREFIX, name_val);
                let stderr_target =
                    format!("{}{}", target_ids::SETTINGS_MCP_STDERR_PREFIX, name_val);

                widget(surface_item_card(SpacingStep::Xs)).children((
                    widget(settings_item_header()).children((
                        truncating_text(row.name()).foreground(Some(SemanticColorRole::Text)),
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
                        when(
                            move || {
                                settings
                                    .mcp_extras()
                                    .with(|m| m.get(&extra_key_oauth).is_some_and(|e| e.has_oauth))
                            },
                            || tag("OAuth"),
                        ),
                        when(move || row.requires_approval().get(), || tag("需确认")),
                        when(
                            move || !row.tool_names().get().is_empty(),
                            move || {
                                reactive_tag(move || {
                                    format!("{} 个工具", row.tool_names().get().len())
                                })
                            },
                        ),
                        when(
                            move || {
                                settings.mcp_extras().with(|m| {
                                    m.get(&extra_key_res).is_some_and(|e| e.resource_count > 0)
                                })
                            },
                            move || {
                                let lookup = extra_key.clone();
                                reactive_tag(move || {
                                    let count = settings.mcp_extras().with(|m| {
                                        m.get(&lookup).map(|e| e.resource_count).unwrap_or(0)
                                    });
                                    format!("{count} 个资源")
                                })
                            },
                        ),
                        when(
                            {
                                let lookup = extra_key_prompt.clone();
                                move || {
                                    settings.mcp_extras().with(|m| {
                                        m.get(&lookup).is_some_and(|e| e.prompt_count > 0)
                                    })
                                }
                            },
                            move || {
                                let lookup = extra_key_prompt.clone();
                                reactive_tag(move || {
                                    let count = settings.mcp_extras().with(|m| {
                                        m.get(&lookup).map(|e| e.prompt_count).unwrap_or(0)
                                    });
                                    format!("{count} 个提示词")
                                })
                            },
                        ),
                        status_badge(move || {
                            if !row.enabled().get() {
                                Arc::from("已停用")
                            } else if row.connected().get() {
                                Arc::from("已连接")
                            } else if !row.allowed().get() {
                                Arc::from("未允许")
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
                            } else if !row.allowed().get() {
                                StatusTone::Warning
                            } else if !row.last_error().get().trim().is_empty() {
                                StatusTone::Danger
                            } else {
                                StatusTone::Warning
                            }
                        })
                        .compact(true),
                    )),
                    dynamic(
                        move || (row.shown().get(), row.target_summary().get()),
                        |(shown, summary)| match shown {
                            Some(command) => command_text(command),
                            None => text(summary.clone())
                                .foreground(Some(SemanticColorRole::Muted))
                                .into_any(),
                        },
                    ),
                    when(
                        move || {
                            row.enabled().get()
                                && (awaits_consent() || !row.last_error().get().trim().is_empty())
                        },
                        move || {
                            callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, move || {
                                if !awaits_consent() {
                                    row.last_error().get()
                                } else if row.transport().get() == "stdio" {
                                    String::from("还没有允许运行这个服务，点击“连接”后才会启动")
                                } else {
                                    String::from("还没有允许连接这个服务，点击“连接”后才会连接")
                                }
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
                            widget(super::horizontal_scroll_strip("MCP 工具列表"))
                                .children(widget(Stack::row(0.0).gap_step(SpacingStep::Xs)).with(
                                    move |container| {
                                        for name in display_tools {
                                            container.add(tag(name));
                                        }
                                        if overflow > 0 {
                                            container.add(tag(format!("+{overflow} 个工具")));
                                        }
                                    },
                                ))
                                .into_any()
                        },
                    ),
                    dynamic(
                        move || {
                            let expanded = settings
                                .expanded_mcp_catalog()
                                .with(|list| list.iter().any(|k| k == &extra_key_catalog_view));
                            let (resources, prompts) = settings.mcp_extras().with(|m| {
                                m.get(&extra_key_catalog_view)
                                    .map(|e| (e.resource_tags.clone(), e.prompt_tags.clone()))
                                    .unwrap_or_default()
                            });
                            (expanded, resources, prompts)
                        },
                        |(expanded, resources, prompts)| {
                            if resources.is_empty() && prompts.is_empty() {
                                return ().into_any();
                            }
                            let max_items = if *expanded { usize::MAX } else { 4 };
                            let res_slice: Vec<String> =
                                resources.iter().take(max_items).cloned().collect();
                            let prompt_slice: Vec<String> =
                                prompts.iter().take(max_items).cloned().collect();
                            let hidden = resources.len().saturating_sub(res_slice.len())
                                + prompts.len().saturating_sub(prompt_slice.len());
                            widget(super::horizontal_scroll_strip("MCP 资源与提示"))
                                .children(widget(Stack::row(0.0).gap_step(SpacingStep::Xs)).with(
                                    move |container| {
                                        for r in res_slice {
                                            container.add(tag(format!("资源: {r}")));
                                        }
                                        for p in prompt_slice {
                                            container.add(tag(format!("提示: {p}")));
                                        }
                                        if hidden > 0 {
                                            container.add(tag(format!("+{hidden} 项")));
                                        }
                                    },
                                ))
                                .into_any()
                        },
                    ),
                    dynamic(
                        move || {
                            let expanded = settings
                                .expanded_mcp_stderr()
                                .with(|list| list.iter().any(|k| k == &extra_key_stderr_view));
                            let lines = if expanded {
                                settings.mcp_extras().with(|m| {
                                    m.get(&extra_key_stderr_view)
                                        .map(|e| e.stderr_tail.clone())
                                        .unwrap_or_default()
                                })
                            } else {
                                Vec::new()
                            };
                            (expanded, lines)
                        },
                        |(expanded, lines)| {
                            if !*expanded || lines.is_empty() {
                                return ().into_any();
                            }
                            widget(
                                TextArea::new("")
                                    .read_only(true)
                                    .auto_grow(3, 8)
                                    .accessible_name("MCP 服务标准错误日志"),
                            )
                            .value(lines.join("\n"))
                            .into_any()
                        },
                    ),
                    widget(settings_row_actions_bar()).children((
                        when(
                            move || row.enabled().get(),
                            move || {
                                let reconnect_name = reconnect_name.clone();
                                let reconnect_scope = reconnect_scope.clone();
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
                                                SettingsMsg::ReconnectMcpServer {
                                                    name: reconnect_name.clone(),
                                                    scope: reconnect_scope.clone(),
                                                },
                                            ),
                                        );
                                    },
                                )
                            },
                        ),
                        when(
                            move || {
                                settings.mcp_extras().with(|m| {
                                    m.get(&extra_key_oauth_btn).is_some_and(|e| e.has_oauth)
                                })
                            },
                            move || {
                                let oauth_name = oauth_name.clone();
                                let oauth_scope = oauth_scope.clone();
                                bind_target_dynamic(
                                    subtle_small_button("授权登录"),
                                    oauth_target.clone(),
                                )
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                SettingsMsg::OAuthLoginMcpServer {
                                                    name: oauth_name.clone(),
                                                    scope: oauth_scope.clone(),
                                                },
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
                        when(
                            move || {
                                settings.mcp_extras().with(|m| {
                                    m.get(&extra_key_catalog_check)
                                        .is_some_and(|e| e.resource_count > 4 || e.prompt_count > 4)
                                })
                            },
                            move || {
                                let key_toggle = extra_key_catalog_btn.clone();
                                let key_label = extra_key_catalog_btn.clone();
                                bind_target_dynamic(
                                    widget(
                                        Button::new("")
                                            .kind(ButtonKind::Subtle)
                                            .size(ControlSize::Small),
                                    )
                                    .label(move || {
                                        if settings
                                            .expanded_mcp_catalog()
                                            .with(|list| list.iter().any(|k| k == &key_label))
                                        {
                                            String::from("收起资源/提示")
                                        } else {
                                            String::from("展开资源/提示")
                                        }
                                    }),
                                    catalog_target.clone(),
                                )
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                SettingsMsg::ToggleMcpCatalog(key_toggle.clone()),
                                            ),
                                        );
                                    },
                                )
                            },
                        ),
                        when(
                            move || {
                                settings.mcp_extras().with(|m| {
                                    m.get(&extra_key_stderr_check)
                                        .is_some_and(|e| !e.stderr_tail.is_empty())
                                })
                            },
                            move || {
                                let key_toggle = extra_key_stderr_btn.clone();
                                let key_label = extra_key_stderr_btn.clone();
                                bind_target_dynamic(
                                    widget(
                                        Button::new("")
                                            .kind(ButtonKind::Subtle)
                                            .size(ControlSize::Small),
                                    )
                                    .label(move || {
                                        let count = settings.mcp_extras().with(|m| {
                                            m.get(&key_label)
                                                .map(|e| e.stderr_tail.len())
                                                .unwrap_or(0)
                                        });
                                        if settings
                                            .expanded_mcp_stderr()
                                            .with(|list| list.iter().any(|k| k == &key_label))
                                        {
                                            String::from("收起日志")
                                        } else {
                                            format!("查看日志 ({count})")
                                        }
                                    }),
                                    stderr_target.clone(),
                                )
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                SettingsMsg::ToggleMcpStderr(key_toggle.clone()),
                                            ),
                                        );
                                    },
                                )
                            },
                        ),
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

    widget(settings_section_column()).children((elicitation_section, list_section, import_card))
}

pub(super) fn build_mcp_editor_body(store: Store<WorkbenchStore>) -> AnyView {
    let settings = store.settings();
    let scope_pills = bind_target(
        single_line_segmented("配置作用域").children((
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
        single_line_segmented("传输协议").children((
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

    drawer_form_section(
        None,
        vec![
            settings_row("服务名称")
                .stacked(true)
                .control(bind_target(
                    text_input()
                        .placeholder("服务名称（如 filesystem）")
                        .model(settings.draft_mcp_name()),
                    target_ids::SETTINGS_MCP_NAME,
                ))
                .into_any(),
            settings_row("配置作用域").control(scope_pills).into_any(),
            settings_row("传输协议").control(transport_pills).into_any(),
            when(
                move || {
                    !matches!(
                        settings.draft_mcp_transport().get().as_str(),
                        "http" | "sse"
                    )
                },
                move || {
                    settings_row("启动命令").stacked(true).control(bind_target(
                        text_input()
                            .placeholder("可执行命令（如 npx 或 uvx）")
                            .model(settings.draft_mcp_command()),
                        target_ids::SETTINGS_MCP_COMMAND,
                    ))
                },
            )
            .into_any(),
            when(
                move || {
                    !matches!(
                        settings.draft_mcp_transport().get().as_str(),
                        "http" | "sse"
                    )
                },
                move || {
                    settings_row("命令参数（可选）")
                        .hint("支持引号包裹含空格路径，如 \"C:\\Program Files\\tool\\app.exe\"")
                        .stacked(true)
                        .control(bind_target(
                            text_input()
                                .placeholder("如 -y @modelcontextprotocol/server-filesystem .")
                                .model(settings.draft_mcp_args()),
                            target_ids::SETTINGS_MCP_ARGS,
                        ))
                },
            )
            .into_any(),
            when(
                move || {
                    !matches!(
                        settings.draft_mcp_transport().get().as_str(),
                        "http" | "sse"
                    )
                },
                move || {
                    settings_row("工作目录（可选）")
                        .stacked(true)
                        .control(bind_target(
                            text_input()
                                .placeholder("留空则继承当前工作区目录")
                                .model(settings.draft_mcp_cwd()),
                            target_ids::SETTINGS_MCP_CWD,
                        ))
                },
            )
            .into_any(),
            when(
                move || {
                    !matches!(
                        settings.draft_mcp_transport().get().as_str(),
                        "http" | "sse"
                    )
                },
                move || {
                    settings_row("环境变量（可选，每行 KEY=VALUE）")
                        .stacked(true)
                        .control(bind_target(
                            widget(TextArea::new("").auto_grow(2, 4))
                                .placeholder("例如：NODE_ENV=production")
                                .model(settings.draft_mcp_env()),
                            target_ids::SETTINGS_MCP_ENV,
                        ))
                },
            )
            .into_any(),
            when(
                move || {
                    matches!(
                        settings.draft_mcp_transport().get().as_str(),
                        "http" | "sse"
                    )
                },
                move || {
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
                                .model(settings.draft_mcp_url())
                                .bind(move |inp| {
                                    if !matches!(
                                        settings.draft_mcp_transport().get().as_str(),
                                        "http" | "sse"
                                    ) {
                                        inp.invalid = false;
                                        return;
                                    }
                                    let raw = settings.draft_mcp_url().get();
                                    let trimmed = raw.trim();
                                    inp.invalid = !trimmed.is_empty() && !is_http_url(trimmed);
                                }),
                            target_ids::SETTINGS_MCP_URL,
                        ))
                },
            )
            .into_any(),
            when(
                move || {
                    matches!(
                        settings.draft_mcp_transport().get().as_str(),
                        "http" | "sse"
                    )
                },
                move || {
                    settings_row("自定义请求头（可选，每行 Key: Value）")
                        .stacked(true)
                        .control(bind_target(
                            widget(TextArea::new("").auto_grow(2, 4))
                                .placeholder("例如：X-Workspace: default")
                                .model(settings.draft_mcp_headers()),
                            target_ids::SETTINGS_MCP_HEADERS,
                        ))
                },
            )
            .into_any(),
            when(
                move || {
                    matches!(
                        settings.draft_mcp_transport().get().as_str(),
                        "http" | "sse"
                    )
                },
                move || {
                    settings_row("认证令牌（可选）")
                        .hint("写入系统钥匙串，留空则保留现有令牌")
                        .stacked(true)
                        .control(bind_target(
                            widget(TextInput::new("").secure(true))
                                .placeholder("输入认证令牌（可选）")
                                .model(settings.draft_mcp_auth_token()),
                            target_ids::SETTINGS_MCP_AUTH_TOKEN,
                        ))
                },
            )
            .into_any(),
            when(
                move || {
                    matches!(
                        settings.draft_mcp_transport().get().as_str(),
                        "http" | "sse"
                    )
                },
                move || {
                    settings_row("认证请求头名（可选）")
                        .hint("留空默认 Authorization")
                        .stacked(true)
                        .control(bind_target(
                            text_input()
                                .placeholder("如 Authorization 或 X-API-Key")
                                .model(settings.draft_mcp_auth_header()),
                            target_ids::SETTINGS_MCP_AUTH_HEADER,
                        ))
                },
            )
            .into_any(),
            when(
                move || {
                    matches!(
                        settings.draft_mcp_transport().get().as_str(),
                        "http" | "sse"
                    )
                },
                move || {
                    settings_row("认证方案前缀（可选）")
                        .hint("留空默认 Bearer（若请求头无需前缀可输入 none 或自定义前缀）")
                        .stacked(true)
                        .control(bind_target(
                            text_input()
                                .placeholder("如 Bearer")
                                .model(settings.draft_mcp_auth_scheme()),
                            target_ids::SETTINGS_MCP_AUTH_SCHEME,
                        ))
                },
            )
            .into_any(),
            settings_row("请求超时（毫秒）")
                .stacked(true)
                .error(move || {
                    let raw = settings.draft_mcp_timeout_ms().get();
                    let trimmed = raw.trim();
                    (!trimmed.is_empty() && !trimmed.parse::<u64>().is_ok_and(|v| v > 0))
                        .then(|| Arc::from("超时时间必须为大于 0 的整数毫秒"))
                })
                .control(bind_target(
                    text_input()
                        .placeholder("默认 30000")
                        .model(settings.draft_mcp_timeout_ms())
                        .bind(move |inp| {
                            let raw = settings.draft_mcp_timeout_ms().get();
                            let trimmed = raw.trim();
                            inp.invalid =
                                !trimmed.is_empty() && !trimmed.parse::<u64>().is_ok_and(|v| v > 0);
                        }),
                    target_ids::SETTINGS_MCP_TIMEOUT_MS,
                ))
                .into_any(),
            when(
                move || {
                    matches!(
                        settings.draft_mcp_transport().get().as_str(),
                        "http" | "sse"
                    )
                },
                move || {
                    settings_row("OAuth Client ID（可选）")
                        .hint("填写后启用 OAuth 2.0 / PKCE 元数据配置")
                        .stacked(true)
                        .control(bind_target(
                            text_input()
                                .placeholder("留空不使用 OAuth")
                                .model(settings.draft_mcp_oauth_client_id()),
                            target_ids::SETTINGS_MCP_OAUTH_CLIENT_ID,
                        ))
                },
            )
            .into_any(),
            when(
                move || {
                    matches!(
                        settings.draft_mcp_transport().get().as_str(),
                        "http" | "sse"
                    ) && !settings.draft_mcp_oauth_client_id().get().trim().is_empty()
                },
                move || {
                    settings_row("OAuth 授权地址（可选）")
                        .stacked(true)
                        .control(bind_target(
                            text_input()
                                .placeholder("如 https://auth.example.com/authorize")
                                .model(settings.draft_mcp_oauth_auth_url()),
                            target_ids::SETTINGS_MCP_OAUTH_AUTH_URL,
                        ))
                },
            )
            .into_any(),
            when(
                move || {
                    matches!(
                        settings.draft_mcp_transport().get().as_str(),
                        "http" | "sse"
                    ) && !settings.draft_mcp_oauth_client_id().get().trim().is_empty()
                },
                move || {
                    settings_row("OAuth 令牌地址（可选）")
                        .stacked(true)
                        .control(bind_target(
                            text_input()
                                .placeholder("如 https://auth.example.com/token")
                                .model(settings.draft_mcp_oauth_token_url()),
                            target_ids::SETTINGS_MCP_OAUTH_TOKEN_URL,
                        ))
                },
            )
            .into_any(),
            when(
                move || {
                    matches!(
                        settings.draft_mcp_transport().get().as_str(),
                        "http" | "sse"
                    ) && !settings.draft_mcp_oauth_client_id().get().trim().is_empty()
                },
                move || {
                    settings_row("OAuth 权限范围（可选）")
                        .stacked(true)
                        .control(bind_target(
                            text_input()
                                .placeholder("空格或逗号分隔，如 read write")
                                .model(settings.draft_mcp_oauth_scopes()),
                            target_ids::SETTINGS_MCP_OAUTH_SCOPES,
                        ))
                },
            )
            .into_any(),
            settings_row("调用前需用户确认")
                .control(bind_target(
                    switch("").model(settings.draft_mcp_requires_approval()),
                    target_ids::SETTINGS_MCP_REQUIRES_APPROVAL,
                ))
                .into_any(),
        ],
    )
}

pub(super) fn build_mcp_editor_footer(store: Store<WorkbenchStore>) -> AnyView {
    let settings = store.settings();
    widget(settings_footer_bar())
        .children((
            bind_target(
                ghost_small_button("取消"),
                target_ids::SETTINGS_MCP_CANCEL_EDIT,
            )
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::CancelEditMcpServer,
                ));
            }),
            bind_target(
                primary_small_button("保存 MCP 服务"),
                target_ids::SETTINGS_MCP_SAVE,
            )
            .disabled(move || {
                let name = settings.draft_mcp_name().get();
                if name.trim().is_empty() {
                    return true;
                }
                let timeout_raw = settings.draft_mcp_timeout_ms().get();
                let timeout_trimmed = timeout_raw.trim();
                if !timeout_trimmed.is_empty()
                    && !timeout_trimmed.parse::<u64>().is_ok_and(|v| v > 0)
                {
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
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::SaveMcpServer,
                ));
            }),
        ))
        .into_any()
}

pub(super) fn build_skills_management_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let warnings_section = when(
        move || !settings.skill_warnings().is_empty(),
        move || {
            widget(list_section_column()).children((
                section_heading("技能解析警告"),
                settings
                    .skill_warnings()
                    .keyed(|w| format!("{}::{}", w.path, w.reason))
                    .each(|w| {
                        callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, move || {
                            format!(
                                "[{}] {}：{}",
                                w.scope().get(),
                                nana_ui::path::display_path(w.path().get(), false),
                                w.reason().get()
                            )
                        })
                        .quiet()
                    }),
            ))
        },
    );

    let list_section = widget(list_section_column()).children((
        section_header_with_add(
            "已发现的技能",
            "新增技能",
            target_ids::SETTINGS_SKILL_NEW,
            SettingsEditor::Skill,
        ),
        settings_empty_action_card(
            move || settings.skill_details().is_empty(),
            "暂未发现可用技能",
            "创建全局或工作区技能后，即可在对话输入框中通过 `/` 快捷调用。",
            "新增技能",
            SettingsEditor::Skill,
        ),
        settings
            .skill_details()
            .keyed(|skill| format!("{}::{}", skill.source, skill.name))
            .each(move |skill| {
                let name_val = skill.name().get_untracked();
                let source_val = skill.source().get_untracked();
                let use_name = name_val.clone();
                let preview_name = name_val.clone();
                let preview_source = source_val.clone();
                let toggle_name = name_val.clone();
                let edit_name = name_val.clone();
                let delete_name = name_val.clone();
                let delete_source = source_val.clone();

                let use_target = format!("{}{}", target_ids::SETTINGS_SKILL_USE_PREFIX, name_val);
                let preview_target =
                    format!("{}{}", target_ids::SETTINGS_SKILL_PREVIEW_PREFIX, name_val);
                let toggle_target =
                    format!("{}{}", target_ids::SETTINGS_SKILL_TOGGLE_PREFIX, name_val);
                let edit_target = format!("{}{}", target_ids::SETTINGS_SKILL_EDIT_PREFIX, name_val);
                let delete_target =
                    format!("{}{}", target_ids::SETTINGS_SKILL_DELETE_PREFIX, name_val);

                widget(surface_item_card(SpacingStep::Xs)).children((
                    widget(settings_item_header()).children((
                        truncating_text(move || format!("/{}", skill.name().get()))
                            .foreground(Some(SemanticColorRole::Text)),
                        widget(Stack::spacer()),
                        reactive_tag(move || format!("{}技能", skill.source().get())),
                        when(
                            move || !skill.allowed_tools_text().get().is_empty(),
                            move || {
                                reactive_tag(move || {
                                    format!("工具限制: {}", skill.allowed_tools_text().get())
                                })
                            },
                        ),
                        status_badge(move || {
                            if skill.enabled().get() {
                                Arc::from("已启用")
                            } else {
                                Arc::from("已停用")
                            }
                        })
                        .tone(move || {
                            if skill.enabled().get() {
                                StatusTone::Success
                            } else {
                                StatusTone::Neutral
                            }
                        })
                        .compact(true),
                    )),
                    when(
                        move || !skill.description().get().is_empty(),
                        move || {
                            text(skill.description()).foreground(Some(SemanticColorRole::Muted))
                        },
                    ),
                    widget(settings_row_actions_bar()).children((
                        bind_target_dynamic(subtle_small_button("在对话中使用"), use_target)
                            .disabled(move || !skill.enabled().get())
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ConversationMsg::UseSkillInComposer(use_name.clone()),
                                ));
                            }),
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
                        bind_target_dynamic(
                            widget(
                                Button::new("")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .label(move || {
                                if skill.enabled().get() {
                                    String::from("停用")
                                } else {
                                    String::from("启用")
                                }
                            }),
                            toggle_target,
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::ToggleSkillEnabled {
                                    name: toggle_name.clone(),
                                    enabled: !skill.enabled().get_untracked(),
                                },
                            ));
                        }),
                        when(
                            move || matches!(skill.source().get().as_str(), "全局" | "工作区"),
                            move || {
                                let edit_name = edit_name.clone();
                                let edit_source = source_val.clone();
                                let delete_name = delete_name.clone();
                                let delete_source = delete_source.clone();
                                widget(Stack::row(0.0).gap_step(SpacingRole::Buttons)).children((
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
                                            settings
                                                .pending_delete_skill_name()
                                                .set(delete_name.clone());
                                            settings
                                                .pending_delete_skill_scope()
                                                .set(delete_source.clone());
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

    let preview_card = when(
        move || !settings.preview_skill_name().get().trim().is_empty(),
        move || {
            widget(surface_item_card(SpacingStep::Sm)).children((
                widget(settings_item_header()).children((
                    truncating_text(move || {
                        format!("技能内容预览：/{}", settings.preview_skill_name().get())
                    })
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
                    bind_target(
                        subtle_small_button("关闭预览"),
                        target_ids::SETTINGS_SKILL_PREVIEW_CLOSE,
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

    widget(settings_section_column()).children((warnings_section, list_section, preview_card))
}

pub(super) fn build_skill_editor_body(store: Store<WorkbenchStore>) -> AnyView {
    let settings = store.settings();
    let scope_pills = bind_target(
        single_line_segmented("技能作用域").children((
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
    drawer_form_section(
        None,
        vec![
            settings_row("技能作用域").control(scope_pills).into_any(),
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
                        .model(settings.draft_skill_name())
                        .bind(move |inp| {
                            let raw = settings.draft_skill_name().get();
                            let trimmed = raw.trim();
                            inp.invalid = !trimmed.is_empty()
                                && (trimmed.contains('/')
                                    || trimmed.contains('\\')
                                    || trimmed.contains(char::is_whitespace));
                        }),
                    target_ids::SETTINGS_SKILL_NAME,
                ))
                .into_any(),
            settings_row("技能描述")
                .stacked(true)
                .control(bind_target(
                    text_input()
                        .placeholder("简短说明技能用途")
                        .model(settings.draft_skill_description()),
                    target_ids::SETTINGS_SKILL_DESCRIPTION,
                ))
                .into_any(),
            settings_row("技能提示词正文")
                .stacked(true)
                .control(bind_target(
                    widget(TextArea::new("").auto_grow(4, 10))
                        .placeholder("输入触发该技能时注入的指令正文")
                        .model(settings.draft_skill_body()),
                    target_ids::SETTINGS_SKILL_BODY,
                ))
                .into_any(),
        ],
    )
}

pub(super) fn build_skill_editor_footer(store: Store<WorkbenchStore>) -> AnyView {
    let settings = store.settings();
    widget(settings_footer_bar())
        .children((
            bind_target(
                ghost_small_button("取消"),
                target_ids::SETTINGS_SKILL_CANCEL_EDIT,
            )
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::CancelEditGlobalSkill,
                ));
            }),
            bind_target(
                primary_small_button("保存技能"),
                target_ids::SETTINGS_SKILL_SAVE,
            )
            .disabled(move || {
                let name = settings.draft_skill_name().get();
                let trimmed = name.trim();
                trimmed.is_empty()
                    || trimmed.contains('/')
                    || trimmed.contains('\\')
                    || trimmed.contains(char::is_whitespace)
                    || settings.draft_skill_body().get().trim().is_empty()
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::CreateGlobalSkill,
                ));
            }),
        ))
        .into_any()
}

pub(super) fn build_hooks_management_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let scope_pills = bind_target(
        single_line_segmented("钩子作用域").children((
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
    let import_card = settings_group(
        Some(String::from("作用域与导入 Claude 钩子配置")),
        vec![
            group_row_on_line(
                settings_row("目标配置作用域")
                    .hint("决定导入钩子与新增规则的保存位置")
                    .control(scope_pills),
            ),
            group_row_on_line(
                settings_row("外部配置文件路径")
                    .hint("导入到上方当前选中的作用域，留空自动查找默认配置路径")
                    .stacked(true)
                    .control(
                        widget(
                            Stack::bar(0.0)
                                .gap_step(SpacingRole::Buttons)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            widget(
                                Stack::row(0.0)
                                    .width(LengthSpec::Px(0.0))
                                    .grow(1.0)
                                    .shrink(1.0)
                                    .min_width(LengthSpec::Px(0.0))
                                    .with_layout(|l| {
                                        l.allow_shrink = true;
                                    }),
                            )
                            .children(bind_target(
                                text_input()
                                    .placeholder("留空自动查找默认 Claude 设置文件")
                                    .model(settings.draft_hook_import_path()),
                                target_ids::SETTINGS_HOOK_IMPORT_PATH,
                            )),
                            bind_target(
                                subtle_small_button("导入 Claude 钩子配置"),
                                target_ids::SETTINGS_HOOK_IMPORT_CLAUDE,
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::ImportClaudeSettingsHooks,
                                ));
                            }),
                        )),
                    ),
            ),
        ],
    );

    let list_section = widget(list_section_column()).children((
        section_header_with_add(
            "已配置的钩子规则",
            "新增钩子规则",
            target_ids::SETTINGS_HOOK_NEW,
            SettingsEditor::Hook,
        ),
        settings_empty_action_card(
            move || settings.hook_rules().is_empty(),
            "暂无钩子规则",
            "可添加在工具调用或对话生命周期节点自动执行的脚本规则。",
            "新增钩子规则",
            SettingsEditor::Hook,
        ),
        settings
            .hook_rules()
            .keyed(|rule| format!("{}::{}", rule.scope, rule.id))
            .each(move |rule| {
                let id_val = rule.id().get_untracked();
                let scope_val = rule.scope().get_untracked();
                let extra_key = format!("{scope_val}::{id_val}");
                let extra_key_kind = extra_key.clone();
                let extra_key_timeout = extra_key.clone();
                let toggle_id = id_val.clone();
                let toggle_scope = scope_val.clone();
                let edit_id = id_val.clone();
                let edit_scope = scope_val.clone();
                let delete_id = id_val.clone();
                let delete_scope = scope_val.clone();

                let id_val = row_target(id_val, &scope_val);
                let toggle_target =
                    format!("{}{}", target_ids::SETTINGS_HOOK_TOGGLE_PREFIX, id_val);
                let edit_target = format!("{}{}", target_ids::SETTINGS_HOOK_EDIT_PREFIX, id_val);
                let delete_target =
                    format!("{}{}", target_ids::SETTINGS_HOOK_DELETE_PREFIX, id_val);

                widget(surface_item_card(SpacingStep::Xs)).children((
                    widget(settings_item_header()).children((
                        truncating_text(move || lilia_harness::visible(&rule.id().get()))
                            .foreground(Some(SemanticColorRole::Text)),
                        widget(Stack::spacer()),
                        dynamic(
                            move || rule.shown().get(),
                            |shown| {
                                shown
                                    .as_ref()
                                    .map(|command| tag(kind_label(command)))
                                    .into_any()
                            },
                        ),
                        reactive_tag(move || hook_event_label_zh(&rule.event().get()).to_owned()),
                        reactive_tag(move || {
                            let kind = settings.hook_extras().with(|m| {
                                m.get(&extra_key_kind)
                                    .map(|e| e.matcher_kind.clone())
                                    .unwrap_or_else(|| String::from("glob"))
                            });
                            hook_matcher_kind_label_zh(&kind).to_owned()
                        }),
                        reactive_tag(move || scope_label_zh(&rule.scope().get()).to_owned()),
                        status_badge(move || {
                            if rule.enabled().get() && !rule.allowed().get() {
                                Arc::from("未允许")
                            } else if rule.enabled().get() {
                                Arc::from("已启用")
                            } else {
                                Arc::from("已停用")
                            }
                        })
                        .tone(move || {
                            if rule.enabled().get() && !rule.allowed().get() {
                                StatusTone::Warning
                            } else if rule.enabled().get() {
                                StatusTone::Success
                            } else {
                                StatusTone::Neutral
                            }
                        })
                        .compact(true),
                    )),
                    text(move || {
                        let timeout_ms = settings.hook_extras().with(|m| {
                            m.get(&extra_key_timeout)
                                .map(|e| e.timeout_ms)
                                .unwrap_or(lilia_harness::DEFAULT_HOOK_TIMEOUT_MS)
                        });
                        let matcher = lilia_harness::visible(&rule.matcher().get());
                        let when = format!("匹配：{matcher} · 超时：{timeout_ms}ms");
                        if rule.shown().get().is_some() {
                            return when;
                        }
                        let command = rule.command().get();
                        let args = rule.args_text().get();
                        if args.is_empty() {
                            format!("{when} · 命令：{command}")
                        } else {
                            format!("{when} · 命令：{command} {args}")
                        }
                    })
                    .foreground(Some(SemanticColorRole::Muted)),
                    dynamic(
                        move || rule.shown().get(),
                        |shown| shown.as_ref().map(command_text).into_any(),
                    ),
                    widget(settings_row_actions_bar()).children((
                        bind_target_dynamic(
                            widget(
                                Button::new("")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .label(move || {
                                if rule.enabled().get() && rule.allowed().get() {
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
                                    enabled: !(rule.enabled().get_untracked()
                                        && rule.allowed().get_untracked()),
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

    widget(settings_section_column()).children((list_section, import_card))
}

pub(super) fn build_hook_editor_body(store: Store<WorkbenchStore>) -> AnyView {
    let settings = store.settings();
    let matcher_kind_pills = bind_target(
        single_line_segmented("匹配模式").children((
            segmented_option("通配匹配")
                .selected(move || {
                    !matches!(
                        settings.draft_hook_matcher_kind().get().as_str(),
                        "exact" | "regex"
                    )
                })
                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        SettingsMsg::SetDraftHookMatcherKind("glob"),
                    ));
                }),
            segmented_option("精确匹配")
                .selected(move || settings.draft_hook_matcher_kind().get() == "exact")
                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        SettingsMsg::SetDraftHookMatcherKind("exact"),
                    ));
                }),
            segmented_option("正则匹配")
                .selected(move || settings.draft_hook_matcher_kind().get() == "regex")
                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        SettingsMsg::SetDraftHookMatcherKind("regex"),
                    ));
                }),
        )),
        target_ids::SETTINGS_HOOK_MATCHER_KIND,
    );
    let kind_option = move |label: &'static str, kind: &'static str| {
        segmented_option(label)
            .selected(move || settings.draft_hook_kind().get() == kind)
            .on_cx(move |_, _: &SegmentedOptionChosen, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::SetDraftHookKind(kind),
                ));
            })
    };
    let kind_pills = bind_target(
        single_line_segmented("触发后").children((
            kind_option("运行命令", "command"),
            kind_option("请求网址", "http"),
            kind_option("模型判断", "prompt"),
        )),
        target_ids::SETTINGS_HOOK_KIND,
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
                SelectOption::new("UserPromptSubmit", "用户提交提示词"),
                SelectOption::new("Stop", "停止生成时"),
                SelectOption::new("SubagentStart", "子代理启动时"),
                SelectOption::new("SubagentStop", "子代理结束时"),
                SelectOption::new("Notification", "系统通知时"),
                SelectOption::new("PreCompact", "上下文压缩前"),
                SelectOption::new("PermissionRequest", "权限请求时"),
            ])
            .value(move || Some(Arc::from(settings.draft_hook_event().get())))
            .on_cx(|_, event: &SelectChanged, cx| {
                let static_ev = match event.value.as_ref() {
                    "PostToolUse" => "PostToolUse",
                    "PostToolUseFailure" => "PostToolUseFailure",
                    "SessionStart" => "SessionStart",
                    "TurnEnd" => "TurnEnd",
                    "UserPromptSubmit" => "UserPromptSubmit",
                    "Stop" => "Stop",
                    "SubagentStart" => "SubagentStart",
                    "SubagentStop" => "SubagentStop",
                    "Notification" => "Notification",
                    "PreCompact" => "PreCompact",
                    "PermissionRequest" => "PermissionRequest",
                    _ => "PreToolUse",
                };
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::SetDraftHookEvent(static_ev),
                ));
            }),
        target_ids::SETTINGS_HOOK_EVENT,
    );

    drawer_form_section(
        None,
        vec![
            settings_row("规则标识")
                .stacked(true)
                .control(bind_target(
                    text_input()
                        .placeholder("规则标识（如 block-force-push）")
                        .model(settings.draft_hook_id()),
                    target_ids::SETTINGS_HOOK_ID,
                ))
                .into_any(),
            settings_row("触发事件").control(event_select).into_any(),
            settings_row("匹配策略")
                .control(matcher_kind_pills)
                .into_any(),
            settings_row("工具匹配规则")
                .stacked(true)
                .error(move || {
                    let matcher = settings.draft_hook_matcher().get();
                    let kind = settings.draft_hook_matcher_kind().get();
                    validate_hook_regex_error(&matcher, &kind).map(Arc::from)
                })
                .control(bind_target(
                    text_input()
                        .placeholder("如 terminal.*、^terminal\\..*$ 或 *")
                        .model(settings.draft_hook_matcher())
                        .bind(move |inp| {
                            let matcher = settings.draft_hook_matcher().get();
                            let kind = settings.draft_hook_matcher_kind().get();
                            inp.invalid = validate_hook_regex_error(&matcher, &kind).is_some();
                        }),
                    target_ids::SETTINGS_HOOK_MATCHER,
                ))
                .into_any(),
            settings_row("触发后").control(kind_pills).into_any(),
            when(
                move || settings.draft_hook_kind().get() == "http",
                move || {
                    settings_row("请求地址").stacked(true).control(bind_target(
                        text_input()
                            .placeholder("如 https://hooks.example.com/check")
                            .model(settings.draft_hook_url()),
                        target_ids::SETTINGS_HOOK_URL,
                    ))
                },
            )
            .into_any(),
            when(
                move || settings.draft_hook_kind().get() == "prompt",
                move || {
                    settings_row("判断要求").stacked(true).control(bind_target(
                        widget(TextArea::new("").auto_grow(3, 8))
                            .placeholder("如：只允许修改 docs 目录下的文件")
                            .model(settings.draft_hook_prompt()),
                        target_ids::SETTINGS_HOOK_PROMPT,
                    ))
                },
            )
            .into_any(),
            when(
                move || !matches!(settings.draft_hook_kind().get().as_str(), "http" | "prompt"),
                move || command_fields(store),
            )
            .into_any(),
            settings_row("超时时间（毫秒）")
                .stacked(true)
                .error(move || {
                    let raw = settings.draft_hook_timeout_ms().get();
                    let trimmed = raw.trim();
                    (!trimmed.is_empty() && !trimmed.parse::<u64>().is_ok_and(|v| v > 0))
                        .then(|| Arc::from("超时时间必须为大于 0 的整数毫秒"))
                })
                .control(bind_target(
                    text_input()
                        .placeholder("默认 10000")
                        .model(settings.draft_hook_timeout_ms())
                        .bind(move |inp| {
                            let raw = settings.draft_hook_timeout_ms().get();
                            let trimmed = raw.trim();
                            inp.invalid =
                                !trimmed.is_empty() && !trimmed.parse::<u64>().is_ok_and(|v| v > 0);
                        }),
                    target_ids::SETTINGS_HOOK_TIMEOUT_MS,
                ))
                .into_any(),
            settings_row("规则试运行测试")
                .hint("使用样例工具名验证匹配策略并预览执行命令")
                .stacked(true)
                .control(
                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Xs)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Stack::bar(0.0)
                                .gap_step(SpacingRole::Buttons)
                                .align(nana_ui::runtime::AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            widget(
                                Stack::row(0.0)
                                    .width(LengthSpec::Px(0.0))
                                    .grow(1.0)
                                    .shrink(1.0)
                                    .min_width(LengthSpec::Px(0.0))
                                    .with_layout(|l| {
                                        l.allow_shrink = true;
                                    }),
                            )
                            .children(bind_target(
                                text_input()
                                    .placeholder("样例工具名（默认 terminal.exec）")
                                    .model(settings.draft_hook_test_tool()),
                                target_ids::SETTINGS_HOOK_TEST_TOOL,
                            )),
                            bind_target(
                                switch("实际执行脚本")
                                    .checked(move || settings.draft_hook_test_execute().get())
                                    .on_cx(|_, ev: &nana_ui::runtime::ToggleChanged, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                SettingsMsg::ToggleDraftHookTestExecute(ev.checked),
                                            ),
                                        );
                                    }),
                                target_ids::SETTINGS_HOOK_TEST_EXECUTE,
                            ),
                            bind_target(
                                subtle_small_button("测试规则"),
                                target_ids::SETTINGS_HOOK_DRY_RUN,
                            )
                            .disabled(move || {
                                draft_hook_action_missing(store)
                                    || validate_hook_regex_error(
                                        &settings.draft_hook_matcher().get(),
                                        &settings.draft_hook_matcher_kind().get(),
                                    )
                                    .is_some()
                            })
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::TestHookDryRun,
                                ));
                            }),
                        )),
                        widget(TextArea::new("").auto_grow(2, 4))
                            .placeholder("可选样例参数 JSON（如 {\"command\":\"git status\"}）")
                            .model(settings.draft_hook_test_input()),
                        dynamic(
                            move || {
                                (
                                    settings.hook_dry_run_summary().get(),
                                    settings.hook_dry_run_ok().get(),
                                )
                            },
                            |(summary, ok)| {
                                if summary.is_empty() {
                                    return ().into_any();
                                }
                                let summary_owned = summary.clone();
                                callout(
                                    tabler::INFO_CIRCLE,
                                    if *ok {
                                        StatusTone::Success
                                    } else {
                                        StatusTone::Info
                                    },
                                    move || summary_owned.clone(),
                                )
                                .quiet()
                                .into_any()
                            },
                        ),
                    )),
                )
                .into_any(),
        ],
    )
}

pub(super) fn build_hook_editor_footer(store: Store<WorkbenchStore>) -> AnyView {
    let settings = store.settings();
    widget(settings_footer_bar())
        .children((
            bind_target(
                ghost_small_button("取消"),
                target_ids::SETTINGS_HOOK_CANCEL_EDIT,
            )
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::CancelEditHookRule,
                ));
            }),
            bind_target(
                primary_small_button("保存钩子规则"),
                target_ids::SETTINGS_HOOK_SAVE,
            )
            .disabled(move || {
                let timeout_raw = settings.draft_hook_timeout_ms().get();
                let timeout_trimmed = timeout_raw.trim();
                let timeout_invalid = !timeout_trimmed.is_empty()
                    && !timeout_trimmed.parse::<u64>().is_ok_and(|v| v > 0);
                settings.draft_hook_id().get().trim().is_empty()
                    || draft_hook_action_missing(store)
                    || timeout_invalid
                    || validate_hook_regex_error(
                        &settings.draft_hook_matcher().get(),
                        &settings.draft_hook_matcher_kind().get(),
                    )
                    .is_some()
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::SaveHookRule,
                ));
            }),
        ))
        .into_any()
}

pub(super) fn build_extensions_management_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let kind_pills = bind_target(
        single_line_segmented("运行方式").children((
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
                            .model(settings.draft_plugin_id())
                            .bind(move |inp| {
                                let raw = settings.draft_plugin_id().get();
                                let trimmed = raw.trim();
                                inp.invalid = !trimmed.is_empty() && !is_valid_plugin_id(trimmed);
                            }),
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

                widget(surface_item_card(SpacingStep::Xs)).children((
                    widget(settings_item_header()).children((
                        truncating_text(plugin.name()).foreground(Some(SemanticColorRole::Text)),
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

fn command_fields(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    widget(super::settings_section_column()).children((
        settings_row("执行命令").stacked(true).control(bind_target(
            text_input()
                .placeholder("如 python 或脚本路径")
                .model(settings.draft_hook_command()),
            target_ids::SETTINGS_HOOK_COMMAND,
        )),
        settings_row("命令参数（可选）")
            .stacked(true)
            .control(bind_target(
                text_input()
                    .placeholder("空格分隔参数（可选）")
                    .model(settings.draft_hook_args()),
                target_ids::SETTINGS_HOOK_ARGS,
            )),
        settings_row("工作目录（可选）").stacked(true).control(
            text_input()
                .placeholder("默认使用当前工作区根目录")
                .model(settings.draft_hook_cwd()),
        ),
        settings_row("环境变量（可选，每行 KEY=VALUE）")
            .stacked(true)
            .control(
                widget(TextArea::new("").auto_grow(2, 4))
                    .placeholder("每行一条，例如：NODE_ENV=production")
                    .model(settings.draft_hook_env()),
            ),
    ))
}
