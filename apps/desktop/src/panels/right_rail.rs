use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StorePath, divider, dynamic, heading_row, heading_tools, status_badge, when,
    widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, ControlSize, Icon, IconButton, IconGlyph, LengthSpec, OverflowSpec,
    SemanticColorRole, Stack, StatusTone, Text,
};
use nana_ui::theme::{SpacingStep, TextWeight, TypeRole};

use crate::panels::{
    build_browser_view, build_diff_view, build_files_view, build_subagents_view,
    build_terminal_view,
};
use crate::store::{
    WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab, effective_right_panel,
};
use crate::target_ids::{self, bind_target};
use crate::view::DesktopMessage;

pub fn build_right_rail(store: Store<WorkbenchStore>) -> impl IntoView {
    let content = dynamic(
        move || effective_right_panel(store),
        move |tab| {
            let body_content = match *tab {
                WorkbenchTab::Diff => build_diff_view(store).into_any(),
                WorkbenchTab::Files => build_files_view(store).into_any(),
                WorkbenchTab::Terminal => build_terminal_view(store).into_any(),
                WorkbenchTab::Subagents => build_subagents_view(store).into_any(),
                WorkbenchTab::Browser => build_browser_view(store).into_any(),
                WorkbenchTab::Conversation | WorkbenchTab::Settings => {
                    build_diff_view(store).into_any()
                }
            };

            let body = widget(
                Stack::fill_column(0.0)
                    .shrink(1.0)
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0)),
            )
            .children(body_content);

            widget(
                Stack::fill_column(0.0)
                    .grow(1.0)
                    .shrink(1.0)
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0)),
            )
            .children((build_panel_header(store, *tab), divider(), body))
        },
    )
    .grow();

    bind_target(
        widget(
            Stack::fill_column(0.0)
                .surface(SemanticColorRole::Surface)
                .min_width(LengthSpec::Px(0.0))
                .min_height(LengthSpec::Px(0.0))
                .with_layout(|layout| {
                    layout.overflow_x = OverflowSpec::Hidden;
                    layout.overflow_y = OverflowSpec::Hidden;
                }),
        ),
        target_ids::INSPECTOR,
    )
    .children(content)
}

fn tab_title_and_icon(tab: WorkbenchTab) -> (&'static str, Icon) {
    match tab {
        WorkbenchTab::Diff => ("代码变更", tabler::FILE_DIFF),
        WorkbenchTab::Files => ("工作区文件", tabler::FILES),
        WorkbenchTab::Terminal => ("终端", tabler::TERMINAL_2),
        WorkbenchTab::Subagents => ("子代理与轨迹", tabler::CPU),
        WorkbenchTab::Browser => ("浏览器", tabler::WORLD),
        WorkbenchTab::Conversation | WorkbenchTab::Settings => ("代码变更", tabler::FILE_DIFF),
    }
}

fn panel_badge_text_and_tone(
    store: Store<WorkbenchStore>,
    tab: WorkbenchTab,
) -> Option<(String, StatusTone)> {
    match tab {
        WorkbenchTab::Diff => {
            let count = store
                .git_entries()
                .get()
                .len()
                .max(store.diff_files().get().len());
            (count > 0).then(|| (format!("{count} 项"), StatusTone::Info))
        }
        WorkbenchTab::Files => {
            let count = store.workspace_files().get().len();
            (count > 0).then(|| (format!("{count} 项"), StatusTone::Neutral))
        }
        WorkbenchTab::Terminal => {
            let count = store
                .pty_tabs()
                .get()
                .len()
                .max(store.terminal_records().get().len());
            (count > 0).then(|| (format!("{count} 项"), StatusTone::Neutral))
        }
        WorkbenchTab::Subagents => {
            let count = store.subagents().get().len();
            (count > 0).then(|| (format!("{count} 个"), StatusTone::Info))
        }
        WorkbenchTab::Browser => {
            let pending = store.browser_host_requests().get().len();
            if pending > 0 {
                Some((format!("{pending} 待确认"), StatusTone::Warning))
            } else {
                let count = store.browser_tabs().get().len();
                (count > 0).then(|| (format!("{count} 标签"), StatusTone::Neutral))
            }
        }
        WorkbenchTab::Conversation | WorkbenchTab::Settings => None,
    }
}

fn build_panel_header(store: Store<WorkbenchStore>, tab: WorkbenchTab) -> impl IntoView {
    let (title, icon) = tab_title_and_icon(tab);
    let icon_view = widget(
        IconGlyph::new(icon)
            .size_role(TypeRole::Body)
            .role(SemanticColorRole::Accent)
            .decorative(),
    );

    let title_view = widget(
        Text::new(title)
            .role(TypeRole::Body)
            .weight(TextWeight::Semibold)
            .color(SemanticColorRole::Text),
    );

    let badge = when(
        move || panel_badge_text_and_tone(store, tab).is_some(),
        move || {
            status_badge(move || {
                Arc::from(
                    panel_badge_text_and_tone(store, tab)
                        .map(|(label, _)| label)
                        .unwrap_or_default(),
                )
            })
            .tone(move || {
                panel_badge_text_and_tone(store, tab)
                    .map(|(_, tone)| tone)
                    .unwrap_or(StatusTone::Neutral)
            })
            .compact(true)
        },
    );

    let refresh_btn = matches!(tab, WorkbenchTab::Diff | WorkbenchTab::Files).then(|| {
        let (tooltip, target_id) = if tab == WorkbenchTab::Files {
            ("刷新文件", target_ids::FILES_REFRESH)
        } else {
            ("刷新变更", target_ids::DIFF_REFRESH)
        };
        bind_target(
            widget(
                IconButton::new(tabler::REFRESH, tooltip)
                    .kind(ButtonKind::Text)
                    .size(ControlSize::Small)
                    .with_tooltip(tooltip),
            ),
            target_id,
        )
        .disabled(move || store.active_project_id().get().is_empty())
        .on_cx(move |_, _: &Activate, cx| {
            let msg = if tab == WorkbenchTab::Files {
                DesktopMessage::RefreshWorkspaceFiles
            } else {
                DesktopMessage::RefreshDiff
            };
            cx.dispatch_program_all(msg);
        })
    });

    let close_btn = widget(
        IconButton::new(tabler::X, "关闭工作台")
            .kind(ButtonKind::Text)
            .size(ControlSize::Small)
            .with_tooltip("关闭工作台"),
    )
    .on_cx(|_, _: &Activate, cx| {
        cx.dispatch_program_all(DesktopMessage::CloseRightPanel);
    });

    let heading_title = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((title_view, badge));

    let tools = heading_tools((refresh_btn, close_btn)).inline();

    widget(
        Stack::row(0.0)
            .width(LengthSpec::Fill)
            .padding_step(SpacingStep::Xxl, SpacingStep::Md)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(heading_row(heading_title, tools).lead(icon_view))
}
