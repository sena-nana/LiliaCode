use lilia_harness::{AgentCatalog, AgentListing, AgentOrigin, AgentTools};
use nana_ui::icons_tabler as tabler;
use nana_ui::path::display_path;
use nana_ui::runtime::view::{
    AnyView, CONTENT_INSET, GroupRow, IntoView, Store, StorePath, dynamic, group_row, icon,
    settings_group, tag, text, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, IconButton, JustifySpec, LengthSpec, SemanticColorRole, Stack, Text,
};
use nana_ui::theme::{SpacingRole, SpacingStep, TextWeight, TypeRole};

use crate::messages::{DesktopMessage, SettingsMsg};
use crate::panels::project_command::{monospace, wrapped};
use crate::panels::{nowrap_text, truncating_text};
use crate::store::{SettingsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields};
use crate::target_ids::{self, bind_target, bind_target_dynamic};

use super::{ghost_small_button, settings_section_column, subtle_small_button};

const TOOLS_SHOWN_FIRST: usize = 12;
/// Leaves room beside it for what the agent may do.
const NAME_WIDTH: f32 = 380.0;
const LABEL_WIDTH: f32 = 56.0;

/// Tells the agents of one catalog apart.
pub(crate) fn agent_key(agent: &AgentListing) -> String {
    match &agent.path {
        Some(path) => path.display().to_string(),
        None => agent.name.clone(),
    }
}

pub(super) fn build_agents_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    dynamic(
        move || {
            (
                settings.agent_catalog().get(),
                settings.expanded_agent().get(),
                settings.shows_all_agent_tools().get(),
            )
        },
        |(catalog, expanded, shows_all)| {
            let Some(catalog) = catalog else {
                return text("正在读取…")
                    .foreground(Some(SemanticColorRole::Muted))
                    .into_any();
            };
            let group = |title: &str, origin: AgentOrigin| {
                let mut rows: Vec<GroupRow> = catalog
                    .agents
                    .iter()
                    .filter(|agent| agent.origin == origin)
                    .map(|agent| {
                        let is_open = agent_key(agent) == *expanded;
                        group_row(agent_row(agent, is_open, *shows_all))
                    })
                    .collect();
                if rows.is_empty() && origin == AgentOrigin::User {
                    let empty = text("还没有自己的代理");
                    let empty = empty.foreground(Some(SemanticColorRole::Muted));
                    rows.push(group_row(padded_row().children(empty)));
                }
                rows.extend(unreadable_row(catalog, origin));
                (!rows.is_empty()).then(|| settings_group(Some(title.to_owned()), rows).into_any())
            };
            widget(settings_section_column())
                .children((
                    group("内置", AgentOrigin::Builtin),
                    group("我的", AgentOrigin::User),
                    group("当前项目", AgentOrigin::Project),
                ))
                .into_any()
        },
    )
}

fn padded_row() -> nana_ui::runtime::view::El<Stack> {
    widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .padding_step(CONTENT_INSET, SpacingStep::Sm)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
}

fn unreadable_row(catalog: &AgentCatalog, origin: AgentOrigin) -> Option<GroupRow> {
    let files = catalog.unreadable.iter().filter(|(of, _)| *of == origin);
    let names: Vec<String> = files
        .filter_map(|(_, path)| Some(path.file_name()?.to_string_lossy().into_owned()))
        .collect();
    if names.is_empty() {
        return None;
    }
    Some(group_row(padded_row().children((
        icon(tabler::ALERT_TRIANGLE).foreground(Some(SemanticColorRole::Warning)),
        nowrap_text(format!("有 {} 个文件没有读取成功", names.len())),
        widget(Stack::spacer()),
        widget(monospace(names.join("  "))).flex_shrink(1.0),
    ))))
}

/// Which of the agents of one name is used.
fn standing(agent: &AgentListing) -> Option<(&'static str, SemanticColorRole)> {
    let unused = |message| Some((message, SemanticColorRole::Warning));
    let used = |message| Some((message, SemanticColorRole::Accent));
    match (agent.replaced_by, agent.replaces) {
        (Some(by), _) if by == agent.origin => unused("没有使用，另一处有同名代理"),
        (Some(AgentOrigin::Project), _) => unused("没有使用，当前项目有同名代理"),
        (Some(_), _) => unused("没有使用，我的代理中有同名代理"),
        (None, Some(of)) if of == agent.origin => used("优先于另一处的同名代理"),
        (None, Some(AgentOrigin::Builtin)) => used("优先于内置的同名代理"),
        (None, Some(_)) => used("优先于我的同名代理"),
        (None, None) => None,
    }
}

fn summary(agent: &AgentListing) -> String {
    let tools = match &agent.tools {
        AgentTools::OfConversation => String::from("可使用会话允许的工具"),
        AgentTools::Named { usable, .. } => format!("可用 {} 个工具", usable.len()),
    };
    let permission = match agent.is_read_only {
        true => "只读",
        false => "权限同会话",
    };
    format!("{tools} · {permission} · {} 步", agent.max_steps)
}

fn agent_row(agent: &AgentListing, is_open: bool, shows_all: bool) -> impl IntoView {
    let key = agent_key(agent);
    let target = target_ids::agent_toggle_target_id(&key);
    let title = agent.display_name.as_ref().unwrap_or(&agent.name);
    let is_unused = agent.replaced_by.is_some();
    let title_color = match is_unused {
        true => SemanticColorRole::Muted,
        false => SemanticColorRole::Text,
    };
    let header = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .justify(JustifySpec::SpaceBetween)
            .wrap(true)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Xxs)
                .width(LengthSpec::FitContent)
                .min_width(LengthSpec::Px(0.0))
                .max_width(NAME_WIDTH),
        )
        .flex_shrink(1.0)
        .children((
            widget(
                Stack::row(0.0)
                    .gap_step(SpacingStep::Sm)
                    .align(AlignSpec::Center)
                    .wrap(true)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    Text::new(title.clone())
                        .weight(TextWeight::Medium)
                        .color(title_color)
                        .truncating(),
                )
                .flex_shrink(1.0)
                .min_width(LengthSpec::Px(0.0)),
                (agent.display_name.is_some()).then(|| widget(monospace(agent.name.clone()))),
                standing(agent)
                    .map(|(message, color)| nowrap_text(message).foreground(Some(color))),
            )),
            (!agent.description.is_empty()).then(|| {
                widget(wrapped(
                    agent.description.clone(),
                    TypeRole::Hint,
                    SemanticColorRole::Muted,
                ))
            }),
        )),
        widget(
            Stack::row(0.0)
                .gap_step(SpacingStep::Sm)
                .align(AlignSpec::Center)
                .min_width(LengthSpec::Px(0.0)),
        )
        .flex_shrink(1.0)
        .children((
            widget(Text::new(summary(agent)).color(SemanticColorRole::Muted))
                .flex_shrink(1.0)
                .min_width(LengthSpec::Px(0.0)),
            bind_target_dynamic(
                widget(match is_open {
                    true => IconButton::tool(tabler::CHEVRON_DOWN, format!("收起 {title}")),
                    false => IconButton::tool(tabler::CHEVRON_RIGHT, format!("展开 {title}")),
                })
                .flex_shrink(0.0)
                .on_cx(move |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(SettingsMsg::ToggleAgent(
                        key.clone(),
                    )));
                }),
                target,
            ),
        )),
    ));
    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Sm)
            .padding_step(CONTENT_INSET, SpacingStep::Sm)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((header, is_open.then(|| details(agent, shows_all))))
}

fn details(agent: &AgentListing, shows_all: bool) -> impl IntoView {
    let plain = |value: String| {
        widget(wrapped(value, TypeRole::Hint, SemanticColorRole::Text))
            .flex_shrink(1.0)
            .into_any()
    };
    let (tools, unusable) = match &agent.tools {
        AgentTools::OfConversation => (plain("会话允许的工具".into()), None),
        AgentTools::Named { usable, unusable } => {
            let tools = match usable.is_empty() {
                true => plain("没有".into()),
                false => tool_tags(usable, shows_all),
            };
            let unusable = (!unusable.is_empty()).then(|| tool_tags(unusable, shows_all));
            (tools, unusable)
        }
    };
    let model = agent.model.clone().unwrap_or_else(|| "同会话".into());
    let location = agent.path.as_ref().map(|path| {
        let file = path.clone();
        let shown = match agent.origin {
            // It is known which project that is.
            AgentOrigin::Project => {
                let tail: Vec<_> = path.iter().rev().take(3).collect();
                let tail: std::path::PathBuf = tail.into_iter().rev().collect();
                tail.display().to_string()
            }
            _ => display_path(path.display().to_string(), false).to_string(),
        };
        let open =
            subtle_small_button("打开文件")
                .flex_shrink(0.0)
                .on_cx(move |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(SettingsMsg::OpenAgentFile(
                        file.clone(),
                    )));
                });
        (
            widget(monospace(shown)).flex_grow(1.0).flex_shrink(1.0),
            bind_target(open, target_ids::SETTINGS_AGENT_OPEN_FILE),
        )
            .into_any()
    });
    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Sm)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        detail_row("工具", tools),
        unusable.map(|tags| detail_row("不可用", tags)),
        detail_row("模型", plain(model)),
        location.map(|location| detail_row("文件位置", location)),
    ))
}

fn detail_row(label: &'static str, value: AnyView) -> impl IntoView {
    widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        truncating_text(label)
            .foreground(Some(SemanticColorRole::Muted))
            .width(LengthSpec::Px(LABEL_WIDTH))
            .flex_shrink(0.0),
        value,
    ))
}

fn tool_tags(tools: &[String], shows_all: bool) -> AnyView {
    let shown = match shows_all {
        true => tools.len(),
        false => TOOLS_SHOWN_FIRST,
    };
    let mut tags: Vec<AnyView> = tools.iter().take(shown).map(tag).collect();
    if tools.len() > shown {
        let all = ghost_small_button("显示全部").on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::from(SettingsMsg::ShowAllAgentTools));
        });
        tags.push(bind_target(all, target_ids::SETTINGS_AGENT_ALL_TOOLS).into_any());
    }
    widget(
        Stack::row(0.0)
            .gap_step(SpacingRole::Buttons)
            .wrap(true)
            .min_width(LengthSpec::Px(0.0)),
    )
    .flex_grow(1.0)
    .flex_shrink(1.0)
    .children(tags)
    .into_any()
}
