mod code_hints;
mod editor;
mod lsp;
mod search;
mod tree;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use nana_ui::icons_tabler as tabler;
use nana_ui::path::display_path;
use nana_ui::runtime::view::{
    AnyView, IntoView, Signal, SplitPaneElExt, Store, StoreList, StorePath, callout, divider,
    dynamic, empty_state, host_surface, node_ref, on_mount, search_input, segmented_option, signal,
    status_badge, text_input, tree_view, use_context, when, widget,
};
use nana_ui::runtime::{
    AccessibilityRole, ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, Chip, CodeEditing,
    ContentFit, ControlSize, Entity, FileTab, FileTabEvent, FindReplaceBar, FindReplaceEvent,
    HighlightRequest, IconButton, IconGlyph, JustifySpec, LengthSpec, ListItem, ListItemRole,
    OverflowSpec, PathText, PopoverAlignment, PopoverPlacement, ScrollAxes, ScrollView,
    SegmentedOptionChosen, SelectionGesture, SelectionState, SemanticColorRole, SplitPane,
    SplitPaneModel, Stack, StatusTone, Text, TextArea, TextChanged, TextCompletion,
    TextCompletionEdit, TextDiagnosticSeverity, TextDiagnosticSpan, TextMatchSpan,
    TextSearchOptions, TextSelection, TextSubmitted, TextureSlotName, TreeNode,
    TreeSelectionRequested, TreeViewEvent, find_matches, replace_all_matches,
};
use nana_ui::theme::{
    HAIRLINE, LineRole, RadiusTier, SpacingRole, SpacingStep, TextWeight, ThemeExpr, ThemeToken,
    TypeRole, space,
};
use nana_ui::{ButtonKind, Icon, KeyInput, KeyState, SplitAxis};
use nana_ui_core::FlexWrap;

use crate::messages::{CodingMsg, DesktopMessage, PendingConfirmAction, ShellMsg};
use crate::panels::{
    PANEL_INSET_X, centered_empty_slot, compact_single_line_segmented, horizontal_scroll_strip,
    needs_project, panel_toolbar, surface_item_card,
};
use crate::pictures::Picture;
use crate::store::{
    CodeHints, FilesStoreStoreFields, LspDiagnosticRow, LspDiagnosticRowStoreFields,
    LspLocationRowStoreFields, OpenFileTabStoreFields, ShellStoreStoreFields,
    ToolsStoreStoreFields, WORKSPACE_SEARCH_PAGE_SIZE, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkspaceFileEntryRow, WorkspaceSearchHitRowStoreFields,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};
use crate::view::DesktopDispatcher;

pub(super) const WIDE_FILES_THRESHOLD_PX: u32 = 520;
pub(super) const WIDE_TREE_WIDTH_PX: f32 = 224.0;
pub(super) const COMPACT_TREE_HEIGHT_PX: f32 = 210.0;

use code_hints::{code_hints_menu, code_hints_question};
use editor::build_file_editor;
pub use lsp::{
    byte_offset_to_lsp_position, language_for_path, lsp_position_to_byte_span,
    map_lsp_diagnostics_for_file,
};
use search::build_workspace_content_search_pane;
use tree::build_file_tree;

pub fn build_files_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let tools = store.tools();
    let selection = signal(Arc::new(SelectionState::<Arc<str>>::single()));

    let toolbar = widget(panel_toolbar("工作区文件工具栏")).children((
        compact_single_line_segmented("文件侧栏视图").children((
            bind_target(
                segmented_option("文件树")
                    .selected(move || tools.files().files_sidebar_mode().get() != "search")
                    .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::SetFilesSidebarMode("tree"),
                        ));
                    }),
                target_ids::FILES_MODE_TREE,
            ),
            bind_target(
                segmented_option("内容搜索")
                    .selected(move || tools.files().files_sidebar_mode().get() == "search")
                    .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::SetFilesSidebarMode("search"),
                        ));
                    }),
                target_ids::FILES_MODE_SEARCH,
            ),
        )),
        widget(Stack::spacer()),
        bind_target(
            widget(IconButton::tool(tabler::FILE_PLUS, "新建文件").with_tooltip("新建文件"))
                .disabled(move || shell.active_project_id().get().is_empty())
                .disabled_reason(move || needs_project(store))
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        CodingMsg::ToggleNewFileForm,
                    ));
                }),
            target_ids::FILES_NEW_TOGGLE,
        ),
        bind_target(
            widget(IconButton::tool(tabler::FOLDER_PLUS, "新建文件夹").with_tooltip("新建文件夹"))
                .disabled(move || shell.active_project_id().get().is_empty())
                .disabled_reason(move || needs_project(store))
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        CodingMsg::ToggleNewDirForm,
                    ));
                }),
            target_ids::FILES_NEW_DIR_TOGGLE,
        ),
        bind_target(
            widget(IconButton::tool(tabler::REFRESH, "刷新文件").with_tooltip("刷新文件"))
                .disabled(move || shell.active_project_id().get().is_empty())
                .disabled_reason(move || needs_project(store))
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(CodingMsg::RefreshWorkspaceFiles));
                }),
            target_ids::FILES_REFRESH,
        ),
    ));

    let new_file_bar = when(
        move || tools.files().new_file_form_open().get(),
        move || {
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .align(AlignSpec::Center)
                    .padding_step(PANEL_INSET_X, SpacingStep::Sm)
                    .surface(SemanticColorRole::Subtle)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    Stack::fill_row(0.0)
                        .grow(1.0)
                        .shrink(1.0)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children(bind_target(
                    text_input()
                        .label("新建文件路径")
                        .placeholder("输入工作区相对路径（如 src/helper.rs）")
                        .model(tools.files().draft_new_file_path())
                        .on_cx(|_, _: &TextSubmitted, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                CodingMsg::CreateWorkspaceFile,
                            ));
                        }),
                    target_ids::FILES_NEW_INPUT,
                )),
                bind_target(
                    widget(
                        Button::new("创建")
                            .kind(ButtonKind::Primary)
                            .size(ControlSize::Small),
                    )
                    .disabled(move || tools.files().draft_new_file_path().get().trim().is_empty())
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::CreateWorkspaceFile,
                        ));
                    }),
                    target_ids::FILES_NEW_CREATE,
                ),
                bind_target(
                    widget(
                        Button::new("取消")
                            .kind(ButtonKind::Text)
                            .size(ControlSize::Small),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::ToggleNewFileForm,
                        ));
                    }),
                    target_ids::FILES_NEW_CANCEL,
                ),
            ))
        },
    );

    let new_dir_bar = when(
        move || tools.files().new_dir_form_open().get(),
        move || {
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .align(AlignSpec::Center)
                    .padding_step(PANEL_INSET_X, SpacingStep::Sm)
                    .surface(SemanticColorRole::Subtle)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    Stack::fill_row(0.0)
                        .grow(1.0)
                        .shrink(1.0)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children(bind_target(
                    text_input()
                        .label("新建文件夹路径")
                        .placeholder("输入工作区相对目录路径（如 src/utils）")
                        .model(tools.files().draft_new_dir_path())
                        .on_cx(|_, _: &TextSubmitted, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                CodingMsg::CreateWorkspaceDir,
                            ));
                        }),
                    target_ids::FILES_NEW_DIR_INPUT,
                )),
                bind_target(
                    widget(
                        Button::new("创建")
                            .kind(ButtonKind::Primary)
                            .size(ControlSize::Small),
                    )
                    .disabled(move || tools.files().draft_new_dir_path().get().trim().is_empty())
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::CreateWorkspaceDir,
                        ));
                    }),
                    target_ids::FILES_NEW_DIR_CREATE,
                ),
                bind_target(
                    widget(
                        Button::new("取消")
                            .kind(ButtonKind::Text)
                            .size(ControlSize::Small),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::ToggleNewDirForm,
                        ));
                    }),
                    target_ids::FILES_NEW_DIR_CANCEL,
                ),
            ))
        },
    );

    let rename_bar = when(
        move || !tools.files().rename_path_target().get().is_empty(),
        move || {
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .align(AlignSpec::Center)
                    .padding_step(PANEL_INSET_X, SpacingStep::Sm)
                    .surface(SemanticColorRole::Subtle)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    Text::new("")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Muted)
                        .truncating(),
                )
                .flex_shrink(1.0)
                .min_width(LengthSpec::Px(0.0))
                .value(move || {
                    format!(
                        "重命名：{}",
                        display_path(tools.files().rename_path_target().get(), false)
                    )
                }),
                widget(
                    Stack::fill_row(0.0)
                        .grow(1.0)
                        .shrink(1.0)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children(bind_target(
                    text_input()
                        .label("新路径名称")
                        .placeholder("输入新的工作区相对路径")
                        .model(tools.files().draft_rename_path())
                        .on_cx(|_, _: &TextSubmitted, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                CodingMsg::CommitRenameWorkspacePath,
                            ));
                        }),
                    target_ids::FILES_RENAME_INPUT,
                )),
                bind_target(
                    widget(
                        Button::new("确认重命名")
                            .kind(ButtonKind::Primary)
                            .size(ControlSize::Small),
                    )
                    .disabled(move || {
                        let draft = tools.files().draft_rename_path().get();
                        let trimmed = draft.trim();
                        trimmed.is_empty() || trimmed == tools.files().rename_path_target().get()
                    })
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::CommitRenameWorkspacePath,
                        ));
                    }),
                    target_ids::FILES_RENAME_SUBMIT,
                ),
                bind_target(
                    widget(
                        Button::new("取消")
                            .kind(ButtonKind::Text)
                            .size(ControlSize::Small),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::CancelRenameWorkspacePath,
                        ));
                    }),
                    target_ids::FILES_RENAME_CANCEL,
                ),
            ))
        },
    );

    let content_search_query = signal(String::new());
    let content = dynamic(
        move || {
            (
                shell.active_project_id().get().is_empty(),
                shell.inspector_width_px().get() >= WIDE_FILES_THRESHOLD_PX,
            )
        },
        move |(no_project, is_wide)| {
            if *no_project {
                return widget(
                    Stack::fill_column(0.0)
                        .gap_step(SpacingStep::Sm)
                        .padding_step(PANEL_INSET_X, SpacingStep::Xxxl)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children(
                    empty_state("当前项目暂无可浏览文件")
                        .message(Some(Arc::from("请先在左侧选择或打开一个项目工作区。")))
                        .compact(true),
                )
                .into_any();
            }

            let tree_pane = move || {
                let tree_el = build_file_tree(store, selection);
                let filter_header = widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Xs)
                        .padding_step(SpacingStep::Lg, SpacingStep::Sm)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    bind_target(
                        text_input()
                            .label("筛选文件")
                            .placeholder("筛选文件名或路径...")
                            .value(move || tools.files().files_tree_filter().get())
                            .on_cx(move |_, ev: &TextChanged, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::SetFilesTreeFilter(ev.value.to_string()),
                                ));
                            }),
                        target_ids::FILES_FILTER,
                    ),
                    when(
                        move || !tools.files().selected_dir_path().get().is_empty(),
                        move || {
                            widget(
                                Stack::bar(0.0)
                                    .gap_step(SpacingStep::Xs)
                                    .align(AlignSpec::Center)
                                    .padding_step(SpacingStep::Sm, SpacingStep::Xs)
                                    .surface(SemanticColorRole::Subtle)
                                    .border(SemanticColorRole::BorderSoft, HAIRLINE)
                                    .radius(RadiusTier::Sm)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
                                widget(PathText::new(""))
                                    .value(move || {
                                        Arc::<str>::from(display_path(
                                            tools.files().selected_dir_path().get(),
                                            false,
                                        ))
                                    })
                                    .flex_shrink(1.0)
                                    .min_width(LengthSpec::Px(0.0)),
                                widget(Stack::spacer()),
                                bind_target(
                                    widget(
                                        Button::new("重命名")
                                            .kind(ButtonKind::Text)
                                            .size(ControlSize::Small)
                                            .icon(tabler::PENCIL),
                                    )
                                    .on_cx(
                                        move |_, _: &Activate, cx| {
                                            let dir =
                                                tools.files().selected_dir_path().get_untracked();
                                            if !dir.is_empty() {
                                                cx.dispatch_program_all(
                                                    crate::messages::DesktopMessage::from(
                                                        CodingMsg::StartRenameWorkspacePath(dir),
                                                    ),
                                                );
                                            }
                                        },
                                    ),
                                    target_ids::FILES_DIR_RENAME,
                                ),
                                bind_target(
                                    widget(
                                        Button::new("删除")
                                            .kind(ButtonKind::Text)
                                            .size(ControlSize::Small)
                                            .icon(tabler::TRASH),
                                    )
                                    .on_cx(
                                        move |_, _: &Activate, cx| {
                                            let dir =
                                                tools.files().selected_dir_path().get_untracked();
                                            if !dir.is_empty() {
                                                cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    ShellMsg::RequestConfirm(
                                                        PendingConfirmAction::DeleteWorkspaceDir(
                                                            dir,
                                                        ),
                                                    ),
                                                ),
                                            );
                                            }
                                        },
                                    ),
                                    target_ids::FILES_DIR_DELETE,
                                ),
                            ))
                        },
                    ),
                    when(
                        move || {
                            let snap = tools.files().workspace_tree().get();
                            let q = tools.files().files_tree_filter().get();
                            !q.trim().is_empty() && snap.filter_truncated
                        },
                        move || {
                            widget(
                                Text::new("匹配结果较多，已显示前 300 项")
                                    .role(TypeRole::Hint)
                                    .color(SemanticColorRole::Muted)
                                    .truncating(),
                            )
                            .min_width(LengthSpec::Px(0.0))
                        },
                    ),
                ));

                let tree_content = widget(
                    Stack::column(0.0)
                        .width(LengthSpec::Fill)
                        .padding_step(PANEL_INSET_X, SpacingStep::Sm)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    when(
                        move || {
                            let snap = tools.files().workspace_tree().get();
                            if snap.loading_dirs.contains("") {
                                return false;
                            }
                            snap.dir_children.get("").is_none_or(|rows| rows.is_empty())
                        },
                        || {
                            empty_state("暂无工作区文件")
                                .message(Some(Arc::from(
                                    "未扫描到可展示的工作区文件，可点击右上角“新建文件”。",
                                )))
                                .compact(true)
                        },
                    ),
                    tree_el,
                    when(
                        move || {
                            let q = tools.files().files_tree_filter().get();
                            let trimmed = q.trim();
                            if trimmed.is_empty() {
                                return false;
                            }
                            let snap = tools.files().workspace_tree().get();
                            !snap.filter_loading
                                && snap.filter_query == trimmed
                                && snap.filter_entries.is_empty()
                        },
                        || {
                            empty_state("没有匹配的文件")
                                .message(Some(Arc::from("尝试调整或清空上方筛选关键词。")))
                                .compact(true)
                        },
                    ),
                ));

                widget(
                    Stack::fill_column(0.0)
                        .min_width(LengthSpec::Px(0.0))
                        .min_height(LengthSpec::Px(0.0)),
                )
                .children((
                    filter_header,
                    divider(),
                    widget(ScrollView::fill(ScrollAxes::Vertical).label("工作区文件树"))
                        .children(tree_content),
                ))
            };

            let editor_el = build_file_editor(store);
            let sidebar_pane = dynamic(
                move || tools.files().files_sidebar_mode().get() == "search",
                move |is_search| {
                    if *is_search {
                        build_workspace_content_search_pane(store, content_search_query).into_any()
                    } else {
                        tree_pane().into_any()
                    }
                },
            )
            .grow();

            if *is_wide {
                let split_model =
                    SplitPaneModel::new(SplitAxis::Horizontal, WIDE_TREE_WIDTH_PX, 160.0, 420.0);

                widget(SplitPane::new(&split_model))
                    .first(sidebar_pane)
                    .second(editor_el)
                    .into_any()
            } else {
                let split_model =
                    SplitPaneModel::new(SplitAxis::Vertical, COMPACT_TREE_HEIGHT_PX, 120.0, 420.0);

                widget(SplitPane::new(&split_model))
                    .first(sidebar_pane)
                    .second(editor_el)
                    .into_any()
            }
        },
    )
    .grow();

    widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0))).children((
        toolbar,
        new_file_bar,
        new_dir_bar,
        rename_bar,
        divider(),
        content,
    ))
}
