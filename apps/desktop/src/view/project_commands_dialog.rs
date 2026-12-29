use lilia_harness::{ProjectCommandKind, ProjectCommandRequest, visible};
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, EntityRef, IntoView, Store, StorePath, button, dynamic, tag, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Card, Dialog, DialogToggled, IconButton, JustifySpec, LengthSpec,
    ModalInitialFocus, ScrollAxes, ScrollView, SemanticColorRole, Stack, Text,
};
use nana_ui::theme::{HAIRLINE, SpacingRole, SpacingStep, TypeRole};
use nana_ui::{ButtonKind, DialogSize};

use crate::messages::{DesktopMessage, ShellMsg};
use crate::panels::project_command::{command_text, kind_label, monospace, title as name, wrapped};
use crate::panels::surface_item_card;
use crate::store::{
    ProjectCommandsPrompt, ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
};
use crate::target_ids::{self, bind_target};

const COMMANDS_MAX_HEIGHT_PX: f32 = 380.0;

fn column() -> Stack {
    Stack::column(0.0)
        .gap_step(SpacingStep::Md)
        .width(LengthSpec::Fill)
        .min_width(LengthSpec::Px(0.0))
}

/// The command whose change is all there is to ask about.
fn only_change(prompt: &ProjectCommandsPrompt) -> Option<&ProjectCommandRequest> {
    match prompt.requests.as_slice() {
        [only] if only.changed && !prompt.code_hints => Some(only),
        _ => None,
    }
}

fn title(prompt: &ProjectCommandsPrompt) -> String {
    match only_change(prompt) {
        Some(only) => format!("{} 的启动命令有改动", name(&only.command)),
        None => String::from("运行这个项目自带的命令？"),
    }
}

fn explanation(prompt: &ProjectCommandsPrompt) -> &'static str {
    match only_change(prompt) {
        Some(_) => "允许后才会运行新的命令。",
        None => "打开项目后，下面的命令会在你的电脑上自动运行。请只允许你信任的项目。",
    }
}

fn frame() -> Card {
    let mut frame = surface_item_card(SpacingStep::Xs);
    frame.style = frame
        .style
        .clone()
        .border(SemanticColorRole::Border, HAIRLINE);
    frame
}

fn heading(name: impl Into<String>, label: &'static str) -> impl IntoView {
    widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(wrapped(name, TypeRole::Body, SemanticColorRole::Text))
            .flex_shrink(1.0)
            .min_width(LengthSpec::Px(0.0)),
        widget(Stack::spacer()),
        tag(label),
    ))
}

fn code_hints_card() -> AnyView {
    widget(frame())
        .children((
            heading("代码提示", "打开代码文件时"),
            widget(wrapped(
                "运行这个项目里的构建脚本，用来显示错误和跳转到定义",
                TypeRole::Hint,
                SemanticColorRole::Muted,
            )),
        ))
        .into_any()
}

fn card(request: &ProjectCommandRequest) -> AnyView {
    let command = &request.command;
    let before = request.changed.then(|| match &request.previous {
        Some(previous) => monospace(format!("原来的命令：{previous}")),
        None => wrapped(
            "环境变量或其他设置有改动",
            TypeRole::Hint,
            SemanticColorRole::Muted,
        ),
    });
    let replaces = request.replaces.then(|| {
        let id = visible(&command.id);
        match command.kind {
            ProjectCommandKind::McpServer => format!("会代替你自己的 MCP 服务 {id}"),
            ProjectCommandKind::Hook => format!("会代替你自己的钩子 {id}"),
        }
    });
    widget(column().gap_step(SpacingStep::Sm))
        .children((
            widget(frame()).children((
                heading(name(command), kind_label(command)),
                command_text(command),
                replaces
                    .map(|text| widget(wrapped(text, TypeRole::Hint, SemanticColorRole::Warning))),
            )),
            before.map(widget),
        ))
        .into_any()
}

fn answer(allowed: bool) -> DesktopMessage {
    ShellMsg::AnswerProjectCommands(allowed).into()
}

pub(super) fn build_project_commands_dialog(
    store: Store<WorkbenchStore>,
    dialog_ref: EntityRef<Dialog>,
) -> impl IntoView {
    let prompt = store.shell().project_commands();
    let content = dynamic(
        move || prompt.get(),
        move |prompt| {
            let Some(prompt) = prompt else {
                return ().into_any();
            };
            let cards: Vec<AnyView> = (prompt.requests.iter().map(card))
                .chain(prompt.code_hints.then(code_hints_card))
                .collect();
            widget(column())
                .children((
                    widget(
                        Text::new(explanation(prompt))
                            .role(TypeRole::Body)
                            .color(SemanticColorRole::Muted),
                    ),
                    widget(
                        ScrollView::new(ScrollAxes::Vertical)
                            .label("将运行的命令")
                            .with_layout(|layout| {
                                layout.width = Some(LengthSpec::Fill);
                                layout.min_width = Some(LengthSpec::Px(0.0));
                                layout.max_height = Some(LengthSpec::Px(COMMANDS_MAX_HEIGHT_PX));
                            }),
                    )
                    .children(widget(column()).children(cards)),
                ))
                .into_any()
        },
    );
    bind_target(
        widget(
            Dialog::new("")
                .size(DialogSize::Medium)
                // Whoever is typing when it opens must not allow anything by accident.
                .initial_focus(ModalInitialFocus::Surface),
        )
        .entity_ref(dialog_ref)
        .open(move || prompt.get().is_some())
        .bind(move |dialog| {
            dialog.title = prompt.get().as_ref().map(title).unwrap_or_default().into();
        })
        .body(content)
        .close_action(widget(IconButton::tool(tabler::X, "暂不运行")).on_cx(
            |_, _: &Activate, cx| {
                cx.dispatch_program_all(answer(false));
            },
        ))
        .footer(
            widget(
                Stack::row(0.0)
                    .gap_step(SpacingRole::Buttons)
                    .justify(JustifySpec::End)
                    .align(AlignSpec::Center)
                    .width(LengthSpec::Fill),
            )
            .children((
                dynamic(
                    move || {
                        let count = |prompt: ProjectCommandsPrompt| {
                            prompt.requests.len() + usize::from(prompt.code_hints)
                        };
                        prompt.get().map_or(0, count)
                    },
                    |count| {
                        // The rest of a longer list is out of sight.
                        (*count > 1)
                            .then(|| {
                                widget(wrapped(
                                    format!("共 {count} 项"),
                                    TypeRole::Body,
                                    SemanticColorRole::Muted,
                                ))
                            })
                            .into_any()
                    },
                ),
                widget(Stack::spacer()),
                bind_target(
                    button("暂不运行")
                        .kind(ButtonKind::Ghost)
                        .on_cx(|_, _: &Activate, cx| cx.dispatch_program_all(answer(false))),
                    target_ids::PROJECT_COMMANDS_DECLINE,
                ),
                bind_target(
                    button("允许")
                        .kind(ButtonKind::Primary)
                        .on_cx(|_, _: &Activate, cx| cx.dispatch_program_all(answer(true))),
                    target_ids::PROJECT_COMMANDS_ALLOW,
                ),
            )),
        )
        .on_cx(move |_, toggled: &DialogToggled, cx| {
            if !toggled.open && prompt.get_untracked().is_some() {
                cx.dispatch_program_all(answer(false));
            }
        }),
        target_ids::PROJECT_COMMANDS_DIALOG,
    )
}
