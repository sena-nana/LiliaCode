use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{IntoView, Store, StorePath, dynamic, when, widget};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, IconGlyph, JustifySpec, LengthSpec,
    SemanticColorRole, Stack, Text,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, SpacingStep, TextWeight, ThemeToken, TypeRole};
use nana_ui::{ButtonKind, Icon};

use crate::messages::{CodingMsg, ConversationMsg, DesktopMessage, OutputsMsg, ProjectPageMsg};
use crate::panels::{line_count, truncating_text};
use crate::store::{
    ConversationStoreStoreFields, ResultState, ShellStoreStoreFields, TimelineStoreStoreFields,
    TurnResult, TurnResultLine, WorkbenchStore, WorkbenchStoreStoreFields,
    active_conversation_capabilities, task_of_conversation, turn_ending_at,
};
use crate::target_ids::{
    bind_target, turn_result_changes_target_id, turn_result_outputs_target_id,
    turn_result_target_id, turn_result_task_target_id, turn_result_undo_target_id,
};

/// The result of the turn that ends with row `row_id`, if any.
pub(super) fn build_turn_result(
    wb: Option<Store<WorkbenchStore>>,
    row_id: String,
) -> impl IntoView {
    dynamic(
        move || {
            let conversation = wb?.conversation();
            conversation.turn_results().with(|results| {
                if results.is_empty() {
                    return None;
                }
                conversation
                    .timeline()
                    .timeline_entries()
                    .with(|rows| results.get(turn_ending_at(rows, &row_id)?).cloned())
            })
        },
        move |result| match (wb, result) {
            (Some(wb), Some(result)) => result_card(wb, result).into_any(),
            _ => widget(Stack::row(0.0)).into_any(),
        },
    )
}

fn result_card(wb: Store<WorkbenchStore>, result: &TurnResult) -> impl IntoView {
    let head = widget(spread_row()).children((
        widget(
            Text::new("本轮结果")
                .role(TypeRole::Body)
                .weight(TextWeight::Semibold)
                .nowrap(true),
        ),
        widget(
            Text::new(result.meta.clone())
                .role(TypeRole::Hint)
                .color(SemanticColorRole::Muted)
                .nowrap(true),
        ),
    ));
    let files = (result.files_changed > 0 || result.incomplete).then(|| {
        line_row(
            tabler::FILE,
            SemanticColorRole::Muted,
            match (result.incomplete, result.files_changed) {
                (false, files) => format!("修改 {files} 个文件"),
                (true, 0) => String::from("部分文件无法比较"),
                (true, files) => format!("至少修改 {files} 个文件，部分无法比较"),
            },
            Some(
                widget(Stack::row(0.0).gap_step(SpacingStep::Sm).shrink(0.0)).children((
                    line_count(
                        format!("+{}", result.added_lines),
                        SemanticColorRole::Success,
                    ),
                    line_count(
                        format!("-{}", result.removed_lines),
                        SemanticColorRole::Danger,
                    ),
                )),
            ),
        )
        .into_any()
    });
    let lines: Vec<_> = files
        .into_iter()
        .chain(result.lines.iter().map(|line| result_line(line).into_any()))
        .collect();
    let actions = {
        let has_changes = result.files_changed > 0 || result.incomplete;
        let has_outputs = has_changes || result.ran_tests || result.took_screenshot;
        let turn_id = result.turn_id.clone();
        dynamic(
            move || {
                let active = wb.shell().active_conversation_id().get();
                task_of_conversation(wb, &active).map(|task| task.id.as_str().to_owned())
            },
            move |task| {
                (has_outputs || task.is_some())
                    .then(|| actions(wb, &turn_id, has_changes, has_outputs, task.clone()))
            },
        )
    };

    let card = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Md)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .padding_step(SpacingStep::Xl, SpacingStep::Lg)
            .surface(SemanticColorRole::Surface)
            .border(SemanticColorRole::BorderSoft, HAIRLINE)
            .radius(RadiusTier::Lg),
    )
    .children((head, lines, actions));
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
    .children(bind_target(card, turn_result_target_id(&result.turn_id)))
}

fn spread_row() -> Stack {
    Stack::bar(0.0)
        .gap_step(SpacingStep::Md)
        .align(AlignSpec::Center)
        .justify(JustifySpec::SpaceBetween)
        .min_width(LengthSpec::Px(0.0))
}

fn line_row(
    icon: Icon,
    icon_role: SemanticColorRole,
    label: String,
    trailing: Option<impl IntoView>,
) -> impl IntoView {
    // A long command gives way before the result does.
    let lead = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .shrink(if trailing.is_some() { 0.0 } else { 1.0 })
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            IconGlyph::new(icon)
                .size_role(TypeRole::Body)
                .role(icon_role)
                .decorative(),
        ),
        truncating_text(label),
    ));
    widget(spread_row()).children((lead, trailing))
}

fn result_line(line: &TurnResultLine) -> impl IntoView {
    let (icon, role) = match line.state {
        ResultState::Failed => (tabler::X, SemanticColorRole::Danger),
        ResultState::Unclear => (tabler::HELP_CIRCLE, SemanticColorRole::Warning),
        ResultState::Passed => (tabler::CHECK, SemanticColorRole::Success),
        ResultState::Screenshot => (tabler::PHOTO, SemanticColorRole::Muted),
        ResultState::NotRun => (tabler::MINUS, SemanticColorRole::Muted),
        ResultState::Open => (tabler::CLOCK, SemanticColorRole::Warning),
    };
    let command = line.command.clone().map(|command| {
        let mut text = Text::new(command)
            .role(TypeRole::Hint)
            .color(SemanticColorRole::Muted)
            .truncating();
        text.style.layout_mut().text_ext.font_family = Some(String::from("monospace"));
        widget(text).flex_shrink(1.0).min_width(LengthSpec::Px(0.0))
    });
    line_row(icon, role, line.label.clone(), command)
}

fn actions(
    wb: Store<WorkbenchStore>,
    turn_id: &str,
    has_changes: bool,
    has_outputs: bool,
    task: Option<String>,
) -> impl IntoView + use<> {
    let (undoable, undone, viewed) = (turn_id.to_owned(), turn_id.to_owned(), turn_id.to_owned());
    let undo_target = turn_result_undo_target_id(turn_id);
    let view =
        |label: &'static str, target: String, open: Box<dyn Fn() -> DesktopMessage + Send>| {
            bind_target(
                widget(
                    Button::new(label)
                        .kind(ButtonKind::Primary)
                        .size(ControlSize::Small),
                )
                .on_cx(move |_, _: &Activate, cx| cx.dispatch_program_all(open())),
                target,
            )
        };
    let view_changes = has_changes.then(|| {
        let turn_id = viewed;
        let open = move || {
            let turn_id = turn_id.clone();
            CodingMsg::OpenTurnChanges { turn_id }.into()
        };
        view(
            "查看变更",
            turn_result_changes_target_id(&undone),
            Box::new(open),
        )
    });
    let view_outputs = has_outputs.then(|| {
        view(
            "查看产物",
            turn_result_outputs_target_id(&undone),
            Box::new(|| OutputsMsg::Open.into()),
        )
    });
    let view_task = task.map(|task| {
        let open = move || ProjectPageMsg::OpenTask(task.clone()).into();
        view(
            "查看任务",
            turn_result_task_target_id(&undone),
            Box::new(open),
        )
    });
    let undo = when(
        move || {
            has_changes
                && active_conversation_capabilities(wb).can_mutate_timeline
                && !super::is_active_conversation_generating(wb)
                && wb
                    .conversation()
                    .timeline()
                    .timeline_entries()
                    .with(|rows| {
                        rows.iter().any(|row| {
                            row.can_restore_checkpoint()
                                && row.checkpoint_turn_id.as_deref() == Some(undoable.as_str())
                        })
                    })
        },
        move || {
            let turn_id = undone.clone();
            let mut button = Button::new("还原本轮")
                .kind(ButtonKind::Subtle)
                .size(ControlSize::Small);
            button.style = button
                .style
                .clone()
                .border(SemanticColorRole::Border, HAIRLINE);
            bind_target(
                widget(button).on_cx(move |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        ConversationMsg::RequestRestoreCodeCheckpoint(turn_id.clone()),
                    ));
                }),
                undo_target.clone(),
            )
        },
    );
    widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .wrap(true)
            .align(AlignSpec::Center),
    )
    .children((view_changes, view_outputs, view_task, undo))
}
