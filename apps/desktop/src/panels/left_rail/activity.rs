use super::*;

use crate::panels::attention_mark;
use crate::store::{AttentionRow, ConversationAttention, waiting_conversation_rows};

/// Sessions across all projects that wait for the user; running and unread ones are only marked in
/// the tree below. Hidden while there are none, and while a search narrows the tree.
pub(super) fn build_activity_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let rows = computed(move || waiting_conversation_rows(store));
    when(
        move || shell.sidebar_search().get().trim().is_empty() && !rows.get().is_empty(),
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
                        .value(move || format!("{} 个会话等你处理", rows.get().len())),
                    ),
                    each(rows, |row| row.clone(), build_activity_row),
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
