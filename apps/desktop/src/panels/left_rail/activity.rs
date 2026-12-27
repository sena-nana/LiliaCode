use super::*;
use nana_ui::runtime::view::SidebarRowSlotsElExt;

use crate::messages::ProjectPageMsg;
use crate::panels::{attention_mark, truncating_text};
use crate::store::{
    AttentionRow, ConversationAttention, ReadyTaskRow, ready_task_rows, sidebar_is_filtered,
    waiting_conversation_rows,
};

const READY_ROW_HEIGHT_PX: f32 = 42.0;

/// Sessions and tasks across all projects that wait for the user; running and unread ones are only marked in
/// the tree below. Hidden while there are none, and while a search narrows the tree.
pub(super) fn build_activity_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let rows = computed(move || waiting_conversation_rows(store));
    let tasks = computed(move || ready_task_rows(store));
    let count = move || rows.with(Vec::len) + tasks.with(Vec::len);
    when(
        move || !sidebar_is_filtered(store) && count() > 0,
        move || {
            bind_target(
                widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Xxs)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    widget(
                        Stack::row(0.0)
                            .padding_step(SpacingStep::Md, SpacingStep::Xxs)
                            .width(LengthSpec::Fill)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children(
                        widget(
                            Text::new("")
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Warning)
                                .truncating(),
                        )
                        .value(move || format!("{} 项等你处理", count())),
                    ),
                    each(rows, |row| row.clone(), build_activity_row),
                    each(tasks, |row| row.clone(), build_ready_task_row),
                )),
                target_ids::SIDEBAR_ACTIVITY,
            )
        },
    )
}

fn build_activity_row(row: AttentionRow) -> impl IntoView {
    let conversation_id = row.conversation_id;
    let target = target_ids::sidebar_activity_target_id(&conversation_id);
    bind_target(
        widget(SidebarRow::new(row.title).tone(SidebarRowTone::Warning))
            .trailing(attention_mark(ConversationAttention::NeedsYou, &row.detail))
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ShellMsg::SelectConversation(conversation_id.clone()),
                ));
            }),
        target,
    )
}

fn build_ready_task_row(row: ReadyTaskRow) -> impl IntoView {
    let task_id = row.task_id;
    let target = target_ids::sidebar_activity_target_id(&task_id);
    let content = widget(
        Stack::column(0.0)
            .grow(1.0)
            .shrink(1.0)
            .width(LengthSpec::Px(0.0))
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        truncating_text(row.title.clone()),
        widget(
            Text::new("可以开始了")
                .role(TypeRole::Hint)
                .color(SemanticColorRole::Muted)
                .nowrap(true),
        ),
    ));
    let mut item = SidebarRow::new(format!("{}，可以开始了", row.title));
    item.style.layout_mut().height = Some(LengthSpec::Px(READY_ROW_HEIGHT_PX));
    bind_target(
        widget(item)
            .leading(widget(SidebarRowIcon::new(tabler::LIST)))
            .content(content)
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ProjectPageMsg::OpenTask(task_id.clone()),
                ));
            }),
        target,
    )
}
