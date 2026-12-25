use lilia_harness::RestoreChangeKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, EntityRef, IntoView, Store, StorePath, button, callout, dynamic, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Checkbox, Dialog, DialogToggled, JustifySpec, LengthSpec, Spinner, Stack,
    StatusTone, ToggleChanged,
};
use nana_ui::theme::{SpacingRole, SpacingStep, type_scale};
use nana_ui::{ButtonKind, DialogSize};

use super::path_lists::{WIDTH_PX, column, later_changes, list, moved_row, muted, path_row};
use crate::messages::{ConversationMsg, DesktopMessage};
use crate::store::{
    CheckpointPreview, ConversationOverlaysStoreStoreFields, ConversationStoreStoreFields,
    WorkbenchStore, WorkbenchStoreStoreFields,
};
use crate::target_ids::{self, bind_target};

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

fn body(preview: &CheckpointPreview) -> AnyView {
    let mut parts: Vec<AnyView> = Vec::new();
    if preview.is_done() {
        parts.push(muted("文件已经是这条回答之前的样子。"));
    } else if !preview.changes.is_empty() {
        let mut explanation = String::from("文件会回到这条回答之前的样子。");
        if preview.answers > 1 {
            explanation.push_str("之后的回答改动的文件也会一起还原。");
        }
        explanation.push_str(later_changes(preview.changed_later));
        explanation.push_str("移走的内容会留着，还原后可以撤回。");
        parts.push(muted(explanation));
        parts.push(list(
            ("会还原", preview.files()),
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
    if !preview.not_restorable.is_empty() {
        let kept = preview.not_restorable.clone();
        parts.push(list(("无法还原", kept.len()), kept, |path| {
            path_row(path, None)
        }));
        parts.push(muted("有内容无法还原，所以对话记录不会一起回退。"));
    }
    widget(column(SpacingStep::Lg)).children(parts).into_any()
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
    let changes = dynamic(preview, |preview| {
        preview.as_ref().map_or_else(|| ().into_any(), body)
    });
    let rewind = when(
        move || preview().is_some_and(|preview| preview.not_restorable.is_empty()),
        move || {
            let shown = overlays.checkpoint_restore_preview().get_untracked();
            let label = if shown.is_done() {
                "回退之后的对话记录"
            } else {
                "同时回退之后的对话记录"
            };
            bind_target(
                widget(Checkbox::new(label, false))
                    .checked(move || overlays.checkpoint_restore_rewind_conversation().get())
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
            button(move || match preview() {
                Some(preview) if preview.is_done() => String::from("回退对话"),
                Some(preview) if preview.files() > 0 => {
                    format!("还原 {} 个文件", preview.files())
                }
                _ => String::from("还原"),
            })
            .kind(ButtonKind::Primary)
            .disabled(move || {
                let rewinds = overlays.checkpoint_restore_rewind_conversation().get();
                preview().is_none_or(|preview| {
                    preview.changes.is_empty() && !(preview.is_done() && rewinds)
                })
            })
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
            .body(widget(column(SpacingStep::Lg)).children((loading, error, changes, rewind)))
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
