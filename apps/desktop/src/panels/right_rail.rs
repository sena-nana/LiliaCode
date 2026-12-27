use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{IntoView, Store, StorePath, callout, when, widget};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, JustifySpec, LengthSpec, Stack, StatusTone,
};
use nana_ui::theme::{SpacingRole, SpacingStep};

use crate::messages::{CodingMsg, DesktopMessage};
use crate::panels::PANEL_INSET_X;
use crate::panels::{
    build_browser_view, build_diff_view, build_files_view, build_plugin_panel,
    build_subagents_view, build_terminal_view,
};
use crate::store::{
    FilesStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkbenchTab, is_dock_pane_open,
};
use crate::target_ids::{self, bind_target};

fn build_tab_body(store: Store<WorkbenchStore>, tab: WorkbenchTab) -> impl IntoView {
    match tab {
        WorkbenchTab::Diff => build_diff_view(store).into_any(),
        WorkbenchTab::Files => build_files_view(store).into_any(),
        WorkbenchTab::Terminal => build_terminal_view(store).into_any(),
        WorkbenchTab::Subagents => build_subagents_view(store).into_any(),
        WorkbenchTab::Browser => build_browser_view(store).into_any(),
        WorkbenchTab::PluginPanel => build_plugin_panel(store).into_any(),
        _ => build_diff_view(store).into_any(),
    }
}

fn build_files_close_guard_banner(store: Store<WorkbenchStore>) -> impl IntoView {
    when(
        move || store.tools().files().pending_close_panel_confirm().get(),
        move || {
            let dirty_count = store
                .tools()
                .files()
                .open_files()
                .get()
                .iter()
                .filter(|t| t.dirty)
                .count()
                .max(1);
            let actions = widget(
                Stack::row(0.0)
                    .gap_step(SpacingRole::Buttons)
                    .justify(JustifySpec::End)
                    .align(AlignSpec::Center)
                    .width(LengthSpec::Fill),
            )
            .children((
                bind_target(
                    widget(
                        Button::new("取消")
                            .kind(ButtonKind::Ghost)
                            .size(ControlSize::Small),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::CancelClosePanelConfirm,
                        ));
                    }),
                    target_ids::INSPECTOR_CLOSE_CANCEL,
                ),
                bind_target(
                    widget(
                        Button::new("不保存关闭")
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::ConfirmClosePanelDiscard,
                        ));
                    }),
                    target_ids::INSPECTOR_CLOSE_KEEP_DRAFT,
                ),
                bind_target(
                    widget(
                        Button::new("全部保存并关闭")
                            .kind(ButtonKind::Primary)
                            .size(ControlSize::Small),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::SaveAllDirtyWorkspaceFiles {
                                close_panel_after: true,
                            },
                        ));
                    }),
                    target_ids::INSPECTOR_CLOSE_SAVE_ALL,
                ),
            ));
            widget(
                Stack::row(0.0)
                    .padding_step(PANEL_INSET_X, SpacingStep::Sm)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(
                callout(
                    tabler::ALERT_TRIANGLE,
                    StatusTone::Warning,
                    format!("当前有 {dirty_count} 个未保存的文件，关闭前如何处理？"),
                )
                .actions(actions),
            )
        },
    )
}

pub fn build_dock_tool_pane(store: Store<WorkbenchStore>, tab: WorkbenchTab) -> impl IntoView {
    when(
        move || is_dock_pane_open(store, tab),
        move || {
            let banner =
                (tab == WorkbenchTab::Files).then(|| build_files_close_guard_banner(store));
            widget(
                Stack::fill_column(0.0)
                    .grow(1.0)
                    .shrink(1.0)
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0)),
            )
            .children((banner, build_tab_body(store, tab)))
        },
    )
    .grow()
}
