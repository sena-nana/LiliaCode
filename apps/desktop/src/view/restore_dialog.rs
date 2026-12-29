use lilia_harness::{KeptPath, KeptReason, RestoreChange, RestoreChangeKind};
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, EntityRef, IntoView, Store, StorePath, button, callout, dynamic, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Checkbox, ControlSize, Dialog, DialogToggled, JustifySpec, LengthSpec,
    SemanticColorRole, Spinner, Stack, StatusTone, Text, ToggleChanged,
};
use nana_ui::theme::{SpacingRole, SpacingStep, TypeRole, type_scale};
use nana_ui::{ButtonKind, DialogSize};

use super::path_lists::{
    LATER_CHANGES, WIDTH_PX, column, kept_row, list, moved_row, muted, path_row, shown_names,
};
use crate::app::turn::OUTDATED;
use crate::messages::{ConversationMsg, DesktopMessage};
use crate::panels::{dialog_body, reason_when};
use crate::store::{
    CheckpointPreview, ConversationOverlaysStoreStoreFields, ConversationStoreStoreFields,
    WorkbenchStore, WorkbenchStoreStoreFields,
};
use crate::target_ids::{self, bind_target};

/// The warning beside the buttons names no more, so that it leaves room for the lists.
const LOST_SHOWN: usize = 2;

fn note(kind: &RestoreChangeKind) -> &'static str {
    match kind {
        RestoreChangeKind::PutBack => "改回原内容",
        RestoreChangeKind::Recreate => "恢复删除的文件",
        RestoreChangeKind::Remove => "移走新建的文件",
        RestoreChangeKind::RemoveFolder => "移走新建的文件夹",
        RestoreChangeKind::MoveBack {
            is_edited: true, ..
        } => "移回并改回原内容",
        RestoreChangeKind::MoveBack { .. } => "移回原处",
    }
}

fn body(store: Store<WorkbenchStore>, preview: &CheckpointPreview) -> AnyView {
    let mut parts: Vec<AnyView> = Vec::new();
    if preview.is_done() {
        parts.push(muted("文件已经是这条回答之前的样子。"));
    } else if !(preview.changes.is_empty() && preview.kept.is_empty()) {
        let mut explanation = String::new();
        if !preview.changes.is_empty() {
            explanation.push_str("文件会回到这条回答之前的样子。");
            if preview.answers > 1 {
                explanation.push_str("之后的回答改动的文件也会一起还原。");
            }
            if preview.changed_later {
                explanation.push_str(LATER_CHANGES);
            }
        }
        explanation.push_str("移走的内容会留着，还原后可以撤回。");
        parts.push(muted(explanation));
    }
    if !preview.changes.is_empty() {
        parts.push(list(
            ("会还原", preview.count(&[])),
            preview.changes.clone(),
            |change| {
                let note = Some(note(&change.kind));
                match &change.kind {
                    RestoreChangeKind::MoveBack { from, .. } => moved_row(from, &change.path, note),
                    _ => path_row(&change.path, note),
                }
            },
        ));
    }
    if !preview.kept.is_empty() {
        parts.push(list(
            ("会保留", preview.kept.len()),
            preview.kept.clone(),
            move |kept| kept_row(kept, Some(anyway_checkbox(store, &kept.path))),
        ));
    }
    if !preview.not_restorable.is_empty() {
        let left = preview.not_restorable.clone();
        parts.push(list(("无法还原", left.len()), left, |path| {
            path_row(path, None)
        }));
        parts.push(muted("有内容无法还原，所以对话记录不会一起回退。"));
    }
    widget(column(SpacingStep::Lg)).children(parts).into_any()
}

fn anyway_checkbox(store: Store<WorkbenchStore>, path: &str) -> AnyView {
    let anyway = store.conversation().overlays().checkpoint_restore_anyway();
    let target = format!("{}{path}", target_ids::CHECKPOINT_RESTORE_ANYWAY_PREFIX);
    let (shown, path) = (path.to_owned(), path.to_owned());
    bind_target(
        widget(Checkbox::new("仍要还原", false).size(ControlSize::Small))
            .checked(move || anyway.with(|all| all.iter().any(|wanted| wanted.path == shown)))
            .on_cx(move |_, ev: &ToggleChanged, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::SetRestoreAnyway {
                    path: path.clone(),
                    anyway: ev.checked,
                }));
            }),
        target,
    )
    .into_any()
}

/// What becomes of the changes of others in something that is restored anyway.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fate {
    Lost,
    PerhapsLost,
    Moved,
}

fn fate(kept: &KeptPath) -> Fate {
    let replaces = |change: &RestoreChange| {
        matches!(
            change.kind,
            RestoreChangeKind::PutBack
                | RestoreChangeKind::Remove
                | RestoreChangeKind::MoveBack {
                    is_edited: true,
                    ..
                }
        )
    };
    match (&kept.moved_from, kept.changes.iter().any(replaces)) {
        (None, _) => Fate::Lost,
        (Some(_), true) => Fate::PerhapsLost,
        (Some(_), false) => Fate::Moved,
    }
}

/// What restoring what would stay does to the changes of others.
fn lost_text(store: Store<WorkbenchStore>) -> impl IntoView {
    let overlays = store.conversation().overlays();
    let text = move || {
        let preview = overlays.checkpoint_restore_preview().get();
        let anyway = overlays.checkpoint_restore_anyway().get();
        let mut sentences = Vec::new();
        for (reason, changes) in [
            (KeptReason::ChangedSince, "之后的改动"),
            (KeptReason::OtherConversation, "另一个会话的改动"),
            (
                KeptReason::DuringHook,
                " Hook 运行时的改动（可能包括你自己的）",
            ),
        ] {
            for fated in [Fate::Lost, Fate::PerhapsLost, Fate::Moved] {
                let chosen = preview.kept.iter().filter(|kept| {
                    kept.reason == reason
                        && fate(kept) == fated
                        && anyway.iter().any(|wanted| wanted.path == kept.path)
                });
                let paths: Vec<&str> = chosen.map(|kept| kept.path.as_str()).collect();
                if paths.is_empty() {
                    continue;
                }
                let paths = shown_names(paths.into_iter(), LOST_SHOWN);
                sentences.push(match fated {
                    Fate::Lost => format!("还原 {paths} 会去掉{changes}。"),
                    Fate::PerhapsLost => format!("还原 {paths} 可能会去掉{changes}。"),
                    Fate::Moved => format!("还原 {paths} 会把{changes}一起移回去。"),
                });
            }
        }
        sentences.join("\n")
    };
    dynamic(text, |text| {
        (!text.is_empty()).then(|| {
            widget(
                Text::new(text.clone())
                    .role(TypeRole::Hint)
                    .color(SemanticColorRole::Warning),
            )
        })
    })
}

pub(super) fn build_checkpoint_restore_dialog(
    store: Store<WorkbenchStore>,
    dialog_ref: EntityRef<Dialog>,
) -> impl IntoView {
    let overlays = store.conversation().overlays();
    let is_loading = move || overlays.checkpoint_restore_loading().get();
    // `None` until it is known what would happen.
    let preview = move || {
        let is_known = !is_loading() && overlays.checkpoint_restore_error().get().is_empty();
        is_known.then(|| overlays.checkpoint_restore_preview().get())
    };
    let loading = when(is_loading, || {
        widget(
            Stack::row(0.0)
                .gap_step(SpacingStep::Sm)
                .align(AlignSpec::Center),
        )
        .children((
            widget(
                Spinner::new("正在查看改动")
                    .label_visible(false)
                    .size(type_scale::HINT),
            ),
            muted("正在查看改动…"),
        ))
    });
    let error = when(
        move || !overlays.checkpoint_restore_error().get().is_empty(),
        move || {
            callout(tabler::ALERT_TRIANGLE, StatusTone::Danger, move || {
                overlays.checkpoint_restore_error().get()
            })
        },
    );
    let outdated = when(
        move || !is_loading() && overlays.checkpoint_restore_is_outdated().get(),
        || {
            let text = format!("{OUTDATED}。已重新查看，请再确认一次。");
            callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, text)
        },
    );
    let changes = dynamic(preview, move |preview| match preview {
        Some(preview) => body(store, preview),
        None => ().into_any(),
    });
    let anyway = move || overlays.checkpoint_restore_anyway().get();
    // Then only the messages are left.
    let restores_nothing =
        move |preview: &CheckpointPreview| preview.changes.is_empty() && anyway().is_empty();
    let nothing_chosen = move || {
        let rewinds = overlays.checkpoint_restore_rewind_conversation().get();
        preview()
            .is_some_and(|preview| restores_nothing(&preview) && !(preview.can_rewind() && rewinds))
    };
    let rewind = when(
        move || preview().is_some_and(|preview| preview.can_rewind()),
        move || {
            bind_target(
                widget(Checkbox::new("", false))
                    .bind(move |check| {
                        let is_alone = preview().is_some_and(|preview| restores_nothing(&preview));
                        check.label = String::from(if is_alone {
                            "回退之后的对话记录"
                        } else {
                            "同时回退之后的对话记录"
                        });
                        check.checked = overlays.checkpoint_restore_rewind_conversation().get();
                    })
                    .on_cx(|_, ev: &ToggleChanged, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            ConversationMsg::SetCheckpointRewindConversation(ev.checked),
                        ));
                    }),
                target_ids::CHECKPOINT_RESTORE_REWIND_CHECK,
            )
        },
    );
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
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        ConversationMsg::CloseCheckpointRestoreDialog,
                    ))
                }),
            target_ids::CHECKPOINT_RESTORE_CANCEL,
        ),
        bind_target(
            button(move || {
                let preview = preview();
                let anyway = anyway();
                let count = preview.as_ref().map_or(0, |shown| shown.count(&anyway));
                match preview {
                    Some(shown) if shown.has_folders(&anyway) => format!("还原 {count} 项"),
                    _ if count > 0 => format!("还原 {count} 个文件"),
                    Some(shown) if restores_nothing(&shown) && shown.can_rewind() => {
                        String::from("回退对话")
                    }
                    _ => String::from("还原"),
                }
            })
            .kind(ButtonKind::Primary)
            .disabled(move || preview().is_none() || nothing_chosen())
            .disabled_reason(move || reason_when(nothing_chosen(), "没有可以还原的内容"))
            .on_cx(move |_, _: &Activate, cx| {
                let turn_id = overlays.checkpoint_restore_turn_id().get_untracked();
                let rewind_conversation = overlays
                    .checkpoint_restore_rewind_conversation()
                    .get_untracked();
                if !turn_id.is_empty() {
                    cx.dispatch_program_all(DesktopMessage::from(
                        ConversationMsg::ConfirmRestoreCodeCheckpoint {
                            turn_id,
                            rewind_conversation,
                        },
                    ));
                }
            }),
            target_ids::CHECKPOINT_RESTORE_CONFIRM,
        ),
    ));
    bind_target(
        widget(Dialog::new("还原这条回答的改动？").size(DialogSize::capped(WIDTH_PX, 92.0)))
            .entity_ref(dialog_ref)
            .open(move || overlays.checkpoint_restore_open().get())
            .body(dialog_body(
                "会还原和保留的内容",
                widget(column(SpacingStep::Lg)).children((loading, error, outdated, changes)),
                (rewind, lost_text(store)),
            ))
            .footer(footer)
            .on_cx(move |_, toggled: &DialogToggled, cx| {
                if !toggled.open && overlays.checkpoint_restore_open().get_untracked() {
                    cx.dispatch_program_all(DesktopMessage::from(
                        ConversationMsg::MarkCheckpointRestoreDialogClosed,
                    ));
                }
            }),
        target_ids::CHECKPOINT_RESTORE_DIALOG,
    )
}
