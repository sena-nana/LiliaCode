use std::sync::Arc;

use lilia_harness::LiliaMode;
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, callout, dynamic, signal, when, widget,
};
use nana_ui::runtime::{
    ActionId, ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, ContentFit, ControlSize,
    FocusWithinChanged, Icon, IconButton, IconGlyph, JustifySpec, LengthSpec, MenuItemMark,
    NodeStyle, PopoverPlacement, SemanticColorRole, Stack, StatusTone, Text, TextArea, TextChanged,
    TextCompletionAccepted, TextSelection, TextSubmitted, Thumbnail, ThumbnailPick, Toolbar,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, SpacingStep, TypeRole, space};

use crate::actions::action_id_for_mode;
use crate::composer::{build_composer_completions, format_attachment_size};
use crate::messages::{ConversationMsg, DesktopMessage, SettingsMsg, ShellMsg};
use crate::panels::{build_composer_status_bar, composer_card_with_focus};
use crate::store::{
    ComposerAttachmentRowStoreFields, ConversationStoreStoreFields, QueuedPromptItemStoreFields,
    SettingsSection, SettingsStoreStoreFields, ShellStoreStoreFields, ToolsStoreStoreFields,
    WorkbenchStore, WorkbenchStoreStoreFields, has_blocking_interaction, mode_label_zh,
    permission_mode_label_zh,
};
use crate::target_ids::{self, bind_target};

use super::{is_active_stream_visible, is_active_task_generating};

pub(super) fn build_composer_block(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let conv = store.conversation();
    let tools = store.tools();
    let composer_focused = signal(false);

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
                    cx.dispatch_program_all(DesktopMessage::from(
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
                        cx.dispatch_program_all(DesktopMessage::from(ShellMsg::SelectTask(
                            target_task,
                        )));
                    }
                }),
                target_ids::COMPOSER_JUMP_RUNNING_TASK,
            ))
        },
    );

    let attachments_row = build_composer_attachments_row(store);

    let initial_prompt = conv.draft_prompt().get_untracked();
    let prompt_area = bind_target(
        widget(
            TextArea::new(initial_prompt)
                .bare(true)
                .accessible_name("任务描述输入框")
                .auto_grow(2, 6)
                .submit_on_enter(true),
        ),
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
        ta.completions =
            build_composer_completions(&source, selection, &skills, &files, &mcp_extras);
    })
    .model(conv.draft_prompt())
    .on_cx(move |_, _: &TextChanged, cx| {
        cx.dispatch_program_all(DesktopMessage::from(
            ConversationMsg::ResetPromptHistoryCursor,
        ));
    })
    .on_cx(move |_, ev: &TextCompletionAccepted, cx| {
        if crate::store::has_blocking_interaction_untracked(store) {
            return;
        }
        if ev.item.label.starts_with('/') && !matches!(ev.item.kind_label.as_str(), "技能" | "MCP")
        {
            cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::ExecuteSlashCommand(
                ev.item.label.clone(),
            )));
        }
    })
    .on_cx(move |_, _: &TextSubmitted, cx| {
        if !crate::store::has_blocking_interaction_untracked(store) {
            cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::SubmitPrompt));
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
            let make_send_btn = move |tooltip_ready: &'static str| {
                bind_target(
                    widget(
                        IconButton::new(tabler::ARROW_UP, "发送")
                            .round(true)
                            .kind(ButtonKind::Primary)
                            .size(ControlSize::Medium),
                    )
                    .flex_shrink(0.0),
                    target_ids::COMPOSER_SEND,
                )
                .tooltip(move || {
                    Some(Arc::<str>::from(if has_blocking_interaction(store) {
                        "请先处理上方待确认项"
                    } else {
                        tooltip_ready
                    }))
                })
                .disabled(move || {
                    has_blocking_interaction(store)
                        || (conv.draft_prompt().get().trim().is_empty()
                            && conv.composer_attachments().is_empty())
                })
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::SubmitPrompt));
                })
            };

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
                    cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::StopGeneration));
                });

                widget(
                    Stack::row(0.0)
                        .gap_step(SpacingStep::Xs)
                        .align(AlignSpec::Center)
                        .shrink(0.0),
                )
                .children((
                    stop_btn,
                    make_send_btn("加入待发送队列（当前回复完成后自动发送）"),
                ))
                .into_any()
            } else {
                make_send_btn("发送").into_any()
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

    let toolbar = widget(Toolbar::new().chrome(false).label("输入工具栏").style({
        let mut bar = Toolbar::new().chrome(false).style;
        let l = bar.layout_mut();
        l.padding_left = Some(LengthSpec::Px(0.0));
        l.padding_right = Some(LengthSpec::Px(0.0));
        l.padding_top = Some(LengthSpec::Px(0.0));
        l.padding_bottom = Some(LengthSpec::Px(0.0));
        l.justify_content = JustifySpec::SpaceBetween;
        l.min_width = Some(LengthSpec::Px(0.0));
        bar
    }))
    .children((left_controls, widget(Stack::spacer()), right_controls));

    let card = widget(composer_card_with_focus(false))
        .on(move |ev: &FocusWithinChanged| {
            composer_focused.set_if_changed(ev.focused);
        })
        .bind(move |card| {
            let active = composer_focused.get() || conv.file_drag_hovering().get();
            card.style.border = Some(if active {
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

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .width(LengthSpec::Percent(100.0))
            .min_width(LengthSpec::Px(0.0))
            .shrink(0.0),
    )
    .children((
        build_queued_prompts_strip(store),
        card,
        build_composer_status_bar(store),
    ))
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
                        cx.dispatch_program_all(DesktopMessage::from(
                            ConversationMsg::PickComposerAttachments,
                        ));
                    },
                ),
                target_ids::COMPOSER_ATTACH_FILES,
            ),
            bind_target(
                widget(ActionMenuItem::new("粘贴剪贴板图片").leading(tabler::CLIPBOARD)).on_cx(
                    |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            ConversationMsg::PasteClipboardAttachments,
                        ));
                    },
                ),
                target_ids::COMPOSER_PASTE_IMAGE,
            ),
            bind_target(
                widget(ActionMenuItem::new("压缩上下文").leading(tabler::PACKAGE)).on_cx(
                    |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            ConversationMsg::CompactActiveSession,
                        ));
                    },
                ),
                target_ids::COMPOSER_COMPACT,
            ),
            bind_target(
                widget(ActionMenuItem::new("分叉会话").leading(tabler::GIT_BRANCH)).on_cx(
                    |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            ConversationMsg::ForkActiveSession,
                        ));
                    },
                ),
                target_ids::COMPOSER_FORK,
            ),
            bind_target(
                widget(ActionMenuItem::new("导出对话为 Markdown").leading(tabler::DOWNLOAD)).on_cx(
                    |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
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
                                cx.dispatch_program_all(DesktopMessage::from(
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
                                cx.dispatch_program_all(DesktopMessage::from(
                                    SettingsMsg::ActivateCustomProfile(activate_name.clone()),
                                ));
                            }),
                            profile_target,
                        ));
                    }

                    menu.add(bind_target(
                        widget(ActionMenuItem::new("管理自定义配置...").leading(tabler::SETTINGS))
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    SettingsMsg::SetAdvancedSubtab("profiles"),
                                ));
                                cx.dispatch_program_all(DesktopMessage::from(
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
                                cx.dispatch_program_all(DesktopMessage::from(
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
                            cx.dispatch_program_all(DesktopMessage::from(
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
                        cx.dispatch_program_all(DesktopMessage::from(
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
        move |(
            initialized,
            providers,
            provider_models,
            active_provider_override,
            active_override,
        )| {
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
                        cx.dispatch_program_all(DesktopMessage::from(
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
                                    cx.dispatch_program_all(DesktopMessage::from(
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
                                    Some(pid) if !pid.trim().is_empty() => {
                                        pid.trim() == provider.id
                                    }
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
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                ConversationMsg::SetTaskModelOverride {
                                                    provider_id: Some(pid.clone()),
                                                    model: Some(model_msg.clone()),
                                                },
                                            ));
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
                                cx.dispatch_program_all(DesktopMessage::from(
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
                            Some(LengthSpec::Px(space::XXXL * 15.0));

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
                                if let Some((slot, w, h)) = slot_opt {
                                    let click_path = preview_path.clone();
                                    let click_title = preview_title.clone();
                                    widget(
                                        Thumbnail::new(slot.clone())
                                            .size(ControlSize::Small)
                                            .fit(ContentFit::Cover)
                                            .intrinsic_size(*w, *h)
                                            .label(preview_title.clone())
                                            .pickable(),
                                    )
                                    .on_cx(move |_, ev: &ThumbnailPick, cx| {
                                        if matches!(ev, ThumbnailPick::Press { .. }) {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                ConversationMsg::OpenAttachmentPreview {
                                                    path: click_path.clone(),
                                                    title: click_title.clone(),
                                                },
                                            ));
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
                                widget(IconButton::tool(tabler::EYE, "预览图片")).on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            ConversationMsg::OpenAttachmentPreview {
                                                path: p.clone(),
                                                title: t.clone(),
                                            },
                                        ));
                                    },
                                )
                            },
                        );

                        let remove_btn = bind_target(
                            widget(IconButton::tool(tabler::X, "移除附件")).on_cx(
                                move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        ConversationMsg::RemoveComposerAttachment(
                                            remove_id.clone(),
                                        ),
                                    ));
                                },
                            ),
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
                    let item_id = QueuedPromptItemStoreFields::id(item).get_untracked();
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
                            cx.dispatch_program_all(DesktopMessage::from(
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
                            cx.dispatch_program_all(DesktopMessage::from(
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
                            cx.dispatch_program_all(DesktopMessage::from(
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
