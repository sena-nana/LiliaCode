use lilia_harness::{StoredUndo, visible};
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{IntoView, Store, StorePath, dynamic, widget};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, IconGlyph, LengthSpec, SemanticColorRole, Stack, Text,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, SpacingStep, ThemeToken, TypeRole};

use crate::messages::{ConversationMsg, DesktopMessage};
use crate::panels::reason_when;
use crate::store::{
    ConversationStoreStoreFields, TimelineStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, active_conversation_capabilities, row_before_undo,
};
use crate::target_ids::{self, bind_target};

const MIN_HEIGHT_PX: f32 = 40.0;

/// What was undone while row `after` was the last one, or before all rows.
pub(super) fn build_undo_rows(
    store: Store<WorkbenchStore>,
    after: Option<String>,
) -> impl IntoView {
    let conversation = store.conversation();
    dynamic(
        move || {
            conversation.undos().with(|undos| {
                if undos.undos.is_empty() {
                    return Vec::new();
                }
                let last = undos.undos.last().map(|undo| undo.id.clone());
                conversation.timeline().timeline_entries().with(|rows| {
                    undos
                        .undos
                        .iter()
                        .filter(|undo| row_before_undo(rows, undo) == after.as_deref())
                        .map(|undo| (undo.clone(), last.as_ref() == Some(&undo.id)))
                        .collect()
                })
            })
        },
        move |undos: &Vec<(StoredUndo, bool)>| {
            let rows = undos
                .iter()
                .map(|(undo, is_last)| undo_row(store, undo, *is_last).into_any());
            widget(
                Stack::column(0.0)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(rows.collect::<Vec<_>>())
        },
    )
}

fn names(paths: &[String]) -> String {
    const SHOWN: usize = 2;
    let shown: Vec<String> = paths.iter().take(SHOWN).map(|path| visible(path)).collect();
    let shown = shown.join("、");
    if paths.len() > SHOWN {
        format!("{shown} 等")
    } else {
        shown
    }
}

fn message(undo: &StoredUndo) -> String {
    if !undo.not_taken_back.is_empty() {
        let left = &undo.not_taken_back;
        return format!(
            "还原已撤回一部分，{} 个没有撤回：{}",
            left.len(),
            names(left)
        );
    }
    let done = match (undo.files, undo.folders) {
        (0, 0) => String::from("已还原改动"),
        (files, 0) => format!("已还原 {files} 个文件"),
        (files, folders) => format!("已还原 {} 项", files + folders),
    };
    let is_kept = |path: &&String| !undo.later_lost.contains(path);
    let left: Vec<String> = undo.not_undone.iter().filter(is_kept).cloned().collect();
    let mut message = done;
    if !left.is_empty() {
        message.push_str(&format!("，保留 {} 个：{}", left.len(), names(&left)));
    }
    if !undo.later_lost.is_empty() {
        let lost = names(&undo.later_lost);
        message.push_str(&format!("，后来写入的内容没有找回：{lost}"));
    }
    message
}

fn notes(undo: &StoredUndo) -> Vec<String> {
    let mut notes = Vec::new();
    if !undo.not_taken_back.is_empty() {
        notes.push(String::from(
            "它们的位置上可能有了别的内容，或者不能写入。处理后可以再次撤回。",
        ));
    }
    if undo.is_rewound {
        notes.push(String::from(
            "有些回答已不在对话中。撤回只会恢复文件，不会找回它们。",
        ));
    }
    if let Some(folder) = &undo.other_folder {
        notes.push(format!(
            "这次还原在另一个文件夹中进行：{}。项目回到那个文件夹后才能撤回。",
            visible(&folder.display().to_string())
        ));
    } else if let Some(folder) = &undo.newer_in_other_folder {
        notes.push(format!(
            "之后的一次还原没有完成，它在另一个文件夹中进行：{}。项目回到那个文件夹后才能撤回。",
            visible(&folder.display().to_string())
        ));
    }
    notes
}

fn undo_row(store: Store<WorkbenchStore>, undo: &StoredUndo, is_last: bool) -> impl IntoView {
    let notes = notes(undo).into_iter().map(|note| {
        widget(
            Text::new(note)
                .role(TypeRole::Hint)
                .color(SemanticColorRole::Muted),
        )
        .into_any()
    });
    let words = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xxs)
            .grow(1.0)
            .shrink(1.0)
            .width(LengthSpec::Px(0.0))
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(Text::new(message(undo)).role(TypeRole::Body)),
        notes.collect::<Vec<_>>(),
    ));
    let undo_id = undo.id.clone();
    let can_be_taken_back =
        is_last && undo.other_folder.is_none() && undo.newer_in_other_folder.is_none();
    let take_back = can_be_taken_back.then(|| {
        let mut button = Button::new("撤回这次还原")
            .kind(ButtonKind::Subtle)
            .size(ControlSize::Small);
        button.style = button
            .style
            .clone()
            .border(SemanticColorRole::Border, HAIRLINE);
        bind_target(
            widget(button)
                .visible(move || active_conversation_capabilities(store).can_mutate_timeline)
                .disabled(move || {
                    super::is_active_conversation_running(store)
                        || store.conversation().undos().with(|undos| undos.is_busy)
                })
                .disabled_reason(move || {
                    let is_running = super::is_active_conversation_running(store);
                    reason_when(is_running, "等这一轮结束后再撤回")
                })
                .on_cx(move |_, _: &Activate, cx| {
                    let undo_id = undo_id.clone();
                    cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::TakeBackUndo {
                        undo_id,
                    }));
                }),
            target_ids::CONVERSATION_UNDO_TAKE_BACK,
        )
    });
    let row = widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Md)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(MIN_HEIGHT_PX))
            .padding_step(SpacingStep::Lg, SpacingStep::Sm)
            .surface(SemanticColorRole::Surface)
            .border(SemanticColorRole::Border, HAIRLINE)
            .radius(RadiusTier::Md),
    )
    .children((
        widget(
            IconGlyph::new(tabler::ARROW_BACK_UP)
                .size_role(TypeRole::Body)
                .role(SemanticColorRole::Muted)
                .decorative(),
        ),
        words,
        take_back,
    ));
    widget(
        Stack::column(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .with_layout(|layout| {
                let gap = Some(ThemeToken::Space(SpacingStep::Sm).into());
                layout.theme.padding_top = gap.clone();
                layout.theme.padding_bottom = gap;
            }),
    )
    .children(bind_target(
        row,
        format!("{}{}", target_ids::CONVERSATION_UNDO_ROW_PREFIX, undo.id),
    ))
}
