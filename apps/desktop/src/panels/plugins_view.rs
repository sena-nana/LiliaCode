use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, button, empty_state, settings_row, status_badge, switch,
    text, text_input, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, LengthSpec, SemanticColorRole, SettingsGroup, Stack,
    StatusTone, Text, TextInput, ToggleChanged,
};
use nana_ui::theme::{RadiusTier, TextWeight, TypeRole, space};

use crate::panels::{CHAT_CONTENT_MAX_WIDTH, pill_button, settings_card, vertical_fill_scroll};
use crate::store::{
    ComposerSkillRowStoreFields, ContextProviderRowStoreFields, HookRuleRowStoreFields,
    McpServerRowStoreFields, RuntimeScopeRowStoreFields, RuntimeToolRowStoreFields,
    UserPluginRowStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
    mode_label_zh,
};
use crate::view::DesktopMessage;

pub fn build_plugins_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let header = widget(
        Stack::bar(space::SM)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Stack::column(space::XXS)
                .grow(1.0)
                .shrink(1.0)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            widget(
                Text::new("插件与扩展")
                    .role(TypeRole::Heading)
                    .weight(TextWeight::Semibold)
                    .color(SemanticColorRole::Text),
            ),
            text(move || {
                format!(
                    "当前模式: {} · {} 个作用域 · {} 个工具 · {} 个扩展",
                    mode_label_zh(&store.runtime_active_mode().get()),
                    store.runtime_scopes().len(),
                    store.runtime_tools().len(),
                    store.user_plugins().len()
                )
            })
            .foreground(Some(SemanticColorRole::Muted)),
        )),
        widget(Stack::row(space::SM).shrink(0.0)).children((
            button("刷新状态")
                .kind(ButtonKind::Subtle)
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::RefreshRuntime);
                }),
            button("返回工作区")
                .kind(ButtonKind::Subtle)
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::SelectTab(WorkbenchTab::Conversation));
                }),
        )),
    ));

    let plugins_list = widget(Stack::column(space::LG).min_width(LengthSpec::Px(0.0))).children((
        when(
            move || store.user_plugins().is_empty(),
            || {
                empty_state("暂未发现本地扩展")
                    .message(Some(Arc::from(
                        "可使用下方“新建本地扩展”生成新的本地扩展模板。",
                    )))
                    .compact(true)
            },
        ),
        store
            .user_plugins()
            .keyed(|plugin| plugin.plugin_id.clone())
            .each(|plugin| {
                let validate_id = plugin.plugin_id().get_untracked();
                let reload_id = validate_id.clone();

                widget(
                    Stack::column(space::SM)
                        .padding_xy(space::XXL, space::XL)
                        .surface(SemanticColorRole::Subtle)
                        .border(SemanticColorRole::BorderSoft, 1.0)
                        .radius(RadiusTier::Md)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    widget(
                        Stack::bar(space::XS)
                            .wrap(true)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        text(plugin.plugin_id()).foreground(Some(SemanticColorRole::Text)),
                        text(move || {
                            let name = plugin.name().get();
                            let version = plugin.version().get();
                            if name.is_empty() {
                                String::new()
                            } else if version.is_empty() {
                                name
                            } else {
                                format!("{name} v{version}")
                            }
                        })
                        .foreground(Some(SemanticColorRole::Muted))
                        .visible(move || !plugin.name().get().is_empty()),
                        widget(Stack::spacer()),
                        status_badge(move || {
                            if plugin.valid().get() {
                                Arc::from("有效")
                            } else {
                                Arc::from("无效")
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
                        button("校验").kind(ButtonKind::Subtle).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::ValidatePlugin(
                                    validate_id.clone(),
                                ));
                            },
                        ),
                        button("重载").kind(ButtonKind::Primary).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::ReloadPlugin(
                                    reload_id.clone(),
                                ));
                            },
                        ),
                    )),
                    text(plugin.path()).foreground(Some(SemanticColorRole::Muted)),
                    text(plugin.errors_summary())
                        .foreground(Some(SemanticColorRole::Danger))
                        .visible(move || !plugin.errors_summary().get().is_empty()),
                ))
            })
            .gap(space::LG),
    ));

    let extensions_card = widget(settings_card("已安装本地扩展")).children(
        widget(SettingsGroup::new()).children((
            settings_row("当前模式")
                .hint("不同模式会挂载对应能力集合")
                .divided(true)
                .control(
                    status_badge(move || {
                        Arc::from(mode_label_zh(&store.runtime_active_mode().get()))
                    })
                    .tone(StatusTone::Info)
                    .compact(true),
                ),
            settings_row("已发现扩展")
                .hint("校验本地扩展清单并热重载到当前作用域")
                .stacked(true)
                .control(plugins_list),
        )),
    );

    let scaffold_card = widget(settings_card("新建本地扩展")).children(
        widget(SettingsGroup::new()).children((
            settings_row("扩展标识")
                .hint("小写字母、数字、- 或 _，2~48 位")
                .divided(true)
                .stacked(true)
                .control(
                    text_input()
                        .placeholder("如 rust-workspace-helper")
                        .model(store.draft_plugin_id()),
                ),
            settings_row("显示名称")
                .divided(true)
                .stacked(true)
                .control(
                    text_input()
                        .placeholder("如 Rust Workspace Helper")
                        .model(store.draft_plugin_name()),
                ),
            settings_row("能力简介")
                .divided(true)
                .stacked(true)
                .control(
                    text_input()
                        .placeholder("一句话说明插件职责")
                        .model(store.draft_plugin_description()),
                ),
            settings_row("扩展类型")
                .hint("进程扩展可跨语言运行，Rust 扩展直接基于 Cargo 工程编译")
                .divided(true)
                .control(
                    widget(Stack::row(space::XS)).children((
                        widget(pill_button("进程扩展", ButtonKind::Subtle))
                            .kind(move || {
                                if store.draft_plugin_kind().get() != "rust_crate" {
                                    ButtonKind::Selected
                                } else {
                                    ButtonKind::Subtle
                                }
                            })
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::SetDraftPluginKind(
                                    "process",
                                ));
                            }),
                        widget(pill_button("Rust 扩展", ButtonKind::Subtle))
                            .kind(move || {
                                if store.draft_plugin_kind().get() == "rust_crate" {
                                    ButtonKind::Selected
                                } else {
                                    ButtonKind::Subtle
                                }
                            })
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::SetDraftPluginKind(
                                    "rust_crate",
                                ));
                            }),
                    )),
                ),
            settings_row("脚手架操作")
                .hint("在本地扩展目录创建新的扩展骨架")
                .control(
                    button("生成扩展模板")
                        .kind(ButtonKind::Primary)
                        .disabled(move || {
                            store.draft_plugin_id().get().trim().is_empty()
                                || store.draft_plugin_name().get().trim().is_empty()
                                || store.draft_plugin_description().get().trim().is_empty()
                        })
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::ScaffoldPlugin);
                        }),
                ),
        )),
    );

    let scopes_list = widget(Stack::column(space::LG).min_width(LengthSpec::Px(0.0))).children((
        when(
            move || store.runtime_scopes().is_empty(),
            || {
                empty_state("暂无运行作用域记录")
                    .message(Some(Arc::from("扩展激活后的作用域将在此处列出。")))
                    .compact(true)
            },
        ),
        store
            .runtime_scopes()
            .keyed(|scope| scope.scope_id.clone())
            .each(|scope| {
                widget(
                    Stack::bar(space::SM)
                        .wrap(true)
                        .padding_xy(space::XXL, space::LG)
                        .surface(SemanticColorRole::Subtle)
                        .border(SemanticColorRole::BorderSoft, 1.0)
                        .radius(RadiusTier::Md)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    text(scope.plugin_id()).foreground(Some(SemanticColorRole::Text)),
                    text(move || {
                        format!(
                            "{} · 代次 {}",
                            scope.scope_id().get(),
                            scope.generation().get()
                        )
                    })
                    .foreground(Some(SemanticColorRole::Muted)),
                    widget(Stack::spacer()),
                    status_badge(move || match scope.state().get().as_str() {
                        "Active" => Arc::from("运行中"),
                        "Disposed" => Arc::from("已释放"),
                        "FailedDirty" => Arc::from("异常"),
                        other => Arc::from(other.to_string()),
                    })
                    .tone(move || match scope.state().get().as_str() {
                        "Active" => StatusTone::Success,
                        "Disposed" => StatusTone::Neutral,
                        "FailedDirty" => StatusTone::Danger,
                        _ => StatusTone::Info,
                    })
                    .compact(true),
                ))
            })
            .gap(space::LG),
    ));

    let tools_list =
        widget(Stack::column(space::XS).min_width(LengthSpec::Px(0.0))).children((
            when(
                move || store.runtime_tools().is_empty(),
                || empty_state("当前模式暂无已注册工具").compact(true),
            ),
            widget(
                Stack::row(space::XS)
                    .wrap(true)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(store.runtime_tools().keyed(|tool| tool.name.clone()).each(
                |tool| {
                    status_badge(move || Arc::<str>::from(tool.name().get()))
                        .tone(StatusTone::Info)
                        .compact(true)
                },
            )),
        ));

    let providers_list =
        widget(Stack::column(space::XS).min_width(LengthSpec::Px(0.0))).children((
            when(
                move || store.runtime_context_providers().is_empty(),
                || empty_state("当前模式暂无已挂载上下文扩展").compact(true),
            ),
            widget(
                Stack::row(space::XS)
                    .wrap(true)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(
                store
                    .runtime_context_providers()
                    .keyed(|provider| provider.id.clone())
                    .each(|provider| {
                        status_badge(move || Arc::<str>::from(provider.id().get()))
                            .tone(StatusTone::Neutral)
                            .compact(true)
                    }),
            ),
        ));

    let runtime_card = widget(settings_card("运行时能力清单")).children(
        widget(SettingsGroup::new()).children((
            settings_row("运行作用域")
                .hint("已装载插件的隔离运行实例")
                .stacked(true)
                .divided(true)
                .control(scopes_list),
            settings_row("可用工具")
                .hint("当前模式下智能体可调用的工具能力")
                .stacked(true)
                .divided(true)
                .control(tools_list),
            settings_row("上下文扩展")
                .hint("自动注入工作区与会话信息的上下文提供者")
                .stacked(true)
                .control(providers_list),
        )),
    );

    let mcp_card = build_mcp_management_card(store);
    let skills_card = build_skills_management_card(store);
    let hooks_card = build_hooks_management_card(store);

    let centered_column = widget(
        Stack::column(space::XXXL)
            .padding_xy(space::PAGE, space::PAGE)
            .width(LengthSpec::Percent(100.0))
            .max_width(CHAT_CONTENT_MAX_WIDTH)
            .with_layout(|layout| {
                layout.margin_left = Some(LengthSpec::Auto);
                layout.margin_right = Some(LengthSpec::Auto);
            })
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        header,
        mcp_card,
        skills_card,
        hooks_card,
        extensions_card,
        scaffold_card,
        runtime_card,
    ));

    let scroll_content = widget(
        Stack::column(0.0)
            .width(LengthSpec::Fill)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(centered_column);

    widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0)))
        .children(widget(vertical_fill_scroll("插件与扩展")).children(scroll_content))
}

fn build_mcp_management_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let server_list = widget(Stack::column(space::LG).min_width(LengthSpec::Px(0.0))).children((
        when(
            move || store.mcp_servers().is_empty(),
            || {
                empty_state("暂未配置 MCP 服务器")
                    .message(Some(Arc::from(
                        "在下方添加本地命令行或远程 HTTP MCP 服务，即可接入外部工具。",
                    )))
                    .compact(true)
            },
        ),
        store
            .mcp_servers()
            .keyed(|row| format!("{}:{}", row.scope, row.name))
            .each(|row| {
                let toggle_name = row.name().get_untracked();
                let toggle_scope = row.scope().get_untracked();
                let edit_name = toggle_name.clone();
                let del_name = toggle_name.clone();
                let del_scope = toggle_scope.clone();
                widget(
                    Stack::column(space::XS)
                        .padding_xy(space::XXL, space::XL)
                        .surface(SemanticColorRole::Subtle)
                        .border(SemanticColorRole::BorderSoft, 1.0)
                        .radius(RadiusTier::Md)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    widget(
                        Stack::bar(space::XS)
                            .wrap(true)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        text(row.name()).foreground(Some(SemanticColorRole::Text)),
                        status_badge(move || Arc::<str>::from(row.transport().get()))
                            .tone(StatusTone::Info)
                            .compact(true),
                        status_badge(move || {
                            if row.scope().get() == "project" {
                                Arc::from("项目")
                            } else {
                                Arc::from("全局")
                            }
                        })
                        .tone(StatusTone::Neutral)
                        .compact(true),
                        widget(Stack::spacer()),
                        switch("").checked(move || row.enabled().get()).on_cx(
                            move |_, ev: &ToggleChanged, cx| {
                                cx.dispatch_program_all(DesktopMessage::ToggleMcpServer {
                                    name: toggle_name.clone(),
                                    scope: toggle_scope.clone(),
                                    enabled: ev.checked,
                                });
                            },
                        ),
                        widget(
                            Button::new("编辑")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::EditMcpServer(
                                edit_name.clone(),
                            ));
                        }),
                        widget(
                            Button::new("删除")
                                .kind(ButtonKind::Danger)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::DeleteMcpServer {
                                name: del_name.clone(),
                                scope: del_scope.clone(),
                            });
                        }),
                    )),
                    text(row.target_summary()).foreground(Some(SemanticColorRole::Muted)),
                ))
            })
            .gap(space::LG),
    ));

    let transport_pills = widget(Stack::row(space::XS)).children((
        widget(pill_button("命令行 (Stdio)", ButtonKind::Subtle))
            .kind(move || {
                if store.draft_mcp_transport().get() != "http" {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Subtle
                }
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::SetDraftMcpTransport("stdio"));
            }),
        widget(pill_button("远程 HTTP / SSE", ButtonKind::Subtle))
            .kind(move || {
                if store.draft_mcp_transport().get() == "http" {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Subtle
                }
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::SetDraftMcpTransport("http"));
            }),
    ));

    let stdio_fields = when(
        move || store.draft_mcp_transport().get() != "http",
        move || {
            widget(Stack::column(space::SM).min_width(LengthSpec::Px(0.0))).children((
                text_input()
                    .placeholder("启动命令（如 npx、uvx 或可执行文件路径）")
                    .model(store.draft_mcp_command()),
                text_input()
                    .placeholder(
                        "命令参数（空格分隔，如 -y @modelcontextprotocol/server-filesystem .）",
                    )
                    .model(store.draft_mcp_args()),
            ))
        },
    );

    let http_fields = when(
        move || store.draft_mcp_transport().get() == "http",
        move || {
            widget(Stack::column(space::SM).min_width(LengthSpec::Px(0.0))).children((
                text_input()
                    .placeholder("服务地址（如 https://mcp.example.com/sse）")
                    .model(store.draft_mcp_url()),
                widget(TextInput::new("").secure(true))
                    .placeholder("认证令牌（可选，保存至系统钥匙串）")
                    .model(store.draft_mcp_auth_token()),
            ))
        },
    );

    widget(settings_card("MCP 外部工具服务")).children(
        widget(SettingsGroup::new()).children((
            settings_row("已配置服务")
                .hint("支持全局与项目级 MCP 工具服务，可随时启停或移除")
                .divided(true)
                .stacked(true)
                .control(server_list),
            settings_row("新增或编辑服务").stacked(true).control(
                widget(Stack::column(space::SM).min_width(LengthSpec::Px(0.0))).children((
                    text_input()
                        .placeholder("服务名称（如 filesystem、github）")
                        .model(store.draft_mcp_name()),
                    transport_pills,
                    stdio_fields,
                    http_fields,
                    widget(
                        Stack::bar(space::SM)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        switch("调用前需用户审批").model(store.draft_mcp_requires_approval()),
                        widget(Stack::spacer()),
                        button("保存 MCP 服务")
                            .kind(ButtonKind::Primary)
                            .disabled(move || store.draft_mcp_name().get().trim().is_empty())
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::SaveMcpServer);
                            }),
                    )),
                )),
            ),
        )),
    )
}

fn build_skills_management_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let skills_list = widget(Stack::column(space::MD).min_width(LengthSpec::Px(0.0))).children((
        when(
            move || store.discovered_skills().is_empty(),
            || {
                empty_state("暂未发现技能包")
                    .message(Some(Arc::from(
                        "创建全局技能或打开包含技能目录的项目后，可在对话框输入 / 快速调用。",
                    )))
                    .compact(true)
            },
        ),
        store
            .discovered_skills()
            .keyed(|skill| format!("{}:{}", skill.source, skill.name))
            .each(|skill| {
                let use_name = skill.name().get_untracked();
                let del_name = use_name.clone();
                let is_global = skill.source().get_untracked() == "全局";
                widget(
                    Stack::column(space::XXS)
                        .padding_xy(space::XXL, space::LG)
                        .surface(SemanticColorRole::Subtle)
                        .border(SemanticColorRole::BorderSoft, 1.0)
                        .radius(RadiusTier::Md)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    widget(
                        Stack::bar(space::XS)
                            .wrap(true)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        text(move || format!("/{}", skill.name().get()))
                            .foreground(Some(SemanticColorRole::Accent)),
                        status_badge(move || Arc::<str>::from(skill.source().get()))
                            .tone(StatusTone::Neutral)
                            .compact(true),
                        widget(Stack::spacer()),
                        widget(
                            Button::new("在对话中使用")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::UseSkillInComposer(
                                use_name.clone(),
                            ));
                        }),
                        when(
                            move || is_global,
                            move || {
                                let name = del_name.clone();
                                widget(
                                    Button::new("删除")
                                        .kind(ButtonKind::Danger)
                                        .size(ControlSize::Small),
                                )
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::DeleteGlobalSkill(
                                            name.clone(),
                                        ));
                                    },
                                )
                            },
                        ),
                    )),
                    text(skill.description()).foreground(Some(SemanticColorRole::Muted)),
                ))
            })
            .gap(space::MD),
    ));

    widget(settings_card("技能管理 (Skills)")).children(
        widget(SettingsGroup::new()).children((
            settings_row("已发现技能")
                .hint("自动扫描全局与当前工作区技能，支持在输入框输入 / 触发")
                .divided(true)
                .stacked(true)
                .control(skills_list),
            settings_row("新建全局技能").stacked(true).control(
                widget(Stack::column(space::SM).min_width(LengthSpec::Px(0.0))).children((
                    text_input()
                        .placeholder("技能名称（如 code-review）")
                        .model(store.draft_skill_name()),
                    text_input()
                        .placeholder("一句话简介")
                        .model(store.draft_skill_description()),
                    text_input()
                        .placeholder("技能指令正文（调用该技能时注入的说明）")
                        .model(store.draft_skill_body()),
                    widget(Stack::bar(space::SM).justify(nana_ui::runtime::JustifySpec::End))
                        .children(
                            button("创建全局技能")
                                .kind(ButtonKind::Primary)
                                .disabled(move || {
                                    store.draft_skill_name().get().trim().is_empty()
                                        || store.draft_skill_body().get().trim().is_empty()
                                })
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::CreateGlobalSkill);
                                }),
                        ),
                )),
            ),
        )),
    )
}

fn build_hooks_management_card(store: Store<WorkbenchStore>) -> impl IntoView {
    const HOOK_EVENTS: [&str; 4] = ["PreToolUse", "PostToolUse", "SessionStart", "TurnEnd"];

    let hook_list = widget(Stack::column(space::MD).min_width(LengthSpec::Px(0.0))).children((
        when(
            move || store.hook_rules().is_empty(),
            || {
                empty_state("暂未配置生命周期 Hook")
                    .message(Some(Arc::from(
                        "添加 Hook 规则可在工具执行前后或会话节点运行自定义检查脚本。",
                    )))
                    .compact(true)
            },
        ),
        store
            .hook_rules()
            .keyed(|rule| format!("{}:{}", rule.scope, rule.id))
            .each(|rule| {
                let toggle_id = rule.id().get_untracked();
                let toggle_scope = rule.scope().get_untracked();
                let del_id = toggle_id.clone();
                let del_scope = toggle_scope.clone();
                widget(
                    Stack::column(space::XXS)
                        .padding_xy(space::XXL, space::LG)
                        .surface(SemanticColorRole::Subtle)
                        .border(SemanticColorRole::BorderSoft, 1.0)
                        .radius(RadiusTier::Md)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    widget(
                        Stack::bar(space::XS)
                            .wrap(true)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        text(rule.id()).foreground(Some(SemanticColorRole::Text)),
                        status_badge(move || Arc::<str>::from(rule.event().get()))
                            .tone(StatusTone::Info)
                            .compact(true),
                        status_badge(move || Arc::<str>::from(rule.matcher().get()))
                            .tone(StatusTone::Neutral)
                            .compact(true),
                        widget(Stack::spacer()),
                        switch("").checked(move || rule.enabled().get()).on_cx(
                            move |_, ev: &ToggleChanged, cx| {
                                cx.dispatch_program_all(DesktopMessage::ToggleHookRule {
                                    id: toggle_id.clone(),
                                    scope: toggle_scope.clone(),
                                    enabled: ev.checked,
                                });
                            },
                        ),
                        widget(
                            Button::new("删除")
                                .kind(ButtonKind::Danger)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::DeleteHookRule {
                                id: del_id.clone(),
                                scope: del_scope.clone(),
                            });
                        }),
                    )),
                    text(move || {
                        let args = rule.args_text().get();
                        if args.is_empty() {
                            rule.command().get()
                        } else {
                            format!("{} {args}", rule.command().get())
                        }
                    })
                    .foreground(Some(SemanticColorRole::Muted)),
                ))
            })
            .gap(space::MD),
    ));

    let event_pills = widget(Stack::row(space::XS).wrap(true)).with(|row| {
        for ev in HOOK_EVENTS {
            row.add(
                widget(pill_button(ev, ButtonKind::Subtle))
                    .kind(move || {
                        if store.draft_hook_event().get() == ev {
                            ButtonKind::Selected
                        } else {
                            ButtonKind::Subtle
                        }
                    })
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::SetDraftHookEvent(ev));
                    }),
            );
        }
    });

    widget(settings_card("生命周期 Hooks")).children(
        widget(SettingsGroup::new()).children((
            settings_row("已配置规则")
                .hint("拦截工具调用或监听会话生命周期事件")
                .divided(true)
                .stacked(true)
                .control(hook_list),
            settings_row("新增 Hook 规则").stacked(true).control(
                widget(Stack::column(space::SM).min_width(LengthSpec::Px(0.0))).children((
                    text_input()
                        .placeholder("规则标识（如 block-force-push）")
                        .model(store.draft_hook_id()),
                    event_pills,
                    text_input()
                        .placeholder("工具匹配规则（如 terminal.* 或 *）")
                        .model(store.draft_hook_matcher()),
                    text_input()
                        .placeholder("执行命令（如 python 或脚本路径）")
                        .model(store.draft_hook_command()),
                    text_input()
                        .placeholder("命令参数（空格分隔，可选）")
                        .model(store.draft_hook_args()),
                    widget(Stack::bar(space::SM).justify(nana_ui::runtime::JustifySpec::End))
                        .children(
                            button("添加 Hook 规则")
                                .kind(ButtonKind::Primary)
                                .disabled(move || {
                                    store.draft_hook_id().get().trim().is_empty()
                                        || store.draft_hook_command().get().trim().is_empty()
                                })
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::SaveHookRule);
                                }),
                        ),
                )),
            ),
        )),
    )
}
