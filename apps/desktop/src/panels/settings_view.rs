use std::sync::Arc;

use nana_ui::{ButtonKind, icons_tabler as tabler};
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, button, callout, dynamic, empty_state,
    group_row_on_line, heading_row, heading_tools, segmented, segmented_option, select,
    settings_group, settings_row, status_badge, switch, text, text_input, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, BrowseRequested, Button, ControlSize, JustifySpec, LengthSpec,
    NumberChanged, NumberInput, PathField, PathText, QrCode, SegmentedOptionChosen, SelectChanged,
    SelectOption, SemanticColorRole, Stack, StatusTone, Text, TextArea, TextChanged, TextInput,
    ToggleChanged,
};
use nana_ui::theme::{SpacingRole, SpacingStep, TextWeight, ThemeAppearance, TypeRole};

use crate::panels::{CHAT_CONTENT_MAX_WIDTH, outlined_item_card, vertical_fill_scroll};
use crate::store::{
    AutomationItemRowStoreFields, AutomationRunRowStoreFields, ComposerSkillRowStoreFields,
    ContextProviderRowStoreFields, CustomProfileRowStoreFields, DetectedEnvProviderRowStoreFields,
    HookRuleRowStoreFields, McpServerRowStoreFields, MemoryItemRowStoreFields,
    MigrationRunRowStoreFields, ProviderProfileRowStoreFields, RemoteDeviceRowStoreFields,
    RuntimeScopeRowStoreFields, RuntimeToolRowStoreFields, SettingsSection,
    UserPluginRowStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, mode_label_zh,
};
use crate::target_ids::{self, bind_target};
use crate::view::{DesktopMessage, PendingConfirmAction};

fn section_heading(title: &'static str) -> impl IntoView {
    widget(
        Text::new(title)
            .role(TypeRole::Meta)
            .weight(TextWeight::Semibold)
            .color(SemanticColorRole::Muted),
    )
}

pub fn build_settings_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let title = widget(
        Text::new("外观")
            .role(TypeRole::Heading)
            .weight(TextWeight::Semibold)
            .color(SemanticColorRole::Text),
    )
    .value(move || store.active_settings_section().get().label_zh().to_owned());

    let refresh_tools = when(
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
            heading_tools(
                bind_target(
                    button("刷新状态").kind(ButtonKind::Subtle),
                    target_ids::PLUGINS_REFRESH,
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::RefreshRuntime);
                }),
            )
            .inline()
        },
    );

    let header = heading_row(title, refresh_tools);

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
        Stack::column(0.0)
            .gap_step(SpacingRole::GroupInPage)
            .padding_step(SpacingStep::Page, SpacingStep::Page)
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
    let theme_card = settings_group(
        Some(String::from("主题外观")),
        vec![group_row_on_line(
            settings_row("界面主题")
                .hint("切换浅色或深色界面外观")
                .control(
                    segmented().label("界面主题").children((
                        segmented_option("浅色")
                            .selected(move || store.theme_name().get() == "light")
                            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                cx.dispatch_program_all(DesktopMessage::SetTheme(
                                    ThemeAppearance::Light,
                                ));
                            }),
                        segmented_option("深色")
                            .selected(move || store.theme_name().get() == "dark")
                            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                cx.dispatch_program_all(DesktopMessage::SetTheme(
                                    ThemeAppearance::Dark,
                                ));
                            }),
                    )),
                ),
        )],
    );

    let layout_card = settings_group(
        Some(String::from("工作区布局")),
        vec![
            group_row_on_line(
                settings_row("左侧会话栏")
                    .hint("控制项目树与历史会话侧边栏的显示")
                    .control(
                        switch("")
                            .accessible_name(Some(Arc::from("显示左侧会话栏")))
                            .checked(move || store.sidebar_visible().get())
                            .on_cx(move |_, event: &ToggleChanged, cx| {
                                if event.checked != store.sidebar_visible().get_untracked() {
                                    cx.dispatch_program_all(DesktopMessage::ToggleSidebar);
                                }
                            }),
                    ),
            ),
            group_row_on_line(
                settings_row("右侧工作台面板")
                    .hint("控制右侧代码变更、文件与终端等工作台面板的默认显示")
                    .control(
                        switch("")
                            .accessible_name(Some(Arc::from("显示右侧工作台面板")))
                            .checked(move || store.inspector_visible().get())
                            .on_cx(move |_, event: &ToggleChanged, cx| {
                                if event.checked != store.inspector_visible().get_untracked() {
                                    cx.dispatch_program_all(DesktopMessage::ToggleInspector);
                                }
                            }),
                    ),
            ),
            group_row_on_line(
                settings_row("代码差异视图")
                    .hint("设置右侧“代码变更”面板的默认对比布局")
                    .control(
                        segmented().label("代码差异视图").children((
                            segmented_option("统一")
                                .selected(move || !store.diff_split_layout().get())
                                .on_cx(move |_, _: &SegmentedOptionChosen, cx| {
                                    if store.diff_split_layout().get_untracked() {
                                        cx.dispatch_program_all(DesktopMessage::ToggleDiffLayout);
                                    }
                                }),
                            segmented_option("分栏")
                                .selected(move || store.diff_split_layout().get())
                                .on_cx(move |_, _: &SegmentedOptionChosen, cx| {
                                    if !store.diff_split_layout().get_untracked() {
                                        cx.dispatch_program_all(DesktopMessage::ToggleDiffLayout);
                                    }
                                }),
                        )),
                    ),
            ),
        ],
    );

    widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::GroupInPage)
            .min_width(LengthSpec::Px(0.0)),
    )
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

    let preset_pills = segmented().label("模型服务预设").with(|ctrl| {
        for (label, preset_key, expected_id) in PRESETS {
            ctrl.add(
                segmented_option(label)
                    .selected(move || store.draft_provider_id().get() == expected_id)
                    .on_cx(move |_, _: &SegmentedOptionChosen, cx| {
                        cx.dispatch_program_all(DesktopMessage::ApplyProviderPreset(preset_key));
                    }),
            );
        }
    });

    let status_and_preset_card = settings_group(
        Some(String::from("服务状态与预设")),
        vec![
            group_row_on_line(
                settings_row("连接状态")
                    .hint("当前默认模型服务的配置与就绪状态")
                    .control(
                        widget(
                            Stack::row(0.0)
                                .gap_step(SpacingStep::Xs)
                                .align(AlignSpec::Center),
                        )
                        .children((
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
            ),
            group_row_on_line(
                settings_row("快速模板")
                    .hint("选择常用服务模板以预填协议、接口与默认模型")
                    .stacked(true)
                    .control(preset_pills),
            ),
        ],
    );

    let provider_list = widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::Attach)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        section_heading("已保存的模型服务"),
        when(
            move || store.providers().is_empty(),
            || {
                widget(outlined_item_card(SpacingStep::Sm)).children(
                    empty_state("暂未配置模型服务")
                        .message(Some(Arc::from(
                            "在下方新增或选择模板并保存，即可启用智能代理对话。",
                        )))
                        .compact(true),
                )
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
                widget(outlined_item_card(SpacingStep::Xs)).children((
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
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
                        Stack::bar(0.0)
                            .gap_step(SpacingRole::Buttons)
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
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::RequestConfirm(
                                PendingConfirmAction::DeleteProviderProfile(delete_id.clone()),
                            ));
                        }),
                    )),
                ))
            })
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Md)
                    .min_width(LengthSpec::Px(0.0)),
            )),
    ));

    let env_detected_card = when(
        move || !store.detected_env_providers().is_empty(),
        move || {
            widget(
                Stack::column(0.0)
                    .gap_step(SpacingRole::Attach)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                section_heading("检测到环境变量中的密钥"),
                store
                    .detected_env_providers()
                    .keyed(|item| item.env_var.clone())
                    .each(|item| {
                        let env_var = item.env_var().get_untracked();
                        widget(outlined_item_card(SpacingStep::Sm)).children(
                            widget(
                                Stack::bar(0.0)
                                    .gap_step(SpacingStep::Sm)
                                    .align(AlignSpec::Center)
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
                                .on_cx(move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::ImportEnvProvider(
                                        env_var.clone(),
                                    ));
                                }),
                            )),
                        )
                    })
                    .container(widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Sm)
                            .min_width(LengthSpec::Px(0.0)),
                    )),
            ))
        },
    );

    let protocol_pills = segmented().label("协议类型").children((
        segmented_option("OpenAI 兼容")
            .selected(move || store.draft_protocol_family().get() == "openai.chat-completions")
            .on_cx(move |_, _: &SegmentedOptionChosen, _| {
                store
                    .draft_protocol_family()
                    .set(String::from("openai.chat-completions"));
            }),
        segmented_option("Anthropic")
            .selected(move || store.draft_protocol_family().get() == "anthropic.messages")
            .on_cx(move |_, _: &SegmentedOptionChosen, _| {
                store
                    .draft_protocol_family()
                    .set(String::from("anthropic.messages"));
            }),
    ));

    let form_card = settings_group(
        Some(String::from("新增或更新服务配置")),
        vec![
            group_row_on_line(
                settings_row("配置标识")
                    .hint("用于区分不同服务配置的唯一标识")
                    .stacked(true)
                    .control(
                        text_input()
                            .placeholder("如 openai-main")
                            .model(store.draft_provider_id()),
                    ),
            ),
            group_row_on_line(
                settings_row("协议类型")
                    .hint("支持 OpenAI 兼容接口或 Anthropic 接口")
                    .control(protocol_pills),
            ),
            group_row_on_line(
                settings_row("接口地址").stacked(true).control(
                    text_input()
                        .placeholder("如 https://api.openai.com/v1")
                        .model(store.draft_endpoint()),
                ),
            ),
            group_row_on_line(
                settings_row("默认模型").stacked(true).control(
                    text_input()
                        .placeholder("如 gpt-4o-mini")
                        .model(store.draft_model()),
                ),
            ),
            group_row_on_line(
                settings_row("API 密钥")
                    .hint("保存时自动写入系统钥匙串，不写明文；本地 Ollama 可留空")
                    .stacked(true)
                    .control(
                        bind_target(
                            widget(TextInput::new("").secure(true)),
                            target_ids::SETTINGS_PROVIDER_API_KEY,
                        )
                        .placeholder("输入 API 密钥（编辑已有配置且无需更换密钥时可留空）")
                        .model(store.draft_api_key()),
                    ),
            ),
            group_row_on_line(
                settings_row("设为默认模型服务").control(
                    switch("")
                        .accessible_name(Some(Arc::from("设为默认模型服务")))
                        .model(store.draft_provider_is_default()),
                ),
            ),
        ],
    )
    .footer(
        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Sm)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            when(
                move || !store.provider_test_status().get().trim().is_empty(),
                move || {
                    dynamic(
                        move || {
                            let s = store.provider_test_status().get();
                            s.contains("失败") || s.contains("错误") || s.contains("异常")
                        },
                        move |is_error| {
                            if *is_error {
                                callout(
                                    tabler::ALERT_CIRCLE,
                                    StatusTone::Danger,
                                    move || store.provider_test_status().get(),
                                )
                                .quiet()
                                .into_any()
                            } else {
                                callout(
                                    tabler::CIRCLE_CHECK,
                                    StatusTone::Success,
                                    move || store.provider_test_status().get(),
                                )
                                .quiet()
                                .into_any()
                            }
                        },
                    )
                },
            ),
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingRole::Buttons)
                    .wrap(true)
                    .justify(JustifySpec::End)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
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
                bind_target(
                    button("测试连接").kind(ButtonKind::Subtle),
                    target_ids::SETTINGS_PROVIDER_TEST,
                )
                .disabled(move || {
                    store.provider_testing().get()
                        || store.draft_endpoint().get().trim().is_empty()
                })
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::TestProviderConnection(None));
                }),
                bind_target(
                    button("保存配置").kind(ButtonKind::Primary),
                    target_ids::SETTINGS_PROVIDER_SAVE,
                )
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
        )),
    );

    widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::GroupInPage)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((status_and_preset_card, env_detected_card, provider_list, form_card))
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

    let provider_select = select()
        .label("搜索引擎")
        .options(
            PROVIDERS
                .iter()
                .map(|(label, key)| SelectOption::new(*key, *label))
                .collect::<Vec<_>>(),
        )
        .value(move || Some(Arc::from(store.web_search_provider().get())))
        .on_cx(move |_, ev: &SelectChanged, _| {
            if let Some((_, static_key)) = PROVIDERS.iter().find(|(_, k)| *k == ev.value.as_ref()) {
                store.web_search_provider().set((*static_key).to_owned());
            }
        });

    let search_card = settings_group(
        Some(String::from("联网搜索服务")),
        vec![
            group_row_on_line(
                settings_row("搜索引擎")
                    .hint("配置联网检索来源；自动模式在未配密钥时优先使用免密钥检索")
                    .control(provider_select),
            ),
            group_row_on_line(
                settings_row("密钥状态").control(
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
            ),
            group_row_on_line(
                settings_row("API 密钥")
                    .hint("保存时安全写入系统钥匙串，不落盘明文")
                    .stacked(true)
                    .control(
                        widget(TextInput::new("").secure(true))
                            .placeholder("输入搜索服务 API 密钥（可选）")
                            .model(store.web_search_api_key()),
                    ),
            ),
            group_row_on_line(
                settings_row("自定义接口地址")
                    .hint("适用于自托管 SearXNG 或企业代理地址，留空使用默认地址")
                    .stacked(true)
                    .control(
                        text_input()
                            .placeholder("如 https://search.example.com/search")
                            .model(store.web_search_endpoint()),
                    ),
            ),
            group_row_on_line(
                settings_row("默认返回条数")
                    .hint("每次检索返回的结果数量（1~20）")
                    .stacked(true)
                    .control(
                        widget(NumberInput::new(5.0).range(1.0, 20.0).step(1.0).label("默认返回条数"))
                            .placeholder("5")
                            .value(move || {
                                store
                                    .web_search_max_results()
                                    .get()
                                    .trim()
                                    .parse::<f64>()
                                    .unwrap_or(5.0)
                                    .clamp(1.0, 20.0)
                            })
                            .on_cx(move |_, ev: &NumberChanged, _| {
                                let rounded = ev.value.round().clamp(1.0, 20.0) as u32;
                                store.web_search_max_results().set(rounded.to_string());
                            }),
                    ),
            ),
        ],
    )
    .footer(
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingRole::Buttons)
                .justify(JustifySpec::End)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children(
            button("保存联网搜索配置").kind(ButtonKind::Primary).on_cx(
                |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::SaveWebSearchConfig);
                },
            ),
        ),
    );

    widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::GroupInPage)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(search_card)
}

fn build_remote_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let host_card = settings_group(
        Some(String::from("远程主机控制")),
        vec![
            group_row_on_line(
                settings_row("远程访问")
                    .hint("允许已配对移动端连接并查看任务进度")
                    .control(
                        widget(
                            Stack::row(0.0)
                                .gap_step(SpacingStep::Sm)
                                .align(AlignSpec::Center),
                        )
                        .children((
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
                            bind_target(
                                button(move || {
                                    if store.remote_host_enabled().get() {
                                        String::from("停用")
                                    } else {
                                        String::from("启用")
                                    }
                                }),
                                target_ids::SETTINGS_REMOTE_TOGGLE,
                            )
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
            ),
            group_row_on_line(
                settings_row("连接状态").control(
                    text(move || store.remote_state_label().get())
                        .foreground(Some(SemanticColorRole::Muted)),
                ),
            ),
            group_row_on_line(
                settings_row("主机名称").control(
                    text(move || store.remote_pc_name().get())
                        .foreground(Some(SemanticColorRole::Muted)),
                ),
            ),
        ],
    );

    let pairing_card = settings_group(
        Some(String::from("设备配对")),
        vec![group_row_on_line(
            settings_row("扫码配对")
                .hint("生成一次性配对二维码以连接移动客户端")
                .stacked(true)
                .control(
                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Sm)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(Stack::row(0.0).gap_step(SpacingRole::Buttons)).children((
                            bind_target(
                                button("开始配对").kind(ButtonKind::Primary),
                                target_ids::SETTINGS_REMOTE_START_PAIRING,
                            )
                            .disabled(move || {
                                !store.remote_host_enabled().get()
                                    || !store.remote_pairing_uri().get().is_empty()
                            })
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::RemoteStartPairing);
                            }),
                            bind_target(
                                button("取消配对").kind(ButtonKind::Subtle),
                                target_ids::SETTINGS_REMOTE_CANCEL_PAIRING,
                            )
                            .disabled(move || store.remote_pairing_uri().get().is_empty())
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::RemoteCancelPairing);
                            }),
                        )),
                        when(
                            move || !store.remote_pairing_uri().get().is_empty(),
                            move || {
                                let uri = store.remote_pairing_uri().get();
                                let qr_view = match QrCode::encode(uri.as_bytes(), 180.0) {
                                    Ok(qr) => widget(qr.label("远程配对二维码")).into_any(),
                                    Err(_) => text("无法生成二维码")
                                        .foreground(Some(SemanticColorRole::Warning))
                                        .into_any(),
                                };
                                widget(outlined_item_card(SpacingStep::Sm)).children((
                                    qr_view,
                                    text(uri).foreground(Some(SemanticColorRole::Muted)),
                                ))
                            },
                        ),
                    )),
                ),
        )],
    );

    let devices_section = widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::Attach)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        section_heading("已授权设备"),
        when(
            move || store.remote_devices().is_empty(),
            || {
                widget(outlined_item_card(SpacingStep::Sm)).children(
                    empty_state("暂无已配对设备")
                        .message(Some(Arc::from(
                            "启用远程控制并点击“开始配对”后，可扫码绑定移动设备。",
                        )))
                        .compact(true),
                )
            },
        ),
        store
            .remote_devices()
            .keyed(|device| device.device_id.clone())
            .each(|device| {
                let device_id = device.device_id().get_untracked();
                widget(outlined_item_card(SpacingStep::Sm)).children(
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Sm)
                            .align(AlignSpec::Center),
                    )
                    .children((
                        text(device.device_name()).foreground(Some(SemanticColorRole::Text)),
                        text(device.device_id()).foreground(Some(SemanticColorRole::Muted)),
                        widget(Stack::spacer()),
                        button("撤销").kind(ButtonKind::Subtle).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::RequestConfirm(
                                    PendingConfirmAction::RemoteRevokeDevice(device_id.clone()),
                                ));
                            },
                        ),
                    )),
                )
            })
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Md)
                    .min_width(LengthSpec::Px(0.0)),
            )),
    ));

    widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::GroupInPage)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((host_card, pairing_card, devices_section))
}

fn build_telemetry_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let cache_card = settings_group(
        Some(String::from("上下文缓存与 Token")),
        vec![
            group_row_on_line(
                settings_row("上下文缓存命中").control(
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
            ),
            group_row_on_line(
                settings_row("缓存读取").control(
                    text(move || format!("{} tok", store.cache_read_tokens().get()))
                        .foreground(Some(SemanticColorRole::Muted)),
                ),
            ),
            group_row_on_line(
                settings_row("缓存写入").control(
                    text(move || format!("{} tok", store.cache_creation_tokens().get()))
                        .foreground(Some(SemanticColorRole::Muted)),
                ),
            ),
            group_row_on_line(
                settings_row("累计消耗 Token").control(
                    text(move || format!("{} tok", store.total_tokens().get()))
                        .foreground(Some(SemanticColorRole::Text)),
                ),
            ),
        ],
    );

    let runtime_card = settings_group(
        Some(String::from("运行时状态")),
        vec![
            group_row_on_line(
                settings_row("当前工作模式").control(
                    status_badge(move || {
                        Arc::<str>::from(crate::store::mode_label_zh(&store.active_mode().get()))
                    })
                    .tone(StatusTone::Info)
                    .compact(true),
                ),
            ),
            group_row_on_line(
                settings_row("模型服务状态").control(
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
            ),
            group_row_on_line(
                settings_row("已挂载能力").control(
                    text(move || {
                        format!(
                            "{} 个运行实例 · {} 个工具 · {} 个扩展",
                            store.runtime_scopes().len(),
                            store.runtime_tools().len(),
                            store.user_plugins().len()
                        )
                    })
                    .foreground(Some(SemanticColorRole::Muted)),
                ),
            ),
        ],
    );

    let capabilities_card = build_runtime_capabilities_card(store);

    widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::GroupInPage)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((cache_card, runtime_card, capabilities_card))
}

fn build_runtime_capabilities_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let scopes_list = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Sm)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || store.runtime_scopes().is_empty(),
            || {
                empty_state("暂无运行实例记录")
                    .message(Some(Arc::from("扩展激活后的运行状态将在此处列出。")))
                    .compact(true)
            },
        ),
        store
            .runtime_scopes()
            .keyed(|scope| scope.scope_id.clone())
            .each(|scope| {
                widget(outlined_item_card(SpacingStep::Xs)).children(
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Sm)
                            .wrap(true)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        text(scope.plugin_id()).foreground(Some(SemanticColorRole::Text)),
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
                    )),
                )
            })
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Sm)
                    .min_width(LengthSpec::Px(0.0)),
            )),
    ));

    let tools_list = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || store.runtime_tools().is_empty(),
            || empty_state("当前模式暂无已注册工具").compact(true),
        ),
        widget(
            Stack::row(0.0)
                .gap_step(SpacingStep::Xs)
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

    let providers_list = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || store.runtime_context_providers().is_empty(),
            || empty_state("当前模式暂无已挂载上下文扩展").compact(true),
        ),
        widget(
            Stack::row(0.0)
                .gap_step(SpacingStep::Xs)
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

    settings_group(
        Some(String::from("运行时能力清单")),
        vec![
            group_row_on_line(
                settings_row("扩展运行状态")
                    .hint("已装载扩展的当前运行状态")
                    .stacked(true)
                    .control(scopes_list),
            ),
            group_row_on_line(
                settings_row("可用工具")
                    .hint("当前模式下智能体可调用的工具能力")
                    .stacked(true)
                    .control(tools_list),
            ),
            group_row_on_line(
                settings_row("上下文扩展")
                    .hint("自动注入工作区与会话信息的上下文提供者")
                    .stacked(true)
                    .control(providers_list),
            ),
        ],
    )
}

fn build_memories_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let scope_pills = segmented().label("记忆作用域").children((
        segmented_option("全局记忆")
            .selected(move || store.draft_memory_scope().get() != "project")
            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                cx.dispatch_program_all(DesktopMessage::SetDraftMemoryScope("global"));
            }),
        segmented_option("当前项目")
            .selected(move || store.draft_memory_scope().get() == "project")
            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                cx.dispatch_program_all(DesktopMessage::SetDraftMemoryScope("project"));
            }),
    ));

    let list_section = widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::Attach)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        section_heading("已保存记忆"),
        when(
            move || store.memories().is_empty(),
            || {
                widget(outlined_item_card(SpacingStep::Sm)).children(
                    empty_state("暂无长期记忆")
                        .message(Some(Arc::from(
                            "对话中自动提取或手动添加的偏好与项目约定会保存在此处，并在后续会话自动注入。",
                        )))
                        .compact(true),
                )
            },
        ),
        store
            .memories()
            .keyed(|row| row.id.clone())
            .each(|row| {
                let edit_id = row.id().get_untracked();
                let del_id = edit_id.clone();
                widget(outlined_item_card(SpacingStep::Xs)).children((
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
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
                            cx.dispatch_program_all(DesktopMessage::EditMemory(edit_id.clone()));
                        }),
                        widget(
                            Button::new("删除")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::RequestConfirm(
                                PendingConfirmAction::DeleteMemory(del_id.clone()),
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
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Md)
                    .min_width(LengthSpec::Px(0.0)),
            )),
    ));

    let add_card = settings_group(
        Some(String::from("新增长期记忆")),
        vec![
            group_row_on_line(settings_row("作用范围").control(scope_pills)),
            group_row_on_line(
                settings_row("标题").stacked(true).control(
                    text_input()
                        .placeholder("如：代码风格偏好")
                        .model(store.draft_memory_title()),
                ),
            ),
            group_row_on_line(
                settings_row("记忆内容").stacked(true).control(
                    widget(TextArea::new("").auto_grow(2, 5))
                        .placeholder("输入需要记住的约定、背景事实或偏好...")
                        .model(store.draft_memory_content()),
                ),
            ),
            group_row_on_line(
                settings_row("标签（可选）").stacked(true).control(
                    text_input()
                        .placeholder("用逗号分隔，如 rust, ui")
                        .model(store.draft_memory_tags()),
                ),
            ),
        ],
    )
    .footer(
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingRole::Buttons)
                .wrap(true)
                .justify(JustifySpec::End)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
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
        )),
    );

    widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::GroupInPage)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((list_section, add_card))
}

fn build_automations_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let list_section = widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::Attach)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        section_heading("定时自动化任务"),
        when(
            move || store.automations().is_empty(),
            || {
                widget(outlined_item_card(SpacingStep::Sm)).children(
                    empty_state("暂无定时自动化")
                        .message(Some(Arc::from(
                            "创建按固定间隔运行的周期任务，可随时启停或立即手动执行。",
                        )))
                        .compact(true),
                )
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
                widget(outlined_item_card(SpacingStep::Xs)).children((
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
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
                        switch("")
                            .accessible_name(move || {
                                Some(Arc::from(format!("启用定时任务 {}", row.name().get())))
                            })
                            .checked(move || row.enabled().get())
                            .on_cx(move |_, ev: &ToggleChanged, cx| {
                                cx.dispatch_program_all(DesktopMessage::ToggleAutomation {
                                    id: toggle_id.clone(),
                                    enabled: ev.checked,
                                });
                            }),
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
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::RequestConfirm(
                                PendingConfirmAction::DeleteAutomation(del_id.clone()),
                            ));
                        }),
                    )),
                    text(row.prompt()).foreground(Some(SemanticColorRole::Muted)),
                    when(
                        move || !row.last_run_label().get().is_empty(),
                        move || {
                            text(row.last_run_label()).foreground(Some(SemanticColorRole::Faint))
                        },
                    ),
                ))
            })
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Md)
                    .min_width(LengthSpec::Px(0.0)),
            )),
    ));

    let add_card = settings_group(
        Some(String::from("新建定时任务")),
        vec![
            group_row_on_line(
                settings_row("任务名称").stacked(true).control(
                    text_input()
                        .placeholder("如：每日代码健康检查")
                        .model(store.draft_automation_name()),
                ),
            ),
            group_row_on_line(
                settings_row("执行指令").stacked(true).control(
                    widget(TextArea::new("").auto_grow(2, 5))
                        .placeholder("输入每次触发时执行的目标说明...")
                        .model(store.draft_automation_prompt()),
                ),
            ),
            group_row_on_line(
                settings_row("执行间隔")
                    .hint("最小 60 秒，默认 3600 秒（1 小时）")
                    .stacked(true)
                    .control(
                        widget(
                            NumberInput::new(3600.0)
                                .range(60.0, 86400.0)
                                .step(60.0)
                                .unit("秒")
                                .label("执行间隔"),
                        )
                        .placeholder("3600")
                        .value(move || {
                            store
                                .draft_automation_interval_secs()
                                .get()
                                .trim()
                                .parse::<f64>()
                                .unwrap_or(3600.0)
                                .clamp(60.0, 86400.0)
                        })
                        .on_cx(move |_, ev: &NumberChanged, _| {
                            let rounded = ev.value.round().clamp(60.0, 86400.0) as u64;
                            store
                                .draft_automation_interval_secs()
                                .set(rounded.to_string());
                        }),
                    ),
            ),
        ],
    )
    .footer(
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingRole::Buttons)
                .wrap(true)
                .justify(JustifySpec::End)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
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
        )),
    );

    let runs_section = widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::Attach)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        section_heading("最近运行记录"),
        when(
            move || store.automation_runs().is_empty(),
            || {
                widget(outlined_item_card(SpacingStep::Sm)).children(
                    empty_state("暂无运行记录")
                        .message(Some(Arc::from("定时任务触发后的运行结果将记录在此处。")))
                        .compact(true),
                )
            },
        ),
        store
            .automation_runs()
            .keyed(|run| run.run_id.clone())
            .each(|run| {
                widget(outlined_item_card(SpacingStep::Xxs)).children((
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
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
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Xs)
                    .min_width(LengthSpec::Px(0.0)),
            )),
    ));

    widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::GroupInPage)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((list_section, add_card, runs_section))
}

fn build_legacy_import_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let wizard_card = settings_group(
        Some(String::from("旧版数据显式导入")),
        vec![
            group_row_on_line(
                settings_row("安全说明")
                    .hint("仅以只读方式打开指定旧数据库，绝不自动导入、修改或删除原文件")
                    .control(
                        status_badge("只读安全导入")
                            .tone(StatusTone::Success)
                            .compact(true),
                    ),
            ),
            group_row_on_line(
                settings_row("旧数据库路径").stacked(true).control(
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Sm)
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
                            widget(
                                PathField::new("")
                                    .placeholder("选择或输入旧版 lilia.db 完整路径...")
                                    .label("旧版数据库路径"),
                            )
                            .bind(move |field| {
                                let next: Arc<str> =
                                    Arc::from(store.draft_legacy_db_path().get());
                                if field.value != next {
                                    field.value = next;
                                }
                            })
                            .on_cx(move |_, ev: &TextChanged, _| {
                                store.draft_legacy_db_path().set(ev.value.to_string());
                            })
                            .on_cx(|_, _: &BrowseRequested, cx| {
                                cx.dispatch_program_all(DesktopMessage::PickLegacyDbFile);
                            }),
                        ),
                        button("预览导入")
                            .kind(ButtonKind::Subtle)
                            .disabled(move || {
                                store.draft_legacy_db_path().get().trim().is_empty()
                            })
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::PreviewLegacyImport);
                            }),
                    )),
                ),
            ),
            group_row_on_line(
                settings_row("导入预览与确认").stacked(true).control(
                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Sm)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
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
                                widget(outlined_item_card(SpacingStep::Sm)).children((
                                    text(move || store.legacy_preview_summary().get())
                                        .foreground(Some(SemanticColorRole::Text)),
                                    when(
                                        move || !store.legacy_preview_warnings().get().is_empty(),
                                        move || {
                                            callout(
                                                tabler::ALERT_TRIANGLE,
                                                StatusTone::Warning,
                                                move || store.legacy_preview_warnings().get(),
                                            )
                                            .quiet()
                                        },
                                    ),
                                    widget(
                                        Stack::bar(0.0)
                                            .gap_step(SpacingRole::Buttons)
                                            .justify(JustifySpec::End),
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
            ),
        ],
    );

    let history_section = widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::Attach)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        section_heading("导入历史记录"),
        when(
            move || store.migration_runs().is_empty(),
            || {
                widget(outlined_item_card(SpacingStep::Sm)).children(
                    empty_state("暂无导入记录")
                        .message(Some(Arc::from(
                            "执行旧数据导入后，审计记录将持久保存在此处。",
                        )))
                        .compact(true),
                )
            },
        ),
        store
            .migration_runs()
            .keyed(|run| run.run_id.clone())
            .each(|run| {
                widget(outlined_item_card(SpacingStep::Xxs)).children((
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(PathText::new(""))
                            .value(move || Arc::<str>::from(run.source_path().get()))
                            .flex_shrink(1.0)
                            .min_width(LengthSpec::Px(0.0)),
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
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Xs)
                    .min_width(LengthSpec::Px(0.0)),
            )),
    ));

    widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::GroupInPage)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((wizard_card, history_section))
}

fn build_custom_profiles_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let base_mode_pills = segmented().label("基础模式").children((
        segmented_option("极简")
            .selected(move || store.draft_profile_base_mode().get() == "minimal")
            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                cx.dispatch_program_all(DesktopMessage::SetDraftProfileBaseMode("minimal"));
            }),
        segmented_option("标准")
            .selected(move || store.draft_profile_base_mode().get() == "standard")
            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                cx.dispatch_program_all(DesktopMessage::SetDraftProfileBaseMode("standard"));
            }),
        segmented_option("编码")
            .selected(move || store.draft_profile_base_mode().get() == "code")
            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                cx.dispatch_program_all(DesktopMessage::SetDraftProfileBaseMode("code"));
            }),
        segmented_option("创作者")
            .selected(move || store.draft_profile_base_mode().get() == "creator")
            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                cx.dispatch_program_all(DesktopMessage::SetDraftProfileBaseMode("creator"));
            }),
    ));

    let form_card = settings_group(
        Some(String::from("新建或编辑自定义配置")),
        vec![
            group_row_on_line(
                settings_row("配置名称")
                    .hint("小写字母、数字、- 或 _")
                    .stacked(true)
                    .control(
                        text_input()
                            .placeholder("例如 rust-reviewer")
                            .model(store.draft_profile_name()),
                    ),
            ),
            group_row_on_line(settings_row("基础模式").control(base_mode_pills)),
            group_row_on_line(
                settings_row("覆盖模型（可选）").stacked(true).control(
                    text_input()
                        .placeholder("留空则沿用当前默认模型")
                        .model(store.draft_profile_model_id()),
                ),
            ),
            group_row_on_line(
                settings_row("系统提示词（每行一条）").stacked(true).control(
                    widget(TextArea::new("").auto_grow(2, 5))
                        .placeholder("例如：请始终使用中文总结变更并附上验证命令")
                        .model(store.draft_profile_instructions()),
                ),
            ),
        ],
    )
    .footer(
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingRole::Buttons)
                .justify(JustifySpec::End)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children(
            button("保存自定义配置")
                .kind(ButtonKind::Primary)
                .disabled(move || store.draft_profile_name().get().trim().is_empty())
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::SaveCustomProfile);
                }),
        ),
    );

    let list_section = widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::Attach)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingStep::Xs)
                .align(AlignSpec::Center)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            section_heading("已保存的自定义配置"),
            widget(Stack::spacer()),
            text(move || {
                let active = store.active_profile_name().get();
                if active.is_empty() {
                    format!(
                        "当前使用内置模式：{}",
                        mode_label_zh(&store.active_mode().get())
                    )
                } else {
                    format!("当前已启用：{active}")
                }
            })
            .foreground(Some(SemanticColorRole::Muted)),
            status_badge(move || {
                Arc::<str>::from(format!("{} 个配置", store.custom_profiles().len()))
            })
            .tone(StatusTone::Neutral)
            .compact(true),
        )),
        when(
            move || store.custom_profiles().is_empty(),
            || {
                widget(outlined_item_card(SpacingStep::Sm)).children(
                    empty_state("暂无自定义配置")
                        .message(Some(Arc::from(
                            "在上方保存专属模式与提示词组合，可随时一键切换生效。",
                        )))
                        .compact(true),
                )
            },
        ),
        store
            .custom_profiles()
            .keyed(|row| row.name.clone())
            .each(|row| {
                let activate_name = row.name().get_untracked();
                let edit_name = activate_name.clone();
                let delete_name = activate_name.clone();
                widget(outlined_item_card(SpacingStep::Sm)).children((
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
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
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::RequestConfirm(
                                PendingConfirmAction::DeleteCustomProfile(delete_name.clone()),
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
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Sm)
                    .min_width(LengthSpec::Px(0.0)),
            )),
    ));

    widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::GroupInPage)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((form_card, list_section))
}

fn build_extensions_management_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let mode_summary_card = settings_group(
        Some(String::from("扩展运行环境")),
        vec![group_row_on_line(
            settings_row("当前模式")
                .hint("不同模式会挂载对应能力集合")
                .control(
                    status_badge(move || {
                        Arc::from(mode_label_zh(&store.runtime_active_mode().get()))
                    })
                    .tone(StatusTone::Info)
                    .compact(true),
                ),
        )],
    );

    let plugins_section = widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::Attach)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        section_heading("已安装本地扩展"),
        when(
            move || store.user_plugins().is_empty(),
            || {
                widget(outlined_item_card(SpacingStep::Sm)).children(
                    empty_state("暂未发现本地扩展")
                        .message(Some(Arc::from(
                            "可使用下方“新建本地扩展”生成新的本地扩展模板。",
                        )))
                        .compact(true),
                )
            },
        ),
        store
            .user_plugins()
            .keyed(|plugin| plugin.plugin_id.clone())
            .each(|plugin| {
                let validate_id = plugin.plugin_id().get_untracked();
                let reload_id = validate_id.clone();

                widget(outlined_item_card(SpacingStep::Sm)).children((
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .wrap(true)
                            .align(AlignSpec::Center)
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
                    widget(PathText::new(""))
                        .value(move || Arc::<str>::from(plugin.path().get()))
                        .flex_shrink(1.0)
                        .min_width(LengthSpec::Px(0.0)),
                    text(plugin.errors_summary())
                        .foreground(Some(SemanticColorRole::Danger))
                        .visible(move || !plugin.errors_summary().get().is_empty()),
                ))
            })
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Md)
                    .min_width(LengthSpec::Px(0.0)),
            )),
    ));

    let scaffold_card = settings_group(
        Some(String::from("新建本地扩展")),
        vec![
            group_row_on_line(
                settings_row("扩展标识")
                    .hint("小写字母、数字、- 或 _，2~48 位")
                    .stacked(true)
                    .control(
                        text_input()
                            .placeholder("如 rust-workspace-helper")
                            .model(store.draft_plugin_id()),
                    ),
            ),
            group_row_on_line(
                settings_row("显示名称").stacked(true).control(
                    text_input()
                        .placeholder("如 Rust Workspace Helper")
                        .model(store.draft_plugin_name()),
                ),
            ),
            group_row_on_line(
                settings_row("能力简介").stacked(true).control(
                    text_input()
                        .placeholder("一句话说明插件职责")
                        .model(store.draft_plugin_description()),
                ),
            ),
            group_row_on_line(
                settings_row("扩展类型")
                    .hint("进程扩展可跨语言运行，Rust 扩展直接基于 Cargo 工程编译")
                    .control(
                        segmented().label("扩展类型").children((
                            segmented_option("进程扩展")
                                .selected(move || store.draft_plugin_kind().get() != "rust_crate")
                                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                    cx.dispatch_program_all(DesktopMessage::SetDraftPluginKind(
                                        "process",
                                    ));
                                }),
                            segmented_option("Rust 扩展")
                                .selected(move || store.draft_plugin_kind().get() == "rust_crate")
                                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                    cx.dispatch_program_all(DesktopMessage::SetDraftPluginKind(
                                        "rust_crate",
                                    ));
                                }),
                        )),
                    ),
            ),
        ],
    )
    .footer(
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingRole::Buttons)
                .justify(JustifySpec::End)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children(
            bind_target(
                button("生成扩展模板").kind(ButtonKind::Primary),
                target_ids::PLUGINS_SCAFFOLD,
            )
            .disabled(move || {
                store.draft_plugin_id().get().trim().is_empty()
                    || store.draft_plugin_name().get().trim().is_empty()
                    || store.draft_plugin_description().get().trim().is_empty()
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::ScaffoldPlugin);
            }),
        ),
    );

    widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::GroupInPage)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((mode_summary_card, plugins_section, scaffold_card))
}

fn build_mcp_management_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let server_section = widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::Attach)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        section_heading("已配置 MCP 外部工具服务"),
        when(
            move || store.mcp_servers().is_empty(),
            || {
                widget(outlined_item_card(SpacingStep::Sm)).children(
                    empty_state("暂未配置 MCP 服务器")
                        .message(Some(Arc::from(
                            "在下方添加本地命令行或远程 HTTP MCP 服务，即可接入外部工具。",
                        )))
                        .compact(true),
                )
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
                widget(outlined_item_card(SpacingStep::Xs)).children((
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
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
                        switch("")
                            .accessible_name(move || {
                                Some(Arc::from(format!("启用 MCP 服务 {}", row.name().get())))
                            })
                            .checked(move || row.enabled().get())
                            .on_cx(move |_, ev: &ToggleChanged, cx| {
                                cx.dispatch_program_all(DesktopMessage::ToggleMcpServer {
                                    name: toggle_name.clone(),
                                    scope: toggle_scope.clone(),
                                    enabled: ev.checked,
                                });
                            }),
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
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::RequestConfirm(
                                PendingConfirmAction::DeleteMcpServer {
                                    name: del_name.clone(),
                                    scope: del_scope.clone(),
                                },
                            ));
                        }),
                    )),
                    text(row.target_summary()).foreground(Some(SemanticColorRole::Muted)),
                ))
            })
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Md)
                    .min_width(LengthSpec::Px(0.0)),
            )),
    ));

    let transport_pills = segmented().label("传输协议").children((
        segmented_option("命令行 (Stdio)")
            .selected(move || store.draft_mcp_transport().get() != "http")
            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                cx.dispatch_program_all(DesktopMessage::SetDraftMcpTransport("stdio"));
            }),
        segmented_option("远程 HTTP / SSE")
            .selected(move || store.draft_mcp_transport().get() == "http")
            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                cx.dispatch_program_all(DesktopMessage::SetDraftMcpTransport("http"));
            }),
    ));

    let form_card = settings_group(
        Some(String::from("新增或编辑 MCP 服务")),
        vec![
            group_row_on_line(
                settings_row("服务名称").stacked(true).control(
                    text_input()
                        .placeholder("服务名称（如 filesystem、github）")
                        .model(store.draft_mcp_name()),
                ),
            ),
            group_row_on_line(settings_row("传输协议").control(transport_pills)),
            group_row_on_line(
                settings_row("启动命令").stacked(true).control(
                    text_input()
                        .placeholder("启动命令（如 npx、uvx 或可执行文件路径）")
                        .model(store.draft_mcp_command()),
                ),
            )
            .visible(move || store.draft_mcp_transport().get() != "http"),
            group_row_on_line(
                settings_row("命令参数").stacked(true).control(
                    text_input()
                        .placeholder(
                            "命令参数（空格分隔，如 -y @modelcontextprotocol/server-filesystem .）",
                        )
                        .model(store.draft_mcp_args()),
                ),
            )
            .visible(move || store.draft_mcp_transport().get() != "http"),
            group_row_on_line(
                settings_row("服务地址").stacked(true).control(
                    text_input()
                        .placeholder("服务地址（如 https://mcp.example.com/sse）")
                        .model(store.draft_mcp_url()),
                ),
            )
            .visible(move || store.draft_mcp_transport().get() == "http"),
            group_row_on_line(
                settings_row("认证令牌（可选）")
                    .hint("保存至系统钥匙串")
                    .stacked(true)
                    .control(
                        widget(TextInput::new("").secure(true))
                            .placeholder("认证令牌（可选，保存至系统钥匙串）")
                            .model(store.draft_mcp_auth_token()),
                    ),
            )
            .visible(move || store.draft_mcp_transport().get() == "http"),
            group_row_on_line(
                settings_row("调用前需用户审批").control(
                    switch("")
                        .accessible_name(Some(Arc::from("调用前需用户审批")))
                        .model(store.draft_mcp_requires_approval()),
                ),
            ),
        ],
    )
    .footer(
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingRole::Buttons)
                .justify(JustifySpec::End)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children(
            button("保存 MCP 服务")
                .kind(ButtonKind::Primary)
                .disabled(move || store.draft_mcp_name().get().trim().is_empty())
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::SaveMcpServer);
                }),
        ),
    );

    widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::GroupInPage)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((server_section, form_card))
}

fn build_skills_management_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let skills_section = widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::Attach)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        section_heading("已发现技能包"),
        when(
            move || store.discovered_skills().is_empty(),
            || {
                widget(outlined_item_card(SpacingStep::Sm)).children(
                    empty_state("暂未发现技能包")
                        .message(Some(Arc::from(
                            "创建全局技能或打开包含技能目录的项目后，可在对话框输入 / 快速调用。",
                        )))
                        .compact(true),
                )
            },
        ),
        store
            .discovered_skills()
            .keyed(|skill| format!("{}:{}", skill.source, skill.name))
            .each(|skill| {
                let use_name = skill.name().get_untracked();
                let del_name = use_name.clone();
                let is_global = skill.source().get_untracked() == "全局";
                widget(outlined_item_card(SpacingStep::Xxs)).children((
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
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
                                        .kind(ButtonKind::Subtle)
                                        .size(ControlSize::Small),
                                )
                                .on_cx(move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::RequestConfirm(
                                        PendingConfirmAction::DeleteGlobalSkill(name.clone()),
                                    ));
                                })
                            },
                        ),
                    )),
                    text(skill.description()).foreground(Some(SemanticColorRole::Muted)),
                ))
            })
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Md)
                    .min_width(LengthSpec::Px(0.0)),
            )),
    ));

    let add_card = settings_group(
        Some(String::from("新建全局技能")),
        vec![
            group_row_on_line(
                settings_row("技能名称").stacked(true).control(
                    text_input()
                        .placeholder("技能名称（如 code-review）")
                        .model(store.draft_skill_name()),
                ),
            ),
            group_row_on_line(
                settings_row("简介").stacked(true).control(
                    text_input()
                        .placeholder("一句话简介")
                        .model(store.draft_skill_description()),
                ),
            ),
            group_row_on_line(
                settings_row("技能指令正文").stacked(true).control(
                    widget(TextArea::new("").auto_grow(3, 6))
                        .placeholder("技能指令正文（调用该技能时注入的说明）")
                        .model(store.draft_skill_body()),
                ),
            ),
        ],
    )
    .footer(
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingRole::Buttons)
                .justify(JustifySpec::End)
                .min_width(LengthSpec::Px(0.0)),
        )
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
    );

    widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::GroupInPage)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((skills_section, add_card))
}

fn hook_event_label_zh(event: &str) -> &str {
    match event {
        "PreToolUse" => "工具执行前",
        "PostToolUse" => "工具执行后",
        "SessionStart" => "会话开始",
        "TurnEnd" => "回合结束",
        _ => event,
    }
}

fn build_hooks_management_card(store: Store<WorkbenchStore>) -> impl IntoView {
    const HOOK_EVENTS: [(&str, &str); 4] = [
        ("PreToolUse", "工具执行前"),
        ("PostToolUse", "工具执行后"),
        ("SessionStart", "会话开始"),
        ("TurnEnd", "回合结束"),
    ];

    let hook_section = widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::Attach)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        section_heading("已配置生命周期 Hooks"),
        when(
            move || store.hook_rules().is_empty(),
            || {
                widget(outlined_item_card(SpacingStep::Sm)).children(
                    empty_state("暂未配置生命周期 Hook")
                        .message(Some(Arc::from(
                            "添加 Hook 规则可在工具执行前后或会话节点运行自定义检查脚本。",
                        )))
                        .compact(true),
                )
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
                widget(outlined_item_card(SpacingStep::Xxs)).children((
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .wrap(true)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        text(rule.id()).foreground(Some(SemanticColorRole::Text)),
                        status_badge(move || Arc::<str>::from(hook_event_label_zh(&rule.event().get())))
                            .tone(StatusTone::Info)
                            .compact(true),
                        status_badge(move || Arc::<str>::from(rule.matcher().get()))
                            .tone(StatusTone::Neutral)
                            .compact(true),
                        widget(Stack::spacer()),
                        switch("")
                            .accessible_name(move || {
                                Some(Arc::from(format!("启用 Hook 规则 {}", rule.id().get())))
                            })
                            .checked(move || rule.enabled().get())
                            .on_cx(move |_, ev: &ToggleChanged, cx| {
                                cx.dispatch_program_all(DesktopMessage::ToggleHookRule {
                                    id: toggle_id.clone(),
                                    scope: toggle_scope.clone(),
                                    enabled: ev.checked,
                                });
                            }),
                        widget(
                            Button::new("删除")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::RequestConfirm(
                                PendingConfirmAction::DeleteHookRule {
                                    id: del_id.clone(),
                                    scope: del_scope.clone(),
                                },
                            ));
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
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Md)
                    .min_width(LengthSpec::Px(0.0)),
            )),
    ));

    let event_pills = segmented().label("触发事件").with(|ctrl| {
        for (ev, label) in HOOK_EVENTS {
            ctrl.add(
                segmented_option(label)
                    .selected(move || store.draft_hook_event().get() == ev)
                    .on_cx(move |_, _: &SegmentedOptionChosen, cx| {
                        cx.dispatch_program_all(DesktopMessage::SetDraftHookEvent(ev));
                    }),
            );
        }
    });

    let add_card = settings_group(
        Some(String::from("新增 Hook 规则")),
        vec![
            group_row_on_line(
                settings_row("规则标识").stacked(true).control(
                    text_input()
                        .placeholder("规则标识（如 block-force-push）")
                        .model(store.draft_hook_id()),
                ),
            ),
            group_row_on_line(
                settings_row("触发事件")
                    .stacked(true)
                    .control(event_pills),
            ),
            group_row_on_line(
                settings_row("工具匹配规则").stacked(true).control(
                    text_input()
                        .placeholder("工具匹配规则（如 terminal.* 或 *）")
                        .model(store.draft_hook_matcher()),
                ),
            ),
            group_row_on_line(
                settings_row("执行命令").stacked(true).control(
                    text_input()
                        .placeholder("执行命令（如 python 或脚本路径）")
                        .model(store.draft_hook_command()),
                ),
            ),
            group_row_on_line(
                settings_row("命令参数（可选）").stacked(true).control(
                    text_input()
                        .placeholder("命令参数（空格分隔，可选）")
                        .model(store.draft_hook_args()),
                ),
            ),
        ],
    )
    .footer(
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingRole::Buttons)
                .justify(JustifySpec::End)
                .min_width(LengthSpec::Px(0.0)),
        )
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
    );

    widget(
        Stack::column(0.0)
            .gap_step(SpacingRole::GroupInPage)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((hook_section, add_card))
}
