use std::sync::Arc;

use lilia_harness::LiliaMode;
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, IntoView, Store, StoreList, StorePath, callout, divider, dynamic, signal,
    status_badge, when, widget,
};
use nana_ui::runtime::{
    ActionId, ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, ContentFit, ControlSize,
    FocusWithinChanged, HighlightRequest, Icon, IconButton, IconGlyph, JustifySpec, LengthSpec,
    MenuItemMark, NodeStyle, PopoverAlignment, PopoverPlacement, RangeChanged, RangeField,
    RangeTick, ScrollAxes, ScrollView, SemanticColorRole, Stack, StatusTone, Text, TextArea,
    TextChanged, TextCompletionAccepted, TextMatchSpan, TextSelection, TextSpan, TextSubmitted,
    Thumbnail, ThumbnailPick,
};
use nana_ui::theme::{
    HAIRLINE, LineRole, RadiusTier, SpacingStep, TextWeight, ThemeExpr, ThemeToken, TypeRole, space,
};

use crate::actions::action_id_for_mode;
use crate::composer::{build_composer_completions, file_mentions, format_attachment_size};
use crate::messages::{ConversationMsg, DesktopMessage, SettingsMsg, ShellMsg};
use crate::panels::{
    build_composer_footer_bar, composer_card_with_focus, horizontal_scroll_strip, reason_when,
};
use crate::store::PluginsStoreStoreFields;
use crate::store::{
    ComposerAttachmentRowStoreFields, ComposerEditorFile, ComposerStoreStoreFields,
    ConversationStoreStoreFields, FilesStoreStoreFields, QueuedPromptItemStoreFields,
    SessionStoreStoreFields, SettingsSection, SettingsStoreStoreFields, ShellStoreStoreFields,
    TimelineStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    active_conversation_read_only_reason, composer_editor_files, effective_mode,
    has_blocking_interaction, mode_label_zh, permission_mode_label_zh,
};
use crate::target_ids::{self, bind_target};
use crate::timeline::line_range_label;

use super::{is_active_conversation_running, is_active_stream_visible};

const SHOWN_LINES: usize = 6;

pub(super) fn build_composer_block(store: Store<WorkbenchStore>) -> impl IntoView {
    dynamic(
        move || active_conversation_read_only_reason(store),
        move |reason| match *reason {
            Some(lilia_harness::ConversationReadOnlyReason::HistoryUnreadable) => ().into_any(),
            Some(r) => {
                let of_project = r == lilia_harness::ConversationReadOnlyReason::ProjectArchived;
                build_archived_composer_bar(store, of_project).into_any()
            }
            None => build_active_composer_block(store).into_any(),
        },
    )
}

fn build_archived_composer_bar(store: Store<WorkbenchStore>, of_project: bool) -> impl IntoView {
    let shell = store.shell();
    let (hint_copy, unarchive_label) = if of_project {
        (
            "所属工作区已归档，当前为只读状态，取消归档工作区后可继续对话",
            "取消归档工作区",
        )
    } else {
        (
            "此对话已归档，当前为只读状态，取消归档后可继续对话",
            "取消归档",
        )
    };
    let leading = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .grow(1.0)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            IconGlyph::new(tabler::ARCHIVE)
                .size_role(TypeRole::Body)
                .role(SemanticColorRole::Muted)
                .decorative(),
        ),
        status_badge("已归档")
            .tone(StatusTone::Warning)
            .compact(true),
        widget(
            Text::new(hint_copy)
                .role(TypeRole::Hint)
                .color(SemanticColorRole::Muted)
                .truncating(),
        )
        .flex_shrink(1.0)
        .min_width(LengthSpec::Px(0.0)),
    ));

    let unarchive_btn = bind_target(
        widget(
            Button::new(unarchive_label)
                .kind(ButtonKind::Primary)
                .size(ControlSize::Small)
                .icon(tabler::ARCHIVE_OFF),
        )
        .on_cx(move |_, _: &Activate, cx| {
            let conversation_id = shell.active_conversation_id().get_untracked();
            if of_project {
                let project_id = shell
                    .conversations()
                    .get_untracked()
                    .into_iter()
                    .find(|t| t.id == conversation_id)
                    .map(|t| t.project_id)
                    .unwrap_or_else(|| shell.active_project_id().get_untracked());
                if !project_id.is_empty() {
                    cx.dispatch_program_all(DesktopMessage::from(ShellMsg::ToggleArchiveProject(
                        project_id,
                    )));
                }
            } else if !conversation_id.is_empty() {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::ToggleArchiveConversation(
                    conversation_id,
                )));
            }
        }),
        target_ids::CONVERSATION_UNARCHIVE,
    );

    let new_conversation_btn = bind_target(
        widget(
            Button::new("新对话")
                .kind(ButtonKind::Subtle)
                .size(ControlSize::Small)
                .icon(tabler::PLUS),
        )
        .on_cx(move |_, _: &Activate, cx| {
            let project_id = shell.active_project_id().get_untracked();
            cx.dispatch_program_all(DesktopMessage::from(ShellMsg::NewConversationInProject(
                project_id,
            )));
        }),
        target_ids::CONVERSATION_ARCHIVED_NEW_CONVERSATION,
    );

    let actions = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center)
            .shrink(0.0),
    )
    .children((unarchive_btn, new_conversation_btn));

    let bar = widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((leading, actions));

    let card = bind_target(
        widget(composer_card_with_focus(false)).children(bar),
        target_ids::CONVERSATION_ARCHIVED_BANNER,
    );

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .width(LengthSpec::Percent(100.0))
            .min_width(LengthSpec::Px(0.0))
            .shrink(0.0),
    )
    .children((
        build_drop_note(store, false),
        card,
        build_composer_footer_bar(store, widget(Stack::row(0.0)).into_any()),
    ))
}

/// What a release would do with the files held over the window.
fn build_drop_note(store: Store<WorkbenchStore>, takes_files: bool) -> impl IntoView {
    dynamic(
        move || store.conversation().composer().file_drag().get(),
        move |drag| {
            let drag = drag.as_ref()?;
            let folders = match drag.folders {
                0 => String::new(),
                1 => String::from("把文件夹作为项目打开"),
                many => format!("把 {many} 个文件夹作为项目打开"),
            };
            let (tone, note) = match drag.files {
                Some(0) if drag.folders == 1 => {
                    (StatusTone::Info, String::from("松开后作为项目打开"))
                }
                Some(0) => (StatusTone::Info, format!("松开后{folders}")),
                _ if !takes_files && drag.folders == 0 => (
                    StatusTone::Warning,
                    String::from("已归档的对话不能添加文件"),
                ),
                _ if !takes_files => (
                    StatusTone::Warning,
                    format!("松开后{folders}，已归档的对话不能添加文件"),
                ),
                files => {
                    let files = files.map_or_else(
                        || String::from("添加文件"),
                        |files| format!("添加 {files} 个文件"),
                    );
                    let separator = if folders.is_empty() { "" } else { "，并" };
                    (
                        StatusTone::Info,
                        format!("松开后{files}{separator}{folders}"),
                    )
                }
            };
            Some(callout(tabler::UPLOAD, tone, note))
        },
    )
}

fn build_refused_files(store: Store<WorkbenchStore>) -> impl IntoView {
    const LISTED: usize = 5;
    let refused = store.conversation().composer().refused_files();
    dynamic(
        move || {
            let active = store.shell().active_conversation_id().get();
            refused.with(|refused| refused.get(&active).cloned().unwrap_or_default())
        },
        move |files| {
            if files.is_empty() {
                return None;
            }
            let line = |text: String| {
                widget(
                    Text::new(text)
                        .role(TypeRole::Meta)
                        .color(SemanticColorRole::Muted),
                )
            };
            let mut lines: Vec<_> = files
                .iter()
                .take(LISTED)
                .map(|file| line(format!("{}　{}", file.name, file.reason)))
                .collect();
            if files.len() > LISTED {
                lines.push(line(format!("还有 {} 个", files.len() - LISTED)));
            }
            let close = bind_target(
                widget(IconButton::tool(tabler::X, "关闭提示")).on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        ConversationMsg::CloseRefusedFiles,
                    ));
                }),
                target_ids::COMPOSER_REFUSED_FILES_CLOSE,
            );
            let title = format!("{} 个文件没有添加", files.len());
            let names = widget(
                Stack::column(0.0)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0))
                    // Under the title, which stands behind the icon.
                    .with_layout(|layout| {
                        let icon = ThemeExpr::from(ThemeToken::Line(LineRole::Line));
                        layout.theme.padding_left =
                            Some(icon.plus(ThemeToken::Space(SpacingStep::Md).into()));
                    }),
            )
            .children(lines);
            Some(
                callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, title)
                    .trailing(close)
                    .actions(names),
            )
        },
    )
}

/// Whether not all of `draft` may be in sight in the composer.
fn is_longer_than_shown(draft: &str) -> bool {
    const LINE_UNITS: usize = 64;
    let lines = draft.split('\n').map(|line| {
        let units = line.chars().map(|ch| if ch.is_ascii() { 1 } else { 2 });
        units.sum::<usize>().div_ceil(LINE_UNITS).max(1)
    });
    lines.sum::<usize>() > SHOWN_LINES
}

fn build_active_composer_block(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    let tools = store.tools();
    let composer_focused = signal(false);

    let edit_banner = when(
        move || conv.composer().editing_user_turn_index().get().is_some(),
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

    let attachments_row = build_composer_attachments_row(store);
    let editor_files_row = build_editor_files_row(store);

    let initial_prompt = conv.composer().draft_prompt().get_untracked();
    let mut prompt_ta = TextArea::new(initial_prompt)
        .bare(true)
        .accessible_name("任务描述输入框")
        .auto_grow(1, SHOWN_LINES)
        .submit_on_enter(true);
    {
        let layout = prompt_ta.style.layout_mut();
        layout.width = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
    }
    let prompt_area = bind_target(widget(prompt_ta), target_ids::COMPOSER_INPUT)
        .placeholder("向 LiliaCode 描述任务，或输入 / 与 @...")
        .bind(move |ta| {
            let draft = conv.composer().draft_prompt().get();
            let skills = conv.composer().discovered_skills().get();
            let mcp_extras = store.settings().mcp_extras().get();
            let plugins = store.plugins().interfaces().get();
            let (source, selection) = if ta.state.value.as_str() == draft.as_str() {
                (Arc::from(ta.state.value.as_str()), ta.state.selection)
            } else {
                (Arc::from(draft.as_str()), TextSelection::caret(draft.len()))
            };
            let mentions = tools
                .files()
                .workspace_files()
                .with(|files| file_mentions(&source, files));
            ta.match_spans = mentions
                .iter()
                .map(|range| TextMatchSpan::new(range.start, range.len()))
                .collect();
            let colored = mentions.into_iter().map(|range| TextSpan {
                start: range.start,
                end: range.end,
                color: SemanticColorRole::AccentOnSoft,
            });
            ta.highlight =
                Some(HighlightRequest::highlight("plaintext").with_overlay(colored.collect()));
            ta.completions = tools.files().workspace_files().with(|files| {
                build_composer_completions(
                    &source,
                    selection,
                    &skills,
                    files,
                    &mcp_extras,
                    &plugins,
                )
            });
        })
        .model(conv.composer().draft_prompt())
        .on_cx(move |_, ev: &TextChanged, cx| {
            cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::DraftPromptChanged(
                ev.value.to_string(),
            )));
        })
        .on_cx(move |_, ev: &TextCompletionAccepted, cx| {
            if crate::store::has_blocking_interaction_untracked(store) {
                return;
            }
            // The others put their text into the composer.
            let is_built_in = ev.item.label.starts_with('/')
                && !ev.item.label.contains(':')
                && !matches!(ev.item.kind_label.as_str(), "技能" | "MCP");
            if is_built_in {
                cx.dispatch_program_all(DesktopMessage::from(
                    ConversationMsg::ExecuteSlashCommand(ev.item.label.clone()),
                ));
            }
        })
        .on_cx(move |_, _: &TextSubmitted, cx| {
            if !crate::store::has_blocking_interaction_untracked(store) {
                cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::SubmitPrompt));
            }
        });

    let length_hint = when(
        move || {
            let draft = conv.composer().draft_prompt();
            draft.with(|draft| is_longer_than_shown(draft))
        },
        move || {
            let count = move || {
                let draft = conv.composer().draft_prompt();
                draft.with(|draft| draft.chars().count())
            };
            // Below the text, beside the button for more.
            widget(Stack::row(0.0).padding_xy(space::XXL, 0.0)).children(
                widget(
                    Text::new("")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Muted),
                )
                .value(move || format!("共 {} 字，滚动查看全文", count())),
            )
        },
    );

    let picker_controls = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xxs)
            .align(AlignSpec::Center)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        build_mode_picker_menu(store),
        build_model_picker_control(store),
    ));

    let action_button = dynamic(
        move || is_active_conversation_running(store),
        move |generating| {
            if *generating {
                bind_target(
                    widget(
                        IconButton::new(tabler::PLAYER_STOP, "停止")
                            .round(true)
                            .kind(ButtonKind::Primary)
                            .size(ControlSize::Medium),
                    )
                    .flex_shrink(0.0),
                    target_ids::COMPOSER_STOP,
                )
                .tooltip(|| Some(Arc::<str>::from("停止生成")))
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::StopGeneration));
                })
                .into_any()
            } else {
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
                .tooltip(|| Some(Arc::<str>::from("发送")))
                .disabled_reason(move || {
                    reason_when(has_blocking_interaction(store), "先处理上方待确认的事项")
                })
                .disabled(move || {
                    has_blocking_interaction(store)
                        || (conv.composer().draft_prompt().get().trim().is_empty()
                            && conv.composer().composer_attachments().is_empty())
                })
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::SubmitPrompt));
                })
                .into_any()
            }
        },
    );

    let input_row = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .width(LengthSpec::Percent(100.0))
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        build_quick_action_menu(),
        widget(
            Stack::row(0.0)
                .grow(1.0)
                .shrink(1.0)
                .width(LengthSpec::Px(0.0))
                .min_width(LengthSpec::Px(0.0)),
        )
        .children(prompt_area),
        action_button,
    ));

    let card = widget(composer_card_with_focus(false))
        .on_cx(move |_, ev: &FocusWithinChanged, cx| {
            composer_focused.set_if_changed(ev.focused);
            if ev.focused {
                cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::ComposerFocused));
            }
        })
        .bind(move |card| {
            let would_take = conv.composer().file_drag().get();
            let would_take = would_take.is_some_and(|drag| drag.files != Some(0));
            card.style.set_border(Some(if would_take {
                SemanticColorRole::Accent
            } else if composer_focused.get() {
                SemanticColorRole::BorderStrong
            } else {
                SemanticColorRole::BorderSoft
            }));
        })
        .children((
            edit_banner,
            blocking_banner,
            attachments_row,
            editor_files_row,
            input_row,
            length_hint,
        ));

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .width(LengthSpec::Percent(100.0))
            .min_width(LengthSpec::Px(0.0))
            .shrink(0.0),
    )
    .children((
        super::session_strip::build_todo_strip(store),
        build_queued_prompts_strip(store),
        super::workplace::build_planned_worktree_strip(store),
        super::workplace::build_parallel_card(store),
        build_drop_note(store, true),
        build_refused_files(store),
        card,
        build_composer_footer_bar(store, picker_controls.into_any()),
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

fn menu_section_label(title: impl Into<String>) -> impl IntoView {
    widget(
        Stack::row(0.0)
            .padding_step(SpacingStep::Sm, SpacingStep::Xxs)
            .width(LengthSpec::Fill),
    )
    .children(
        widget(
            Text::new(title)
                .role(TypeRole::Meta)
                .color(SemanticColorRole::Muted)
                .nowrap(true),
        )
        .flex_shrink(0.0),
    )
}

pub(crate) fn reasoning_effort_label_zh(key: &str) -> &'static str {
    match key.trim().to_ascii_lowercase().as_str() {
        "low" => "低",
        "medium" => "中",
        "high" => "高",
        _ => "自动",
    }
}

pub(crate) fn reasoning_effort_to_step(key: &str) -> f64 {
    match key.trim().to_ascii_lowercase().as_str() {
        "low" => 1.0,
        "medium" => 2.0,
        "high" => 3.0,
        _ => 0.0,
    }
}

pub(crate) fn step_to_reasoning_effort(step: f64) -> &'static str {
    if !step.is_finite() {
        return "auto";
    }
    match step.round().clamp(0.0, 3.0) as i32 {
        1 => "low",
        2 => "medium",
        3 => "high",
        _ => "auto",
    }
}

fn model_chip_label(store: Store<WorkbenchStore>) -> String {
    let conv = store.conversation();
    let override_provider = conv
        .composer()
        .conversation_provider_override()
        .get()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let override_model = conv
        .composer()
        .conversation_model_override()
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

fn model_trigger_label(store: Store<WorkbenchStore>) -> String {
    let shell = store.shell();
    let settings = store.settings();
    let conv = store.conversation();
    let has_override = conv
        .composer()
        .conversation_model_override()
        .get()
        .is_some_and(|s| !s.trim().is_empty());
    let ready = settings.provider_ready().get();
    if !has_override && (!shell.providers_initialized().get() && !ready || !ready) {
        return model_chip_label(store);
    }
    let model = model_chip_label(store);
    let effort = reasoning_effort_label_zh(&conv.composer().conversation_reasoning_effort().get());
    format!("{model} · {effort}")
}

fn build_quick_action_menu() -> impl IntoView {
    bind_target(
        widget(
            ActionMenu::new()
                .trigger_icon(tabler::PLUS, "附件与会话操作")
                .bare_trigger(true)
                .compact_trigger(true)
                .placement(PopoverPlacement::Top)
                .alignment(PopoverAlignment::Start)
                .width(184.0),
        )
        .children((
            bind_target(
                widget(ActionMenuItem::new("添加文件或图片").leading(tabler::PAPERCLIP)).on_cx(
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
            divider(),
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
                widget(ActionMenuItem::new("导出 Markdown").leading(tabler::DOWNLOAD)).on_cx(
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
        move || conv.composer().custom_profiles().get(),
        move |profiles| {
            let profiles = profiles.clone();
            let mut trigger_style = NodeStyle::default().foreground(SemanticColorRole::Muted);
            {
                let layout = trigger_style.layout_mut();
                layout.min_width = Some(LengthSpec::Px(0.0));
                layout.flex_shrink = Some(0.0);
            }
            bind_target(
                widget(
                    ActionMenu::new()
                        .picker_trigger(Some(tabler::SHIELD_CHECK), "模式与权限")
                        .trigger_kind(ButtonKind::Ghost)
                        .placement(PopoverPlacement::Top)
                        .alignment(PopoverAlignment::End)
                        .width(184.0)
                        .trigger_style(trigger_style),
                )
                .bind(move |menu| {
                    let role = if effective_permission(store) == "bypass" {
                        SemanticColorRole::Danger
                    } else {
                        SemanticColorRole::Muted
                    };
                    if let Some(style) = menu.popover.trigger_style.as_mut() {
                        style.set_foreground(Some(role));
                    }
                })
                .leading_icon(move || {
                    Some(match effective_permission(store).as_str() {
                        PLAN => tabler::LIST_NUMBERS,
                        "full" => tabler::SHIELD_BOLT,
                        "bypass" => tabler::BOLT,
                        "read_only" => tabler::EYE,
                        _ => tabler::SHIELD_CHECK,
                    })
                })
                .label(move || {
                    Arc::<str>::from(format!(
                        "{} · {}",
                        effective_mode(store).label(store),
                        effective_permission_label(store)
                    ))
                })
                .accessible_name(move || {
                    Arc::<str>::from(format!(
                        "模式：{}，权限：{}",
                        effective_mode(store).label(store),
                        effective_permission_label(store)
                    ))
                })
                .with(move |menu| {
                    menu.add(menu_section_label("模式"));
                    for mode in LiliaMode::ALL {
                        let action_id = ActionId::new(action_id_for_mode(mode));
                        let label = mode_label_zh(mode.as_str());
                        menu.add(bind_target(
                            widget(ActionMenuItem::new(label).leading(mode_icon(mode)))
                                .bind(move |item| {
                                    item.mark =
                                        MenuItemMark::Radio(effective_mode(store).is_builtin(mode));
                                })
                                .on_cx(move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        ShellMsg::DispatchAction(action_id.clone()),
                                    ));
                                }),
                            target_ids::mode_target_id(mode),
                        ));
                    }

                    if !profiles.is_empty() {
                        menu.add(divider());
                        menu.add(menu_section_label("自定义配置"));
                        for profile in &profiles {
                            let profile_name = profile.name.clone();
                            let activate_name = profile_name.clone();
                            let profile_target =
                                target_ids::composer_profile_target_id(&profile_name);
                            menu.add(bind_target(
                                widget(
                                    ActionMenuItem::new(profile.label.clone())
                                        .leading(tabler::ADJUSTMENTS),
                                )
                                .bind(move |item| {
                                    item.mark = MenuItemMark::Radio(
                                        effective_mode(store).is_profile(&profile_name),
                                    );
                                })
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            SettingsMsg::ActivateCustomProfile(
                                                activate_name.clone(),
                                            ),
                                        ));
                                    },
                                ),
                                profile_target,
                            ));
                        }
                    }

                    menu.add(divider());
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

                    menu.add(divider());
                    menu.add(menu_section_label("权限"));
                    for (key, icon) in PERMISSION_OPTIONS {
                        menu.add(permission_item(store, key, icon));
                    }
                }),
                target_ids::COMPOSER_MODE_MENU,
            )
        },
    )
}

const PLAN: &str = "plan";

/// Every way to work, from asking to never asking. The plan mode is stored apart from the others and
/// goes before them while it is on.
const PERMISSION_OPTIONS: [(&str, Icon); 5] = [
    ("ask", tabler::SHIELD_CHECK),
    ("full", tabler::SHIELD_BOLT),
    (PLAN, tabler::LIST_NUMBERS),
    ("read_only", tabler::EYE),
    ("bypass", tabler::BOLT),
];

fn effective_permission(store: Store<WorkbenchStore>) -> String {
    let composer = store.conversation().composer();
    if composer.plan_mode_enabled().get() {
        String::from(PLAN)
    } else {
        composer.permission_mode().get()
    }
}

fn effective_permission_label(store: Store<WorkbenchStore>) -> &'static str {
    permission_option_label(&effective_permission(store))
}

fn permission_option_label(key: &str) -> &'static str {
    match key {
        PLAN => "计划模式",
        key => permission_mode_label_zh(key),
    }
}

fn permission_item(store: Store<WorkbenchStore>, key: &'static str, icon: Icon) -> impl IntoView {
    let target = if key == PLAN {
        String::from(target_ids::COMPOSER_PLAN_TOGGLE)
    } else {
        target_ids::composer_permission_target_id(key)
    };
    bind_target(
        widget(
            ActionMenuItem::new(permission_option_label(key))
                .leading(icon)
                .danger(key == "bypass"),
        )
        .bind(move |item| {
            item.mark = MenuItemMark::Radio(effective_permission(store) == key);
        })
        .on_cx(move |_, _: &Activate, cx| {
            if key != PLAN {
                cx.dispatch_program_all(DesktopMessage::from(
                    ConversationMsg::SetConversationPermissionMode(key.to_owned()),
                ));
                return;
            }
            let composer = store.conversation().composer();
            if !composer.plan_mode_enabled().get_untracked() {
                cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::TogglePlanMode));
            }
        }),
        target,
    )
}

fn build_reasoning_effort_slider_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    let header = widget(
        Stack::bar(0.0)
            .justify(JustifySpec::SpaceBetween)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill),
    )
    .children((
        widget(
            Text::new("推理强度")
                .role(TypeRole::Meta)
                .color(SemanticColorRole::Muted)
                .nowrap(true),
        )
        .flex_shrink(0.0),
        widget(
            Text::new("")
                .role(TypeRole::Meta)
                .weight(TextWeight::Semibold)
                .color(SemanticColorRole::Text)
                .nowrap(true),
        )
        .flex_shrink(0.0)
        .value(move || {
            reasoning_effort_label_zh(&conv.composer().conversation_reasoning_effort().get())
                .to_owned()
        }),
    ));

    let initial_step = reasoning_effort_to_step(
        &conv
            .composer()
            .conversation_reasoning_effort()
            .get_untracked(),
    );
    let ticks: Arc<[RangeTick]> = Arc::from([
        RangeTick::dot(0.0),
        RangeTick::dot(1.0),
        RangeTick::dot(2.0),
        RangeTick::dot(3.0),
    ]);
    let mut slider_field = RangeField::new(initial_step, 0.0, 3.0, 1.0)
        .label("推理强度")
        .show_label(false)
        .show_value(false)
        .size(ControlSize::Small)
        .flush_track(true)
        .ticks(ticks);
    slider_field.page_step = 1.0;
    slider_field.style.layout_mut().width = Some(LengthSpec::Fill);
    slider_field.style.layout_mut().min_width = Some(LengthSpec::Px(0.0));

    let slider = bind_target(
        widget(slider_field)
            .bind(move |field| {
                if field.dragging.is_none() {
                    let step = reasoning_effort_to_step(
                        &conv.composer().conversation_reasoning_effort().get(),
                    );
                    if (field.value - step).abs() > f64::EPSILON {
                        field.value = step;
                    }
                }
            })
            .on_cx(|_, ev: &RangeChanged, cx| {
                let effort = step_to_reasoning_effort(ev.value);
                cx.dispatch_program_all(DesktopMessage::from(
                    ConversationMsg::SetConversationReasoningEffort(effort.to_owned()),
                ));
            }),
        target_ids::COMPOSER_REASONING_MENU,
    );

    const STEP_LABELS: [(&str, &str); 4] = [
        ("auto", "自动"),
        ("low", "低"),
        ("medium", "中"),
        ("high", "高"),
    ];

    let labels_row = widget(
        Stack::bar(0.0)
            .justify(JustifySpec::SpaceBetween)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill),
    )
    .with(|row| {
        for (key, label) in STEP_LABELS {
            let target = target_ids::composer_reasoning_target_id(key);
            row.add(bind_target(
                widget({
                    let mut btn = Button::new(label)
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small);
                    btn.style.layout_mut().padding_left = Some(LengthSpec::Px(4.0));
                    btn.style.layout_mut().padding_right = Some(LengthSpec::Px(4.0));
                    btn
                })
                .bind(move |btn| {
                    let active = conv.composer().conversation_reasoning_effort().get() == key;
                    btn.style.set_foreground(Some(if active {
                        SemanticColorRole::Text
                    } else {
                        SemanticColorRole::Muted
                    }));
                    btn.style.layout_mut().theme.font_weight = Some(
                        nana_ui::theme::ThemeToken::Weight(if active {
                            TextWeight::Semibold
                        } else {
                            TextWeight::Regular
                        })
                        .into(),
                    );
                })
                .on_cx(move |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        ConversationMsg::SetConversationReasoningEffort(key.to_owned()),
                    ));
                }),
                target,
            ));
        }
    });

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xxs)
            .padding_step(SpacingStep::Sm, SpacingStep::Xs)
            .width(LengthSpec::Fill),
    )
    .children((header, slider, labels_row))
}

fn build_cost_limit_section(store: Store<WorkbenchStore>) -> impl IntoView {
    const CHOICES: [(&str, Option<u64>); 5] = [
        ("不限", None),
        ("$1", Some(100)),
        ("$5", Some(500)),
        ("$20", Some(2_000)),
        ("$50", Some(5_000)),
    ];
    let session = store.conversation().session();
    let options = widget(
        Stack::bar(0.0)
            .justify(JustifySpec::SpaceBetween)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill),
    )
    .with(|row| {
        for (label, cents) in CHOICES {
            let key = cents.map_or_else(|| String::from("none"), |cents| cents.to_string());
            row.add(bind_target(
                widget({
                    let mut btn = Button::new(label)
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small);
                    btn.style.layout_mut().padding_left = Some(LengthSpec::Px(4.0));
                    btn.style.layout_mut().padding_right = Some(LengthSpec::Px(4.0));
                    btn
                })
                .bind(move |btn| {
                    btn.style
                        .set_foreground(Some(if session.cost_limit_cents().get() == cents {
                            SemanticColorRole::Text
                        } else {
                            SemanticColorRole::Muted
                        }));
                })
                .on_cx(move |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        ConversationMsg::SetSessionCostLimit(cents),
                    ));
                }),
                target_ids::composer_cost_limit_target_id(&key),
            ));
        }
    });
    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xxs)
            .padding_step(SpacingStep::Sm, SpacingStep::Xs)
            .width(LengthSpec::Fill),
    )
    .children((
        widget(
            Text::new("会话费用上限")
                .role(TypeRole::Meta)
                .color(SemanticColorRole::Muted)
                .nowrap(true),
        ),
        options,
    ))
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
                conv.composer().provider_models().get(),
                conv.composer().conversation_provider_override().get(),
                conv.composer().conversation_model_override().get(),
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
                            .color(SemanticColorRole::Muted)
                            .nowrap(true),
                    )
                    .flex_shrink(0.0)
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
                        !conv.timeline().timeline_entries().is_empty()
                            || is_active_stream_visible(store)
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
                let mut trigger_style = NodeStyle::default().foreground(SemanticColorRole::Muted);
                {
                    let layout = trigger_style.layout_mut();
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.max_width = Some(LengthSpec::Px(240.0));
                    layout.flex_shrink = Some(1.0);
                }
                let has_override = active_override
                    .as_deref()
                    .is_some_and(|m| !m.trim().is_empty())
                    || active_provider_override
                        .as_deref()
                        .is_some_and(|p| !p.trim().is_empty());
                let multi_provider = providers.len() > 1;
                let mut total_models = 0usize;
                let mut model_items: Vec<AnyView> = Vec::new();
                for (p_idx, provider) in providers.iter().enumerate() {
                    let id = provider.id.clone();
                    let models = provider_models
                        .get(&id)
                        .cloned()
                        .filter(|list| !list.is_empty())
                        .unwrap_or_else(|| vec![provider.model.clone()]);
                    if multi_provider {
                        if p_idx > 0 {
                            model_items.push(divider().into_any());
                        }
                        model_items.push(menu_section_label(provider.label.clone()).into_any());
                    }
                    let provider_selected = match active_provider_override.as_deref() {
                        Some(pid) if !pid.trim().is_empty() => pid.trim() == provider.id,
                        _ => provider.is_default,
                    };
                    for (idx, model_name) in models.into_iter().enumerate() {
                        total_models += 1;
                        let pid = id.clone();
                        let item_target = if idx == 0 {
                            target_ids::composer_model_item_target_id(&id)
                        } else {
                            target_ids::composer_model_item_target_id(&format!(
                                "{id}::{model_name}"
                            ))
                        };
                        let is_selected = match active_override.as_deref() {
                            Some(ov) if !ov.trim().is_empty() => {
                                provider_selected && ov.trim() == model_name
                            }
                            _ => provider_selected && model_name == provider.model,
                        };
                        let model_msg = model_name.clone();
                        model_items.push(
                            bind_target(
                                widget(ActionMenuItem::new(model_name))
                                    .bind(move |item| {
                                        item.mark = MenuItemMark::Radio(is_selected);
                                    })
                                    .on_cx(move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            ConversationMsg::SetConversationModelOverride {
                                                provider_id: Some(pid.clone()),
                                                model: Some(model_msg.clone()),
                                            },
                                        ));
                                    }),
                                item_target,
                            )
                            .into_any(),
                        );
                    }
                }

                bind_target(
                    widget(
                        ActionMenu::new()
                            .picker_trigger(Some(tabler::CPU), "模型")
                            .trigger_kind(ButtonKind::Ghost)
                            .placement(PopoverPlacement::Top)
                            .alignment(PopoverAlignment::End)
                            .width(256.0)
                            .trigger_style(trigger_style),
                    )
                    .label(move || Arc::<str>::from(model_trigger_label(store)))
                    .with(move |menu| {
                        if total_models > 8 {
                            menu.add(
                                widget(
                                    ScrollView::new(ScrollAxes::Vertical)
                                        .label("模型列表")
                                        .with_layout(|layout| {
                                            layout.width = Some(LengthSpec::Fill);
                                            layout.min_width = Some(LengthSpec::Px(0.0));
                                            layout.max_height = Some(LengthSpec::Px(220.0));
                                        }),
                                )
                                .children(
                                    widget(
                                        Stack::column(0.0)
                                            .gap_step(SpacingStep::Xxs)
                                            .width(LengthSpec::Fill),
                                    )
                                    .children(model_items),
                                ),
                            );
                        } else {
                            for item in model_items {
                                menu.add(item);
                            }
                        }

                        menu.add(divider());
                        menu.add(build_reasoning_effort_slider_section(store));
                        menu.add(divider());
                        menu.add(build_cost_limit_section(store));
                        menu.add(divider());

                        if has_override {
                            menu.add(bind_target(
                                widget(
                                    ActionMenuItem::new("恢复默认模型").leading(tabler::REFRESH),
                                )
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        ConversationMsg::SetConversationModelOverride {
                                            provider_id: None,
                                            model: None,
                                        },
                                    ));
                                }),
                                target_ids::COMPOSER_CONVERSATION_MODEL_CLEAR,
                            ));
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
        move || !conv.composer().composer_attachments().is_empty(),
        move || {
            widget(horizontal_scroll_strip("附件列表")).children(
                conv.composer()
                    .composer_attachments()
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
                                        conv.composer()
                                            .composer_attachment_thumbnails()
                                            .get()
                                            .remove(&thumb_path)
                                            .flatten()
                                    })
                                    .flatten()
                            },
                            move |thumbnail| {
                                if let Some(picture) = thumbnail {
                                    let [width, height] = picture.size();
                                    let click_path = preview_path.clone();
                                    let click_title = preview_title.clone();
                                    widget(
                                        Thumbnail::new(picture.slot())
                                            .size(ControlSize::Small)
                                            .fit(ContentFit::Cover)
                                            .intrinsic_size(width, height)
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
                    })
                    .container(widget(
                        Stack::row(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center),
                    )),
            )
        },
    )
}

/// The files of the editor that go along with the next message.
fn build_editor_files_row(store: Store<WorkbenchStore>) -> impl IntoView {
    dynamic(
        move || composer_editor_files(store),
        |files| {
            if files.is_empty() {
                return ().into_any();
            }
            let row = widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .align(AlignSpec::Center)
                    .wrap(true)
                    .min_width(LengthSpec::Px(0.0)),
            );
            row.with(|row| {
                for file in files {
                    row.add(build_editor_file_chip(file));
                }
            })
            .into_any()
        },
    )
}

fn build_editor_file_chip(file: &ComposerEditorFile) -> impl IntoView {
    let name = file
        .path
        .rsplit('/')
        .next()
        .unwrap_or(&file.path)
        .to_owned();
    let (icon, icon_color) = attachment_icon(&name, "", false);
    let hint = |text: String, color| {
        widget(
            Text::new(text)
                .role(TypeRole::Hint)
                .color(color)
                .nowrap(true),
        )
        .flex_shrink(0.0)
    };
    let path = file.path.clone();
    let mut label = Text::new(name.clone())
        .role(TypeRole::Hint)
        .color(SemanticColorRole::Text)
        .truncating();
    label.style.layout_mut().max_width = Some(LengthSpec::Px(space::XXXL * 8.0));
    let chip = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center)
            .shrink(0.0)
            .padding_step(SpacingStep::Sm, SpacingStep::Xxs)
            .surface(SemanticColorRole::Subtle)
            .border(SemanticColorRole::BorderSoft, HAIRLINE)
            .radius(RadiusTier::Sm),
    );
    chip.with(|chip| {
        chip.add(widget(
            IconGlyph::new(icon)
                .size_role(TypeRole::Hint)
                .role(icon_color)
                .decorative(),
        ));
        chip.add(widget(label));
        if let Some((first, last)) = file.lines {
            chip.add(hint(
                line_range_label(first, last),
                SemanticColorRole::Muted,
            ));
        }
        if file.unsaved {
            chip.add(hint(String::from("未保存"), SemanticColorRole::Warning));
        }
        chip.add(bind_target(
            widget(IconButton::tool(tabler::X, format!("不附带 {name}"))).on_cx(
                move |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::SkipEditorFile(
                        path.clone(),
                    )));
                },
            ),
            target_ids::composer_editor_file_skip_target_id(&file.path),
        ));
    })
}

fn build_queued_prompts_strip(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    when(
        move || !conv.composer().queued_prompts().is_empty(),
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
            .children(
                conv.composer()
                    .queued_prompts()
                    .keyed(|item| item.id.clone())
                    .each(|item| {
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
                                    .color(SemanticColorRole::Muted)
                                    .nowrap(true),
                            )
                            .flex_shrink(0.0),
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
                    }),
            )
        },
    )
}
