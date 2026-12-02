use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, button, dynamic, empty_state, settings_row,
    status_badge, switch, text, text_input, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, LengthSpec, QrCode, SemanticColorRole, SettingsGroup,
    Stack, StatusTone, Text, TextInput, ToggleChanged,
};
use nana_ui::theme::{RadiusTier, TextWeight, ThemeAppearance, TypeRole, space};

use crate::panels::{CHAT_CONTENT_MAX_WIDTH, pill_button, settings_card, vertical_fill_scroll};
use crate::store::{
    DetectedEnvProviderRowStoreFields, ProviderProfileRowStoreFields, RemoteDeviceRowStoreFields,
    SettingsSection, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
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
        button("返回工作区")
            .kind(ButtonKind::Subtle)
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::SelectTab(WorkbenchTab::Conversation));
            }),
    ));

    let section_body = dynamic(
        move || store.active_settings_section().get(),
        move |section| match section {
            SettingsSection::Appearance => build_appearance_card(store).into_any(),
            SettingsSection::Providers => build_providers_card(store).into_any(),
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
            settings_row("右侧浮动面板")
                .hint("控制 Claude Desktop 风格右侧活动浮动卡片的默认显示")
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
                .hint("openai.chat-completions 或 anthropic.messages")
                .divided(true)
                .stacked(true)
                .control(
                    text_input()
                        .placeholder("如 openai.chat-completions")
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

    widget(Stack::column(space::XXXL).min_width(LengthSpec::Px(0.0)))
        .children((cache_card, runtime_card))
}
