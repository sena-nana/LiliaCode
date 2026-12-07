use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, callout, chip, disclosure_toggle, dynamic,
    group_row_on_line, segmented, segmented_option, select, settings_group, settings_row,
    status_badge, switch, tag, text, text_input, use_context, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, LengthSpec, NumberChanged, NumberInput,
    SegmentedOptionChosen, SelectChanged, SelectOption, SemanticColorRole, Stack, StatusTone,
    TextArea, TextInput,
};
use nana_ui::theme::{SpacingRole, SpacingStep};

use crate::messages::{PendingConfirmAction, SettingsMsg, ShellMsg};
use crate::panels::outlined_item_card;
use crate::store::{
    ConversationStoreStoreFields, CustomProfileRowStoreFields, DetectedEnvProviderRowStoreFields,
    PermissionRuleRowStoreFields, ProviderProfileRowStoreFields, ProviderTestStatus,
    SettingsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, mode_label_zh,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};

use super::{
    danger_small_button, is_http_url, list_section_column, primary_small_button, reactive_tag,
    section_heading, settings_empty_card, settings_footer_bar, settings_form_footer,
    settings_item_header, settings_row_actions_bar, settings_section_column, subtle_small_button,
};

pub(super) fn build_providers_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let presets = bind_target(
        widget(
            Stack::row(0.0)
                .gap_step(SpacingRole::Buttons)
                .wrap(true)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            bind_target(
                subtle_small_button("OpenAI"),
                target_ids::SETTINGS_PRESET_OPENAI,
            )
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::ApplyProviderPreset("openai"),
                ));
            }),
            bind_target(
                subtle_small_button("Anthropic"),
                target_ids::SETTINGS_PRESET_ANTHROPIC,
            )
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::ApplyProviderPreset("anthropic"),
                ));
            }),
            bind_target(
                subtle_small_button("DeepSeek"),
                target_ids::SETTINGS_PRESET_DEEPSEEK,
            )
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::ApplyProviderPreset("deepseek"),
                ));
            }),
            bind_target(
                subtle_small_button("Gemini"),
                target_ids::SETTINGS_PRESET_GEMINI,
            )
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::ApplyProviderPreset("gemini"),
                ));
            }),
            bind_target(
                subtle_small_button("OpenRouter"),
                target_ids::SETTINGS_PRESET_OPENROUTER,
            )
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::ApplyProviderPreset("openrouter"),
                ));
            }),
            bind_target(
                subtle_small_button("Ollama 本地"),
                target_ids::SETTINGS_PRESET_OLLAMA,
            )
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::ApplyProviderPreset("ollama"),
                ));
            }),
            bind_target(
                subtle_small_button("LM Studio 本地"),
                target_ids::SETTINGS_PRESET_LMSTUDIO,
            )
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::ApplyProviderPreset("lmstudio"),
                ));
            }),
            bind_target(
                subtle_small_button("自定义"),
                target_ids::SETTINGS_PRESET_CUSTOM,
            )
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::ApplyProviderPreset("custom"),
                ));
            }),
        )),
        target_ids::SETTINGS_PROVIDER_PRESETS,
    );

    let env_card = when(
        move || !settings.detected_env_providers().is_empty(),
        move || {
            widget(list_section_column()).children((
                section_heading("环境变量检测"),
                settings
                    .detected_env_providers()
                    .keyed(|row| row.env_var.clone())
                    .each(move |env_row| {
                        let import_var = env_row.env_var().get_untracked();
                        let target = format!(
                            "{}{}",
                            target_ids::SETTINGS_PROVIDER_IMPORT_ENV_PREFIX,
                            import_var
                        );
                        widget(outlined_item_card(SpacingStep::Xs)).children(
                            widget(
                                Stack::bar(0.0)
                                    .gap_step(SpacingStep::Sm)
                                    .wrap(true)
                                    .align(AlignSpec::Center)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
                                widget(
                                    Stack::column(0.0)
                                        .gap_step(SpacingStep::Xxs)
                                        .min_width(LengthSpec::Px(0.0)),
                                )
                                .children((
                                    text(env_row.env_var())
                                        .foreground(Some(SemanticColorRole::Text)),
                                    text(move || {
                                        let preview = env_row.masked_preview().get();
                                        let trimmed = preview.trim();
                                        if trimmed.is_empty() {
                                            format!(
                                                "检测到 {} 环境变量，可直接导入钥匙串",
                                                env_row.label().get()
                                            )
                                        } else {
                                            format!(
                                                "检测到 {}（{}），可直接导入钥匙串",
                                                env_row.label().get(),
                                                trimmed
                                            )
                                        }
                                    })
                                    .foreground(Some(SemanticColorRole::Muted)),
                                )),
                                widget(Stack::spacer()),
                                bind_target_dynamic(subtle_small_button("导入到钥匙串"), target)
                                    .on_cx(move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                SettingsMsg::ImportEnvProvider(import_var.clone()),
                                            ),
                                        );
                                    }),
                            )),
                        )
                    }),
            ))
        },
    );

    let status_and_preset_card = settings_group(
        Some(String::from("当前状态与快速预设")),
        vec![
            group_row_on_line(
                settings_row("服务状态").control(
                    status_badge(move || {
                        if settings.provider_ready().get() {
                            Arc::from("已就绪")
                        } else {
                            Arc::from("未配置")
                        }
                    })
                    .tone(move || {
                        if settings.provider_ready().get() {
                            StatusTone::Success
                        } else {
                            StatusTone::Warning
                        }
                    })
                    .compact(true),
                ),
            ),
            group_row_on_line(
                settings_row("快速预设")
                    .hint("选择模板可自动填入接口地址与默认模型")
                    .stacked(true)
                    .control(presets),
            ),
        ],
    );

    let provider_list = widget(list_section_column()).children((
        section_heading("已保存的模型服务"),
        settings_empty_card(
            move || settings.providers().is_empty(),
            "暂未配置模型服务",
            "在下方新增或选择预设并保存，即可启用智能代理对话。",
        ),
        settings
            .providers()
            .keyed(|provider| provider.id.clone())
            .each(move |provider| {
                let id_val = provider.id().get_untracked();
                let default_id = id_val.clone();
                let edit_id = id_val.clone();
                let test_id = id_val.clone();
                let delete_id = id_val.clone();

                let default_target =
                    format!("{}{}", target_ids::SETTINGS_PROVIDER_DEFAULT_PREFIX, id_val);
                let edit_target =
                    format!("{}{}", target_ids::SETTINGS_PROVIDER_EDIT_PREFIX, id_val);
                let test_target =
                    format!("{}{}", target_ids::SETTINGS_PROVIDER_TEST_PREFIX, id_val);
                let delete_target =
                    format!("{}{}", target_ids::SETTINGS_PROVIDER_DELETE_PREFIX, id_val);

                widget(outlined_item_card(SpacingStep::Xs)).children((
                    widget(settings_item_header()).children((
                        text(move || {
                            let label = provider.label().get();
                            if label.trim().is_empty() {
                                provider.id().get()
                            } else {
                                label
                            }
                        })
                        .foreground(Some(SemanticColorRole::Text)),
                        widget(Stack::spacer()),
                        reactive_tag(move || provider.protocol_family().get()),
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
                            if provider.has_credential().get() || provider.is_local_keyless().get()
                            {
                                StatusTone::Success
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
                        format!(
                            "{} · {} · {}",
                            provider.id().get(),
                            provider.model().get(),
                            provider.endpoint().get()
                        )
                    })
                    .foreground(Some(SemanticColorRole::Muted)),
                    widget(settings_row_actions_bar()).children((
                        when(
                            move || !provider.is_default().get(),
                            move || {
                                let default_id = default_id.clone();
                                bind_target_dynamic(
                                    subtle_small_button("设为默认"),
                                    default_target.clone(),
                                )
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                SettingsMsg::SetDefaultProvider(default_id.clone()),
                                            ),
                                        );
                                    },
                                )
                            },
                        ),
                        bind_target_dynamic(subtle_small_button("编辑"), edit_target).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::EditProviderProfile(edit_id.clone()),
                                ));
                            },
                        ),
                        bind_target_dynamic(subtle_small_button("测试连接"), test_target)
                            .disabled(move || settings.provider_test_state().get().is_testing())
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::TestProviderConnection(Some(test_id.clone())),
                                ));
                            }),
                        bind_target_dynamic(danger_small_button("删除"), delete_target).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ShellMsg::RequestConfirm(
                                        PendingConfirmAction::DeleteProviderProfile(
                                            delete_id.clone(),
                                        ),
                                    ),
                                ));
                            },
                        ),
                    )),
                ))
            }),
    ));

    let form_card = dynamic(
        move || !settings.editing_provider_id().get().trim().is_empty(),
        move |is_editing| {
            let is_editing = *is_editing;
            let test_callout = dynamic(
                move || settings.provider_test_state().get(),
                |state| match state {
                    ProviderTestStatus::Idle => ().into_any(),
                    ProviderTestStatus::Testing(msg) => {
                        callout(tabler::REFRESH, StatusTone::Info, msg.clone())
                            .quiet()
                            .into_any()
                    }
                    ProviderTestStatus::Ok(msg) => {
                        callout(tabler::CIRCLE_CHECK, StatusTone::Success, msg.clone())
                            .quiet()
                            .into_any()
                    }
                    ProviderTestStatus::Err(msg) => {
                        callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, msg.clone())
                            .quiet()
                            .into_any()
                    }
                },
            );

            let adv_dispatcher = use_context::<crate::view::DesktopDispatcher>();
            let step1_card = settings_group(
                Some(String::from(if is_editing {
                    "编辑模型服务"
                } else {
                    "新增模型服务"
                })),
                vec![
                    group_row_on_line(
                        settings_row("服务名称")
                            .hint("显示在设置列表与选择器中的友好名称，留空则沿用服务标识")
                            .stacked(true)
                            .control(bind_target(
                                text_input()
                                    .placeholder("如 OpenAI / DeepSeek 主力")
                                    .model(settings.draft_provider_label()),
                                target_ids::SETTINGS_PROVIDER_LABEL,
                            )),
                    ),
                    group_row_on_line(
                        settings_row("服务标识")
                            .stacked(true)
                            .error(move || {
                                let raw = settings.draft_provider_id().get();
                                let trimmed = raw.trim();
                                (!trimmed.is_empty() && trimmed.contains(char::is_whitespace))
                                    .then(|| Arc::from("服务标识不能包含空白字符"))
                            })
                            .control(bind_target(
                                text_input()
                                    .placeholder("唯一标识（如 openai-main）")
                                    .model(settings.draft_provider_id()),
                                target_ids::SETTINGS_PROVIDER_ID,
                            )),
                    ),
                    group_row_on_line(
                        settings_row("访问密钥")
                            .hint(if is_editing {
                                "留空表示沿用系统钥匙串中已保存的密钥"
                            } else {
                                "保存时写入系统钥匙串，不以明文落盘"
                            })
                            .stacked(true)
                            .control(bind_target(
                                widget(TextInput::new("").secure(true))
                                    .placeholder("输入访问密钥（可选）")
                                    .model(settings.draft_api_key()),
                                target_ids::SETTINGS_PROVIDER_API_KEY,
                            )),
                    ),
                    group_row_on_line(
                        settings_row("模型名称")
                            .hint("可直接输入模型 ID，或配置接口地址后点击“获取模型列表”自动发现")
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
                                            .gap_step(SpacingStep::Xs)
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
                                                .with_layout(|layout| {
                                                    layout.allow_shrink = true;
                                                }),
                                        )
                                        .children(bind_target(
                                            text_input()
                                                .placeholder(
                                                    "如 gpt-4o-mini 或 claude-sonnet-4-20250514",
                                                )
                                                .model(settings.draft_model()),
                                            target_ids::SETTINGS_PROVIDER_MODEL,
                                        )),
                                        bind_target(
                                            subtle_small_button("获取模型列表")
                                                .label(move || {
                                                    if settings.provider_models_loading().get() {
                                                        String::from("获取中...")
                                                    } else {
                                                        String::from("获取模型列表")
                                                    }
                                                })
                                                .disabled(move || {
                                                    settings.provider_models_loading().get()
                                                        || !is_http_url(
                                                            &settings.draft_endpoint().get(),
                                                        )
                                                })
                                                .on_cx(|_, _: &Activate, cx| {
                                                    cx.dispatch_program_all(
                                                        crate::messages::DesktopMessage::from(
                                                            SettingsMsg::FetchProviderModels,
                                                        ),
                                                    );
                                                }),
                                            target_ids::SETTINGS_PROVIDER_FETCH_MODELS,
                                        ),
                                    )),
                                    dynamic(
                                        move || settings.discovered_provider_models().get(),
                                        move |models| {
                                            if models.is_empty() {
                                                return ().into_any();
                                            }
                                            let options: Vec<SelectOption> = models
                                                .iter()
                                                .map(|m| SelectOption::new(m.clone(), m.clone()))
                                                .collect();
                                            bind_target(
                                                select()
                                                    .label("可用模型列表")
                                                    .options(options)
                                                    .value(move || {
                                                        let current = settings.draft_model().get();
                                                        (!current.trim().is_empty())
                                                            .then(|| Arc::from(current))
                                                    })
                                                    .on_cx(move |_, ev: &SelectChanged, _| {
                                                        settings
                                                            .draft_model()
                                                            .set(ev.value.to_string());
                                                    }),
                                                target_ids::SETTINGS_PROVIDER_MODEL_PICKER,
                                            )
                                            .into_any()
                                        },
                                    ),
                                    when(
                                        move || {
                                            !settings
                                                .provider_models_error()
                                                .get()
                                                .trim()
                                                .is_empty()
                                        },
                                        move || {
                                            callout(
                                                tabler::ALERT_TRIANGLE,
                                                StatusTone::Warning,
                                                move || settings.provider_models_error().get(),
                                            )
                                            .quiet()
                                        },
                                    ),
                                )),
                            ),
                    ),
                    group_row_on_line(settings_row("设为默认模型服务").control(bind_target(
                        switch("").model(settings.draft_provider_is_default()),
                        target_ids::SETTINGS_PROVIDER_IS_DEFAULT,
                    ))),
                ],
            );

            let advanced_section = widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Xs)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                bind_target(
                    widget(Stack::row(0.0).min_width(LengthSpec::Px(0.0))).children(
                        disclosure_toggle(
                            "高级连接选项（接口地址 / 协议 / 代理 / 请求头）",
                            move || settings.provider_advanced_open().get(),
                        )
                        .on_toggle(move |_| {
                            if let Some(dispatcher) = adv_dispatcher.as_ref() {
                                dispatcher.dispatch(SettingsMsg::ToggleProviderAdvanced.into());
                            }
                        }),
                    ),
                    target_ids::SETTINGS_PROVIDER_ADVANCED_TOGGLE,
                ),
                when(
                    move || settings.provider_advanced_open().get(),
                    move || {
                        let protocol_select = bind_target(
                            select()
                                .label("协议类型")
                                .options(vec![
                                    SelectOption::new("openai.chat-completions", "OpenAI 对话接口"),
                                    SelectOption::new("openai.responses", "OpenAI 响应接口"),
                                    SelectOption::new("anthropic.messages", "Anthropic 消息接口"),
                                ])
                                .value(move || {
                                    Some(Arc::from(settings.draft_protocol_family().get()))
                                })
                                .on_cx(move |_, event: &SelectChanged, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        SettingsMsg::SetDraftProtocolFamily(
                                            event.value.to_string(),
                                        ),
                                    ));
                                }),
                            target_ids::SETTINGS_PROVIDER_PROTOCOL,
                        );
                        settings_group(
                            Some(String::from("高级连接选项")),
                            vec![
                                group_row_on_line(
                                    settings_row("协议类型")
                                        .stacked(true)
                                        .control(protocol_select),
                                ),
                                group_row_on_line(
                                    settings_row("接口地址")
                                        .stacked(true)
                                        .error(move || {
                                            let raw = settings.draft_endpoint().get();
                                            let trimmed = raw.trim();
                                            (!trimmed.is_empty() && !is_http_url(trimmed)).then(
                                                || {
                                                    Arc::from(
                                                        "接口地址必须以 http:// 或 https:// 开头",
                                                    )
                                                },
                                            )
                                        })
                                        .control(bind_target(
                                            text_input()
                                                .placeholder("如 https://api.openai.com/v1")
                                                .model(settings.draft_endpoint()),
                                            target_ids::SETTINGS_PROVIDER_ENDPOINT,
                                        )),
                                ),
                                group_row_on_line(
                                    settings_row("候选模型列表")
                                        .hint("为当前模型服务添加多个可选模型（将随主模型一并保存）")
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
                                                        .gap_step(SpacingStep::Xs)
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
                                                            .with_layout(|layout| {
                                                                layout.allow_shrink = true;
                                                            }),
                                                    )
                                                    .children(bind_target(
                                                        text_input()
                                                            .placeholder("输入模型 ID 添加到列表...")
                                                            .model(
                                                                settings
                                                                    .draft_provider_model_input(),
                                                            ),
                                                        target_ids::SETTINGS_PROVIDER_MODEL_INPUT,
                                                    )),
                                                    bind_target(
                                                        subtle_small_button("添加模型")
                                                            .disabled(move || {
                                                                settings
                                                                    .draft_provider_model_input()
                                                                    .get()
                                                                    .trim()
                                                                    .is_empty()
                                                            })
                                                            .on_cx(move |_, _: &Activate, cx| {
                                                                let m = settings
                                                                    .draft_provider_model_input()
                                                                    .get_untracked();
                                                                if !m.trim().is_empty() {
                                                                    cx.dispatch_program_all(
                                                                        crate::messages::DesktopMessage::from(
                                                                            SettingsMsg::AddDraftProviderModel(
                                                                                m,
                                                                            ),
                                                                        ),
                                                                    );
                                                                }
                                                            }),
                                                        target_ids::SETTINGS_PROVIDER_MODEL_ADD,
                                                    ),
                                                )),
                                                dynamic(
                                                    move || {
                                                        settings.draft_provider_models().get()
                                                    },
                                                    move |models| {
                                                        if models.is_empty() {
                                                            return ().into_any();
                                                        }
                                                        widget(
                                                            Stack::row(0.0)
                                                                .gap_step(SpacingStep::Xs)
                                                                .wrap(true)
                                                                .min_width(LengthSpec::Px(0.0)),
                                                        )
                                                        .with(|row| {
                                                            for model_id in models {
                                                                let rm_id = model_id.clone();
                                                                let rm_target = format!(
                                                                    "{}{}",
                                                                    target_ids::SETTINGS_PROVIDER_MODEL_REMOVE_PREFIX,
                                                                    model_id
                                                                );
                                                                row.add(
                                                                    bind_target_dynamic(
                                                                        chip(Arc::<str>::from(format!(
                                                                            "{model_id} ×"
                                                                        )))
                                                                        .on_cx(move |_, _: &Activate, cx| {
                                                                            cx.dispatch_program_all(
                                                                                crate::messages::DesktopMessage::from(
                                                                                    SettingsMsg::RemoveDraftProviderModel(
                                                                                        rm_id.clone(),
                                                                                    ),
                                                                                ),
                                                                            );
                                                                        }),
                                                                        rm_target,
                                                                    ),
                                                                );
                                                            }
                                                        })
                                                        .into_any()
                                                    },
                                                ),
                                            )),
                                        ),
                                ),
                                group_row_on_line(
                                    settings_row("代理地址（可选）")
                                        .stacked(true)
                                        .control(bind_target(
                                            text_input()
                                                .placeholder("如 http://127.0.0.1:7890 或 socks5://...")
                                                .model(settings.draft_provider_proxy_url()),
                                            target_ids::SETTINGS_PROVIDER_PROXY,
                                        )),
                                ),
                                group_row_on_line(
                                    settings_row("上下文窗口覆盖（可选）")
                                        .hint("留空则按模型默认上下文大小计算占用率")
                                        .stacked(true)
                                        .error(move || {
                                            let raw =
                                                settings.draft_provider_context_window().get();
                                            let trimmed = raw.trim();
                                            (!trimmed.is_empty()
                                                && trimmed
                                                    .parse::<u64>()
                                                    .ok()
                                                    .is_none_or(|v| v == 0))
                                            .then(|| Arc::from("请输入大于 0 的整数词元数"))
                                        })
                                        .control(bind_target(
                                            text_input()
                                                .placeholder("如 128000")
                                                .model(settings.draft_provider_context_window()),
                                            target_ids::SETTINGS_PROVIDER_CONTEXT_WINDOW,
                                        )),
                                ),
                                group_row_on_line(
                                    settings_row("自定义请求头（可选，每行 Key: Value）")
                                        .stacked(true)
                                        .control(bind_target(
                                            widget(TextArea::new("").auto_grow(2, 5))
                                                .placeholder("例如：HTTP-Referer: https://example.com\nX-Title: LiliaCode")
                                                .model(settings.draft_provider_custom_headers()),
                                            target_ids::SETTINGS_PROVIDER_CUSTOM_HEADERS,
                                        )),
                                ),
                            ],
                        )
                    },
                ),
            ));

            step1_card.footer(
                widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Sm)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    advanced_section,
                    test_callout,
                    widget(settings_footer_bar()).children((
                        is_editing.then(|| {
                            bind_target(
                                subtle_small_button("取消编辑"),
                                target_ids::SETTINGS_PROVIDER_CANCEL_EDIT,
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::ResetProviderForm,
                                ));
                            })
                        }),
                        bind_target(
                            subtle_small_button("测试连接"),
                            target_ids::SETTINGS_PROVIDER_TEST,
                        )
                        .disabled(move || {
                            settings.provider_test_state().get().is_testing()
                                || !is_http_url(&settings.draft_endpoint().get())
                        })
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::TestProviderConnection(None),
                            ));
                        }),
                        bind_target(
                            primary_small_button(if is_editing {
                                "保存更改"
                            } else {
                                "保存模型服务"
                            }),
                            target_ids::SETTINGS_PROVIDER_SAVE,
                        )
                        .disabled(move || {
                            let id = settings.draft_provider_id().get();
                            let endpoint = settings.draft_endpoint().get();
                            let model = settings.draft_model().get();
                            id.trim().is_empty()
                                || id.trim().contains(char::is_whitespace)
                                || !is_http_url(&endpoint)
                                || model.trim().is_empty()
                        })
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::SaveProviderProfile,
                            ));
                        }),
                    )),
                )),
            )
        },
    );

    widget(settings_section_column()).children((
        status_and_preset_card,
        provider_list,
        env_card,
        form_card,
    ))
}

pub(super) fn build_web_search_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let provider_select = bind_target(
        select()
            .label("搜索提供方")
            .options(vec![
                SelectOption::new("auto", "自动（免密钥兜底）"),
                SelectOption::new("duckduckgo", "DuckDuckGo（免密钥）"),
                SelectOption::new("tavily", "Tavily 搜索"),
                SelectOption::new("brave", "Brave 搜索"),
                SelectOption::new("exa", "Exa 搜索"),
                SelectOption::new("searxng", "SearXNG（自托管）"),
                SelectOption::new("wikipedia", "Wikipedia（免密钥）"),
            ])
            .value(move || Some(Arc::from(settings.web_search_provider().get())))
            .on_cx(|_, event: &SelectChanged, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::SelectWebSearchProvider(event.value.to_string()),
                ));
            }),
        target_ids::SETTINGS_WEB_SEARCH_PROVIDER,
    );

    settings_group(
        Some(String::from("联网搜索引擎")),
        vec![
            group_row_on_line(
                settings_row("当前提供方")
                    .hint("控制内置联网检索工具使用的搜索服务")
                    .control(provider_select),
            ),
            group_row_on_line(
                settings_row("凭据状态").control(
                    widget(
                        Stack::row(0.0)
                            .gap_step(SpacingStep::Sm)
                            .align(AlignSpec::Center)
                            .wrap(true),
                    )
                    .children((
                        status_badge(move || {
                            if settings.web_search_has_key().get() {
                                Arc::from("已配置密钥")
                            } else if matches!(
                                settings.web_search_provider().get().as_str(),
                                "auto" | "duckduckgo" | "wikipedia"
                            ) {
                                Arc::from("免密钥可用")
                            } else {
                                Arc::from("未配置密钥")
                            }
                        })
                        .tone(move || {
                            if settings.web_search_has_key().get()
                                || matches!(
                                    settings.web_search_provider().get().as_str(),
                                    "auto" | "duckduckgo" | "wikipedia"
                                )
                            {
                                StatusTone::Success
                            } else {
                                StatusTone::Neutral
                            }
                        })
                        .compact(true),
                        when(
                            move || settings.web_search_has_key().get(),
                            || {
                                bind_target(
                                    subtle_small_button("清除密钥"),
                                    target_ids::SETTINGS_WEB_SEARCH_CLEAR_KEY,
                                )
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        SettingsMsg::ClearWebSearchApiKey,
                                    ));
                                })
                            },
                        ),
                    )),
                ),
            ),
            group_row_on_line(
                settings_row("访问密钥")
                    .hint("保存时写入系统钥匙串，不落盘明文")
                    .stacked(true)
                    .control(bind_target(
                        widget(TextInput::new("").secure(true))
                            .placeholder("输入搜索服务访问密钥（可选）")
                            .model(settings.web_search_api_key()),
                        target_ids::SETTINGS_WEB_SEARCH_API_KEY,
                    )),
            ),
            group_row_on_line(
                settings_row("自定义接口地址")
                    .hint("适用于自托管 SearXNG 或企业代理地址，留空使用默认地址")
                    .stacked(true)
                    .error(move || {
                        let raw = settings.web_search_endpoint().get();
                        let trimmed = raw.trim();
                        (!trimmed.is_empty() && !is_http_url(trimmed))
                            .then(|| Arc::from("接口地址必须以 http:// 或 https:// 开头"))
                    })
                    .control(bind_target(
                        text_input()
                            .placeholder("如 https://search.example.com/search")
                            .model(settings.web_search_endpoint()),
                        target_ids::SETTINGS_WEB_SEARCH_ENDPOINT,
                    )),
            ),
            group_row_on_line(
                settings_row("默认返回条数")
                    .hint("每次检索返回的结果数量（1~20）")
                    .stacked(true)
                    .control(bind_target(
                        widget(
                            NumberInput::new(5.0)
                                .range(1.0, 20.0)
                                .step(1.0)
                                .label("默认返回条数"),
                        )
                        .placeholder("5")
                        .value(move || {
                            settings
                                .web_search_max_results()
                                .get()
                                .trim()
                                .parse::<f64>()
                                .unwrap_or(5.0)
                                .clamp(1.0, 20.0)
                        })
                        .on_cx(|_, ev: &NumberChanged, cx| {
                            let rounded = ev.value.round().clamp(1.0, 20.0) as u32;
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::SetWebSearchMaxResults(rounded.to_string()),
                            ));
                        }),
                        target_ids::SETTINGS_WEB_SEARCH_MAX_RESULTS,
                    )),
            ),
        ],
    )
    .footer(
        widget(settings_footer_bar()).children(
            bind_target(
                primary_small_button("保存搜索配置"),
                target_ids::SETTINGS_WEB_SEARCH_SAVE,
            )
            .disabled(move || {
                let raw = settings.web_search_endpoint().get();
                let trimmed = raw.trim();
                !trimmed.is_empty() && !is_http_url(trimmed)
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::SaveWebSearchConfig,
                ));
            }),
        ),
    )
}

pub(super) fn build_custom_profiles_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    let settings = store.settings();
    let active_card = settings_group(
        Some(String::from("当前运行配置")),
        vec![group_row_on_line(
            settings_row("生效模式").control(
                widget(
                    Stack::row(0.0)
                        .gap_step(SpacingStep::Sm)
                        .align(AlignSpec::Center)
                        .wrap(true),
                )
                .children((
                    reactive_tag(move || {
                        format!("{}模式", mode_label_zh(&conv.active_mode().get()))
                    }),
                    when(
                        move || !conv.active_profile_name().get().is_empty(),
                        move || {
                            widget(
                                Stack::row(0.0)
                                    .gap_step(SpacingStep::Xs)
                                    .align(AlignSpec::Center),
                            )
                            .children((
                                status_badge(move || {
                                    Arc::<str>::from(format!(
                                        "已启用配置：{}",
                                        conv.active_profile_name().get()
                                    ))
                                })
                                .tone(StatusTone::Success)
                                .compact(true),
                                bind_target(
                                    subtle_small_button("停用并恢复内建"),
                                    target_ids::SETTINGS_PROFILE_DEACTIVATE,
                                )
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        SettingsMsg::DeactivateCustomProfile,
                                    ));
                                }),
                            ))
                        },
                    ),
                )),
            ),
        )],
    );

    let list_section = widget(list_section_column()).children((
        section_heading("已保存的自定义配置"),
        settings_empty_card(
            move || conv.custom_profiles().is_empty(),
            "暂无自定义配置",
            "可在下方创建带专属模型与系统指令的工作模式配置。",
        ),
        conv.custom_profiles()
            .keyed(|row| row.name.clone())
            .each(move |row| {
                let name_val = row.name().get_untracked();
                let extra_name_perm = name_val.clone();
                let extra_name_steps = name_val.clone();
                let extra_name_steps_lookup = name_val.clone();
                let extra_name_tools = name_val.clone();
                let extra_name_tools_lookup = name_val.clone();
                let activate_name = name_val.clone();
                let edit_name = name_val.clone();
                let delete_name = name_val.clone();

                let activate_target = format!(
                    "{}{}",
                    target_ids::SETTINGS_PROFILE_ACTIVATE_PREFIX,
                    name_val
                );
                let edit_target =
                    format!("{}{}", target_ids::SETTINGS_PROFILE_EDIT_PREFIX, name_val);
                let delete_target =
                    format!("{}{}", target_ids::SETTINGS_PROFILE_DELETE_PREFIX, name_val);

                widget(outlined_item_card(SpacingStep::Xs)).children((
                    widget(settings_item_header()).children((
                        text(row.name()).foreground(Some(SemanticColorRole::Text)),
                        widget(Stack::spacer()),
                        reactive_tag(move || mode_label_zh(&row.base_mode().get()).to_owned()),
                        when(
                            move || {
                                settings.custom_profile_extras().with(|m| {
                                    m.get(&extra_name_perm)
                                        .is_some_and(|e| !e.default_permission_mode_label.is_empty())
                                })
                            },
                            move || {
                                let lookup = name_val.clone();
                                reactive_tag(move || {
                                    settings
                                        .custom_profile_extras()
                                        .with(|m| {
                                            m.get(&lookup)
                                                .map(|e| e.default_permission_mode_label.clone())
                                                .unwrap_or_default()
                                        })
                                })
                            },
                        ),
                        when(
                            move || {
                                settings.custom_profile_extras().with(|m| {
                                    m.get(&extra_name_steps)
                                        .is_some_and(|e| !e.max_steps_label.is_empty())
                                })
                            },
                            move || {
                                let lookup = extra_name_steps_lookup.clone();
                                reactive_tag(move || {
                                    settings
                                        .custom_profile_extras()
                                        .with(|m| {
                                            m.get(&lookup)
                                                .map(|e| e.max_steps_label.clone())
                                                .unwrap_or_default()
                                        })
                                })
                            },
                        ),
                        when(
                            move || row.is_active().get(),
                            || {
                                status_badge("已启用")
                                    .tone(StatusTone::Success)
                                    .compact(true)
                            },
                        ),
                    )),
                    when(
                        move || !row.model_id().get().is_empty(),
                        move || {
                            text(move || format!("覆盖模型：{}", row.model_id().get()))
                                .foreground(Some(SemanticColorRole::Muted))
                        },
                    ),
                    when(
                        move || {
                            settings.custom_profile_extras().with(|m| {
                                m.get(&extra_name_tools)
                                    .is_some_and(|e| !e.tool_allowlist_summary.is_empty())
                            })
                        },
                        move || {
                            let lookup = extra_name_tools_lookup.clone();
                            text(move || {
                                settings.custom_profile_extras().with(|m| {
                                    m.get(&lookup)
                                        .map(|e| format!("工具白名单：{}", e.tool_allowlist_summary))
                                        .unwrap_or_default()
                                })
                            })
                            .foreground(Some(SemanticColorRole::Muted))
                        },
                    ),
                    when(
                        move || !row.instruction_preview().get().is_empty(),
                        move || {
                            text(row.instruction_preview())
                                .foreground(Some(SemanticColorRole::Muted))
                        },
                    ),
                    widget(settings_row_actions_bar()).children((
                        bind_target_dynamic(subtle_small_button("启用"), activate_target)
                            .disabled(move || row.is_active().get())
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::ActivateCustomProfile(activate_name.clone()),
                                ));
                            }),
                        bind_target_dynamic(subtle_small_button("编辑"), edit_target).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::EditCustomProfile(edit_name.clone()),
                                ));
                            },
                        ),
                        bind_target_dynamic(danger_small_button("删除"), delete_target).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ShellMsg::RequestConfirm(
                                        PendingConfirmAction::DeleteCustomProfile(
                                            delete_name.clone(),
                                        ),
                                    ),
                                ));
                            },
                        ),
                    )),
                ))
            }),
    ));

    const KNOWN_CONTEXT_PROVIDERS: &[(&str, &str)] = &[
        ("lilia.context.workspace", "工作区"),
        ("lilia.context.skills", "技能"),
        ("lilia.context.memory", "长期记忆"),
        ("lilia.context.coding", "代码与诊断"),
        ("lilia.context.browser", "浏览器"),
        ("lilia.context.plugins", "扩展插件"),
    ];

    let form_card = dynamic(
        move || {
            !settings
                .draft_editing_profile_name()
                .get()
                .trim()
                .is_empty()
        },
        move |is_editing| {
            let is_editing = *is_editing;
            let base_mode_pills = bind_target(
                segmented().label("基础模式").children((
                    segmented_option("标准")
                        .selected(move || settings.draft_profile_base_mode().get() == "standard")
                        .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::SetDraftProfileBaseMode("standard"),
                            ));
                        }),
                    segmented_option("代码")
                        .selected(move || settings.draft_profile_base_mode().get() == "code")
                        .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::SetDraftProfileBaseMode("code"),
                            ));
                        }),
                    segmented_option("创作")
                        .selected(move || settings.draft_profile_base_mode().get() == "creator")
                        .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::SetDraftProfileBaseMode("creator"),
                            ));
                        }),
                    segmented_option("极简")
                        .selected(move || settings.draft_profile_base_mode().get() == "minimal")
                        .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::SetDraftProfileBaseMode("minimal"),
                            ));
                        }),
                )),
                target_ids::SETTINGS_PROFILE_BASE_MODE,
            );
            let default_permission_select = bind_target(
                select()
                    .label("默认权限模式")
                    .options(vec![
                        SelectOption::new("", "跟随基础模式默认"),
                        SelectOption::new("ask", "每次确认"),
                        SelectOption::new("auto_edit", "自动编辑"),
                        SelectOption::new("bypass", "自动放行"),
                        SelectOption::new("read_only", "仅只读"),
                    ])
                    .value(move || {
                        Some(Arc::from(
                            settings.draft_profile_default_permission_mode().get(),
                        ))
                    })
                    .on_cx(|_, ev: &SelectChanged, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            SettingsMsg::SetDraftProfileDefaultPermissionMode(
                                ev.value.to_string(),
                            ),
                        ));
                    }),
                target_ids::SETTINGS_PROFILE_DEFAULT_PERMISSION,
            );
            let context_provider_chips = widget(
                Stack::row(0.0)
                    .gap_step(SpacingStep::Xs)
                    .wrap(true)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .with(move |row_container| {
                for &(provider_id, label) in KNOWN_CONTEXT_PROVIDERS {
                    let toggle_id = provider_id.to_owned();
                    let check_id = provider_id.to_owned();
                    row_container.add(
                        chip(label)
                            .selected(move || {
                                settings
                                    .draft_profile_context_providers()
                                    .get()
                                    .split([',', '，', '\n', '\r'])
                                    .map(str::trim)
                                    .any(|item| item == check_id)
                            })
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::ToggleDraftProfileContextProvider(
                                        toggle_id.clone(),
                                    ),
                                ));
                            }),
                    );
                }
            });

            settings_group(
                Some(String::from(if is_editing {
                    "编辑自定义配置"
                } else {
                    "新增自定义配置"
                })),
                vec![
                    group_row_on_line(
                        settings_row("配置名称")
                            .stacked(true)
                            .error(move || {
                                let raw = settings.draft_profile_name().get();
                                let trimmed = raw.trim();
                                (!trimmed.is_empty()
                                    && (trimmed.contains('/') || trimmed.contains('\\')))
                                .then(|| Arc::from("配置名称不能包含路径分隔符"))
                            })
                            .control(bind_target(
                                text_input()
                                    .placeholder("配置名称（如 rust-architect）")
                                    .model(settings.draft_profile_name()),
                                target_ids::SETTINGS_PROFILE_NAME,
                            )),
                    ),
                    group_row_on_line(settings_row("基础模式").control(base_mode_pills)),
                    group_row_on_line(
                        settings_row("默认权限模式")
                            .hint("激活此配置时应用的默认工具审批策略")
                            .control(default_permission_select),
                    ),
                    group_row_on_line(
                        settings_row("覆盖模型（可选）")
                            .stacked(true)
                            .control(bind_target(
                                text_input()
                                    .placeholder("留空沿用基础模式默认模型")
                                    .model(settings.draft_profile_model_id()),
                                target_ids::SETTINGS_PROFILE_MODEL,
                            )),
                    ),
                    group_row_on_line(
                        settings_row("最大步数限制（可选）")
                            .hint("单轮代理循环最大步数，留空沿用基础模式默认值")
                            .stacked(true)
                            .error(move || {
                                let raw = settings.draft_profile_max_steps().get();
                                let trimmed = raw.trim();
                                (!trimmed.is_empty()
                                    && !trimmed.parse::<u32>().is_ok_and(|v| v > 0))
                                .then(|| Arc::from("请输入大于 0 的整数步数"))
                            })
                            .control(bind_target(
                                text_input()
                                    .placeholder("如 24（留空使用默认值）")
                                    .model(settings.draft_profile_max_steps()),
                                target_ids::SETTINGS_PROFILE_MAX_STEPS,
                            )),
                    ),
                    group_row_on_line(
                        settings_row("工具白名单（可选）")
                            .hint("逗号或换行分隔允许的工具名或通配模式；留空表示沿用基础模式全部工具")
                            .stacked(true)
                            .control(bind_target(
                                text_input()
                                    .placeholder("如 workspace.*, terminal.exec, git.*")
                                    .model(settings.draft_profile_tool_allowlist()),
                                target_ids::SETTINGS_PROFILE_TOOL_ALLOWLIST,
                            )),
                    ),
                    group_row_on_line(
                        settings_row("上下文提供方")
                            .hint("点击标签快速开关，或直接编辑逗号分隔的提供方标识")
                            .stacked(true)
                            .control(
                                widget(
                                    Stack::column(0.0)
                                        .gap_step(SpacingStep::Xs)
                                        .min_width(LengthSpec::Px(0.0)),
                                )
                                .children((
                                    context_provider_chips,
                                    bind_target(
                                        text_input()
                                            .placeholder("如 lilia.context.workspace, lilia.context.skills")
                                            .model(settings.draft_profile_context_providers()),
                                        target_ids::SETTINGS_PROFILE_CONTEXT_PROVIDERS,
                                    ),
                                )),
                            ),
                    ),
                    group_row_on_line(
                        settings_row("系统指令（每行一条）")
                            .stacked(true)
                            .control(bind_target(
                                widget(nana_ui::runtime::TextArea::new("").auto_grow(2, 5))
                                    .placeholder("例如：请始终使用中文总结变更并附上验证命令")
                                    .model(settings.draft_profile_instructions()),
                                target_ids::SETTINGS_PROFILE_INSTRUCTIONS,
                            )),
                    ),
                ],
            )
            .footer(settings_form_footer(
                is_editing,
                target_ids::SETTINGS_PROFILE_CANCEL_EDIT,
                || SettingsMsg::CancelEditCustomProfile.into(),
                target_ids::SETTINGS_PROFILE_SAVE,
                "保存自定义配置",
                move || {
                    let raw = settings.draft_profile_name().get();
                    let trimmed = raw.trim();
                    let steps_raw = settings.draft_profile_max_steps().get();
                    let steps_trimmed = steps_raw.trim();
                    let steps_invalid = !steps_trimmed.is_empty()
                        && !steps_trimmed.parse::<u32>().is_ok_and(|v| v > 0);
                    trimmed.is_empty()
                        || trimmed.contains('/')
                        || trimmed.contains('\\')
                        || steps_invalid
                },
                || SettingsMsg::SaveCustomProfile.into(),
            ))
        },
    );

    widget(settings_section_column()).children((
        active_card,
        list_section,
        form_card,
    ))
}

pub(super) fn build_permission_rules_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let add_card = dynamic(
        move || {
            !settings
                .draft_editing_permission_rule_id()
                .get()
                .trim()
                .is_empty()
        },
        move |is_editing| {
            let is_editing = *is_editing;
            let action_select = bind_target(
                select()
                    .label("权限策略")
                    .options(vec![
                        SelectOption::new("allow", "允许 (Allow)"),
                        SelectOption::new("ask", "询问 (Ask)"),
                        SelectOption::new("deny", "拒绝 (Deny)"),
                    ])
                    .value(move || Some(Arc::from(settings.draft_permission_action().get())))
                    .on_cx(move |_, ev: &SelectChanged, _| {
                        settings.draft_permission_action().set(ev.value.to_string());
                    }),
                target_ids::SETTINGS_PERMISSION_RULE_ACTION,
            );
            let tool_picker = dynamic(
                move || settings.runtime_tools().get(),
                move |runtime_tools| {
                    let mut options = vec![
                        SelectOption::new("*", "全部工具 (*)"),
                        SelectOption::new("terminal.exec", "terminal.exec"),
                        SelectOption::new("workspace.write_file", "workspace.write_file"),
                        SelectOption::new("workspace.read_file", "workspace.read_file"),
                        SelectOption::new("browser.navigate", "browser.navigate"),
                    ];
                    for rt in runtime_tools {
                        if !options.iter().any(|o| o.value.as_ref() == rt.name) {
                            options.push(SelectOption::new(rt.name.clone(), rt.name.clone()));
                        }
                    }
                    bind_target(
                        select()
                            .label("选择已知工具")
                            .placeholder("从已注册工具快速填入...")
                            .options(options)
                            .value(move || {
                                let current = settings.draft_permission_tool().get();
                                (!current.trim().is_empty()).then(|| Arc::from(current))
                            })
                            .on_cx(move |_, ev: &SelectChanged, _| {
                                settings
                                    .draft_permission_tool()
                                    .set(ev.value.to_string());
                            }),
                        target_ids::SETTINGS_PERMISSION_RULE_TOOL_PICKER,
                    )
                },
            );

            settings_group(
                Some(String::from(if is_editing {
                    "编辑工具权限规则"
                } else {
                    "持久化工具权限规则"
                })),
                vec![
                    group_row_on_line(
                        settings_row("工具名称")
                            .hint("可从下拉选择已知工具，或手动输入工具名 / 通配符 *")
                            .stacked(true)
                            .control(
                                widget(
                                    Stack::column(0.0)
                                        .gap_step(SpacingStep::Xs)
                                        .min_width(LengthSpec::Px(0.0)),
                                )
                                .children((
                                    tool_picker,
                                    bind_target(
                                        text_input()
                                            .placeholder("输入工具名（如 terminal.exec）")
                                            .model(settings.draft_permission_tool()),
                                        target_ids::SETTINGS_PERMISSION_RULE_TOOL,
                                    ),
                                )),
                            ),
                    ),
                    group_row_on_line(
                        settings_row("命令前缀（可选）")
                            .hint("仅匹配命令类调用（如 git status 或 cargo test）")
                            .stacked(true)
                            .control(bind_target(
                                text_input()
                                    .placeholder("如 git status（留空不限制命令前缀）")
                                    .model(settings.draft_permission_command_prefix()),
                                target_ids::SETTINGS_PERMISSION_RULE_COMMAND_PREFIX,
                            )),
                    ),
                    group_row_on_line(
                        settings_row("路径通配（可选）")
                            .hint("仅匹配文件路径通配符（如 src/** 或 *.md）")
                            .stacked(true)
                            .control(bind_target(
                                text_input()
                                    .placeholder("如 src/**（留空不限制路径）")
                                    .model(settings.draft_permission_path_glob()),
                                target_ids::SETTINGS_PERMISSION_RULE_PATH_GLOB,
                            )),
                    ),
                    group_row_on_line(settings_row("执行动作").control(action_select)),
                ],
            )
            .footer(settings_form_footer(
                is_editing,
                target_ids::SETTINGS_PERMISSION_RULE_CANCEL_EDIT,
                || SettingsMsg::CancelEditPermissionRule.into(),
                target_ids::SETTINGS_PERMISSION_RULE_ADD,
                "添加规则",
                move || settings.draft_permission_tool().get().trim().is_empty(),
                || SettingsMsg::AddPermissionRule.into(),
            ))
        },
    );

    let list = widget(list_section_column()).children((
        section_heading("已保存权限规则"),
        settings_empty_card(
            move || settings.permission_rules().is_empty(),
            "暂无持久化权限规则",
            "添加规则后，工具调用将优先按规则自动放行或拦截。",
        ),
        settings
            .permission_rules()
            .keyed(|rule| rule.id.clone())
            .each(|rule| {
                let id_val = rule.id().get_untracked();
                let toggle_id = id_val.clone();
                let edit_id = id_val.clone();
                let remove_id = id_val.clone();
                let toggle_target = format!(
                    "{}{}",
                    target_ids::SETTINGS_PERMISSION_RULE_TOGGLE_PREFIX,
                    id_val
                );
                let edit_target = format!(
                    "{}{}",
                    target_ids::SETTINGS_PERMISSION_RULE_EDIT_PREFIX,
                    id_val
                );
                let remove_target = format!(
                    "{}{}",
                    target_ids::SETTINGS_PERMISSION_RULE_REMOVE_PREFIX,
                    id_val
                );
                widget(outlined_item_card(SpacingStep::Xs)).children((
                    widget(settings_item_header()).children((
                        text(rule.tool_pattern()).foreground(Some(SemanticColorRole::Text)),
                        widget(Stack::spacer()),
                        when(
                            move || !rule.command_prefix().get().is_empty(),
                            move || tag(format!("命令: {}", rule.command_prefix().get())),
                        ),
                        when(
                            move || !rule.path_glob().get().is_empty(),
                            move || tag(format!("路径: {}", rule.path_glob().get())),
                        ),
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
                        status_badge(move || match rule.action().get().as_str() {
                            "allow" => Arc::from("允许"),
                            "deny" => Arc::from("拒绝"),
                            _ => Arc::from("询问"),
                        })
                        .tone(move || match rule.action().get().as_str() {
                            "allow" => StatusTone::Success,
                            "deny" => StatusTone::Danger,
                            _ => StatusTone::Warning,
                        })
                        .compact(true),
                    )),
                    when(
                        move || !rule.scope_summary().get().is_empty(),
                        move || {
                            text(rule.scope_summary()).foreground(Some(SemanticColorRole::Muted))
                        },
                    ),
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
                                SettingsMsg::TogglePermissionRule {
                                    id: toggle_id.clone(),
                                    enabled: !rule.enabled().get_untracked(),
                                },
                            ));
                        }),
                        bind_target_dynamic(subtle_small_button("编辑"), edit_target).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::EditPermissionRule(edit_id.clone()),
                                ));
                            },
                        ),
                        bind_target_dynamic(danger_small_button("删除"), remove_target).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ShellMsg::RequestConfirm(
                                        PendingConfirmAction::DeletePermissionRule(
                                            remove_id.clone(),
                                        ),
                                    ),
                                ));
                            },
                        ),
                    )),
                ))
            }),
    ));

    widget(settings_section_column()).children((add_card, list))
}
