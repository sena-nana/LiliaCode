use std::sync::Arc;

use lilia_harness::{IsolationSupport, IsolationUnavailableReason, MAX_DISPLAY_NAME_LEN};
use lilia_product::visible_line;
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, ChipElExt, El, IntoView, NumberInputElExt, SettingsRowElExt, Store, StoreList,
    StorePath, callout, chip, divider, dynamic, group_row_on_line, segmented_option, select,
    settings_group, settings_row, status_badge, switch, tag, text, text_input, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, Checkbox, ControlSize, LengthSpec, ListItem, ListItemRole,
    NumberChanged, NumberInput, PointerEventsSpec, ScrollAxes, ScrollView, SegmentedOptionChosen,
    SelectChanged, SelectOption, SemanticColorRole, Stack, StatusTone, Text, TextArea, TextInput,
    TextSubmitted, ToggleChanged, ViewContext,
};
use nana_ui::theme::{SpacingRole, SpacingStep, TextWeight, TypeRole};

use crate::messages::{PendingConfirmAction, SettingsMsg, ShellMsg};
use crate::panels::{single_line_segmented, surface_item_card, truncating_text};
use crate::store::{
    ComposerStoreStoreFields, ConversationStoreStoreFields, CustomProfileRowStoreFields,
    DetectedEnvProviderRowStoreFields, DraftProviderModelRowStoreFields,
    PermissionRuleRowStoreFields, ProviderProfileRowStoreFields, ProviderTestStatus,
    SettingsEditor, SettingsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    agent_label, mode_label_zh, parse_cost_limit_cents, parse_token_limit,
    permission_mode_label_zh, provider_draft_snapshot,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};

use super::{
    danger_small_button, drawer_form_section, ghost_small_button, is_http_url, list_section_column,
    primary_small_button, reactive_tag, section_header_with_add, section_heading,
    settings_empty_action_card, settings_footer_bar, settings_item_header,
    settings_row_actions_bar, settings_section_column, subtle_small_button,
};

pub(super) fn build_providers_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    dynamic(
        move || {
            settings.provider_catalog_open().get()
                || (settings.providers().get().is_empty() && !settings.provider_draft_open().get())
        },
        move |catalog| {
            if *catalog {
                build_provider_catalog_page(store)
            } else {
                build_provider_workspace(store)
            }
        },
    )
}

fn build_provider_workspace(store: Store<WorkbenchStore>) -> AnyView {
    let settings = store.settings();
    let header = widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        truncating_text(move || {
            let rows = settings.providers().get();
            match rows.iter().find(|row| row.is_default) {
                Some(row) => format!(
                    "{} 个服务 · 默认 {} / {}",
                    rows.len(),
                    provider_display_name(row),
                    row.model
                ),
                None => format!("{} 个服务", rows.len()),
            }
        })
        .foreground(Some(SemanticColorRole::Muted)),
        widget(Stack::spacer()),
        bind_target(
            widget(
                Button::new("添加服务")
                    .kind(ButtonKind::Primary)
                    .size(ControlSize::Small)
                    .icon(tabler::PLUS),
            )
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::OpenProviderCatalog(true),
                ));
            }),
            target_ids::SETTINGS_PROVIDER_NEW,
        ),
    ));

    let body = widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Lg)
            .align(AlignSpec::Start)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        build_provider_list(store),
        widget(
            Stack::column(0.0)
                .width(LengthSpec::Px(0.0))
                .grow(1.0)
                .shrink(1.0)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children(build_provider_detail(store)),
    ));

    widget(settings_section_column())
        .children((header, body))
        .into_any()
}

fn provider_display_name(row: &crate::store::ProviderProfileRow) -> String {
    if row.label.trim().is_empty() {
        row.id.clone()
    } else {
        row.label.clone()
    }
}

fn provider_list_item(
    label: impl Fn() -> String + Send + Sync + 'static,
    detail: impl Fn() -> String + Send + Sync + 'static,
    badge: impl Fn() -> Option<(&'static str, StatusTone)> + Send + Sync + 'static,
) -> El<ListItem> {
    let content = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xxs)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .with_layout(|layout| {
                layout.pointer_events = Some(PointerEventsSpec::None);
            }),
    )
    .children((
        widget(settings_item_header()).children((
            truncating_text(label).foreground(Some(SemanticColorRole::Text)),
            widget(Stack::spacer()),
            dynamic(badge, |badge| match badge {
                Some((label, tone)) => status_badge(*label).tone(*tone).compact(true).into_any(),
                None => ().into_any(),
            }),
        )),
        truncating_text(detail).foreground(Some(SemanticColorRole::Muted)),
    ));
    let mut item = ListItem::new("")
        .role(ListItemRole::Button)
        .auto_height(true);
    {
        let layout = item.style.layout_mut();
        layout.width = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
    }
    widget(item).content(content)
}

fn build_provider_list(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let new_draft_item = when(
        move || {
            settings.provider_draft_open().get()
                && settings.editing_provider_id().get().trim().is_empty()
        },
        move || {
            provider_list_item(
                move || {
                    let label = settings.draft_provider_label().get();
                    if label.trim().is_empty() {
                        String::from("新服务")
                    } else {
                        label
                    }
                },
                || String::from("尚未保存"),
                || Some(("新建", StatusTone::Info)),
            )
            .bind(|row| {
                row.selected = true;
                row.read_only = true;
            })
        },
    );

    let saved_items = settings
        .providers()
        .keyed(|provider| provider.id.clone())
        .each(move |provider| {
            let id_val = provider.id().get_untracked();
            let target = format!("{}{}", target_ids::SETTINGS_PROVIDER_EDIT_PREFIX, id_val);
            let selected_id = id_val.clone();
            let edit_id = id_val;
            bind_target_dynamic(
                provider_list_item(
                    move || {
                        let label = provider.label().get();
                        if label.trim().is_empty() {
                            provider.id().get()
                        } else {
                            label
                        }
                    },
                    move || {
                        let primary = provider.model().get();
                        let others = provider
                            .models()
                            .get()
                            .iter()
                            .filter(|m| **m != primary)
                            .count();
                        if others == 0 {
                            primary
                        } else {
                            format!("{primary} · 另 {others} 个模型")
                        }
                    },
                    move || {
                        if provider.is_default().get() {
                            Some(("默认", StatusTone::Success))
                        } else if provider.is_local_keyless().get() {
                            Some(("免密钥", StatusTone::Neutral))
                        } else if !provider.has_credential().get() {
                            Some(("缺少密钥", StatusTone::Warning))
                        } else {
                            None
                        }
                    },
                )
                .bind(move |row| {
                    row.selected = settings.provider_draft_open().get()
                        && settings.editing_provider_id().get() == selected_id;
                })
                .on_cx(move |_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        SettingsMsg::EditProviderProfile(edit_id.clone()),
                    ));
                }),
                target,
            )
        });

    let env_rows = settings
        .detected_env_providers()
        .keyed(|row| row.env_var.clone())
        .each(move |env_row| {
            let import_var = env_row.env_var().get_untracked();
            let target = format!(
                "{}{}",
                target_ids::SETTINGS_PROVIDER_IMPORT_ENV_PREFIX,
                import_var
            );
            widget(surface_item_card(SpacingStep::Xs)).children((
                truncating_text(move || format!("检测到 {}", env_row.env_var().get()))
                    .foreground(Some(SemanticColorRole::Muted)),
                widget(Stack::row(0.0)).children(
                    bind_target_dynamic(subtle_small_button("导入为服务"), target).on_cx(
                        move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::ImportEnvProvider(import_var.clone()),
                            ));
                        },
                    ),
                ),
            ))
        });

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .width(LengthSpec::Px(PROVIDER_LIST_WIDTH))
            .min_width(LengthSpec::Px(PROVIDER_LIST_WIDTH)),
    )
    .children((new_draft_item, saved_items, env_rows))
}

fn address_problem(address: &str) -> Arc<str> {
    Arc::from(match address.trim() {
        "" => "先填写服务地址",
        address if is_http_url(address) => "",
        _ => "地址要以 http:// 或 https:// 开头",
    })
}

const PROVIDER_LIST_WIDTH: f32 = 240.0;
const LIMIT_COLUMN_WIDTH: f32 = 112.0;
const DEFAULT_COLUMN_WIDTH: f32 = 76.0;

fn two_column_row(left: AnyView, right: AnyView) -> impl IntoView {
    let cell = || {
        Stack::column(0.0)
            .width(LengthSpec::Px(0.0))
            .grow(1.0)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0))
    };
    widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Md)
            .align(AlignSpec::Start)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(cell()).children(left),
        widget(cell()).children(right),
    ))
}

fn build_provider_detail(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    when(
        move || settings.provider_draft_open().get(),
        move || {
            widget(surface_item_card(SpacingStep::Lg)).children((
                build_provider_detail_header(store),
                divider(),
                build_provider_connection_section(store),
                build_provider_models_section(store),
                build_provider_advanced_section(store),
                build_provider_test_callout(store),
                divider(),
                build_provider_detail_footer(store),
            ))
        },
    )
}

fn build_provider_detail_header(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let editing_row = move || {
        let editing = settings.editing_provider_id().get();
        settings
            .providers()
            .get()
            .into_iter()
            .find(|row| row.id == editing)
    };
    widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0))
            .wrap(true),
    )
    .children((
        widget(
            Text::new("")
                .role(TypeRole::CardTitle)
                .weight(TextWeight::Semibold)
                .truncating(),
        )
        .bind(move |title| {
            let label = settings.draft_provider_label().get();
            let id = settings.draft_provider_id().get();
            title.value = if !label.trim().is_empty() {
                label
            } else if !id.trim().is_empty() {
                id
            } else {
                String::from("新服务")
            };
        })
        .flex_shrink(1.0)
        .min_width(LengthSpec::Px(0.0)),
        dynamic(
            move || {
                editing_row().map(|row| {
                    if row.has_credential {
                        ("已配置密钥", StatusTone::Success)
                    } else if row.is_local_keyless {
                        ("本地免密钥", StatusTone::Success)
                    } else {
                        ("未配置密钥", StatusTone::Warning)
                    }
                })
            },
            |badge| match badge {
                Some((label, tone)) => status_badge(*label).tone(*tone).compact(true).into_any(),
                None => ().into_any(),
            },
        ),
        when(
            move || editing_row().is_some_and(|row| row.is_default),
            || {
                status_badge("默认服务")
                    .tone(StatusTone::Success)
                    .compact(true)
            },
        ),
        widget(Stack::spacer()),
        bind_target(
            subtle_small_button("测试连接"),
            target_ids::SETTINGS_PROVIDER_TEST,
        )
        .disabled(move || {
            settings.provider_test_state().get().is_testing()
                || !is_http_url(&settings.draft_endpoint().get())
        })
        .disabled_reason(move || address_problem(&settings.draft_endpoint().get()))
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                SettingsMsg::TestProviderConnection(None),
            ));
        }),
        when(
            move || !settings.editing_provider_id().get().trim().is_empty(),
            move || {
                bind_target(
                    ghost_small_button("删除"),
                    target_ids::SETTINGS_PROVIDER_DELETE,
                )
                .on_cx(move |_, _: &Activate, cx| {
                    let id = settings.editing_provider_id().get_untracked();
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        ShellMsg::RequestConfirm(PendingConfirmAction::DeleteProviderProfile(id)),
                    ));
                })
            },
        ),
    ))
}

fn build_provider_connection_section(store: Store<WorkbenchStore>) -> AnyView {
    let settings = store.settings();
    let protocol_select = bind_target(
        select()
            .options(vec![
                SelectOption::new("openai.chat-completions", "OpenAI 对话接口"),
                SelectOption::new("openai.responses", "OpenAI 响应接口"),
                SelectOption::new("anthropic.messages", "Anthropic 消息接口"),
                SelectOption::new("google.generative-language", "Gemini 接口"),
            ])
            .value(move || Some(Arc::from(settings.draft_protocol_family().get())))
            .on_cx(move |_, event: &SelectChanged, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::SetDraftProtocolFamily(event.value.to_string()),
                ));
            }),
        target_ids::SETTINGS_PROVIDER_PROTOCOL,
    );

    let label_row = settings_row("服务名称")
        .stacked(true)
        .control(bind_target(
            text_input()
                .placeholder("如 OpenAI 主力")
                .model(settings.draft_provider_label()),
            target_ids::SETTINGS_PROVIDER_LABEL,
        ))
        .into_any();
    let id_row = settings_row("服务标识")
        .stacked(true)
        .error(move || {
            let raw = settings.draft_provider_id().get();
            let trimmed = raw.trim();
            (!trimmed.is_empty() && trimmed.contains(char::is_whitespace))
                .then(|| Arc::from("服务标识不能包含空白字符"))
        })
        .control(bind_target(
            text_input()
                .placeholder("如 openai-main")
                .model(settings.draft_provider_id())
                .bind(move |inp| {
                    let raw = settings.draft_provider_id().get();
                    let trimmed = raw.trim();
                    inp.invalid = !trimmed.is_empty() && trimmed.contains(char::is_whitespace);
                }),
            target_ids::SETTINGS_PROVIDER_ID,
        ))
        .into_any();
    let protocol_row = settings_row("协议类型")
        .stacked(true)
        .control(protocol_select)
        .into_any();
    let endpoint_row = settings_row("接口地址")
        .stacked(true)
        .error(move || {
            let raw = settings.draft_endpoint().get();
            let trimmed = raw.trim();
            (!trimmed.is_empty() && !is_http_url(trimmed))
                .then(|| Arc::from("接口地址必须以 http:// 或 https:// 开头"))
        })
        .control(bind_target(
            text_input()
                .placeholder("如 https://api.openai.com/v1")
                .model(settings.draft_endpoint())
                .bind(move |inp| {
                    let raw = settings.draft_endpoint().get();
                    let trimmed = raw.trim();
                    inp.invalid = !trimmed.is_empty() && !is_http_url(trimmed);
                }),
            target_ids::SETTINGS_PROVIDER_ENDPOINT,
        ))
        .into_any();
    let key_row = settings_row("访问密钥")
        .stacked(true)
        .control(bind_target(
            widget(TextInput::new("").secure(true))
                .placeholder(move || {
                    if settings.editing_provider_id().get().trim().is_empty() {
                        Arc::from("保存时写入系统钥匙串")
                    } else {
                        Arc::from("已保存在系统钥匙串，留空沿用")
                    }
                })
                .model(settings.draft_api_key()),
            target_ids::SETTINGS_PROVIDER_API_KEY,
        ))
        .into_any();
    let default_row = settings_row("设为默认模型服务")
        .control(bind_target(
            switch("").model(settings.draft_provider_is_default()),
            target_ids::SETTINGS_PROVIDER_IS_DEFAULT,
        ))
        .into_any();

    drawer_form_section(
        Some("连接"),
        vec![
            two_column_row(label_row, id_row).into_any(),
            two_column_row(protocol_row, endpoint_row).into_any(),
            key_row,
            default_row,
        ],
    )
}

fn build_provider_models_section(store: Store<WorkbenchStore>) -> AnyView {
    let settings = store.settings();
    let toolbar = widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0))
            .wrap(true),
    )
    .children((
        section_heading("模型"),
        text(move || {
            let rows = settings.draft_provider_model_rows().get();
            format!(
                "已启用 {} / {}",
                rows.iter().filter(|row| row.enabled).count(),
                rows.len()
            )
        })
        .foreground(Some(SemanticColorRole::Muted)),
        widget(Stack::spacer()),
        widget(
            Stack::row(0.0)
                .width(LengthSpec::Px(180.0))
                .min_width(LengthSpec::Px(0.0)),
        )
        .children(bind_target(
            text_input()
                .placeholder("输入模型 ID")
                .model(settings.draft_provider_model_input()),
            target_ids::SETTINGS_PROVIDER_MODEL_INPUT,
        )),
        bind_target(
            subtle_small_button("添加")
                .disabled(move || {
                    settings
                        .draft_provider_model_input()
                        .get()
                        .trim()
                        .is_empty()
                })
                .on_cx(move |_, _: &Activate, cx| {
                    let model = settings.draft_provider_model_input().get_untracked();
                    if !model.trim().is_empty() {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            SettingsMsg::AddDraftProviderModel(model),
                        ));
                    }
                }),
            target_ids::SETTINGS_PROVIDER_MODEL_ADD,
        ),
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
                        || !is_http_url(&settings.draft_endpoint().get())
                })
                .disabled_reason(move || address_problem(&settings.draft_endpoint().get()))
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        SettingsMsg::FetchProviderModels,
                    ));
                }),
            target_ids::SETTINGS_PROVIDER_FETCH_MODELS,
        ),
    ));

    let rows = settings
        .draft_provider_model_rows()
        .keyed(|row| row.id.clone())
        .each(move |row| {
            let model_id = row.id().get_untracked();
            let toggle_id = model_id.clone();
            let default_id = model_id.clone();
            let badge_id = model_id.clone();
            let toggle_target = format!(
                "{}{}",
                target_ids::SETTINGS_PROVIDER_MODEL_TOGGLE_PREFIX,
                model_id
            );
            let context_target = format!(
                "{}{}",
                target_ids::SETTINGS_PROVIDER_MODEL_CONTEXT_PREFIX,
                model_id
            );
            let output_target = format!(
                "{}{}",
                target_ids::SETTINGS_PROVIDER_MODEL_OUTPUT_PREFIX,
                model_id
            );
            let default_target = format!(
                "{}{}",
                target_ids::SETTINGS_PROVIDER_MODEL_DEFAULT_PREFIX,
                model_id
            );
            let default_limits =
                lilia_harness::resolve_model_limits(Some(&model_id), None, None, None);
            let context_placeholder = if default_limits.context_source
                == lilia_harness::ModelLimitSource::BuiltinSpec
            {
                format!(
                    "内置 {}",
                    crate::panels::status_bar::format_compact_tokens(default_limits.context_window)
                )
            } else {
                String::from("默认 128k")
            };
            let output_placeholder = format!(
                "默认 {}",
                crate::panels::status_bar::format_compact_tokens(default_limits.max_output_tokens)
            );
            let context_input = dynamic(
                move || row.enabled().get(),
                move |enabled| {
                    if *enabled {
                        bind_target_dynamic(
                            text_input()
                                .placeholder(context_placeholder.clone())
                                .model(row.context_window())
                                .bind(move |inp| {
                                    inp.invalid =
                                        parse_token_limit(&row.context_window().get()).is_err();
                                }),
                            context_target.clone(),
                        )
                        .into_any()
                    } else {
                        disabled_limit_cell()
                    }
                },
            );
            let output_input = dynamic(
                move || row.enabled().get(),
                move |enabled| {
                    if *enabled {
                        bind_target_dynamic(
                            text_input()
                                .placeholder(output_placeholder.clone())
                                .model(row.max_output())
                                .bind(move |inp| {
                                    inp.invalid =
                                        parse_token_limit(&row.max_output().get()).is_err();
                                }),
                            output_target.clone(),
                        )
                        .into_any()
                    } else {
                        disabled_limit_cell()
                    }
                },
            );
            let default_cell = dynamic(
                move || {
                    let is_primary = settings
                        .draft_provider_model_rows()
                        .get()
                        .iter()
                        .find(|candidate| candidate.enabled)
                        .is_some_and(|candidate| candidate.id == badge_id);
                    (is_primary, row.enabled().get())
                },
                move |(primary, enabled)| {
                    if *primary {
                        status_badge("默认")
                            .tone(StatusTone::Success)
                            .compact(true)
                            .into_any()
                    } else if *enabled {
                        let default_id = default_id.clone();
                        bind_target_dynamic(ghost_small_button("设为默认"), default_target.clone())
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::SetDraftDefaultModel(default_id.clone()),
                                ));
                            })
                            .into_any()
                    } else {
                        ().into_any()
                    }
                },
            );
            widget(model_table_row()).children((
                widget(model_name_cell()).children(bind_target_dynamic(
                    widget(Checkbox::new(model_id, false))
                        .checked(move || row.enabled().get())
                        .on_cx(move |_, _: &ToggleChanged, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::ToggleDraftProviderModel(toggle_id.clone()),
                            ));
                        }),
                    toggle_target,
                )),
                widget(model_fixed_cell(LIMIT_COLUMN_WIDTH)).children(context_input),
                widget(model_fixed_cell(LIMIT_COLUMN_WIDTH)).children(output_input),
                widget(model_fixed_cell(DEFAULT_COLUMN_WIDTH)).children(default_cell),
            ))
        });

    let table = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || !settings.draft_provider_model_rows().get().is_empty(),
            model_table_header_row,
        ),
        widget(
            ScrollView::new(ScrollAxes::Vertical)
                .label("模型列表")
                .with_layout(|layout| {
                    layout.width = Some(LengthSpec::Fill);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.max_height = Some(LengthSpec::Px(320.0));
                }),
        )
        .children(
            widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Xs)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(rows),
        ),
    ));

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Sm)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        toolbar,
        table,
        text("留空的数值使用内置模型表；未启用的模型不会出现在模型选择器中。")
            .foreground(Some(SemanticColorRole::Muted)),
        when(
            move || !settings.provider_models_error().get().trim().is_empty(),
            move || {
                callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, move || {
                    settings.provider_models_error().get()
                })
                .quiet()
            },
        ),
    ))
    .into_any()
}

fn model_table_header_row() -> impl IntoView {
    widget(model_table_row()).children((
        widget(model_name_cell()).children(model_table_header("模型")),
        widget(model_fixed_cell(LIMIT_COLUMN_WIDTH)).children(model_table_header("上下文窗口")),
        widget(model_fixed_cell(LIMIT_COLUMN_WIDTH)).children(model_table_header("最大输出")),
        widget(model_fixed_cell(DEFAULT_COLUMN_WIDTH)).children(model_table_header("默认")),
    ))
}

fn model_table_row() -> Stack {
    Stack::bar(0.0)
        .gap_step(SpacingStep::Sm)
        .align(AlignSpec::Center)
        .min_width(LengthSpec::Px(0.0))
}

fn model_name_cell() -> Stack {
    Stack::row(0.0)
        .width(LengthSpec::Px(0.0))
        .grow(1.0)
        .shrink(1.0)
        .min_width(LengthSpec::Px(0.0))
        .align(AlignSpec::Center)
}

fn model_fixed_cell(width: f32) -> Stack {
    Stack::row(0.0)
        .width(LengthSpec::Px(width))
        .min_width(LengthSpec::Px(width))
        .align(AlignSpec::Center)
}

fn model_table_header(label: &'static str) -> impl IntoView {
    widget(
        Text::new(label)
            .role(TypeRole::Meta)
            .color(SemanticColorRole::Muted)
            .truncating(),
    )
}

fn disabled_limit_cell() -> AnyView {
    text("—")
        .foreground(Some(SemanticColorRole::Muted))
        .into_any()
}

fn build_provider_advanced_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let toggle = widget(Stack::row(0.0)).children(bind_target(
        widget(
            Button::new("高级选项 · 备用服务、代理地址、自定义请求头")
                .kind(ButtonKind::Ghost)
                .size(ControlSize::Small)
                .icon(tabler::CHEVRON_RIGHT),
        )
        .bind(move |button| {
            button.icon = Some(if settings.provider_advanced_open().get() {
                tabler::CHEVRON_DOWN
            } else {
                tabler::CHEVRON_RIGHT
            });
        })
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                SettingsMsg::ToggleProviderAdvanced,
            ));
        }),
        target_ids::SETTINGS_PROVIDER_ADVANCED_TOGGLE,
    ));
    let fields = when(
        move || settings.provider_advanced_open().get(),
        move || {
            let fallback_select = dynamic(
                move || {
                    (
                        settings.providers().get(),
                        settings.editing_provider_id().get(),
                    )
                },
                move |(providers, editing)| {
                    let mut options = vec![SelectOption::new("", "不使用")];
                    options.extend(
                        providers
                            .iter()
                            .filter(|row| row.id != *editing)
                            .map(|row| SelectOption::new(row.id.clone(), row.label.clone())),
                    );
                    bind_target(
                        select()
                            .label("备用服务")
                            .options(options)
                            .value(move || {
                                Some(Arc::from(settings.draft_provider_fallback_id().get()))
                            })
                            .on_cx(move |_, ev: &SelectChanged, _| {
                                settings
                                    .draft_provider_fallback_id()
                                    .set(ev.value.to_string());
                            }),
                        target_ids::SETTINGS_PROVIDER_FALLBACK,
                    )
                },
            );
            drawer_form_section(
                None,
                vec![
                    settings_row("备用服务")
                        .hint("此服务不可用时，自动改用所选服务继续")
                        .stacked(true)
                        .control(fallback_select)
                        .into_any(),
                    settings_row("代理地址")
                        .stacked(true)
                        .control(bind_target(
                            text_input()
                                .placeholder("如 http://127.0.0.1:7890 或 socks5://...")
                                .model(settings.draft_provider_proxy_url()),
                            target_ids::SETTINGS_PROVIDER_PROXY,
                        ))
                        .into_any(),
                    settings_row("自定义请求头（每行 Key: Value）")
                        .stacked(true)
                        .control(bind_target(
                            widget(TextArea::new("").auto_grow(2, 5))
                                .placeholder(
                                    "例如：HTTP-Referer: https://example.com\nX-Title: LiliaCode",
                                )
                                .model(settings.draft_provider_custom_headers()),
                            target_ids::SETTINGS_PROVIDER_CUSTOM_HEADERS,
                        ))
                        .into_any(),
                ],
            )
        },
    );
    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Sm)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((toggle, fields))
}

fn build_provider_test_callout(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    dynamic(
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
    )
}

fn build_provider_detail_footer(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let dirty = move || provider_draft_snapshot(store) != settings.draft_provider_baseline().get();
    let invalid = move || {
        let id = settings.draft_provider_id().get();
        let rows = settings.draft_provider_model_rows().get();
        id.trim().is_empty()
            || id.trim().contains(char::is_whitespace)
            || !is_http_url(&settings.draft_endpoint().get())
            || !rows.iter().any(|row| row.enabled)
            || !rows.iter().all(|row| row.limits_valid())
    };
    widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(dirty, || {
            text("有未保存的更改").foreground(Some(SemanticColorRole::Warning))
        }),
        widget(Stack::spacer()),
        bind_target(
            ghost_small_button("放弃"),
            target_ids::SETTINGS_PROVIDER_CANCEL_EDIT,
        )
        .disabled(move || !dirty())
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                SettingsMsg::ResetProviderForm,
            ));
        }),
        bind_target(
            primary_small_button("保存"),
            target_ids::SETTINGS_PROVIDER_SAVE,
        )
        .disabled(move || !dirty() || invalid())
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                SettingsMsg::SaveProviderProfile,
            ));
        }),
    ))
}

fn endpoint_host(endpoint: &str) -> &str {
    let without_scheme = endpoint
        .strip_prefix("https://")
        .or_else(|| endpoint.strip_prefix("http://"))
        .unwrap_or(endpoint);
    without_scheme.split('/').next().unwrap_or(without_scheme)
}

const CATALOG_COLUMNS: usize = 3;

fn build_provider_catalog_page(store: Store<WorkbenchStore>) -> AnyView {
    let settings = store.settings();
    let header = widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || !settings.providers().get().is_empty() || settings.provider_draft_open().get(),
            || {
                bind_target(
                    widget(
                        Button::new("模型服务")
                            .kind(ButtonKind::Ghost)
                            .size(ControlSize::Small)
                            .icon(tabler::ARROW_LEFT),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            SettingsMsg::OpenProviderCatalog(false),
                        ));
                    }),
                    target_ids::SETTINGS_PROVIDER_CATALOG_BACK,
                )
            },
        ),
        truncating_text("选择服务商后填写密钥并勾选模型")
            .foreground(Some(SemanticColorRole::Muted)),
    ));

    let mut cards: Vec<AnyView> = lilia_harness::builtin_provider_presets()
        .into_iter()
        .map(|preset| build_provider_catalog_card(store, preset))
        .collect();
    cards.push(build_custom_provider_card());

    let grid = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Md)
            .min_width(LengthSpec::Px(0.0)),
    )
    .with(move |column| {
        let mut cards = cards.into_iter().peekable();
        while cards.peek().is_some() {
            let row_cards: Vec<AnyView> = cards.by_ref().take(CATALOG_COLUMNS).collect();
            let filler = CATALOG_COLUMNS - row_cards.len();
            column.add(
                widget(
                    Stack::bar(0.0)
                        .gap_step(SpacingStep::Md)
                        .align(AlignSpec::Stretch)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .with(move |row| {
                    for card in row_cards {
                        row.add(widget(catalog_cell()).children(card));
                    }
                    for _ in 0..filler {
                        row.add(widget(catalog_cell()));
                    }
                }),
            );
        }
    });

    widget(settings_section_column())
        .children((
            header,
            bind_target(grid, target_ids::SETTINGS_PROVIDER_PRESETS),
        ))
        .into_any()
}

fn catalog_cell() -> Stack {
    Stack::column(0.0)
        .width(LengthSpec::Px(0.0))
        .grow(1.0)
        .shrink(1.0)
        .min_width(LengthSpec::Px(0.0))
}

fn catalog_card_body(
    title: String,
    badge: AnyView,
    summary: String,
    models: String,
    action: AnyView,
) -> AnyView {
    widget(surface_item_card(SpacingStep::Xs))
        .children((
            widget(settings_item_header()).children((
                truncating_text(title).foreground(Some(SemanticColorRole::Text)),
                widget(Stack::spacer()),
                badge,
            )),
            truncating_text(summary).foreground(Some(SemanticColorRole::Muted)),
            truncating_text(models).foreground(Some(SemanticColorRole::Muted)),
            widget(Stack::row(0.0)).children(action),
        ))
        .into_any()
}

fn build_provider_catalog_card(
    store: Store<WorkbenchStore>,
    preset: lilia_harness::LiliaProviderPreset,
) -> AnyView {
    let settings = store.settings();
    let added_endpoint = preset.endpoint.trim_end_matches('/').to_owned();
    let is_added = move || {
        settings
            .providers()
            .get()
            .iter()
            .any(|row| row.endpoint.trim_end_matches('/') == added_endpoint)
    };
    let env_var = preset.env_var.clone();
    let env_detected = move || {
        env_var.as_ref().is_some_and(|var| {
            settings
                .detected_env_providers()
                .get()
                .iter()
                .any(|row| &row.env_var == var)
        })
    };
    let badge_added = is_added.clone();
    let badge = dynamic(
        move || (badge_added(), env_detected()),
        |(added, env)| {
            if *added {
                status_badge("已添加")
                    .tone(StatusTone::Neutral)
                    .compact(true)
                    .into_any()
            } else if *env {
                status_badge("检测到环境变量")
                    .tone(StatusTone::Info)
                    .compact(true)
                    .into_any()
            } else {
                ().into_any()
            }
        },
    )
    .into_any();
    let summary = format!(
        "{} · {} 个模型",
        endpoint_host(&preset.endpoint),
        preset.models.len()
    );
    let mut model_names: Vec<&str> = preset.models.iter().map(String::as_str).take(3).collect();
    if preset.models.len() > 3 {
        model_names.push("…");
    }
    let models = model_names.join("、");
    let preset_id = preset.id.clone();
    let target = format!(
        "{}{}",
        target_ids::SETTINGS_PROVIDER_PRESET_PREFIX,
        preset.id
    );
    let action = dynamic(is_added, move |added| {
        let preset_id = preset_id.clone();
        let button = if *added {
            subtle_small_button("再添加一个")
        } else {
            primary_small_button("添加")
        };
        bind_target_dynamic(button, target.clone())
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::ApplyProviderPreset(preset_id.clone()),
                ));
            })
            .into_any()
    })
    .into_any();
    catalog_card_body(preset.label, badge, summary, models, action)
}

fn build_custom_provider_card() -> AnyView {
    let target = format!("{}custom", target_ids::SETTINGS_PROVIDER_PRESET_PREFIX);
    let action = bind_target_dynamic(subtle_small_button("从空白开始"), target)
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                SettingsMsg::ApplyProviderPreset(String::from("custom")),
            ));
        })
        .into_any();
    catalog_card_body(
        String::from("自定义服务"),
        ().into_any(),
        String::from("任意 OpenAI 或 Anthropic 兼容接口"),
        String::from("手动填写接口地址与模型"),
        action,
    )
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
                            .align(AlignSpec::Center),
                    )
                    .children((
                        status_badge(move || {
                            let has_key = settings.web_search_has_key().get();
                            if has_key == Some(true) {
                                Arc::from("已配置密钥")
                            } else if matches!(
                                settings.web_search_provider().get().as_str(),
                                "auto" | "duckduckgo" | "wikipedia"
                            ) {
                                Arc::from("免密钥可用")
                            } else if has_key.is_none() {
                                Arc::from("正在检查…")
                            } else {
                                Arc::from("未配置密钥")
                            }
                        })
                        .tone(move || {
                            if settings.web_search_has_key().get() == Some(true)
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
                            move || settings.web_search_has_key().get() == Some(true),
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
                            .model(settings.web_search_endpoint())
                            .bind(move |inp| {
                                let raw = settings.web_search_endpoint().get();
                                let trimmed = raw.trim();
                                inp.invalid = !trimmed.is_empty() && !is_http_url(trimmed);
                            }),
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
                                .unit("条")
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
                        .align(AlignSpec::Center),
                )
                .children((
                    reactive_tag(move || {
                        format!(
                            "{}模式",
                            mode_label_zh(&conv.composer().active_mode().get())
                        )
                    }),
                    when(
                        move || !conv.composer().active_profile_name().get().is_empty(),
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
                                        agent_label(
                                            store,
                                            &conv.composer().active_profile_name().get()
                                        )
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
        section_header_with_add(
            "已保存的自定义配置",
            "新增自定义配置",
            target_ids::SETTINGS_PROFILE_NEW,
            SettingsEditor::Profile,
        ),
        settings_empty_action_card(
            move || conv.composer().custom_profiles().is_empty(),
            "暂无自定义配置",
            "可创建带专属模型与系统指令的工作模式配置。",
            "新增自定义配置",
            SettingsEditor::Profile,
        ),
        conv.composer()
            .custom_profiles()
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

                widget(surface_item_card(SpacingStep::Xs)).children((
                    widget(settings_item_header()).children((
                        truncating_text(row.label()).foreground(Some(SemanticColorRole::Text)),
                        when(
                            move || !row.label().get().contains(&row.name().get()),
                            move || {
                                truncating_text(row.name())
                                    .foreground(Some(SemanticColorRole::Muted))
                            },
                        ),
                        widget(Stack::spacer()),
                        reactive_tag(move || mode_label_zh(&row.base_mode().get()).to_owned()),
                        when(
                            move || {
                                settings.custom_profile_extras().with(|m| {
                                    m.get(&extra_name_perm).is_some_and(|e| {
                                        !e.default_permission_mode_label.is_empty()
                                    })
                                })
                            },
                            move || {
                                let lookup = name_val.clone();
                                reactive_tag(move || {
                                    settings.custom_profile_extras().with(|m| {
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
                                    settings.custom_profile_extras().with(|m| {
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
                                        .map(|e| {
                                            format!("工具白名单：{}", e.tool_allowlist_summary)
                                        })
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

    widget(settings_section_column()).children((active_card, list_section))
}

const KNOWN_CONTEXT_PROVIDERS: &[(&str, &str)] = &[
    ("lilia.context.workspace", "工作区规则"),
    ("lilia.context.workspace_tree", "工作区目录"),
    ("lilia.context.skills", "技能目录"),
    ("lilia.context.skills_active", "激活技能"),
    ("lilia.context.memory", "长期记忆"),
    ("lilia.context.coding", "代码与诊断"),
    ("lilia.context.browser", "浏览器"),
    ("lilia.context.plugins", "扩展插件"),
];

/// Tracked.
fn is_display_name_too_long(store: Store<WorkbenchStore>) -> bool {
    let typed = store.settings().draft_profile_display_name().get();
    visible_line(&typed).chars().count() > MAX_DISPLAY_NAME_LEN
}

pub(super) fn build_profile_editor_body(store: Store<WorkbenchStore>) -> AnyView {
    let settings = store.settings();
    let is_too_long = move || is_display_name_too_long(store);
    let base_mode_pills = bind_target(
        single_line_segmented("基础模式").children((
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
            .options(
                std::iter::once(SelectOption::new("", "跟随基础模式默认"))
                    .chain(
                        ["ask", "auto_edit", "bypass", "read_only"]
                            .map(|key| SelectOption::new(key, permission_mode_label_zh(key))),
                    )
                    .collect::<Vec<_>>(),
            )
            .value(move || {
                Some(Arc::from(
                    settings.draft_profile_default_permission_mode().get(),
                ))
            })
            .on_cx(|_, ev: &SelectChanged, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::SetDraftProfileDefaultPermissionMode(ev.value.to_string()),
                ));
            }),
        target_ids::SETTINGS_PROFILE_DEFAULT_PERMISSION,
    );
    let context_provider_chips = widget(super::horizontal_scroll_strip("上下文来源选择")).children(
        widget(Stack::row(0.0).gap_step(SpacingStep::Xs)).with(move |row_container| {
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
                                SettingsMsg::ToggleDraftProfileContextProvider(toggle_id.clone()),
                            ));
                        }),
                );
            }
        }),
    );

    drawer_form_section(
        None,
        vec![
            settings_row("配置名称")
                .stacked(true)
                .error(move || {
                    let raw = settings.draft_profile_name().get();
                    let trimmed = raw.trim();
                    (!trimmed.is_empty() && (trimmed.contains('/') || trimmed.contains('\\')))
                        .then(|| Arc::from("配置名称不能包含路径分隔符"))
                })
                .control(bind_target(
                    text_input()
                        .placeholder("配置名称（如 rust-architect）")
                        .model(settings.draft_profile_name())
                        .bind(move |inp| {
                            let raw = settings.draft_profile_name().get();
                            let trimmed = raw.trim();
                            inp.invalid = !trimmed.is_empty()
                                && (trimmed.contains('/') || trimmed.contains('\\'));
                        }),
                    target_ids::SETTINGS_PROFILE_NAME,
                ))
                .into_any(),
            settings_row("显示名称（可选）")
                .stacked(true)
                .error(move || is_too_long().then(|| Arc::from("显示名称最多 40 个字")))
                .control(bind_target(
                    text_input()
                        .placeholder("如 代码审查（留空显示配置名称）")
                        .model(settings.draft_profile_display_name())
                        .bind(move |input| input.invalid = is_too_long()),
                    target_ids::SETTINGS_PROFILE_DISPLAY_NAME,
                ))
                .into_any(),
            settings_row("基础模式").control(base_mode_pills).into_any(),
            settings_row("默认权限模式")
                .hint("激活此配置时应用的默认工具审批策略")
                .control(default_permission_select)
                .into_any(),
            settings_row("覆盖模型（可选）")
                .stacked(true)
                .control(bind_target(
                    text_input()
                        .placeholder("留空沿用基础模式默认模型")
                        .model(settings.draft_profile_model_id()),
                    target_ids::SETTINGS_PROFILE_MODEL,
                ))
                .into_any(),
            settings_row("最大步数限制（可选）")
                .hint("单轮代理循环最大步数，留空沿用基础模式默认值")
                .stacked(true)
                .error(move || {
                    let raw = settings.draft_profile_max_steps().get();
                    let trimmed = raw.trim();
                    (!trimmed.is_empty() && !trimmed.parse::<u32>().is_ok_and(|v| v > 0))
                        .then(|| Arc::from("请输入大于 0 的整数步数"))
                })
                .control(bind_target(
                    text_input()
                        .placeholder("如 24（留空使用默认值）")
                        .model(settings.draft_profile_max_steps())
                        .bind(move |inp| {
                            let raw = settings.draft_profile_max_steps().get();
                            let trimmed = raw.trim();
                            inp.invalid =
                                !trimmed.is_empty() && !trimmed.parse::<u32>().is_ok_and(|v| v > 0);
                        }),
                    target_ids::SETTINGS_PROFILE_MAX_STEPS,
                ))
                .into_any(),
            settings_row("工具白名单（可选）")
                .hint("逗号或换行分隔允许的工具名或通配模式；留空表示沿用基础模式全部工具")
                .stacked(true)
                .control(bind_target(
                    text_input()
                        .placeholder("如 workspace.*, terminal.exec, git.*")
                        .model(settings.draft_profile_tool_allowlist()),
                    target_ids::SETTINGS_PROFILE_TOOL_ALLOWLIST,
                ))
                .into_any(),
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
                )
                .into_any(),
            settings_row("系统指令（每行一条）")
                .stacked(true)
                .control(bind_target(
                    widget(nana_ui::runtime::TextArea::new("").auto_grow(3, 6))
                        .placeholder("例如：请始终使用中文总结变更并附上验证命令")
                        .model(settings.draft_profile_instructions()),
                    target_ids::SETTINGS_PROFILE_INSTRUCTIONS,
                ))
                .into_any(),
        ],
    )
    .into_any()
}

pub(super) fn build_profile_editor_footer(store: Store<WorkbenchStore>) -> AnyView {
    let settings = store.settings();
    widget(settings_footer_bar())
        .children((
            bind_target(
                ghost_small_button("取消"),
                target_ids::SETTINGS_PROFILE_CANCEL_EDIT,
            )
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::CancelEditCustomProfile,
                ));
            }),
            bind_target(
                primary_small_button("保存自定义配置"),
                target_ids::SETTINGS_PROFILE_SAVE,
            )
            .disabled(move || {
                let raw = settings.draft_profile_name().get();
                let trimmed = raw.trim();
                let steps_raw = settings.draft_profile_max_steps().get();
                let steps_trimmed = steps_raw.trim();
                let steps_invalid =
                    !steps_trimmed.is_empty() && !steps_trimmed.parse::<u32>().is_ok_and(|v| v > 0);
                trimmed.is_empty()
                    || trimmed.contains('/')
                    || trimmed.contains('\\')
                    || steps_invalid
                    || is_display_name_too_long(store)
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::SaveCustomProfile,
                ));
            }),
        ))
        .into_any()
}

pub(super) fn build_permission_rule_editor_body(store: Store<WorkbenchStore>) -> AnyView {
    let settings = store.settings();
    let action_select = bind_target(
        select()
            .label("权限策略")
            .options(vec![
                SelectOption::new("allow", "允许"),
                SelectOption::new("ask", "询问"),
                SelectOption::new("deny", "拒绝"),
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
                        settings.draft_permission_tool().set(ev.value.to_string());
                    }),
                target_ids::SETTINGS_PERMISSION_RULE_TOOL_PICKER,
            )
        },
    );

    drawer_form_section(
        None,
        vec![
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
                )
                .into_any(),
            settings_row("命令前缀（可选）")
                .hint("仅匹配命令类调用（如 git status 或 cargo test）")
                .stacked(true)
                .control(bind_target(
                    text_input()
                        .placeholder("如 git status（留空不限制命令前缀）")
                        .model(settings.draft_permission_command_prefix()),
                    target_ids::SETTINGS_PERMISSION_RULE_COMMAND_PREFIX,
                ))
                .into_any(),
            settings_row("路径通配（可选）")
                .hint("仅匹配文件路径通配符（如 src/** 或 *.md）")
                .stacked(true)
                .control(bind_target(
                    text_input()
                        .placeholder("如 src/**（留空不限制路径）")
                        .model(settings.draft_permission_path_glob()),
                    target_ids::SETTINGS_PERMISSION_RULE_PATH_GLOB,
                ))
                .into_any(),
            settings_row("执行动作").control(action_select).into_any(),
        ],
    )
}

pub(super) fn build_permission_rule_editor_footer(store: Store<WorkbenchStore>) -> AnyView {
    let settings = store.settings();
    widget(settings_footer_bar())
        .children((
            bind_target(
                ghost_small_button("取消"),
                target_ids::SETTINGS_PERMISSION_RULE_CANCEL_EDIT,
            )
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::CancelEditPermissionRule,
                ));
            }),
            bind_target(
                primary_small_button("保存规则"),
                target_ids::SETTINGS_PERMISSION_RULE_ADD,
            )
            .disabled(move || settings.draft_permission_tool().get().trim().is_empty())
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::AddPermissionRule,
                ));
            }),
        ))
        .into_any()
}

pub(super) fn build_permission_rules_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let list = widget(list_section_column()).children((
        section_header_with_add(
            "已保存权限规则",
            "新增权限规则",
            target_ids::SETTINGS_PERMISSION_RULE_NEW,
            SettingsEditor::PermissionRule,
        ),
        settings_empty_action_card(
            move || settings.permission_rules().is_empty(),
            "暂无持久化权限规则",
            "添加规则后，工具调用将优先按规则自动放行或拦截。",
            "新增权限规则",
            SettingsEditor::PermissionRule,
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
                widget(surface_item_card(SpacingStep::Xs)).children((
                    widget(settings_item_header()).children((
                        truncating_text(rule.tool_pattern())
                            .foreground(Some(SemanticColorRole::Text)),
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

    widget(settings_section_column()).children(list)
}

fn save_flow_cost_limit<V: nana_ui::runtime::View>(cx: &mut ViewContext<'_, V>) {
    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
        SettingsMsg::SaveFlowCostLimit,
    ));
}

/// What each run of the built-in workflow may cost.
pub(super) fn build_flow_cost_limit_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let limit = store.settings().draft_flow_cost_limit();
    let is_wrong = move || parse_cost_limit_cents(&limit.get()).is_err();
    widget(list_section_column()).children((
        section_heading("费用上限"),
        settings_row("“实现、审查、测试”单次运行（美元）")
            .hint("达到后暂停，由你决定继续或终止。只影响之后开始的运行")
            .stacked(true)
            .error(move || is_wrong().then(|| Arc::from("请输入金额，例如 5 或 0.50")))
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
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children(bind_target(
                        text_input()
                            .label("“实现、审查、测试”单次运行费用上限（美元）")
                            .placeholder("不限制")
                            .model(limit)
                            .bind(move |input| input.invalid = is_wrong())
                            .on_cx(move |_, _: &TextSubmitted, cx| save_flow_cost_limit(cx)),
                        target_ids::SETTINGS_FLOW_COST_LIMIT,
                    )),
                    bind_target(
                        subtle_small_button("保存上限"),
                        target_ids::SETTINGS_FLOW_COST_LIMIT_SAVE,
                    )
                    .disabled(is_wrong)
                    .on_cx(move |_, _: &Activate, cx| save_flow_cost_limit(cx)),
                )),
            ),
    ))
}

pub(super) fn build_command_isolation_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let available = move || {
        settings
            .isolation_support()
            .get()
            .is_some_and(IsolationSupport::is_available)
    };
    let unavailable = move || match settings.isolation_support().get()? {
        support if support.is_available() => None,
        IsolationSupport::Unavailable(IsolationUnavailableReason::NotInstalled) => {
            Some("未安装 bubblewrap，安装并重启应用后即可开启")
        }
        IsolationSupport::Unavailable(IsolationUnavailableReason::NotPermitted) => {
            Some("系统设置不允许限制命令，暂时无法开启")
        }
        _ => Some("当前系统暂不支持限制命令"),
    };
    let unavailable_notice = when(
        move || unavailable().is_some(),
        move || {
            callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, move || {
                String::from(unavailable().unwrap_or_default())
            })
            .quiet()
        },
    );
    let details = when(
        move || settings.isolation_enabled().get(),
        move || {
            widget(settings_section_column()).children((
                settings_row("允许访问网络").control(bind_target(
                    switch("")
                        .checked(move || settings.isolation_network_allowed().get())
                        .on_cx(|_, ev: &ToggleChanged, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::ToggleCommandIsolationNetwork(ev.checked),
                            ));
                        }),
                    target_ids::SETTINGS_ISOLATION_NETWORK,
                )),
                settings_row("额外可写目录（每行一个）")
                    .stacked(true)
                    .control(bind_target(
                        widget(TextArea::new("").auto_grow(2, 5))
                            .placeholder("如 /home/me/.cargo")
                            .model(settings.draft_isolation_writable_paths()),
                        target_ids::SETTINGS_ISOLATION_PATHS,
                    )),
                widget(settings_row_actions_bar()).children(
                    bind_target(
                        subtle_small_button("保存目录"),
                        target_ids::SETTINGS_ISOLATION_PATHS_SAVE,
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            SettingsMsg::SaveCommandIsolationPaths,
                        ));
                    }),
                ),
            ))
        },
    );
    widget(list_section_column()).children((
        section_heading("命令限制"),
        settings_row("限制代理命令")
            .hint("命令只能修改当前工作区，默认不能访问网络")
            .control(
                bind_target(
                    switch("")
                        .checked(move || settings.isolation_enabled().get())
                        .on_cx(|_, ev: &ToggleChanged, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::ToggleCommandIsolation(ev.checked),
                            ));
                        }),
                    target_ids::SETTINGS_ISOLATION_ENABLED,
                )
                .disabled(move || !available() && !settings.isolation_enabled().get())
                .disabled_reason(move || Arc::from(unavailable().unwrap_or_default())),
            ),
        unavailable_notice,
        details,
    ))
}
