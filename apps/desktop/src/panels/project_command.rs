//! What a project has LiliaCode run, shown completely wherever the user can allow it.

use lilia_harness::{
    ProjectCommand, ProjectCommandDetail, ProjectCommandForm, ProjectCommandKind, visible,
};
use nana_ui::runtime::view::{AnyView, IntoView, widget};
use nana_ui::runtime::{LengthSpec, SemanticColorRole, Stack, Text};
use nana_ui::theme::{SpacingStep, TypeRole};
use nana_ui_core::OverflowWrapSpec;

use super::settings::capabilities::{hook_event_label_zh, hook_matcher_kind_label_zh};

pub(crate) fn wrapped(text: impl Into<String>, role: TypeRole, color: SemanticColorRole) -> Text {
    let mut text = Text::new(text.into()).role(role).color(color);
    text.style.layout_mut().text_ext.overflow_wrap = Some(OverflowWrapSpec::Anywhere);
    text
}

/// All of a command, however long it is.
pub(crate) fn monospace(command: String) -> Text {
    let mut text = wrapped(command, TypeRole::Hint, SemanticColorRole::Muted);
    text.style.layout_mut().text_ext.font_family = Some(String::from("monospace"));
    text
}

pub(crate) fn kind_label(command: &ProjectCommand) -> &'static str {
    match (command.kind, command.form) {
        (ProjectCommandKind::McpServer, _) => "MCP 服务",
        (ProjectCommandKind::Hook, ProjectCommandForm::Program) => "钩子",
        (ProjectCommandKind::Hook, ProjectCommandForm::Address) => "网络请求钩子",
        (ProjectCommandKind::Hook, ProjectCommandForm::Prompt) => "提示词钩子",
    }
}

pub(crate) fn title(command: &ProjectCommand) -> String {
    match command.kind {
        ProjectCommandKind::McpServer => visible(&command.id),
        ProjectCommandKind::Hook => hook_title(command),
    }
}

fn hook_title(command: &ProjectCommand) -> String {
    let event = hook_event_label_zh(&command.event);
    let Some(matcher) = &command.matcher else {
        return event.to_owned();
    };
    let what = match matcher.as_str() {
        "workspace.write_file" => Some("写入文件"),
        "workspace.edit_file" => Some("编辑文件"),
        "workspace.delete_file" => Some("删除文件"),
        "workspace.rename_path" => Some("重命名文件"),
        "workspace.create_dir" => Some("新建目录"),
        "workspace.read_file" => Some("读取文件"),
        "terminal.exec" => Some("运行命令"),
        _ => None,
    };
    let when = event.strip_prefix("工具调用");
    match (what, when) {
        (Some(what), Some(when)) => format!("{what}{when}"),
        _ => format!("{event}（{}）", visible(matcher)),
    }
}

fn detail_text(detail: &ProjectCommandDetail) -> String {
    match detail {
        ProjectCommandDetail::SignInSentTo(url) => {
            format!("会把已保存的登录信息发送到 {}", visible(url))
        }
        ProjectCommandDetail::SignInHandedOver => String::from("会把已保存的登录信息交给这个程序"),
        ProjectCommandDetail::SignInAt(url) => format!("登录地址：{}", visible(url)),
        ProjectCommandDetail::SignInRenewedAt(url) => {
            format!("换取和更新登录信息的地址：{}", visible(url))
        }
        ProjectCommandDetail::Matching(kind) => {
            format!("匹配方式：{}", hook_matcher_kind_label_zh(kind))
        }
        ProjectCommandDetail::Model(model) => format!("使用模型：{}", visible(model)),
        ProjectCommandDetail::Variables(names) => {
            let names: Vec<String> = names.iter().map(|name| visible(name)).collect();
            format!("可以发送的环境变量：{}", names.join("、"))
        }
        ProjectCommandDetail::Uses(names) => {
            format!("会用到你的环境变量：{}", names.join("、"))
        }
    }
}

/// The command and what else decides what happens.
pub(crate) fn command_text(command: &ProjectCommand) -> AnyView {
    // A line break is not drawn as one, which would let a header pass for part of another.
    let lines: Vec<AnyView> = command
        .command
        .split('\n')
        .map(|line| widget(monospace(line.to_owned())).into_any())
        .collect();
    let details: Vec<AnyView> = command
        .details
        .iter()
        .map(|detail| {
            let color = match detail {
                ProjectCommandDetail::SignInSentTo(_) | ProjectCommandDetail::SignInHandedOver => {
                    SemanticColorRole::Warning
                }
                _ => SemanticColorRole::Muted,
            };
            widget(wrapped(detail_text(detail), TypeRole::Hint, color)).into_any()
        })
        .collect();
    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        lines,
        details,
        command.unasked.then(|| {
            widget(wrapped(
                "调用这个服务的工具时不会询问你",
                TypeRole::Hint,
                SemanticColorRole::Warning,
            ))
        }),
    ))
    .into_any()
}
