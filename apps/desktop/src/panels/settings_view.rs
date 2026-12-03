use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, button, dynamic, empty_state, settings_row,
    status_badge, switch, text, text_input, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, JustifySpec, LengthSpec, QrCode, SemanticColorRole,
    SettingsGroup, Stack, StatusTone, Text, TextInput, ToggleChanged,
};
use nana_ui::theme::{RadiusTier, TextWeight, ThemeAppearance, TypeRole, space};

use crate::panels::{CHAT_CONTENT_MAX_WIDTH, pill_button, settings_card, vertical_fill_scroll};
use crate::store::{
    AutomationItemRowStoreFields, AutomationRunRowStoreFields, ComposerSkillRowStoreFields,
    ContextProviderRowStoreFields, CustomProfileRowStoreFields, DetectedEnvProviderRowStoreFields,
    HookRuleRowStoreFields, McpServerRowStoreFields, MemoryItemRowStoreFields,
    MigrationRunRowStoreFields, ProviderProfileRowStoreFields, RemoteDeviceRowStoreFields,
    RuntimeScopeRowStoreFields, RuntimeToolRowStoreFields, SettingsSection,
    UserPluginRowStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, mode_label_zh,
};
use crate::view::DesktopMessage;

pub fn build_settings_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let header = widget(Stack::bar(space::SM).min_width(LengthSpec::Px(0.0))).children((
        widget(
            Text::new("外观")
                .role(TypeRole::Heading)
                .weight(TextWeight::Semibold)
                .color(SemanticColorRole::Text),
        )
        .value(move || store.active_settings_section().get().label_zh().to_owned()),
        widget(Stack::spacer()),
        when(
            move || {
                matches!(
                    store.active_settings_section().get(),
                    SettingsSection::Extensions
                        | SettingsSection::Telemetry
                        | SettingsSection::Mcp
                        | SettingsSection::Skills
                        | SettingsSection::Hooks
                )
            },
            || {
                button("刷新状态")
                    .kind(ButtonKind::Subtle)
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::RefreshRuntime);
                    })
            },
        ),
    ));

    let section_body = dynamic(
        move || store.active_settings_section().get(),
        move |section| match section {
            SettingsSection::Appearance => build_appearance_card(store).into_any(),
            SettingsSection::Providers => build_providers_card(store).into_any(),
            SettingsSection::WebSearch => build_web_search_card(store).into_any(),
            SettingsSection::Profiles => build_custom_profiles_card(store).into_any(),
            SettingsSection::Mcp => build_mcp_management_card(store).into_any(),
            SettingsSection::Skills => build_skills_management_card(store).into_any(),
            SettingsSection::Hooks => build_hooks_management_card(store).into_any(),
            SettingsSection::Extensions => build_extensions_management_view(store).into_any(),
            SettingsSection::Memories => build_memories_card(store).into_any(),
            SettingsSection::Automations => build_automations_card(store).into_any(),
            SettingsSection::DataImport => build_legacy_import_card(store).into_any(),
            SettingsSection::Remote => build_remote_card(store).into_any(),
            SettingsSection::Telemetry => build_telemetry_card(store).into_any(),
        },
    );

    let centered_column = widget(
        Stack::column(space::PAGE_TIGHT)
            .padding_xy(space::PAGE, space::PAGE)
            .width(LengthSpec::Percent(100.0))
            .max_width(CHAT_CONTENT_MAX_WIDTH)
            .with_layout(|layout| {
                layout.margin_left = Some(LengthSpec::Auto);
                layout.margin_right = Some(LengthSpec::Auto);
            })
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((header, section_body));

    let scroll_content = widget(
        Stack::column(0.0)
            .width(LengthSpec::Fill)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(centered_column);

    widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0)))
        .children(widget(vertical_fill_scroll("设置")).children(scroll_content))
}

fn build_appearance_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let theme_card = widget(settings_card("主题外观")).children(
        widget(SettingsGroup::new()).children(
            settings_row("界面主题")
                .hint("切换浅色或深色界面外观")
                .first_in_group(true)
                .last_in_group(true)
                .control(
                    widget(Stack::row(space::SM)).children((
                        button("浅色")
                            .kind(move || {
                                if store.theme_name().get() == "light" {
                                    ButtonKind::Selected
                                } else {
                                    ButtonKind::Subtle
                                }
                            })
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::SetTheme(
                                    ThemeAppearance::Light,
                                ));
                            }),
                        button("深色")
                            .kind(move || {
                                if store.theme_name().get() == "dark" {
                                    ButtonKind::Selected
                                } else {
                                    ButtonKind::Subtle
                                }
                            })
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::SetTheme(
                                    ThemeAppearance::Dark,
                                ));
                            }),
                    )),
                ),
        ),
    );

    let layout_card = widget(settings_card("工作区布局")).children(
        widget(SettingsGroup::new()).children((
            settings_row("左侧会话栏")
                .hint("控制项目树与历史会话侧边栏的显示")
                .divided(true)
                .control(
                    switch("")
                        .checked(move || store.sidebar_visible().get())
                        .on_cx(move |_, event: &ToggleChanged, cx| {
                            if event.checked != store.sidebar_visible().get_untracked() {
                                cx.dispatch_program_all(DesktopMessage::ToggleSidebar);
                            }
                        }),
                ),
            settings_row("右侧工作台面板")
                .hint("控制右侧代码变更、文件与终端等工作台面板的默认显示")
                .divided(true)
                .control(
                    switch("")
                        .checked(move || store.inspector_visible().get())
                        .on_cx(move |_, event: &ToggleChanged, cx| {
                            if event.checked != store.inspector_visible().get_untracked() {
                                cx.dispatch_program_all(DesktopMessage::ToggleInspector);
                            }
                        }),
                ),
            settings_row("代码差异视图")
                .hint("设置“变更”标签页的默认对比布局")
                .control(
                    widget(Stack::row(space::SM)).children((
                        button("统一")
                            .kind(move || {
                                if !store.diff_split_layout().get() {
                                    ButtonKind::Selected
                                } else {
                                    ButtonKind::Subtle
                                }
                            })
                            .on_cx(move |_, _: &Activate, cx| {
                                if store.diff_split_layout().get_untracked() {
                                    cx.dispatch_program_all(DesktopMessage::ToggleDiffLayout);
                                }
                            }),
                        button("分栏")
                            .kind(move || {
                                if store.diff_split_layout().get() {
                                    ButtonKind::Selected
                                } else {
                                    ButtonKind::Subtle
                                }
                            })
                            .on_cx(move |_, _: &Activate, cx| {
                                if !store.diff_split_layout().get_untracked() {
                                    cx.dispatch_program_all(DesktopMessage::ToggleDiffLayout);
                                }
                            }),
                    )),
                ),
        )),
    );

    widget(Stack::column(space::XXXL).min_width(LengthSpec::Px(0.0)))
        .children((theme_card, layout_card))
}

fn build_providers_card(store: Store<WorkbenchStore>) -> impl IntoView {
    const PRESETS: [(&str, &str, &str); 5] = [
        ("OpenAI", "openai", "openai-main"),
        ("Anthropic", "anthropic", "anthropic-main"),
        ("DeepSeek", "deepseek", "deepseek-main"),
        ("Ollama (本地)", "ollama", "ollama-local"),
        ("自定义", "custom", "custom-provider"),
    ];

    let preset_pills = widget(
        Stack::bar(space::XS)
            .wrap(true)
            .min_width(LengthSpec::Px(0.0)),
    )
    .with(|row| {
        for (label, preset_key, expected_id) in PRESETS {
            row.add(
                widget(pill_button(label, ButtonKind::Subtle))
                    .kind(move || {
                        if store.draft_provider_id().get() == expected_id {
                            ButtonKind::Selected
                        } else {
                            ButtonKind::Subtle
                        }
                    })
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::ApplyProviderPreset(preset_key));
                    }),
            );
        }
    });

    let status_and_preset_card = widget(settings_card("服务状态与预设")).children(
        widget(SettingsGroup::new()).children((
            settings_row("连接状态")
                .hint("当前默认模型服务的配置与就绪状态")
                .divided(true)
                .control(
                    widget(Stack::row(space::XS)).children((
                        text(move || {
                            let providers = store.providers().get();
                            providers
                                .iter()
                                .find(|p| p.is_default)
                                .or_else(|| providers.first())
                                .map(|p| p.model.clone())
                                .filter(|m| !m.trim().is_empty())
                                .unwrap_or_else(|| String::from("暂无默认模型"))
                        })
                        .foreground(Some(SemanticColorRole::Muted)),
                        status_badge(move || {
                            if store.provider_ready().get() {
                                Arc::from("已就绪")
                            } else {
                                Arc::from("未配置")
                            }
                        })
                        .tone(move || {
                            if store.provider_ready().get() {
                                StatusTone::Success
                            } else {
                                StatusTone::Warning
                            }
                        })
                        .compact(true),
                    )),
                ),
            settings_row("快速模板")
                .hint("选择常用服务模板以预填协议、接口与默认模型")
                .stacked(true)
                .control(preset_pills),
        )),
    );

    let provider_list = widget(Stack::column(space::LG).min_width(LengthSpec::Px(0.0))).children((
        when(
            move || store.providers().is_empty(),
            || {
                empty_state("暂未配置模型服务")
                    .message(Some(Arc::from(
                        "在下方新增或选择模板并保存，即可启用智能代理对话。",
                    )))
                    .compact(true)
            },
        ),
        store
            .providers()
            .keyed(|provider| provider.id.clone())
            .each(move |provider| {
                let default_id = provider.id().get_untracked();
                let edit_id = default_id.clone();
                let test_id = default_id.clone();
                let delete_id = default_id.clone();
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
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        text(provider.id()).foreground(Some(SemanticColorRole::Text)),
                        widget(Stack::spacer()),
                        status_badge(move || Arc::<str>::from(provider.protocol_family().get()))
                            .tone(StatusTone::Info)
                            .compact(true),
                        status_badge(move || {
                            if provider.has_credential().get() {
                                Arc::from("已配置密钥")
                            } else if provider.is_local_keyless().get() {
                                Arc::from("本地免密钥")
                            } else {
                                Arc::from("未配置密钥")
                            }
                        })
                        .tone(move || {
                            if provider.has_credential().get() {
                                StatusTone::Success
                            } else if provider.is_local_keyless().get() {
                                StatusTone::Info
                            } else {
                                StatusTone::Warning
                            }
                        })
                        .compact(true),
                        when(
                            move || provider.is_default().get(),
                            || status_badge("默认").tone(StatusTone::Success).compact(true),
                        ),
                    )),
                    text(move || {
                        format!("{} · {}", provider.model().get(), provider.endpoint().get())
                    })
                    .foreground(Some(SemanticColorRole::Muted)),
                    widget(
                        Stack::bar(space::XS)
                            .wrap(true)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        when(
                            move || !provider.is_default().get(),
                            move || {
                                let id = default_id.clone();
                                widget(
                                    Button::new("设为默认")
                                        .kind(ButtonKind::Subtle)
                                        .size(ControlSize::Small),
                                )
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            DesktopMessage::SetDefaultProvider(id.clone()),
                                        );
                                    },
                                )
                            },
                        ),
                        widget(
                            Button::new("编辑")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::EditProviderProfile(
                                edit_id.clone(),
                            ));
                        }),
                        widget(
                            Button::new("测试连接")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .disabled(move || store.provider_testing().get())
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::TestProviderConnection(Some(
                                test_id.clone(),
                            )));
                        }),
                        widget(Stack::spacer()),
                        widget(
                            Button::new("删除")
                                .kind(ButtonKind::Danger)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::DeleteProviderProfile(
                                delete_id.clone(),
                            ));
                        }),
                    )),
                ))
            })
            .gap(space::LG),
    ));

    let env_detected_card = when(
        move || !store.detected_env_providers().is_empty(),
        move || {
            widget(settings_card("检测到环境变量中的密钥")).children(
                widget(SettingsGroup::new()).children(
                    settings_row("可一键导入系统钥匙串")
                        .hint("从当前运行环境的 API 密钥环境变量导入为本地加密凭据，不以明文落盘")
                        .stacked(true)
                        .control(
                            store
                                .detected_env_providers()
                                .keyed(|item| item.env_var.clone())
                                .each(|item| {
                                    let env_var = item.env_var().get_untracked();
                                    widget(
                                        Stack::bar(space::SM)
                                            .padding_xy(space::XXL, space::LG)
                                            .surface(SemanticColorRole::Subtle)
                                            .border(SemanticColorRole::BorderSoft, 1.0)
                                            .radius(RadiusTier::Md)
                                            .min_width(LengthSpec::Px(0.0)),
                                    )
                                    .children((
                                        text(move || {
                                            format!(
                                                "{} ({}) · {}",
                                                item.label().get(),
                                                item.env_var().get(),
                                                item.masked_preview().get()
                                            )
                                        })
                                        .foreground(Some(SemanticColorRole::Text)),
                                        widget(Stack::spacer()),
                                        widget(
                                            Button::new("导入到钥匙串")
                                                .kind(ButtonKind::Primary)
                                                .size(ControlSize::Small),
                                        )
                                        .on_cx(
                                            move |_, _: &Activate, cx| {
                                                cx.dispatch_program_all(
                                                    DesktopMessage::ImportEnvProvider(
                                                        env_var.clone(),
                                                    ),
                                                );
                                            },
                                        ),
                                    ))
                                })
                                .gap(space::MD),
                        ),
                ),
            )
        },
    );

    let saved_card = widget(settings_card("已保存的模型服务")).children(
        widget(SettingsGroup::new()).children(
            settings_row("服务列表")
                .hint("密钥安全保存在系统钥匙串中，配置文件仅保存非敏感元数据")
                .stacked(true)
                .control(provider_list),
        ),
    );

    let form_card = widget(settings_card("新增或更新服务配置")).children(
        widget(SettingsGroup::new()).children((
            settings_row("配置标识")
                .hint("用于区分不同服务配置的唯一标识")
                .divided(true)
                .stacked(true)
                .control(
                    text_input()
                        .placeholder("如 openai-main")
                        .model(store.draft_provider_id()),
                ),
            settings_row("协议类型")
                .hint("支持 OpenAI 兼容接口或 Anthropic 接口")
                .divided(true)
                .stacked(true)
                .control(
                    text_input()
                        .placeholder("OpenAI 兼容接口或 Anthropic")
                        .model(store.draft_protocol_family()),
                ),
            settings_row("接口地址")
                .divided(true)
                .stacked(true)
                .control(
                    text_input()
                        .placeholder("如 https://api.openai.com/v1")
                        .model(store.draft_endpoint()),
                ),
            settings_row("默认模型")
                .divided(true)
                .stacked(true)
                .control(
                    text_input()
                        .placeholder("如 gpt-4o-mini")
                        .model(store.draft_model()),
                ),
            settings_row("API 密钥")
                .hint("保存时自动写入系统钥匙串，不写明文；本地 Ollama 可留空")
                .divided(true)
                .stacked(true)
                .control(
                    widget(TextInput::new("").secure(true))
                        .placeholder("输入 API 密钥（编辑已有配置且无需更换密钥时可留空）")
                        .model(store.draft_api_key()),
                ),
            settings_row("默认与保存").stacked(true).control(
                widget(Stack::column(space::SM).min_width(LengthSpec::Px(0.0))).children((
                    widget(
                        Stack::bar(space::SM)
                            .wrap(true)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        switch("设为默认模型服务").model(store.draft_provider_is_default()),
                        widget(Stack::spacer()),
                        when(
                            move || !store.editing_provider_id().get().is_empty(),
                            || {
                                button("取消编辑").kind(ButtonKind::Subtle).on_cx(
                                    |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::ResetProviderForm);
                                    },
                                )
                            },
                        ),
                        button("测试连接")
                            .kind(ButtonKind::Subtle)
                            .disabled(move || {
                                store.provider_testing().get()
                                    || store.draft_endpoint().get().trim().is_empty()
                            })
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::TestProviderConnection(
                                    None,
                                ));
                            }),
                        button("保存配置")
                            .kind(ButtonKind::Primary)
                            .disabled(move || {
                                store.draft_provider_id().get().trim().is_empty()
                                    || store.draft_protocol_family().get().trim().is_empty()
                                    || store.draft_endpoint().get().trim().is_empty()
                                    || store.draft_model().get().trim().is_empty()
                            })
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::SaveProviderProfile);
                            }),
                    )),
                    when(
                        move || !store.provider_test_status().get().trim().is_empty(),
                        move || {
                            text(move || store.provider_test_status().get())
                                .foreground(Some(SemanticColorRole::Muted))
                        },
                    ),
                )),
            ),
        )),
    );

    widget(Stack::column(space::XXXL).min_width(LengthSpec::Px(0.0))).children((
        status_and_preset_card,
        env_detected_card,
        saved_card,
        form_card,
    ))
}

fn build_web_search_card(store: Store<WorkbenchStore>) -> impl IntoView {
    const PROVIDERS: [(&str, &str); 7] = [
        ("自动选择", "auto"),
        ("Tavily", "tavily"),
        ("Brave", "brave"),
        ("Exa", "exa"),
        ("SearXNG", "searxng"),
        ("DuckDuckGo", "duckduckgo"),
        ("Wikipedia", "wikipedia"),
    ];

    let provider_pills = widget(
        Stack::bar(space::XS)
            .wrap(true)
            .min_width(LengthSpec::Px(0.0)),
    )
    .with(|row| {
        for (label, key) in PROVIDERS {
            row.add(
                widget(pill_button(label, ButtonKind::Subtle))
                    .kind(move || {
                        if store.web_search_provider().get() == key {
                            ButtonKind::Selected
                        } else {
                            ButtonKind::Subtle
                        }
                    })
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::SelectWebSearchProvider(key));
                    }),
            );
        }
    });

    let search_card = widget(settings_card("联网搜索服务")).children(
        widget(SettingsGroup::new()).children((
            settings_row("搜索引擎")
                .hint("配置联网检索来源；自动模式在未配密钥时优先使用免密钥检索")
                .divided(true)
                .stacked(true)
                .control(provider_pills),
            settings_row("密钥状态").divided(true).control(
                status_badge(move || {
                    let provider = store.web_search_provider().get();
                    if store.web_search_has_key().get() {
                        Arc::from("已配置密钥")
                    } else if matches!(provider.as_str(), "auto" | "duckduckgo" | "wikipedia") {
                        Arc::from("免密钥可用")
                    } else {
                        Arc::from("未配置密钥")
                    }
                })
                .tone(move || {
                    let provider = store.web_search_provider().get();
                    if store.web_search_has_key().get() {
                        StatusTone::Success
                    } else if matches!(provider.as_str(), "auto" | "duckduckgo" | "wikipedia") {
                        StatusTone::Info
                    } else {
                        StatusTone::Warning
                    }
                })
                .compact(true),
            ),
            settings_row("API 密钥")
                .hint("保存时安全写入系统钥匙串，不落盘明文")
                .divided(true)
                .stacked(true)
                .control(
                    widget(TextInput::new("").secure(true))
                        .placeholder("输入搜索服务 API 密钥（可选）")
                        .model(store.web_search_api_key()),
                ),
            settings_row("自定义接口地址")
                .hint("适用于自托管 SearXNG 或企业代理地址，留空使用默认地址")
                .divided(true)
                .stacked(true)
                .control(
                    text_input()
                        .placeholder("如 https://search.example.com/search")
                        .model(store.web_search_endpoint()),
                ),
            settings_row("默认返回条数")
                .hint("每次检索返回的结果数量（1~20）")
                .divided(true)
                .stacked(true)
                .control(
                    text_input()
                        .placeholder("5")
                        .model(store.web_search_max_results()),
                ),
            settings_row("保存配置").control(
                button("保存联网搜索配置").kind(ButtonKind::Primary).on_cx(
                    |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::SaveWebSearchConfig);
                    },
                ),
            ),
        )),
    );

    widget(Stack::column(space::XXXL).min_width(LengthSpec::Px(0.0))).children(search_card)
}

fn build_remote_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let host_card = widget(settings_card("远程主机控制")).children(
        widget(SettingsGroup::new()).children((
            settings_row("远程访问")
                .hint("允许已配对移动端连接并查看任务进度")
                .divided(true)
                .control(
                    widget(Stack::row(space::SM)).children((
                        status_badge(move || {
                            if store.remote_host_enabled().get() {
                                Arc::from("已启用")
                            } else {
                                Arc::from("已停用")
                            }
                        })
                        .tone(move || {
                            if store.remote_host_enabled().get() {
                                StatusTone::Success
                            } else {
                                StatusTone::Neutral
                            }
                        })
                        .compact(true),
                        button(move || {
                            if store.remote_host_enabled().get() {
                                String::from("停用")
                            } else {
                                String::from("启用")
                            }
                        })
                        .kind(move || {
                            if store.remote_host_enabled().get() {
                                ButtonKind::Subtle
                            } else {
                                ButtonKind::Primary
                            }
                        })
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::RemoteToggleHost);
                        }),
                    )),
                ),
            settings_row("连接状态").divided(true).control(
                text(move || store.remote_state_label().get())
                    .foreground(Some(SemanticColorRole::Muted)),
            ),
            settings_row("主机名称").control(
                text(move || store.remote_pc_name().get())
                    .foreground(Some(SemanticColorRole::Muted)),
            ),
        )),
    );

    let pairing_card = widget(settings_card("设备配对")).children(
        widget(SettingsGroup::new()).children(
            settings_row("扫码配对")
                .hint("生成一次性配对二维码以连接移动客户端")
                .stacked(true)
                .control(
                    widget(Stack::column(space::SM).min_width(LengthSpec::Px(0.0))).children((
                        widget(Stack::row(space::SM)).children((
                            button("开始配对")
                                .kind(ButtonKind::Primary)
                                .disabled(move || {
                                    !store.remote_host_enabled().get()
                                        || !store.remote_pairing_uri().get().is_empty()
                                })
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::RemoteStartPairing);
                                }),
                            button("取消配对")
                                .kind(ButtonKind::Subtle)
                                .disabled(move || store.remote_pairing_uri().get().is_empty())
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::RemoteCancelPairing);
                                }),
                        )),
                        dynamic(
                            move || store.remote_pairing_uri().get(),
                            move |uri| {
                                if uri.is_empty() {
                                    widget(Stack::column(0.0)).into_any()
                                } else {
                                    let qr_view = match QrCode::encode(uri.as_bytes(), 180.0) {
                                        Ok(qr) => widget(qr.label("远程配对二维码")).into_any(),
                                        Err(_) => text("无法生成二维码")
                                            .foreground(Some(SemanticColorRole::Warning))
                                            .into_any(),
                                    };
                                    widget(
                                        Stack::column(space::SM)
                                            .padding(space::XXXL)
                                            .surface(SemanticColorRole::Subtle)
                                            .border(SemanticColorRole::BorderSoft, 1.0)
                                            .radius(RadiusTier::Md)
                                            .min_width(LengthSpec::Px(0.0)),
                                    )
                                    .children((
                                        qr_view,
                                        text(uri.clone())
                                            .foreground(Some(SemanticColorRole::Muted)),
                                    ))
                                    .into_any()
                                }
                            },
                        ),
                    )),
                ),
        ),
    );

    let devices_card = widget(settings_card("已授权设备")).children(
        widget(SettingsGroup::new()).children(
            settings_row("设备列表").stacked(true).control(
                widget(Stack::column(space::LG).min_width(LengthSpec::Px(0.0))).children((
                    when(
                        move || store.remote_devices().is_empty(),
                        || {
                            empty_state("暂无已配对设备")
                                .message(Some(Arc::from(
                                    "启用远程控制并点击“开始配对”后，可扫码绑定移动设备。",
                                )))
                                .compact(true)
                        },
                    ),
                    store
                        .remote_devices()
                        .keyed(|device| device.device_id.clone())
                        .each(|device| {
                            let device_id = device.device_id().get_untracked();
                            widget(
                                Stack::bar(space::SM)
                                    .padding_xy(space::XXL, space::LG)
                                    .surface(SemanticColorRole::Subtle)
                                    .border(SemanticColorRole::BorderSoft, 1.0)
                                    .radius(RadiusTier::Md),
                            )
                            .children((
                                text(device.device_name())
                                    .foreground(Some(SemanticColorRole::Text)),
                                text(device.device_id()).foreground(Some(SemanticColorRole::Muted)),
                                widget(Stack::spacer()),
                                button("撤销").kind(ButtonKind::Danger).on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            DesktopMessage::RemoteRevokeDevice(device_id.clone()),
                                        );
                                    },
                                ),
                            ))
                        })
                        .gap(space::LG),
                )),
            ),
        ),
    );

    widget(Stack::column(space::XXXL).min_width(LengthSpec::Px(0.0))).children((
        host_card,
        pairing_card,
        devices_card,
    ))
}

fn build_telemetry_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let cache_card = widget(settings_card("上下文缓存与 Token")).children(
        widget(SettingsGroup::new()).children((
            settings_row("上下文缓存命中").divided(true).control(
                status_badge(move || Arc::<str>::from(store.cache_hit_label().get()))
                    .tone(move || {
                        if store.cache_hit_label().get() == "--" {
                            StatusTone::Neutral
                        } else {
                            StatusTone::Info
                        }
                    })
                    .compact(true),
            ),
            settings_row("缓存读取").divided(true).control(
                text(move || format!("{} tok", store.cache_read_tokens().get()))
                    .foreground(Some(SemanticColorRole::Muted)),
            ),
            settings_row("缓存写入").divided(true).control(
                text(move || format!("{} tok", store.cache_creation_tokens().get()))
                    .foreground(Some(SemanticColorRole::Muted)),
            ),
            settings_row("累计消耗 Token").control(
                text(move || format!("{} tok", store.total_tokens().get()))
                    .foreground(Some(SemanticColorRole::Text)),
            ),
        )),
    );

    let runtime_card = widget(settings_card("运行时状态")).children(
        widget(SettingsGroup::new()).children((
            settings_row("当前工作模式").divided(true).control(
                status_badge(move || {
                    Arc::<str>::from(crate::store::mode_label_zh(&store.active_mode().get()))
                })
                .tone(StatusTone::Info)
                .compact(true),
            ),
            settings_row("模型服务状态").divided(true).control(
                status_badge(move || {
                    if store.provider_ready().get() {
                        Arc::from("已就绪")
                    } else {
                        Arc::from("未配置")
                    }
                })
                .tone(move || {
                    if store.provider_ready().get() {
                        StatusTone::Success
                    } else {
                        StatusTone::Warning
                    }
                })
                .compact(true),
            ),
            settings_row("已挂载能力").control(
                text(move || {
                    format!(
                        "{} 个作用域 · {} 个工具 · {} 个扩展",
                        store.runtime_scopes().len(),
                        store.runtime_tools().len(),
                        store.user_plugins().len()
                    )
                })
                .foreground(Some(SemanticColorRole::Muted)),
            ),
        )),
    );

    let capabilities_card = build_runtime_capabilities_card(store);

    widget(Stack::column(space::XXXL).min_width(LengthSpec::Px(0.0))).children((
        cache_card,
        runtime_card,
        capabilities_card,
    ))
}

fn build_runtime_capabilities_card(store: Store<WorkbenchStore>) -> impl IntoView {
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

    widget(settings_card("运行时能力清单")).children(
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
    )
}

fn build_memories_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let scope_pills = widget(Stack::row(space::XS).wrap(true)).children((
        widget(pill_button("全局记忆", ButtonKind::Subtle))
            .kind(move || {
                if store.draft_memory_scope().get() != "project" {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Subtle
                }
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::SetDraftMemoryScope("global"));
            }),
        widget(pill_button("当前项目", ButtonKind::Subtle))
            .kind(move || {
                if store.draft_memory_scope().get() == "project" {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Subtle
                }
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::SetDraftMemoryScope("project"));
            }),
    ));

    let list_card = widget(settings_card("已保存记忆")).children(
        widget(Stack::column(space::MD).min_width(LengthSpec::Px(0.0))).children((
            when(
                move || store.memories().is_empty(),
                || {
                    empty_state("暂无长期记忆")
                        .message(Some(Arc::from(
                            "对话中自动提取或手动添加的偏好与项目约定会保存在此处，并在后续会话自动注入。",
                        )))
                        .compact(true)
                },
            ),
            store
                .memories()
                .keyed(|row| row.id.clone())
                .each(|row| {
                    let edit_id = row.id().get_untracked();
                    let del_id = edit_id.clone();
                    widget(
                        Stack::column(space::XS)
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
                            text(row.title()).foreground(Some(SemanticColorRole::Text)),
                            status_badge(move || match row.scope().get().as_str() {
                                "project" => Arc::from("项目"),
                                "task" => Arc::from("任务"),
                                _ => Arc::from("全局"),
                            })
                            .tone(StatusTone::Info)
                            .compact(true),
                            status_badge(move || {
                                if row.source().get() == "auto_extracted" {
                                    Arc::from("自动提取")
                                } else {
                                    Arc::from("手动")
                                }
                            })
                            .tone(StatusTone::Neutral)
                            .compact(true),
                            widget(Stack::spacer()),
                            widget(
                                Button::new("编辑")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::EditMemory(
                                    edit_id.clone(),
                                ));
                            }),
                            widget(
                                Button::new("删除")
                                    .kind(ButtonKind::Danger)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::DeleteMemory(
                                    del_id.clone(),
                                ));
                            }),
                        )),
                        text(row.content()).foreground(Some(SemanticColorRole::Muted)),
                        when(
                            move || !row.tags_text().get().is_empty(),
                            move || {
                                text(move || format!("标签: {}", row.tags_text().get()))
                                    .foreground(Some(SemanticColorRole::Faint))
                            },
                        ),
                    ))
                })
                .gap(space::MD),
        )),
    );

    let add_card = widget(settings_card("新增长期记忆")).children(
        widget(SettingsGroup::new()).children((
            settings_row("作用范围").divided(true).control(scope_pills),
            settings_row("标题").divided(true).stacked(true).control(
                text_input()
                    .placeholder("如：代码风格偏好")
                    .model(store.draft_memory_title()),
            ),
            settings_row("记忆内容")
                .divided(true)
                .stacked(true)
                .control(
                    text_input()
                        .placeholder("输入需要记住的约定、背景事实或偏好...")
                        .model(store.draft_memory_content()),
                ),
            settings_row("标签（可选）")
                .divided(true)
                .stacked(true)
                .control(
                    text_input()
                        .placeholder("用逗号分隔，如 rust, ui")
                        .model(store.draft_memory_tags()),
                ),
            settings_row("保存").control(
                widget(Stack::row(space::XS).wrap(true).align(AlignSpec::Center)).children((
                    button("保存记忆")
                        .label(move || {
                            if store.draft_editing_memory_id().get().is_empty() {
                                String::from("保存记忆")
                            } else {
                                String::from("更新记忆")
                            }
                        })
                        .kind(ButtonKind::Primary)
                        .disabled(move || {
                            store.draft_memory_title().get().trim().is_empty()
                                || store.draft_memory_content().get().trim().is_empty()
                        })
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::SaveMemory);
                        }),
                    when(
                        move || !store.draft_editing_memory_id().get().is_empty(),
                        || {
                            button("取消编辑").kind(ButtonKind::Text).on_cx(
                                |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::CancelEditMemory);
                                },
                            )
                        },
                    ),
                )),
            ),
        )),
    );

    widget(Stack::column(space::XXXL).min_width(LengthSpec::Px(0.0)))
        .children((list_card, add_card))
}

fn build_automations_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let list_card = widget(settings_card("定时自动化任务")).children(
        widget(Stack::column(space::MD).min_width(LengthSpec::Px(0.0))).children((
            when(
                move || store.automations().is_empty(),
                || {
                    empty_state("暂无定时自动化")
                        .message(Some(Arc::from(
                            "创建按固定间隔运行的周期任务，可随时启停或立即手动执行。",
                        )))
                        .compact(true)
                },
            ),
            store
                .automations()
                .keyed(|row| row.id.clone())
                .each(|row| {
                    let toggle_id = row.id().get_untracked();
                    let run_id = toggle_id.clone();
                    let edit_id = toggle_id.clone();
                    let del_id = toggle_id.clone();
                    widget(
                        Stack::column(space::XS)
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
                            text(row.name()).foreground(Some(SemanticColorRole::Text)),
                            status_badge(move || {
                                Arc::<str>::from(format!("每 {} 秒", row.interval_secs().get()))
                            })
                            .tone(StatusTone::Info)
                            .compact(true),
                            widget(Stack::spacer()),
                            switch("").checked(move || row.enabled().get()).on_cx(
                                move |_, ev: &ToggleChanged, cx| {
                                    cx.dispatch_program_all(DesktopMessage::ToggleAutomation {
                                        id: toggle_id.clone(),
                                        enabled: ev.checked,
                                    });
                                },
                            ),
                            widget(
                                Button::new("立即运行")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::RunAutomationNow(
                                    run_id.clone(),
                                ));
                            }),
                            widget(
                                Button::new("编辑")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::EditAutomation(
                                    edit_id.clone(),
                                ));
                            }),
                            widget(
                                Button::new("删除")
                                    .kind(ButtonKind::Danger)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::DeleteAutomation(
                                    del_id.clone(),
                                ));
                            }),
                        )),
                        text(row.prompt()).foreground(Some(SemanticColorRole::Muted)),
                        when(
                            move || !row.last_run_label().get().is_empty(),
                            move || {
                                text(row.last_run_label())
                                    .foreground(Some(SemanticColorRole::Faint))
                            },
                        ),
                    ))
                })
                .gap(space::MD),
        )),
    );

    let add_card = widget(settings_card("新建定时任务")).children(
        widget(SettingsGroup::new()).children((
            settings_row("任务名称")
                .divided(true)
                .stacked(true)
                .control(
                    text_input()
                        .placeholder("如：每日代码健康检查")
                        .model(store.draft_automation_name()),
                ),
            settings_row("执行指令")
                .divided(true)
                .stacked(true)
                .control(
                    text_input()
                        .placeholder("输入每次触发时执行的目标说明...")
                        .model(store.draft_automation_prompt()),
                ),
            settings_row("执行间隔（秒）")
                .hint("最小 60 秒，默认 3600 秒（1 小时）")
                .divided(true)
                .stacked(true)
                .control(
                    text_input()
                        .placeholder("3600")
                        .model(store.draft_automation_interval_secs()),
                ),
            settings_row("保存").control(
                widget(Stack::row(space::XS).wrap(true).align(AlignSpec::Center)).children((
                    button("创建定时任务")
                        .label(move || {
                            if store.draft_editing_automation_id().get().is_empty() {
                                String::from("创建定时任务")
                            } else {
                                String::from("更新定时任务")
                            }
                        })
                        .kind(ButtonKind::Primary)
                        .disabled(move || {
                            store.draft_automation_name().get().trim().is_empty()
                                || store.draft_automation_prompt().get().trim().is_empty()
                        })
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::SaveAutomation);
                        }),
                    when(
                        move || !store.draft_editing_automation_id().get().is_empty(),
                        || {
                            button("取消编辑").kind(ButtonKind::Text).on_cx(
                                |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::CancelEditAutomation);
                                },
                            )
                        },
                    ),
                )),
            ),
        )),
    );

    let runs_card = widget(settings_card("最近运行记录")).children(
        widget(Stack::column(space::SM).min_width(LengthSpec::Px(0.0))).children((
            when(
                move || store.automation_runs().is_empty(),
                || {
                    empty_state("暂无运行记录")
                        .message(Some(Arc::from("定时任务触发后的运行结果将记录在此处。")))
                        .compact(true)
                },
            ),
            store
                .automation_runs()
                .keyed(|run| run.run_id.clone())
                .each(|run| {
                    widget(
                        Stack::column(space::XXS)
                            .padding_xy(space::XL, space::MD)
                            .surface(SemanticColorRole::Subtle)
                            .border(SemanticColorRole::BorderSoft, 1.0)
                            .radius(RadiusTier::Sm)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Stack::bar(space::XS)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            text(run.automation_id()).foreground(Some(SemanticColorRole::Text)),
                            widget(Stack::spacer()),
                            status_badge(move || Arc::<str>::from(run.status().get()))
                                .tone(move || match run.status().get().as_str() {
                                    "completed" | "Completed" | "已完成" => StatusTone::Success,
                                    "failed" | "Failed" | "失败" => StatusTone::Danger,
                                    "cancelled" | "Cancelled" | "已取消" => StatusTone::Warning,
                                    _ => StatusTone::Info,
                                })
                                .compact(true),
                        )),
                        text(move || {
                            let err = run.error().get();
                            if err.is_empty() {
                                run.summary().get()
                            } else {
                                err
                            }
                        })
                        .foreground(Some(SemanticColorRole::Muted)),
                    ))
                })
                .gap(space::XS),
        )),
    );

    widget(Stack::column(space::XXXL).min_width(LengthSpec::Px(0.0)))
        .children((list_card, add_card, runs_card))
}

fn build_legacy_import_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let wizard_card = widget(settings_card("旧版数据显式导入")).children(
        widget(SettingsGroup::new()).children((
            settings_row("安全说明")
                .hint("仅以只读方式打开指定旧数据库，绝不自动导入、修改或删除原文件")
                .divided(true)
                .control(
                    status_badge("只读安全导入")
                        .tone(StatusTone::Success)
                        .compact(true),
                ),
            settings_row("旧数据库路径")
                .divided(true)
                .stacked(true)
                .control(
                    widget(
                        Stack::bar(space::SM)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Stack::fill_row(0.0)
                                .grow(1.0)
                                .shrink(1.0)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children(
                            text_input()
                                .placeholder("选择或输入旧版 lilia.db 完整路径...")
                                .model(store.draft_legacy_db_path()),
                        ),
                        button("选择文件...").kind(ButtonKind::Subtle).on_cx(
                            |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::PickLegacyDbFile);
                            },
                        ),
                        button("预览导入")
                            .kind(ButtonKind::Subtle)
                            .disabled(move || store.draft_legacy_db_path().get().trim().is_empty())
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::PreviewLegacyImport);
                            }),
                    )),
                ),
            settings_row("导入预览与确认").stacked(true).control(
                widget(Stack::column(space::SM).min_width(LengthSpec::Px(0.0))).children((
                    when(
                        move || !store.legacy_preview_ready().get(),
                        || {
                            text("请先选择旧版数据库并点击“预览导入”，核对条目数量后再确认执行。")
                                .foreground(Some(SemanticColorRole::Muted))
                        },
                    ),
                    when(
                        move || store.legacy_preview_ready().get(),
                        move || {
                            widget(
                                Stack::column(space::SM)
                                    .padding_xy(space::XL, space::LG)
                                    .surface(SemanticColorRole::Subtle)
                                    .border(SemanticColorRole::BorderSoft, 1.0)
                                    .radius(RadiusTier::Md)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
                                text(move || store.legacy_preview_summary().get())
                                    .foreground(Some(SemanticColorRole::Text)),
                                when(
                                    move || !store.legacy_preview_warnings().get().is_empty(),
                                    move || {
                                        text(move || store.legacy_preview_warnings().get())
                                            .foreground(Some(SemanticColorRole::Warning))
                                    },
                                ),
                                widget(
                                    Stack::bar(space::SM)
                                        .justify(nana_ui::runtime::JustifySpec::End),
                                )
                                .children(
                                    button("确认执行导入").kind(ButtonKind::Primary).on_cx(
                                        |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(
                                                DesktopMessage::ExecuteLegacyImport,
                                            );
                                        },
                                    ),
                                ),
                            ))
                        },
                    ),
                )),
            ),
        )),
    );

    let history_card = widget(settings_card("导入历史记录")).children(
        widget(Stack::column(space::SM).min_width(LengthSpec::Px(0.0))).children((
            when(
                move || store.migration_runs().is_empty(),
                || {
                    empty_state("暂无导入记录")
                        .message(Some(Arc::from(
                            "执行旧数据导入后，审计记录将持久保存在此处。",
                        )))
                        .compact(true)
                },
            ),
            store
                .migration_runs()
                .keyed(|run| run.run_id.clone())
                .each(|run| {
                    widget(
                        Stack::column(space::XXS)
                            .padding_xy(space::XL, space::MD)
                            .surface(SemanticColorRole::Subtle)
                            .border(SemanticColorRole::BorderSoft, 1.0)
                            .radius(RadiusTier::Sm)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Stack::bar(space::XS)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            widget(
                                Text::new("")
                                    .role(TypeRole::Body)
                                    .color(SemanticColorRole::Text)
                                    .truncating(),
                            )
                            .value(run.source_path()),
                            widget(Stack::spacer()),
                            status_badge(move || Arc::<str>::from(run.status().get()))
                                .tone(move || {
                                    let status = run.status().get();
                                    if status.eq_ignore_ascii_case("completed")
                                        || status == "已完成"
                                    {
                                        StatusTone::Success
                                    } else {
                                        StatusTone::Warning
                                    }
                                })
                                .compact(true),
                        )),
                        text(move || {
                            let err = run.error().get();
                            if err.is_empty() {
                                run.summary().get()
                            } else {
                                format!("{} · {}", run.summary().get(), err)
                            }
                        })
                        .foreground(Some(SemanticColorRole::Muted)),
                    ))
                })
                .gap(space::XS),
        )),
    );

    widget(Stack::column(space::XXXL).min_width(LengthSpec::Px(0.0)))
        .children((wizard_card, history_card))
}

fn build_custom_profiles_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let base_mode_pills = widget(
        Stack::row(space::XS)
            .wrap(true)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(pill_button("极简", ButtonKind::Subtle))
            .kind(move || {
                if store.draft_profile_base_mode().get() == "minimal" {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Subtle
                }
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::SetDraftProfileBaseMode("minimal"));
            }),
        widget(pill_button("标准", ButtonKind::Subtle))
            .kind(move || {
                if store.draft_profile_base_mode().get() == "standard" {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Subtle
                }
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::SetDraftProfileBaseMode("standard"));
            }),
        widget(pill_button("编码", ButtonKind::Subtle))
            .kind(move || {
                if store.draft_profile_base_mode().get() == "code" {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Subtle
                }
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::SetDraftProfileBaseMode("code"));
            }),
        widget(pill_button("创作者", ButtonKind::Subtle))
            .kind(move || {
                if store.draft_profile_base_mode().get() == "creator" {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Subtle
                }
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::SetDraftProfileBaseMode("creator"));
            }),
    ));

    let form_card = widget(settings_card("新建或编辑自定义配置")).children(
        widget(Stack::column(space::MD).min_width(LengthSpec::Px(0.0))).children((
            widget(Stack::column(space::XS).min_width(LengthSpec::Px(0.0))).children((
                text("配置名称（小写字母、数字、- 或 _）")
                    .foreground(Some(SemanticColorRole::Muted)),
                text_input()
                    .placeholder("例如 rust-reviewer")
                    .model(store.draft_profile_name()),
            )),
            widget(Stack::column(space::XS).min_width(LengthSpec::Px(0.0))).children((
                text("基础模式").foreground(Some(SemanticColorRole::Muted)),
                base_mode_pills,
            )),
            widget(Stack::column(space::XS).min_width(LengthSpec::Px(0.0))).children((
                text("覆盖模型（可选）").foreground(Some(SemanticColorRole::Muted)),
                text_input()
                    .placeholder("留空则沿用当前默认模型")
                    .model(store.draft_profile_model_id()),
            )),
            widget(Stack::column(space::XS).min_width(LengthSpec::Px(0.0))).children((
                text("系统提示词（每行一条）").foreground(Some(SemanticColorRole::Muted)),
                text_input()
                    .placeholder("例如：请始终使用中文总结变更并附上验证命令")
                    .model(store.draft_profile_instructions()),
            )),
            widget(Stack::row(space::SM).min_width(LengthSpec::Px(0.0))).children((button(
                "保存自定义配置",
            )
            .kind(ButtonKind::Primary)
            .disabled(move || store.draft_profile_name().get().trim().is_empty())
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::SaveCustomProfile);
            }),)),
        )),
    );

    let list_card = widget(settings_card("已保存的自定义配置")).children(
        widget(Stack::column(space::MD).min_width(LengthSpec::Px(0.0))).children((
            widget(
                Stack::bar(space::XS)
                    .align(AlignSpec::Center)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                text(move || {
                    let active = store.active_profile_name().get();
                    if active.is_empty() {
                        format!("当前使用内置模式：{}", store.active_mode().get())
                    } else {
                        format!("当前已启用自定义配置：{active}")
                    }
                })
                .foreground(Some(SemanticColorRole::Muted)),
                widget(Stack::spacer()),
                status_badge(move || {
                    Arc::<str>::from(format!("{} 个配置", store.custom_profiles().len()))
                })
                .tone(StatusTone::Neutral)
                .compact(true),
            )),
            when(
                move || store.custom_profiles().is_empty(),
                || {
                    empty_state("暂无自定义配置")
                        .message(Some(Arc::from(
                            "在上方保存专属模式与提示词组合，可随时一键切换生效。",
                        )))
                        .compact(true)
                },
            ),
            store
                .custom_profiles()
                .keyed(|row| row.name.clone())
                .each(|row| {
                    let activate_name = row.name().get_untracked();
                    let edit_name = activate_name.clone();
                    let delete_name = activate_name.clone();
                    widget(
                        Stack::column(space::SM)
                            .padding_xy(space::XL, space::LG)
                            .surface(SemanticColorRole::Subtle)
                            .border(SemanticColorRole::BorderSoft, 1.0)
                            .radius(RadiusTier::Md)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Stack::bar(space::XS)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            widget(
                                Text::new("")
                                    .role(TypeRole::Body)
                                    .weight(TextWeight::Semibold)
                                    .color(SemanticColorRole::Text)
                                    .truncating(),
                            )
                            .value(row.name()),
                            status_badge(move || Arc::<str>::from(row.base_mode().get()))
                                .tone(StatusTone::Neutral)
                                .compact(true),
                            when(
                                move || row.is_active().get(),
                                || {
                                    status_badge(Arc::<str>::from("当前启用"))
                                        .tone(StatusTone::Success)
                                        .compact(true)
                                },
                            ),
                            widget(Stack::spacer()),
                            widget(
                                Button::new("启用")
                                    .kind(ButtonKind::Primary)
                                    .size(ControlSize::Small),
                            )
                            .disabled(move || row.is_active().get())
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::ActivateCustomProfile(
                                    activate_name.clone(),
                                ));
                            }),
                            widget(
                                Button::new("编辑")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::EditCustomProfile(
                                    edit_name.clone(),
                                ));
                            }),
                            widget(
                                Button::new("删除")
                                    .kind(ButtonKind::Danger)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::DeleteCustomProfile(
                                    delete_name.clone(),
                                ));
                            }),
                        )),
                        text(move || {
                            let model = row.model_id().get();
                            let preview = row.instruction_preview().get();
                            match (model.is_empty(), preview.is_empty()) {
                                (true, true) => String::from("沿用默认模型与基础系统指令"),
                                (false, true) => format!("模型：{model}"),
                                (true, false) => preview,
                                (false, false) => format!("模型：{model} · {preview}"),
                            }
                        })
                        .foreground(Some(SemanticColorRole::Muted)),
                    ))
                })
                .gap(space::SM),
        )),
    );

    widget(Stack::column(space::XXXL).min_width(LengthSpec::Px(0.0)))
        .children((form_card, list_card))
}

fn build_extensions_management_view(store: Store<WorkbenchStore>) -> impl IntoView {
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

    widget(Stack::column(space::XXXL).min_width(LengthSpec::Px(0.0)))
        .children((extensions_card, scaffold_card))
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
                    widget(Stack::bar(space::SM).justify(JustifySpec::End)).children(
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
                    widget(Stack::bar(space::SM).justify(JustifySpec::End)).children(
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
