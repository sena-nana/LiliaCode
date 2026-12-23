use super::*;

use crate::panels::attention_mark;
use crate::store::{AttentionRow, ConversationAttention, background_attention_rows};

/// Sessions across all projects that wait for the user, are running, or have an unseen reply.
/// Hidden while there are none, and while a search narrows the tree below.
pub(super) fn build_activity_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let rows = computed(move || background_attention_rows(store));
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
                                .color(SemanticColorRole::Muted)
                                .truncating(),
                        )
                        .value(move || {
                            let waiting = rows
                                .get()
                                .iter()
                                .filter(|row| row.attention == ConversationAttention::NeedsYou)
                                .count();
                            if waiting > 0 {
                                format!("{waiting} 个会话等你处理")
                            } else {
                                String::from("进行中")
                            }
                        }),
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
        widget(SidebarRow::new(row.title).tone(
            if row.attention == ConversationAttention::NeedsYou {
                SidebarRowTone::Warning
            } else {
                SidebarRowTone::Default
            },
        ))
        .trailing(attention_mark(row.attention, &row.detail))
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                ShellMsg::SelectConversation(conversation_id.clone()),
            ));
        }),
        target,
    )
}
