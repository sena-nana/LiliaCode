use std::sync::Arc;

use lilia_harness::{DroppedAnswers, RestoreChangeKind, visible};
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, EntityRef, IntoView, Store, StorePath, button, callout, dynamic, entity_ref, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Dialog, DialogToggled, JustifySpec, LengthSpec, ModalInitialFocus,
    SemanticColorRole, Stack, StatusTone, Text,
};
use nana_ui::theme::{SpacingRole, SpacingStep};
use nana_ui::{ButtonKind, DialogClosePolicy, DialogSize};

use super::path_lists::{
    LATER_CHANGES, WIDTH_PX, code_style, column, kept_row, list, moved_row, muted, path_row, row,
};
use crate::messages::{ConversationMsg, DesktopMessage};
use crate::panels::{dialog_body, truncating_text};
use crate::store::{
    AnswerReplacement, ConversationOverlaysStoreStoreFields, ConversationStoreStoreFields,
    FilesLeft, ReplacementWish, WorkbenchStore, WorkbenchStoreStoreFields,
};
use crate::target_ids::{self, bind_target};

fn command_row(command: &str) -> AnyView {
    if command.is_empty() {
        let text = String::from("没有记录内容的命令");
        let content = truncating_text(text.clone()).foreground(Some(SemanticColorRole::Muted));
        return row(text, content, None);
    }
    let command = visible(command);
    let mut line = Text::new(command.clone()).style(code_style());
    line = line.truncating();
    let content = widget(line).flex_shrink(1.0).min_width(LengthSpec::Px(0.0));
    row(command, content, None)
}

fn is_resent(replacement: &AnswerReplacement) -> bool {
    replacement.wish == ReplacementWish::ResendEdited
}

fn title(replacement: &AnswerReplacement) -> &'static str {
    if is_resent(replacement) {
        "重新发送这条消息？"
    } else {
        "重新生成这条回答？"
    }
}

fn explanation(replacement: &AnswerReplacement, dropped: &DroppedAnswers) -> String {
    let again = if is_resent(replacement) {
        "重新发送"
    } else {
        "重新生成"
    };
    let answers = match dropped.answers() {
        1 => String::from("上次的回答"),
        count => format!("从这条消息开始的 {count} 条回答"),
    };
    let changed = dropped
        .files
        .as_ref()
        .is_some_and(|files| !files.is_empty())
        || !dropped.kept.is_empty()
        || !dropped.not_restorable.is_empty();
    let ran = !dropped.commands.is_empty();
    let may_have_run = ran || dropped.commands_unknown;
    let did = match (changed, ran) {
        (true, true) => format!("{answers}改过文件，也运行过命令。"),
        (true, false) => format!("{answers}改过文件。"),
        (false, true) => format!("{answers}运行过命令。"),
        (false, false) => String::new(),
    };
    let lasting = if may_have_run {
        format!("命令已经造成的影响无法撤回，{again}时可能再运行一次。")
    } else {
        String::new()
    };
    did + &lasting
}

fn warning(text: impl Into<String>) -> AnyView {
    let text: String = text.into();
    callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, text).into_any()
}

fn body(replacement: &AnswerReplacement) -> AnyView {
    let Some((dropped, left)) = replacement.asked() else {
        return ().into_any();
    };
    let not_yet = if is_resent(replacement) {
        "还没有重新发送"
    } else {
        "还没有重新生成"
    };
    let mut parts: Vec<AnyView> = Vec::new();
    if let Some(left) = left {
        match left {
            FilesLeft::Known(left) => {
                parts.push(warning(format!("有些文件没能还原，{not_yet}。")));
                let left = left.clone();
                parts.push(list(("没有还原的文件", left.len()), left, |path| {
                    path_row(path, None)
                }));
            }
            FilesLeft::Unknown(reason) => {
                let reason = reason.as_ref().map_or_else(String::new, |reason| {
                    format!("{}。", reason.trim_end_matches('。'))
                });
                parts.push(warning(format!(
                    "{reason}无法确认文件是否都已还原，{not_yet}。"
                )));
            }
        }
        return widget(column(SpacingStep::Lg)).children(parts).into_any();
    }
    let explanation = explanation(replacement, dropped);
    if !explanation.is_empty() {
        parts.push(muted(explanation));
    }
    if dropped.commands_unknown {
        parts.push(warning(
            "没能读取命令记录，可能还运行过这里没有列出的命令。",
        ));
    }
    match &dropped.files {
        None => parts.push(warning("无法读取改过哪些文件，所以不能还原。")),
        Some(files) if !files.is_empty() => {
            parts.push(muted(if dropped.changed_later {
                format!("选择还原时，{LATER_CHANGES}还原后可以撤回。")
            } else {
                String::from("还原文件后可以撤回。")
            }));
            parts.push(list(
                ("改过的文件", files.len()),
                files.clone(),
                |file| {
                    let kind = match &file.kind {
                        RestoreChangeKind::Remove | RestoreChangeKind::RemoveFolder => "新建",
                        RestoreChangeKind::PutBack => "修改",
                        RestoreChangeKind::Recreate => "删除",
                        RestoreChangeKind::MoveBack { from, is_edited } => {
                            let kind = if *is_edited {
                                "移动并修改"
                            } else {
                                "移动"
                            };
                            return moved_row(&file.path, from, Some(kind));
                        }
                    };
                    path_row(&file.path, Some(kind))
                },
            ));
        }
        Some(_) => {}
    }
    if !dropped.kept.is_empty() {
        parts.push(list(
            ("会保留", dropped.kept.len()),
            dropped.kept.clone(),
            |kept| kept_row(kept, None),
        ));
    }
    if !dropped.not_restorable.is_empty() {
        let kept = dropped.not_restorable.clone();
        parts.push(list(("无法还原", kept.len()), kept, |path| {
            path_row(path, None)
        }));
    }
    if !dropped.commands.is_empty() {
        let commands = dropped.commands.clone();
        parts.push(list(
            ("运行过的命令", commands.len()),
            commands,
            |line| command_row(line),
        ));
    }
    widget(column(SpacingStep::Lg)).children(parts).into_any()
}

fn confirm_label(replacement: &AnswerReplacement) -> &'static str {
    let resent = is_resent(replacement);
    let kept = replacement.asked().is_some_and(|(dropped, _)| {
        let stays = !dropped.kept.is_empty() || !dropped.not_restorable.is_empty();
        stays || dropped.files.is_none()
    });
    match (replacement.is_restoring(), replacement.can_restore()) {
        (true, _) => "正在还原…",
        (false, true) if resent => "先还原文件再发送",
        (false, true) => "先还原文件再重新生成",
        (false, false) if kept => keep_label(replacement),
        (false, false) if resent => "重新发送",
        (false, false) => "重新生成",
    }
}

fn keep_label(replacement: &AnswerReplacement) -> &'static str {
    if is_resent(replacement) {
        "保留改动，直接发送"
    } else {
        "保留改动，直接重新生成"
    }
}

fn cancel() -> DesktopMessage {
    ConversationMsg::CancelReplaceAnswers.into()
}

pub(super) fn build_replace_answers_dialog(
    store: Store<WorkbenchStore>,
    dialog_ref: EntityRef<Dialog>,
) -> impl IntoView {
    let replacement = store.conversation().overlays().answer_replacement();
    let asked = move || replacement.get().filter(|asked| asked.asked().is_some());
    let is_restoring = move || asked().is_some_and(|asked| asked.is_restoring());
    let confirm_ref = entity_ref();
    let content = dynamic(asked, |asked| {
        asked.as_ref().map_or_else(|| ().into_any(), body)
    });
    let footer = widget(
        Stack::row(0.0)
            .gap_step(SpacingRole::Buttons)
            .justify(JustifySpec::End)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill),
    )
    .children((
        bind_target(
            button("取消")
                .kind(ButtonKind::Ghost)
                .disabled(is_restoring)
                .on_cx(|_, _: &Activate, cx| cx.dispatch_program_all(cancel())),
            target_ids::REPLACE_ANSWERS_CANCEL,
        ),
        bind_target(
            button(move || asked().as_ref().map_or("", keep_label).to_owned())
                .kind(ButtonKind::Subtle)
                .visible(move || asked().is_some_and(|asked| asked.can_restore()))
                .disabled(is_restoring)
                .on_cx(|_, _: &Activate, cx| {
                    let keep = ConversationMsg::ReplaceAnswers {
                        restore_files: false,
                    };
                    cx.dispatch_program_all(DesktopMessage::from(keep));
                }),
            target_ids::REPLACE_ANSWERS_KEEP,
        ),
        bind_target(
            button(move || asked().as_ref().map_or("", confirm_label).to_owned())
                .kind(ButtonKind::Primary)
                .entity_ref(confirm_ref)
                .disabled(is_restoring)
                .on_cx(move |_, _: &Activate, cx| {
                    let restore_files = replacement
                        .get_untracked()
                        .is_some_and(|asked| asked.can_restore());
                    cx.dispatch_program_all(DesktopMessage::from(
                        ConversationMsg::ReplaceAnswers { restore_files },
                    ));
                }),
            target_ids::REPLACE_ANSWERS_CONFIRM,
        ),
    ));
    bind_target(
        widget(Dialog::new("").size(DialogSize::capped(WIDTH_PX, 92.0)))
            .entity_ref(dialog_ref)
            .open(move || asked().is_some())
            .bind(move |dialog| {
                let asked = asked();
                dialog.close_policy = if is_restoring() {
                    DialogClosePolicy::requests_only()
                } else {
                    // The dialog is smaller after an attempt, and a second click on the button may
                    // land beside it.
                    let is_first = asked
                        .as_ref()
                        .and_then(AnswerReplacement::asked)
                        .is_none_or(|(_, left)| left.is_none());
                    DialogClosePolicy {
                        close_on_outside: is_first,
                        ..DialogClosePolicy::default()
                    }
                };
                dialog.title = Arc::from(asked.as_ref().map_or("", title));
                // An edited message is sent with Enter, which must not go on to answer this.
                dialog.initial_focus = match confirm_ref.get() {
                    Some(confirm) if !asked.as_ref().is_some_and(is_resent) => {
                        ModalInitialFocus::Target(confirm.stable_id())
                    }
                    _ => ModalInitialFocus::Surface,
                };
            })
            .body(dialog_body("会受影响的内容", content, ()))
            .footer(footer)
            .on_cx(move |_, toggled: &DialogToggled, cx| {
                let still_asked = replacement.get_untracked();
                if !toggled.open && still_asked.is_some_and(|asked| asked.asked().is_some()) {
                    cx.dispatch_program_all(cancel());
                }
            }),
        target_ids::REPLACE_ANSWERS_DIALOG,
    )
}
