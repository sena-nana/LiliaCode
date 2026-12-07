use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use nana_ui::icons_tabler as tabler;
use nana_ui::path::display_path;
use nana_ui::runtime::view::{
    IntoView, Signal, Store, StoreList, StorePath, callout, divider, dynamic, empty_state,
    host_surface, node_ref, on_mount, search_input, segmented, segmented_option, signal,
    status_badge, text_input, tree_view, use_context, when, widget,
};
use nana_ui::runtime::{
    AccessibilityRole, Activate, AlignSpec, Button, Card, CodeEditing, ContentFit, ControlSize,
    Entity, FileTab, FileTabEvent, FindReplaceBar, FindReplaceEvent, HighlightRequest, IconButton,
    LengthSpec, ListItem, ListItemRole, OverflowSpec, PathText, ScrollAxes, ScrollView,
    SegmentedOptionChosen, SelectionGesture, SelectionState, SemanticColorRole, SplitPane,
    SplitPaneModel, Stack, StatusTone, Text, TextArea, TextChanged, TextCompletion,
    TextCompletionEdit, TextDiagnosticSeverity, TextDiagnosticSpan, TextMatchSpan,
    TextSearchOptions, TextSelection, TextSubmitted, TextureSlotName, Toolbar, TreeNode,
    TreeSelectionRequested, TreeViewEvent, find_matches, replace_all_matches,
};
use nana_ui::theme::{
    HAIRLINE, RadiusTier, SpacingStep, TextWeight, ThemeExpr, ThemeToken, TypeRole,
};
use nana_ui::{ButtonKind, CardKind, KeyInput, KeyState, SplitAxis};

use crate::messages::{CodingMsg, DesktopMessage, PendingConfirmAction, ShellMsg};
use crate::panels::vertical_fill_scroll;
use crate::store::{
    LspDiagnosticRow, LspDiagnosticRowStoreFields, LspLocationRowStoreFields, OpenFileTabStoreFields,
    ShellStoreStoreFields, ToolsStoreStoreFields, WORKSPACE_SEARCH_PAGE_SIZE, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkspaceFileEntryRow, WorkspaceSearchHitRowStoreFields,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};
use crate::view::DesktopDispatcher;

const WIDE_FILES_THRESHOLD_PX: u32 = 520;
const WIDE_TREE_WIDTH_PX: f32 = 224.0;
const COMPACT_TREE_HEIGHT_PX: f32 = 210.0;
const EDITOR_MIN_HEIGHT_PX: f32 = 220.0;

pub fn language_for_path(path: &str) -> Option<&'static str> {
    let ext = path.rsplit('.').next()?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some("rust"),
        "ts" | "mts" | "cts" => Some("typescript"),
        "tsx" => Some("tsx"),
        "js" | "mjs" | "cjs" => Some("javascript"),
        "jsx" => Some("jsx"),
        "py" | "pyi" => Some("python"),
        "go" => Some("go"),
        "json" => Some("json"),
        "toml" => Some("toml"),
        "yaml" | "yml" => Some("yaml"),
        "md" | "markdown" => Some("markdown"),
        "html" | "htm" => Some("html"),
        "css" => Some("css"),
        "sh" | "bash" | "zsh" => Some("bash"),
        "ps1" => Some("powershell"),
        "sql" => Some("sql"),
        "xml" => Some("xml"),
        "c" | "h" => Some("c"),
        "cpp" | "cc" | "cxx" | "hpp" => Some("cpp"),
        "java" => Some("java"),
        "kt" | "kts" => Some("kotlin"),
        _ => None,
    }
}

pub fn build_files_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let tools = store.tools();
    let expanded_dirs = signal(HashSet::<String>::new());
    let selection = signal(Arc::new(SelectionState::<Arc<str>>::single()));
    let tree_filter = signal(String::new());

    let toolbar = widget(Toolbar::new().label("工作区文件工具栏").chrome(false)).children((
        widget(PathText::new(""))
            .value(move || {
                let active_id = shell.active_project_id().get();
                if active_id.is_empty() {
                    return Arc::<str>::from("未选择项目");
                }
                let path = shell
                    .projects()
                    .get()
                    .into_iter()
                    .find(|p| p.id == active_id)
                    .map(|p| display_path(&p.workspace_path, false))
                    .filter(|p| !p.is_empty())
                    .unwrap_or_else(|| String::from("当前项目"));
                Arc::<str>::from(path)
            })
            .flex_shrink(1.0)
            .min_width(LengthSpec::Px(0.0)),
        status_badge(move || {
            let count = tools.workspace_files().len();
            Arc::from(format!("{count} 项"))
        })
        .tone(StatusTone::Neutral)
        .compact(true),
        widget(Stack::spacer()),
        bind_target(
            widget(
                Button::new("新建文件")
                    .kind(ButtonKind::Subtle)
                    .size(ControlSize::Small)
                    .icon(tabler::FILE_PLUS),
            )
            .disabled(move || shell.active_project_id().get().is_empty())
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    CodingMsg::ToggleNewFileForm,
                ));
            }),
            target_ids::FILES_NEW_TOGGLE,
        ),
        bind_target(
            widget(
                Button::new("新建文件夹")
                    .kind(ButtonKind::Subtle)
                    .size(ControlSize::Small)
                    .icon(tabler::FOLDER_PLUS),
            )
            .disabled(move || shell.active_project_id().get().is_empty())
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    CodingMsg::ToggleNewDirForm,
                ));
            }),
            target_ids::FILES_NEW_DIR_TOGGLE,
        ),
    ));

    let new_file_bar = when(
        move || tools.new_file_form_open().get(),
        move || {
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .wrap(true)
                    .align(AlignSpec::Center)
                    .padding_step(SpacingStep::Xxxl, SpacingStep::Sm)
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
                        .model(tools.draft_new_file_path())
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
                    .disabled(move || tools.draft_new_file_path().get().trim().is_empty())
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
        move || tools.new_dir_form_open().get(),
        move || {
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .wrap(true)
                    .align(AlignSpec::Center)
                    .padding_step(SpacingStep::Xxxl, SpacingStep::Sm)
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
                        .model(tools.draft_new_dir_path())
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
                    .disabled(move || tools.draft_new_dir_path().get().trim().is_empty())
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
        move || !tools.rename_path_target().get().is_empty(),
        move || {
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .wrap(true)
                    .align(AlignSpec::Center)
                    .padding_step(SpacingStep::Xxxl, SpacingStep::Sm)
                    .surface(SemanticColorRole::Subtle)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    Text::new("")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Muted),
                )
                .value(move || {
                    format!(
                        "重命名：{}",
                        display_path(tools.rename_path_target().get(), false)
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
                        .model(tools.draft_rename_path())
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
                        let draft = tools.draft_rename_path().get();
                        let trimmed = draft.trim();
                        trimmed.is_empty() || trimmed == tools.rename_path_target().get()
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
                        .padding_step(SpacingStep::Xxxl, SpacingStep::Xxxl)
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
                let tree_el = build_file_tree(store, expanded_dirs, selection, tree_filter);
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
                            .value(move || tree_filter.get())
                            .on_cx(move |_, ev: &TextChanged, _| {
                                tree_filter.set(ev.value.to_string());
                            }),
                        target_ids::FILES_FILTER,
                    ),
                    when(
                        move || !tools.selected_dir_path().get().is_empty(),
                        move || {
                            widget(
                                Stack::bar(0.0)
                                    .gap_step(SpacingStep::Xs)
                                    .wrap(true)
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
                                            tools.selected_dir_path().get(),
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
                                            let dir = tools.selected_dir_path().get_untracked();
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
                                            let dir = tools.selected_dir_path().get_untracked();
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
                        move || tools.workspace_files_truncated().get(),
                        || {
                            widget(
                                Text::new("目录项较多，已截断显示前 5000 项")
                                    .role(TypeRole::Hint)
                                    .color(SemanticColorRole::Muted),
                            )
                        },
                    ),
                ));

                let tree_content = widget(
                    Stack::column(0.0)
                        .width(LengthSpec::Fill)
                        .padding_step(SpacingStep::Xl, SpacingStep::Sm)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    when(
                        move || tools.workspace_files().is_empty(),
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
                            let q = tree_filter.get();
                            if q.trim().is_empty() {
                                return false;
                            }
                            let entries = tools.workspace_files().get();
                            let expanded = expanded_dirs.get();
                            build_workspace_tree_nodes(&entries, &expanded, &q).is_empty()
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
                    widget(vertical_fill_scroll("工作区文件树")).children(tree_content),
                ))
            };

            let editor_el = build_file_editor(store);
            let sidebar_mode_bar = widget(
                Stack::bar(0.0)
                    .padding_step(SpacingStep::Lg, SpacingStep::Xs)
                    .align(AlignSpec::Center)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(
                segmented().label("文件侧栏视图").children((
                    bind_target(
                        segmented_option("文件树")
                            .selected(move || tools.files_sidebar_mode().get() != "search")
                            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    CodingMsg::SetFilesSidebarMode("tree"),
                                ));
                            }),
                        target_ids::FILES_MODE_TREE,
                    ),
                    bind_target(
                        segmented_option("内容搜索")
                            .selected(move || tools.files_sidebar_mode().get() == "search")
                            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    CodingMsg::SetFilesSidebarMode("search"),
                                ));
                            }),
                        target_ids::FILES_MODE_SEARCH,
                    ),
                )),
            );

            let sidebar_pane = widget(
                Stack::fill_column(0.0)
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0)),
            )
            .children((
                sidebar_mode_bar,
                divider(),
                dynamic(
                    move || tools.files_sidebar_mode().get() == "search",
                    move |is_search| {
                        if *is_search {
                            build_workspace_content_search_pane(store, content_search_query)
                                .into_any()
                        } else {
                            tree_pane().into_any()
                        }
                    },
                )
                .grow(),
            ));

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

fn build_workspace_content_search_pane(
    store: Store<WorkbenchStore>,
    query_sig: Signal<String>,
) -> impl IntoView {
    let tools = store.tools();
    let dispatcher = use_context::<DesktopDispatcher>();
    let current_store_q = tools.workspace_search_query().get_untracked();
    if !current_store_q.is_empty() && query_sig.get_untracked() != current_store_q {
        query_sig.set(current_store_q);
    }

    let search_bar = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .padding_step(SpacingStep::Lg, SpacingStep::Sm)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingStep::Xs)
                .align(AlignSpec::Center)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            widget(
                Stack::fill_row(0.0)
                    .min_width(LengthSpec::Px(0.0))
                    .with_layout(|layout| {
                        layout.allow_shrink = true;
                    }),
            )
            .children(
                search_input(query_sig)
                    .node_ref(target_ids::bind_target_ref(
                        target_ids::FILES_CONTENT_SEARCH_INPUT,
                    ))
                    .placeholder("搜索工作区文件内容...")
                    .accessible_name("搜索工作区文件内容")
                    .clear_label("清空搜索")
                    .size(ControlSize::Small)
                    .on_submit(move |next| {
                        let trimmed = next.trim().to_owned();
                        if !trimmed.is_empty()
                            && let Some(ref d) = dispatcher
                        {
                            d.dispatch(
                                CodingMsg::SearchWorkspaceContent {
                                    query: trimmed,
                                    offset: 0,
                                }
                                .into(),
                            );
                        }
                    }),
            ),
            widget(
                Button::new("搜索")
                    .kind(ButtonKind::Subtle)
                    .size(ControlSize::Small)
                    .icon(tabler::SEARCH),
            )
            .disabled(move || {
                query_sig.get().trim().is_empty() || tools.workspace_search_loading().get()
            })
            .on_cx(move |_, _: &Activate, cx| {
                let q = query_sig.get_untracked().trim().to_owned();
                if !q.is_empty() {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        CodingMsg::SearchWorkspaceContent {
                            query: q,
                            offset: 0,
                        },
                    ));
                }
            }),
        )),
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingStep::Xs)
                .wrap(true)
                .align(AlignSpec::Center)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            bind_target(
                widget(Button::new("Aa 区分大小写").size(ControlSize::Small))
                    .bind(move |btn| {
                        btn.kind = if tools.workspace_search_case_sensitive().get() {
                            ButtonKind::Primary
                        } else {
                            ButtonKind::Subtle
                        };
                    })
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::ToggleWorkspaceSearchCaseSensitive,
                        ));
                    }),
                target_ids::FILES_SEARCH_CASE_TOGGLE,
            ),
            bind_target(
                widget(Button::new(".* 正则").size(ControlSize::Small))
                    .bind(move |btn| {
                        btn.kind = if tools.workspace_search_use_regex().get() {
                            ButtonKind::Primary
                        } else {
                            ButtonKind::Subtle
                        };
                    })
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::ToggleWorkspaceSearchUseRegex,
                        ));
                    }),
                target_ids::FILES_SEARCH_REGEX_TOGGLE,
            ),
            widget(
                Stack::fill_row(0.0)
                    .min_width(LengthSpec::Px(0.0))
                    .with_layout(|layout| {
                        layout.allow_shrink = true;
                    }),
            )
            .children(
                bind_target(
                    text_input()
                        .label("文件通配符过滤")
                        .placeholder("路径过滤（如 *.rs）")
                        .model(tools.workspace_search_file_glob())
                        .on_cx(move |_, _: &TextSubmitted, cx| {
                            let q = query_sig.get_untracked().trim().to_owned();
                            if !q.is_empty() {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::SearchWorkspaceContent {
                                        query: q,
                                        offset: 0,
                                    },
                                ));
                            }
                        }),
                    target_ids::FILES_SEARCH_GLOB_INPUT,
                ),
            ),
        )),
        when(
            move || tools.workspace_search_loading().get(),
            || {
                widget(
                    Text::new("正在检索工作区文件...")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Muted),
                )
            },
        ),
        when(
            move || !tools.workspace_search_error().get().trim().is_empty(),
            move || {
                callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, move || {
                    tools.workspace_search_error().get()
                })
                .quiet()
            },
        ),
        when(
            move || tools.workspace_search_skipped_files().get() > 0,
            move || {
                widget(
                    Text::new("")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Muted),
                )
                .value(move || {
                    format!(
                        "已跳过 {} 个超大文件（> 256 KiB）",
                        tools.workspace_search_skipped_files().get()
                    )
                })
            },
        ),
    ));

    let hits_body = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .padding_step(SpacingStep::Md, SpacingStep::Sm)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || {
                !tools.workspace_search_loading().get() && tools.workspace_search_hits().is_empty()
            },
            move || {
                let searched = !tools.workspace_search_query().get().trim().is_empty();
                empty_state(if searched {
                    "未找到匹配内容"
                } else {
                    "输入关键词搜索文件内容"
                })
                .message(Some(Arc::from(if searched {
                    "可尝试更换关键词或缩短查询词后重新回车搜索。"
                } else {
                    "支持跨文件全文检索，点击命中项可直接打开并跳转到对应行。"
                })))
                .compact(true)
            },
        ),
        tools
            .workspace_search_hits()
            .keyed(|hit| hit.id.clone())
            .each(move |hit| {
                let hit_id = hit.id().get_untracked();
                let hit_path = hit.path().get_untracked();
                let hit_line = hit.line().get_untracked();
                let target_id =
                    format!("{}{}", target_ids::FILES_CONTENT_SEARCH_HIT_PREFIX, hit_id);
                let title = format!("{}:{}", display_path(&hit_path, false), hit_line);
                let preview = hit.text().get_untracked();
                let context_preview = hit.context_preview().get_untracked();
                let click_path = hit_path.clone();

                bind_target(
                    widget(
                        ListItem::new(format!("{title}  {preview}"))
                            .role(ListItemRole::Button)
                            .size(ControlSize::Small)
                            .with_tooltip(format!("{title}\n{preview}")),
                    )
                    .content(
                        widget(
                            Stack::column(0.0)
                                .gap_step(SpacingStep::Xxs)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            widget(
                                Text::new(title)
                                    .role(TypeRole::Hint)
                                    .weight(TextWeight::Semibold)
                                    .color(SemanticColorRole::Accent)
                                    .truncating(),
                            )
                            .min_width(LengthSpec::Px(0.0)),
                            widget(
                                Text::new(preview)
                                    .role(TypeRole::Meta)
                                    .color(SemanticColorRole::Text)
                                    .truncating(),
                            )
                            .min_width(LengthSpec::Px(0.0)),
                            (!context_preview.trim().is_empty()).then(|| {
                                widget(
                                    Text::new(context_preview)
                                        .role(TypeRole::Hint)
                                        .color(SemanticColorRole::Muted)
                                        .truncating(),
                                )
                                .min_width(LengthSpec::Px(0.0))
                            }),
                        )),
                    )
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::OpenWorkspaceSearchHit {
                                path: click_path.clone(),
                                line: hit_line,
                            },
                        ));
                    }),
                    target_id,
                )
            }),
    ));

    let pagination_bar = when(
        move || {
            tools.workspace_search_offset().get() > 0 || tools.workspace_search_has_more().get()
        },
        move || {
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .align(AlignSpec::Center)
                    .padding_step(SpacingStep::Lg, SpacingStep::Xs)
                    .surface(SemanticColorRole::Subtle)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                bind_target(
                    widget(
                        Button::new("上一页")
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small),
                    )
                    .disabled(move || {
                        tools.workspace_search_offset().get() == 0
                            || tools.workspace_search_loading().get()
                    })
                    .on_cx(move |_, _: &Activate, cx| {
                        let prev_offset = tools
                            .workspace_search_offset()
                            .get_untracked()
                            .saturating_sub(WORKSPACE_SEARCH_PAGE_SIZE);
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::SearchWorkspaceContentPage(prev_offset),
                        ));
                    }),
                    target_ids::FILES_CONTENT_SEARCH_PREV,
                ),
                widget(Stack::spacer()),
                widget(
                    Text::new("")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Muted),
                )
                .value(move || {
                    let offset = tools.workspace_search_offset().get();
                    let count = tools.workspace_search_hits().len();
                    let page = offset / WORKSPACE_SEARCH_PAGE_SIZE + 1;
                    if count == 0 {
                        format!("第 {page} 页")
                    } else {
                        format!("第 {page} 页（{}-{}）", offset + 1, offset + count)
                    }
                }),
                widget(Stack::spacer()),
                bind_target(
                    widget(
                        Button::new("下一页")
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small),
                    )
                    .disabled(move || {
                        !tools.workspace_search_has_more().get()
                            || tools.workspace_search_loading().get()
                    })
                    .on_cx(move |_, _: &Activate, cx| {
                        let next_offset = tools
                            .workspace_search_offset()
                            .get_untracked()
                            .saturating_add(WORKSPACE_SEARCH_PAGE_SIZE);
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::SearchWorkspaceContentPage(next_offset),
                        ));
                    }),
                    target_ids::FILES_CONTENT_SEARCH_NEXT,
                ),
            ))
        },
    );

    widget(
        Stack::fill_column(0.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((
        search_bar,
        divider(),
        widget(vertical_fill_scroll("工作区内容搜索结果")).children(hits_body),
        pagination_bar,
    ))
}

fn build_file_tree(
    store: Store<WorkbenchStore>,
    expanded_dirs: Signal<HashSet<String>>,
    selection: Signal<Arc<SelectionState<Arc<str>>>>,
    tree_filter: Signal<String>,
) -> impl IntoView {
    let tools = store.tools();
    bind_target(
        tree_view()
            .label("工作区文件")
            .nodes(move || {
                let entries = tools.workspace_files().get();
                let expanded = expanded_dirs.get();
                let query = tree_filter.get();
                build_workspace_tree_nodes(&entries, &expanded, &query)
            })
            .selection(move || selection.get())
            .on(move |event: &TreeViewEvent<Arc<str>>| {
                if let TreeViewEvent::Toggle(id) = event {
                    let path = id.to_string();
                    expanded_dirs.update(|dirs| {
                        if !dirs.remove(&path) {
                            dirs.insert(path);
                        }
                    });
                }
            })
            .on_cx(move |tree, event: &TreeSelectionRequested, cx| {
                let mut next = SelectionState::clone(&selection.get_untracked());
                if event.apply_to(&mut next, &tree.nodes) {
                    selection.set(Arc::new(next));
                }
                let target_path = event.id.to_string();
                let is_dir = tools
                    .workspace_files()
                    .get_untracked()
                    .iter()
                    .find(|entry| entry.path == target_path)
                    .is_some_and(|entry| entry.is_dir);
                if is_dir {
                    if matches!(event.gesture, SelectionGesture::Press(_)) {
                        expanded_dirs.update(|dirs| {
                            if !dirs.remove(&target_path) {
                                dirs.insert(target_path.clone());
                            }
                        });
                    }
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        CodingMsg::SelectWorkspaceDir(target_path),
                    ));
                } else {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        CodingMsg::SelectWorkspaceFile(target_path),
                    ));
                }
            }),
        target_ids::FILES_TREE,
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum EditorJumpTarget {
    MatchIndex { index: usize, seq: u64 },
    LineCol { line: u32, character: u32, seq: u64 },
}

impl EditorJumpTarget {
    fn seq(&self) -> u64 {
        match *self {
            Self::MatchIndex { seq, .. } | Self::LineCol { seq, .. } => seq,
        }
    }
}

fn build_file_editor(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    let find_query = signal(String::new());
    let find_replacement = signal(String::new());
    let find_expanded = signal(false);
    let find_match_index = signal(0usize);
    let editor_jump = signal(None::<EditorJumpTarget>);
    let pending_file_jump = signal(None::<(String, u32, u32)>);
    let jump_seq = signal(0u64);
    let show_all_diagnostics = signal(false);
    let dispatcher = use_context::<DesktopDispatcher>();

    let open_tabs_strip = when(
        move || !tools.open_files().is_empty(),
        move || {
            widget(
                ScrollView::new(ScrollAxes::Horizontal)
                    .label("已打开文件标签")
                    .with_layout(|layout| {
                        layout.width = Some(LengthSpec::Fill);
                        layout.min_width = Some(LengthSpec::Px(0.0));
                        layout.flex_shrink = Some(0.0);
                    }),
            )
            .children(
                tools
                    .open_files()
                    .keyed(|tab| tab.path.clone())
                    .each(move |tab| {
                        let tab_path = tab.path().get_untracked();
                        let activate_path = tab_path.clone();
                        let close_path = tab_path.clone();
                        let active_check = tab_path.clone();
                        let base_name = tab_path
                            .rsplit('/')
                            .next()
                            .unwrap_or(tab_path.as_str())
                            .to_owned();
                        let target_id = target_ids::files_tab_target_id(&tab_path);
                        bind_target_dynamic(
                            widget(FileTab::new(base_name.clone()).close_label("关闭标签"))
                            .bind(move |ft| {
                                let dirty = tab.dirty().get();
                                let conflict = tab.conflict_detected().get();
                                let mut label = base_name.clone();
                                if dirty {
                                    label.push_str(" *");
                                }
                                if conflict {
                                    label.push_str(" !");
                                }
                                ft.label = Arc::from(label);
                                ft.selected = tools.selected_file_path().get() == active_check;
                            })
                            .on_cx(move |_, event: &FileTabEvent, cx| match event {
                                FileTabEvent::Activate => {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        CodingMsg::ActivateWorkspaceTab(activate_path.clone()),
                                    ));
                                }
                                FileTabEvent::Close => {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        CodingMsg::CloseWorkspaceTab(close_path.clone()),
                                    ));
                                }
                            }),
                            target_id,
                        )
                    })
                    .container(widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xxs)
                            .padding_step(SpacingStep::Md, SpacingStep::Xxs)
                            .align(AlignSpec::Center),
                    )),
            )
        },
    );

    let dirty_tab_confirm_banner = when(
        move || !tools.pending_close_dirty_tab().get().is_empty(),
        move || {
            let pending_path = tools.pending_close_dirty_tab().get();
            let save_path = pending_path.clone();
            let discard_path = pending_path.clone();
            let mut card = Card::new()
                .kind(CardKind::Outlined)
                .border(SemanticColorRole::Warning)
                .radius(RadiusTier::Md);
            card.style = card.style.clone().padding_step(SpacingStep::Md, SpacingStep::Sm);
            card.style.layout_mut().width = Some(LengthSpec::Fill);
            widget(card).children(
                widget(
                    Stack::bar(0.0)
                        .gap_step(SpacingStep::Xs)
                        .wrap(true)
                        .align(AlignSpec::Center),
                )
                .children((
                    widget(
                        Text::new(format!(
                            "文件 {} 有未保存的修改：",
                            display_path(&pending_path, false)
                        ))
                        .role(TypeRole::Hint)
                        .weight(TextWeight::Medium)
                        .color(SemanticColorRole::Warning),
                    ),
                    widget(Stack::spacer()),
                    bind_target(
                        widget(
                            Button::new("保存并关闭")
                                .kind(ButtonKind::Primary)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                CodingMsg::ConfirmCloseDirtyTab {
                                    path: save_path.clone(),
                                    save: true,
                                },
                            ));
                        }),
                        target_ids::FILES_DIRTY_TAB_SAVE,
                    ),
                    bind_target(
                        widget(
                            Button::new("放弃更改")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                CodingMsg::ConfirmCloseDirtyTab {
                                    path: discard_path.clone(),
                                    save: false,
                                },
                            ));
                        }),
                        target_ids::FILES_DIRTY_TAB_DISCARD,
                    ),
                    bind_target(
                        widget(
                            Button::new("取消")
                                .kind(ButtonKind::Text)
                                .size(ControlSize::Small),
                        )
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                CodingMsg::CancelCloseDirtyTab,
                            ));
                        }),
                        target_ids::FILES_DIRTY_TAB_CANCEL,
                    ),
                )),
            )
        },
    );

    let disk_conflict_banner = when(
        move || tools.selected_file_disk_conflict().get(),
        move || {
            let active = tools.selected_file_path().get();
            let reload_path = active.clone();
            let overwrite_path = active;
            let mut card = Card::new()
                .kind(CardKind::Outlined)
                .border(SemanticColorRole::Warning)
                .radius(RadiusTier::Md);
            card.style = card.style.clone().padding_step(SpacingStep::Md, SpacingStep::Sm);
            card.style.layout_mut().width = Some(LengthSpec::Fill);
            widget(card).children(
                widget(
                    Stack::bar(0.0)
                        .gap_step(SpacingStep::Xs)
                        .wrap(true)
                        .align(AlignSpec::Center),
                )
                .children((
                    widget(
                        Text::new("磁盘文件已更新：")
                            .role(TypeRole::Hint)
                            .weight(TextWeight::Semibold)
                            .color(SemanticColorRole::Warning),
                    ),
                    widget(
                        Text::new("外部修改与当前未保存草稿存在差异")
                            .role(TypeRole::Hint)
                            .color(SemanticColorRole::Muted),
                    ),
                    widget(Stack::spacer()),
                    bind_target(
                        widget(
                            Button::new("加载最新")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                CodingMsg::ResolveWorkspaceFileConflict {
                                    path: reload_path.clone(),
                                    overwrite: false,
                                },
                            ));
                        }),
                        target_ids::FILES_CONFLICT_RELOAD,
                    ),
                    bind_target(
                        widget(
                            Button::new("保留并覆盖")
                                .kind(ButtonKind::Primary)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                CodingMsg::ResolveWorkspaceFileConflict {
                                    path: overwrite_path.clone(),
                                    overwrite: true,
                                },
                            ));
                        }),
                        target_ids::FILES_CONFLICT_OVERWRITE,
                    ),
                )),
            )
        },
    );

    let body = dynamic(
        move || {
            (
                tools.selected_file_path().get(),
                tools.selected_file_readonly().get(),
                tools.selected_file_truncated().get(),
                tools.selected_file_language().get(),
                tools.selected_file_is_image().get(),
            )
        },
        move |(selected_path, readonly, truncated, language, is_image)| {
            if selected_path.is_empty() {
                return widget(
                    Stack::fill_column(0.0)
                        .gap_step(SpacingStep::Sm)
                        .padding_step(SpacingStep::Xxxl, SpacingStep::Xxxl)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children(
                    empty_state("选择左侧/上方文件开始查看或编辑")
                        .message(Some(Arc::from(
                            "点击项目文件树中的文件即可高亮查看、编辑并使用 Ctrl+S 保存。",
                        )))
                        .compact(true),
                )
                .into_any();
            }

            find_match_index.set(0);
            if let Some((target_path, line, character)) = pending_file_jump.get_untracked()
                && diagnostic_paths_match(&target_path, selected_path)
            {
                pending_file_jump.set(None);
                let seq = jump_seq.get_untracked().wrapping_add(1);
                jump_seq.set(seq);
                editor_jump.set(Some(EditorJumpTarget::LineCol {
                    line,
                    character,
                    seq,
                }));
            } else {
                editor_jump.set(None);
            }

            let delete_target = selected_path.clone();
            let rename_target = selected_path.clone();
            let reveal_target = selected_path.clone();
            let lsp_def_path = selected_path.clone();
            let lsp_hover_path = selected_path.clone();
            let lsp_refs_path = selected_path.clone();
            let lsp_diag_path = selected_path.clone();
            let editor_ref = node_ref();
            let lang_label = language.clone();
            let can_lsp = !*is_image && !*truncated;

            let editor_header = widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .wrap(true)
                    .align(AlignSpec::Center)
                    .padding_step(SpacingStep::Xxxl, SpacingStep::Lg)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(PathText::new(display_path(selected_path, false)))
                    .flex_shrink(1.0)
                    .min_width(LengthSpec::Px(0.0)),
                (!lang_label.is_empty()).then(|| {
                    status_badge(Arc::<str>::from(lang_label))
                        .tone(StatusTone::Neutral)
                        .compact(true)
                }),
                bind_target(
                    status_badge(move || Arc::<str>::from(tools.lsp_status_label().get()))
                        .tone(move || {
                            let s = tools.lsp_status_label().get();
                            if s.contains("已连接") {
                                StatusTone::Success
                            } else if s.contains("就绪") {
                                StatusTone::Info
                            } else {
                                StatusTone::Neutral
                            }
                        })
                        .compact(true),
                    target_ids::FILES_LSP_STATUS,
                ),
                when(
                    move || tools.selected_file_dirty().get(),
                    || {
                        status_badge("未保存")
                            .tone(StatusTone::Warning)
                            .compact(true)
                    },
                ),
                when(
                    move || tools.selected_file_truncated().get(),
                    || {
                        status_badge("只读（文件过大已截断）")
                            .tone(StatusTone::Warning)
                            .compact(true)
                    },
                ),
                widget(Stack::spacer()),
                can_lsp.then(|| {
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xxs)
                            .wrap(true)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        bind_target(
                            widget(
                                Button::new("定义 F12")
                                    .kind(ButtonKind::Text)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::LspGotoDefinition {
                                        path: lsp_def_path.clone(),
                                        cursor: None,
                                    },
                                ));
                            }),
                            target_ids::FILES_LSP_DEFINITION,
                        ),
                        bind_target(
                            widget(
                                Button::new("悬停")
                                    .kind(ButtonKind::Text)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(CodingMsg::LspHover {
                                    path: lsp_hover_path.clone(),
                                    cursor: None,
                                }));
                            }),
                            target_ids::FILES_LSP_HOVER,
                        ),
                        bind_target(
                            widget(
                                Button::new("引用")
                                    .kind(ButtonKind::Text)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::LspFindReferences {
                                        path: lsp_refs_path.clone(),
                                        cursor: None,
                                    },
                                ));
                            }),
                            target_ids::FILES_LSP_REFERENCES,
                        ),
                        bind_target(
                            widget(
                                Button::new("刷新诊断")
                                    .kind(ButtonKind::Text)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::LspRefreshDiagnostics(lsp_diag_path.clone()),
                                ));
                            }),
                            target_ids::FILES_LSP_REFRESH_DIAGS,
                        ),
                    ))
                }),
                widget(
                    Stack::bar(0.0)
                        .gap_step(SpacingStep::Xs)
                        .wrap(true)
                        .align(AlignSpec::Center)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    (!*readonly && !*truncated).then(|| {
                        bind_target(
                            widget(
                                Button::new("保存")
                                    .kind(ButtonKind::Primary)
                                    .size(ControlSize::Small)
                                    .icon(tabler::DEVICE_FLOPPY),
                            )
                            .disabled(move || !tools.selected_file_dirty().get())
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    CodingMsg::SaveWorkspaceFile,
                                ));
                            }),
                            target_ids::FILES_SAVE,
                        )
                    }),
                    bind_target(
                        widget(
                            Button::new("在文件管理器中显示")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small)
                                .icon(tabler::FOLDER_OPEN),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                CodingMsg::RevealInFileManager(reveal_target.clone()),
                            ));
                        }),
                        target_ids::FILES_REVEAL_IN_FM,
                    ),
                    bind_target_dynamic(
                        widget(
                            Button::new("重命名")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small)
                                .icon(tabler::PENCIL),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                CodingMsg::StartRenameWorkspacePath(rename_target.clone()),
                            ));
                        }),
                        String::from("lilia.files.rename"),
                    ),
                    bind_target(
                        widget(
                            Button::new("删除")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small)
                                .icon(tabler::TRASH),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ShellMsg::RequestConfirm(PendingConfirmAction::DeleteWorkspaceFile(
                                    delete_target.clone(),
                                )),
                            ));
                        }),
                        target_ids::FILES_DELETE,
                    ),
                )),
            ));

            let ext = selected_path.rsplit('.').next().unwrap_or("");
            let code_editing = CodeEditing::for_extension(ext);
            let outline_strip = when(
                move || !tools.selected_file_outline().is_empty(),
                move || {
                    let outline_items = tools.selected_file_outline().get();
                    let outline_path = tools.selected_file_path().get_untracked();
                    let chips: Vec<_> = outline_items
                        .into_iter()
                        .take(16)
                        .map(|sym| {
                            let jump_path = outline_path.clone();
                            let jump_line = sym.line;
                            let chip_label = format!("{} · {}", sym.name, sym.line);
                            widget(
                                Button::new(chip_label)
                                    .kind(ButtonKind::Text)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::OpenWorkspaceFileAt {
                                        path: jump_path.clone(),
                                        line: jump_line,
                                        character: 1,
                                    },
                                ));
                            })
                        })
                        .collect();
                    widget(
                        Stack::row(0.0)
                            .gap_step(SpacingStep::Xxs)
                            .wrap(true)
                            .padding_step(SpacingStep::Sm, SpacingStep::Xxs)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children(chips)
                },
            );
            let content_body = if *is_image {
                let image_view = when(
                    move || !tools.selected_file_image_slot().get().is_empty(),
                    move || {
                        bind_target(
                            host_surface(move || {
                                TextureSlotName::from(tools.selected_file_image_slot().get())
                            })
                            .fit(ContentFit::Contain)
                            .texture_size(move || tools.selected_file_image_size().get())
                            .accessibility_role(AccessibilityRole::Region)
                            .label(Some(Arc::from("工作区图片预览")))
                            .width(LengthSpec::Fill)
                            .height(LengthSpec::Fill)
                            .min_width(LengthSpec::Px(0.0))
                            .min_height(LengthSpec::Px(EDITOR_MIN_HEIGHT_PX)),
                            target_ids::FILES_IMAGE_PREVIEW,
                        )
                    },
                );
                let dim_caption = widget(
                    Text::new("")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Muted),
                )
                .value(move || match tools.selected_file_image_size().get() {
                    Some([w, h]) => format!("图片尺寸：{w} × {h} 像素"),
                    None => String::from("正在解码图片..."),
                });
                widget(
                    Stack::fill_column(0.0)
                        .gap_step(SpacingStep::Sm)
                        .padding_step(SpacingStep::Xl, SpacingStep::Lg)
                        .min_width(LengthSpec::Px(0.0))
                        .min_height(LengthSpec::Px(0.0)),
                )
                .children((
                    widget(
                        Stack::fill_column(0.0)
                            .surface(SemanticColorRole::Subtle)
                            .border(SemanticColorRole::Border, HAIRLINE)
                            .radius(RadiusTier::Md)
                            .min_width(LengthSpec::Px(0.0))
                            .min_height(LengthSpec::Px(EDITOR_MIN_HEIGHT_PX))
                            .with_layout(|layout| {
                                layout.overflow_x = OverflowSpec::Hidden;
                                layout.overflow_y = OverflowSpec::Hidden;
                            }),
                    )
                    .children(image_view),
                    dim_caption,
                ))
                .into_any()
            } else {
                let is_readonly = *readonly || *truncated;
                let mut editor = TextArea::new(tools.selected_file_content().get_untracked())
                    .accessible_name(if is_readonly {
                        "文件内容只读预览"
                    } else {
                        "文件内容编辑器"
                    })
                    .read_only(is_readonly)
                    .line_numbers(true)
                    .code_editor(true)
                    .code_editing(Some(code_editing))
                    .occurrence_highlight(true);
                if !language.is_empty() {
                    editor.highlight = Some(HighlightRequest::highlight(language.as_str()));
                }
                {
                    let layout = editor.style.layout_mut();
                    layout.width = Some(LengthSpec::Fill);
                    layout.height = Some(LengthSpec::Fill);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.min_height = Some(LengthSpec::Px(EDITOR_MIN_HEIGHT_PX));
                    layout.flex_grow = Some(1.0);
                    layout.flex_shrink = Some(1.0);
                    layout.text_ext.font_family = Some(String::from("monospace"));
                }

                let mut last_find_open_seq = tools.files_find_open_seq().get_untracked();
                let find_bar = bind_target(
                    widget(FindReplaceBar::new().read_only(is_readonly))
                        .bind(move |bar| {
                            let next_open_seq = tools.files_find_open_seq().get();
                            if next_open_seq != last_find_open_seq {
                                last_find_open_seq = next_open_seq;
                                find_expanded.set(true);
                            }
                            let query = find_query.get();
                            let replacement = find_replacement.get();
                            let expanded = find_expanded.get();
                            let current_idx = find_match_index.get();
                            bar.read_only = is_readonly;
                            bar.expanded = expanded;
                            bar.query = query.clone();
                            bar.replacement = replacement;
                            bar.feedback = if !expanded || query.is_empty() {
                                Arc::from("")
                            } else {
                                let count = tools.selected_file_content().with(|content| {
                                    find_matches(content, &query, TextSearchOptions::default()).len()
                                });
                                if count == 0 {
                                    Arc::from("无匹配")
                                } else {
                                    Arc::from(format!(
                                        "第 {} / {} 处",
                                        current_idx.min(count - 1) + 1,
                                        count
                                    ))
                                }
                            };
                        })
                        .on_cx(move |_, event: &FindReplaceEvent, cx| match event {
                            FindReplaceEvent::Expanded(open) => {
                                find_expanded.set(*open);
                            }
                            FindReplaceEvent::QueryChanged(q) => {
                                find_query.set(q.clone());
                                find_match_index.set(0);
                                if !q.is_empty() {
                                    let seq = jump_seq.get_untracked().wrapping_add(1);
                                    jump_seq.set(seq);
                                    editor_jump
                                        .set(Some(EditorJumpTarget::MatchIndex { index: 0, seq }));
                                }
                            }
                            FindReplaceEvent::ReplacementChanged(r) => {
                                find_replacement.set(r.clone());
                            }
                            FindReplaceEvent::Next | FindReplaceEvent::Previous => {
                                let query = find_query.get_untracked();
                                if query.is_empty() {
                                    return;
                                }
                                let forward = matches!(event, FindReplaceEvent::Next);
                                let count = tools.selected_file_content().with(|content| {
                                    find_matches(content, &query, TextSearchOptions::default()).len()
                                });
                                if count == 0 {
                                    return;
                                }
                                let cur = find_match_index.get_untracked().min(count - 1);
                                let next_idx = if forward {
                                    (cur + 1) % count
                                } else if cur == 0 {
                                    count - 1
                                } else {
                                    cur - 1
                                };
                                find_match_index.set(next_idx);
                                let seq = jump_seq.get_untracked().wrapping_add(1);
                                jump_seq.set(seq);
                                editor_jump.set(Some(EditorJumpTarget::MatchIndex {
                                    index: next_idx,
                                    seq,
                                }));
                            }
                            FindReplaceEvent::Replace => {
                                if is_readonly {
                                    return;
                                }
                                let query = find_query.get_untracked();
                                if query.is_empty() {
                                    return;
                                }
                                let replacement = find_replacement.get_untracked();
                                let replaced = tools.selected_file_content().with(|content| {
                                    let matches =
                                        find_matches(content, &query, TextSearchOptions::default());
                                    if matches.is_empty() {
                                        return None;
                                    }
                                    let cur =
                                        find_match_index.get_untracked().min(matches.len() - 1);
                                    let m = &matches[cur];
                                    let mut next = String::with_capacity(
                                        content.len() - (m.end - m.start) + replacement.len(),
                                    );
                                    next.push_str(&content[..m.start]);
                                    next.push_str(&replacement);
                                    next.push_str(&content[m.end..]);
                                    let next_count =
                                        find_matches(&next, &query, TextSearchOptions::default())
                                            .len();
                                    let next_idx = if next_count == 0 {
                                        0
                                    } else {
                                        cur.min(next_count - 1)
                                    };
                                    Some((next, next_idx, next_count > 0))
                                });
                                if let Some((next_content, next_idx, has_more)) = replaced {
                                    find_match_index.set(next_idx);
                                    if has_more {
                                        let seq = jump_seq.get_untracked().wrapping_add(1);
                                        jump_seq.set(seq);
                                        editor_jump.set(Some(EditorJumpTarget::MatchIndex {
                                            index: next_idx,
                                            seq,
                                        }));
                                    }
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        CodingMsg::ReplaceSelectedFileContent(next_content),
                                    ));
                                }
                            }
                            FindReplaceEvent::ReplaceAll => {
                                if is_readonly {
                                    return;
                                }
                                let query = find_query.get_untracked();
                                if query.is_empty() {
                                    return;
                                }
                                let replacement = find_replacement.get_untracked();
                                let replaced = tools.selected_file_content().with(|content| {
                                    let (next, count) = replace_all_matches(
                                        content,
                                        &query,
                                        &replacement,
                                        TextSearchOptions::default(),
                                    );
                                    (count > 0).then_some(next)
                                });
                                if let Some(next_content) = replaced {
                                    find_match_index.set(0);
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        CodingMsg::ReplaceSelectedFileContent(next_content),
                                    ));
                                }
                            }
                        }),
                    target_ids::FILES_FIND_REPLACE,
                );

                let diag_path = selected_path.clone();
                let mut last_jump_seq = 0u64;
                let mut last_store_jump_seq = 0u64;
                let bind_editor_state = move |ta: &mut TextArea| {
                    tools.selected_file_content().with(|_| ());
                    let next_diags = tools.lsp_diagnostics().with(|rows| {
                        map_lsp_diagnostics_for_file(&diag_path, ta.state.value.as_ref(), rows)
                    });
                    if ta.diagnostics.as_ref() != next_diags.as_ref() {
                        ta.diagnostics = next_diags;
                    }
                    let next_completions: Arc<[TextCompletion]> =
                        if tools.lsp_completions_path().get() == diag_path {
                            let caret = ta.state.selection.focus.min(ta.state.value.len());
                            let source = Arc::<str>::from(ta.state.value.as_str());
                            let word_start = source[..caret]
                                .char_indices()
                                .rev()
                                .take_while(|&(_, ch)| ch.is_alphanumeric() || ch == '_')
                                .last()
                                .map(|(idx, _)| idx)
                                .unwrap_or(caret);
                            let items: Vec<TextCompletion> = tools
                                .lsp_completions()
                                .get()
                                .into_iter()
                                .map(|opt| {
                                    let insert = if opt.insert_text.is_empty() {
                                        opt.label.clone()
                                    } else {
                                        opt.insert_text.clone()
                                    };
                                    let mut c = TextCompletion::new(opt.label, opt.kind);
                                    c.detail = opt.detail;
                                    c.edit = Some(TextCompletionEdit {
                                        snippet: None,
                                        variables: Default::default(),
                                        source: Arc::clone(&source),
                                        caret,
                                        range: word_start..caret,
                                        text: insert,
                                        additional: Vec::new(),
                                        stops: Vec::new(),
                                    });
                                    c
                                })
                                .collect();
                            Arc::from(items)
                        } else {
                            Arc::from([])
                        };
                    if ta.completions.len() != next_completions.len()
                        || !next_completions.is_empty()
                    {
                        ta.completions = next_completions;
                    }

                    let query = find_query.get();
                    let expanded = find_expanded.get();
                    let active_idx = find_match_index.get();
                    let next_matches: Arc<[TextMatchSpan]> = if expanded && !query.is_empty() {
                        let matches = find_matches(
                            ta.state.value.as_ref(),
                            &query,
                            TextSearchOptions::default(),
                        );
                        let clamped_idx = if matches.is_empty() {
                            0
                        } else {
                            active_idx.min(matches.len() - 1)
                        };
                        let spans: Vec<TextMatchSpan> = matches
                            .into_iter()
                            .enumerate()
                            .map(|(i, range)| {
                                let span = TextMatchSpan::new(range.start, range.end - range.start);
                                if i == clamped_idx {
                                    span.current()
                                } else {
                                    span
                                }
                            })
                            .collect();
                        Arc::from(spans)
                    } else {
                        Arc::from([])
                    };
                    if ta.match_spans.as_ref() != next_matches.as_ref() {
                        ta.match_spans = next_matches;
                    }

                    if let Some(target) = editor_jump.get()
                        && target.seq() != last_jump_seq
                    {
                        last_jump_seq = target.seq();
                        let text = ta.state.value.as_ref();
                        let selection = match target {
                            EditorJumpTarget::MatchIndex { index, .. } => {
                                let matches =
                                    find_matches(text, &query, TextSearchOptions::default());
                                matches
                                    .get(index)
                                    .map(|r| TextSelection::new(r.start, r.end))
                            }
                            EditorJumpTarget::LineCol {
                                line, character, ..
                            } => {
                                let (offset, len) = lsp_position_to_byte_span(text, line, character);
                                Some(TextSelection::new(offset, offset.saturating_add(len)))
                            }
                        };
                        if let Some(sel) = selection {
                            ta.state.selection = sel;
                            ta.state.normalize_selections();
                        }
                    }

                    if let Some((jump_path, line, col, seq)) = tools.pending_editor_jump().get()
                        && seq != last_store_jump_seq
                        && diagnostic_paths_match(&jump_path, &diag_path)
                    {
                        last_store_jump_seq = seq;
                        let text = ta.state.value.as_ref();
                        let (offset, len) = lsp_position_to_byte_span(text, line, col);
                        ta.state.selection = TextSelection::new(offset, offset.saturating_add(len));
                        ta.state.normalize_selections();
                    }
                };

                let key_editor_ref = editor_ref;
                let key_dispatcher = dispatcher.clone();
                let key_path = selected_path.clone();
                on_mount(move |cx| {
                    let Some(id) = key_editor_ref.get_untracked() else {
                        return;
                    };
                    let entity = Entity::<TextArea>::from_stable_id(id);
                    let _ = cx.on_view_key(entity, move |ta, key: &KeyInput| {
                        if key.state == KeyState::Pressed {
                            let logical = key.logical.0.as_ref();
                            if logical == "F12" {
                                let offset = ta.state.selection.focus.min(ta.state.value.len());
                                let (line, character) =
                                    byte_offset_to_lsp_position(ta.state.value.as_ref(), offset);
                                if let Some(ref d) = key_dispatcher {
                                    d.dispatch(
                                        CodingMsg::LspGotoDefinition {
                                            path: key_path.clone(),
                                            cursor: Some((line, character)),
                                        }
                                        .into(),
                                    );
                                    return true;
                                }
                            } else if (key.modifiers.control || key.modifiers.meta)
                                && (logical == " " || logical.eq_ignore_ascii_case("space"))
                            {
                                let offset = ta.state.selection.focus.min(ta.state.value.len());
                                let (line, character) =
                                    byte_offset_to_lsp_position(ta.state.value.as_ref(), offset);
                                if let Some(ref d) = key_dispatcher {
                                    d.dispatch(
                                        CodingMsg::LspRequestCompletion {
                                            path: key_path.clone(),
                                            cursor: Some((line, character)),
                                        }
                                        .into(),
                                    );
                                    return true;
                                }
                            }
                        }
                        false
                    });
                });

                let editor_el = if is_readonly {
                    bind_target(
                        widget(editor)
                            .node_ref(editor_ref)
                            .value(tools.selected_file_content())
                            .bind(bind_editor_state),
                        target_ids::FILES_EDITOR,
                    )
                    .into_any()
                } else {
                    bind_target(
                        widget(editor)
                            .node_ref(editor_ref)
                            .model(tools.selected_file_content())
                            .bind(bind_editor_state)
                            .on_cx(|_, _: &TextChanged, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    CodingMsg::MarkWorkspaceFileDirty,
                                ));
                            }),
                        target_ids::FILES_EDITOR,
                    )
                    .into_any()
                };

                let hover_bar = when(
                    move || !tools.lsp_hover_contents().get().trim().is_empty(),
                    move || {
                        let mut card = Card::new()
                            .kind(CardKind::Outlined)
                            .border(SemanticColorRole::Border)
                            .radius(RadiusTier::Md);
                        card.style = card.style.clone().padding_step(SpacingStep::Md, SpacingStep::Sm);
                        card.style.layout_mut().width = Some(LengthSpec::Fill);
                        widget(card).children(
                            widget(Stack::column(0.0).gap_step(SpacingStep::Xxs).width(LengthSpec::Fill))
                                .children((
                                    widget(
                                        Stack::bar(0.0)
                                            .gap_step(SpacingStep::Xs)
                                            .align(AlignSpec::Center)
                                            .min_width(LengthSpec::Px(0.0)),
                                    )
                                    .children((
                                        widget(
                                            Text::new("")
                                                .role(TypeRole::Hint)
                                                .weight(TextWeight::Semibold)
                                                .color(SemanticColorRole::Accent)
                                                .truncating(),
                                        )
                                        .flex_shrink(1.0)
                                        .min_width(LengthSpec::Px(0.0))
                                        .value(move || {
                                            format!("符号说明 · {}", tools.lsp_hover_location().get())
                                        }),
                                        widget(Stack::spacer()),
                                        widget(
                                            IconButton::tool(tabler::X, "关闭悬停说明")
                                                .kind(ButtonKind::Text),
                                        )
                                        .on_cx(|_, _: &Activate, cx| {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                CodingMsg::ClearLspHover,
                                            ));
                                        }),
                                    )),
                                    widget(
                                        ScrollView::new(ScrollAxes::Vertical)
                                            .label("悬停文档内容")
                                            .with_layout(|layout| {
                                                layout.width = Some(LengthSpec::Fill);
                                                layout.theme.max_height = Some(
                                                    ThemeExpr::from(ThemeToken::Control(
                                                        ControlSize::Large,
                                                    ))
                                                    .scaled(5.0),
                                                );
                                            }),
                                    )
                                    .children(
                                        widget(
                                            Text::new("")
                                                .role(TypeRole::Meta)
                                                .color(SemanticColorRole::Text)
                                                .width(LengthSpec::Fill),
                                        )
                                        .value(move || tools.lsp_hover_contents().get()),
                                    ),
                                )),
                        )
                    },
                );

                let refs_section = when(
                    move || !tools.lsp_references().is_empty(),
                    move || {
                        let mut card = Card::new()
                            .kind(CardKind::Outlined)
                            .border(SemanticColorRole::Border)
                            .radius(RadiusTier::Md);
                        card.style = card.style.clone().padding_step(SpacingStep::Md, SpacingStep::Sm);
                        card.style.layout_mut().width = Some(LengthSpec::Fill);
                        widget(card).children(
                            widget(Stack::column(0.0).gap_step(SpacingStep::Xs).width(LengthSpec::Fill))
                                .children((
                                    widget(
                                        Stack::bar(0.0)
                                            .gap_step(SpacingStep::Xs)
                                            .align(AlignSpec::Center)
                                            .min_width(LengthSpec::Px(0.0)),
                                    )
                                    .children((
                                        widget(
                                            Text::new("")
                                                .role(TypeRole::Hint)
                                                .weight(TextWeight::Semibold)
                                                .color(SemanticColorRole::Text)
                                                .truncating(),
                                        )
                                        .flex_shrink(1.0)
                                        .min_width(LengthSpec::Px(0.0))
                                        .value(move || tools.lsp_references_query().get()),
                                        widget(Stack::spacer()),
                                        widget(
                                            IconButton::tool(tabler::X, "关闭引用列表")
                                                .kind(ButtonKind::Text),
                                        )
                                        .on_cx(|_, _: &Activate, cx| {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                CodingMsg::ClearLspReferences,
                                            ));
                                        }),
                                    )),
                                    widget(
                                        ScrollView::new(ScrollAxes::Vertical)
                                            .label("符号引用列表")
                                            .with_layout(|layout| {
                                                layout.width = Some(LengthSpec::Fill);
                                                layout.theme.max_height = Some(
                                                    ThemeExpr::from(ThemeToken::Control(
                                                        ControlSize::Large,
                                                    ))
                                                    .scaled(4.0),
                                                );
                                            }),
                                    )
                                    .children(
                                        tools
                                            .lsp_references()
                                            .keyed(|loc| {
                                                format!(
                                                    "{}:{}:{}",
                                                    loc.path, loc.line, loc.character
                                                )
                                            })
                                            .each(move |loc| {
                                                let path = loc.path().get_untracked();
                                                let line = loc.line().get_untracked();
                                                let character = loc.character().get_untracked();
                                                let preview = loc.preview().get_untracked();
                                                let tid = format!(
                                                    "{}{preview}",
                                                    target_ids::FILES_LSP_REF_PREFIX
                                                );
                                                bind_target_dynamic(
                                                    widget(
                                                        ListItem::new(preview)
                                                            .role(ListItemRole::Button)
                                                            .size(ControlSize::Small),
                                                    )
                                                    .on_cx(move |_, _: &Activate, cx| {
                                                        cx.dispatch_program_all(
                                                            DesktopMessage::from(
                                                                CodingMsg::OpenWorkspaceFileAt {
                                                                    path: path.clone(),
                                                                    line: line.saturating_add(1),
                                                                    character: character
                                                                        .saturating_add(1),
                                                                },
                                                            ),
                                                        );
                                                    }),
                                                    tid,
                                                )
                                            })
                                            .container(widget(
                                                Stack::column(0.0).gap_step(SpacingStep::Xxs),
                                            )),
                                    ),
                                )),
                        )
                    },
                );

                widget(
                    Stack::fill_column(0.0)
                        .gap_step(SpacingStep::Sm)
                        .padding_step(SpacingStep::Xl, SpacingStep::Lg)
                        .min_width(LengthSpec::Px(0.0))
                        .min_height(LengthSpec::Px(0.0)),
                )
                .children((find_bar, editor_el, hover_bar, refs_section))
                .into_any()
            };

            let active_diag_path = selected_path.clone();
            let active_diag_path_for_rows = selected_path.clone();
            let diag_scroll = ScrollView::new(ScrollAxes::Vertical)
                .label("代码诊断列表")
                .with_layout(|layout| {
                    layout.width = Some(LengthSpec::Fill);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.theme.max_height =
                        Some(ThemeExpr::from(ThemeToken::Control(ControlSize::Large)).scaled(4.5));
                });

            let diagnostics_section = when(
                move || !tools.lsp_diagnostics().is_empty(),
                move || {
                    let path_for_header = active_diag_path.clone();
                    let path_for_list = active_diag_path_for_rows.clone();
                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Xs)
                            .padding_step(SpacingStep::Xxxl, SpacingStep::Sm)
                            .surface(SemanticColorRole::Subtle)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Stack::bar(0.0)
                                .gap_step(SpacingStep::Xs)
                                .wrap(true)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            widget(
                                Text::new("代码诊断")
                                    .role(TypeRole::Hint)
                                    .weight(TextWeight::Semibold)
                                    .color(SemanticColorRole::Text),
                            ),
                            status_badge(move || {
                                let show_all = show_all_diagnostics.get();
                                let active_path = path_for_header.clone();
                                tools.lsp_diagnostics().with(|rows| {
                                    let count = if show_all {
                                        rows.len()
                                    } else {
                                        rows.iter()
                                            .filter(|d| {
                                                diagnostic_paths_match(&d.path, &active_path)
                                            })
                                            .count()
                                    };
                                    Arc::from(format!("{count} 条"))
                                })
                            })
                            .tone(StatusTone::Neutral)
                            .compact(true),
                            widget(Stack::spacer()),
                            bind_target(
                                widget(
                                    Button::new("仅当前文件")
                                        .kind(ButtonKind::Text)
                                        .size(ControlSize::Small),
                                )
                                .label(move || {
                                    if show_all_diagnostics.get() {
                                        String::from("仅看当前文件")
                                    } else {
                                        String::from("显示全部文件")
                                    }
                                })
                                .on_cx(
                                    move |_, _: &Activate, _| {
                                        show_all_diagnostics.update(|v| *v = !*v);
                                    },
                                ),
                                target_ids::FILES_DIAGNOSTICS_SCOPE,
                            ),
                        )),
                        widget(diag_scroll.clone()).children(
                            tools
                                .lsp_diagnostics()
                                .keyed(|d| {
                                    format!("{}:{}:{}:{}", d.path, d.line, d.character, d.message)
                                })
                                .each(move |diag| {
                                    let diag_file = diag.path().get_untracked();
                                    let diag_line = diag.line().get_untracked();
                                    let diag_char = diag.character().get_untracked();
                                    let diag_msg = diag.message().get_untracked();
                                    let row_key = format!("{diag_file}:{diag_line}:{diag_char}");
                                    let filter_path = path_for_list.clone();
                                    let visible_file = diag_file.clone();
                                    let click_file = diag_file.clone();
                                    let active_cmp_path = path_for_list.clone();

                                    let severity_badge = status_badge(move || {
                                        Arc::<str>::from(diag.severity().get())
                                    })
                                    .tone(move || match diag.severity().get().as_str() {
                                        "错误" => StatusTone::Danger,
                                        "警告" => StatusTone::Warning,
                                        _ => StatusTone::Info,
                                    })
                                    .compact(true);

                                    let label_text = format!(
                                        "{}:{}:{}  {}",
                                        display_path(&diag_file, false),
                                        diag_line,
                                        diag_char,
                                        diag_msg
                                    );

                                    bind_target(
                                        widget(
                                            ListItem::new(label_text.clone())
                                                .role(ListItemRole::Button)
                                                .size(ControlSize::Small)
                                                .with_tooltip(label_text),
                                        )
                                        .leading(severity_badge)
                                        .visible(move || {
                                            show_all_diagnostics.get()
                                                || diagnostic_paths_match(
                                                    &visible_file,
                                                    &filter_path,
                                                )
                                        })
                                        .on_cx(
                                            move |_, _: &Activate, cx| {
                                                if diagnostic_paths_match(
                                                    &click_file,
                                                    &active_cmp_path,
                                                ) {
                                                    let seq =
                                                        jump_seq.get_untracked().wrapping_add(1);
                                                    jump_seq.set(seq);
                                                    editor_jump.set(Some(
                                                        EditorJumpTarget::LineCol {
                                                            line: diag_line,
                                                            character: diag_char,
                                                            seq,
                                                        },
                                                    ));
                                                    if let Some(id) = editor_ref.get_untracked() {
                                                        let doc = cx.document();
                                                        cx.mutations().request_focus(doc, Some(id));
                                                    }
                                                } else {
                                                    pending_file_jump.set(Some((
                                                        click_file.clone(),
                                                        diag_line,
                                                        diag_char,
                                                    )));
                                                    cx.dispatch_program_all(
                                                        crate::messages::DesktopMessage::from(
                                                            CodingMsg::SelectWorkspaceFile(
                                                                click_file.clone(),
                                                            ),
                                                        ),
                                                    );
                                                }
                                            },
                                        ),
                                        target_ids::files_diagnostic_target_id(&row_key),
                                    )
                                })
                                .container(widget(
                                    Stack::column(0.0)
                                        .gap_step(SpacingStep::Xxs)
                                        .min_width(LengthSpec::Px(0.0)),
                                )),
                        ),
                    ))
                },
            );

            widget(
                Stack::fill_column(0.0)
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0)),
            )
            .children((
                editor_header,
                divider(),
                outline_strip,
                content_body,
                diagnostics_section,
            ))
            .into_any()
        },
    )
    .grow();

    widget(
        Stack::fill_column(0.0)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((
        open_tabs_strip,
        dirty_tab_confirm_banner,
        disk_conflict_banner,
        body,
    ))
}

pub fn byte_offset_to_lsp_position(text: &str, byte_offset: usize) -> (u32, u32) {
    let clamped = byte_offset.min(text.len());
    let mut safe = clamped;
    while safe > 0 && !text.is_char_boundary(safe) {
        safe -= 1;
    }
    let prefix = &text[..safe];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() as u32;
    let line_start = prefix.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let character = prefix[line_start..].encode_utf16().count() as u32;
    (line, character)
}

fn build_workspace_tree_nodes(
    entries: &[WorkspaceFileEntryRow],
    expanded: &HashSet<String>,
    filter_query: &str,
) -> Vec<TreeNode<Arc<str>>> {
    enum BuildTask<'a> {
        Enter(&'a WorkspaceFileEntryRow),
        ExitBranch {
            id: Arc<str>,
            label: String,
            expanded: bool,
            child_count: usize,
        },
    }

    let needle = filter_query.trim().to_ascii_lowercase();
    let filtering = !needle.is_empty();
    let included_paths: Option<HashSet<&str>> = if filtering {
        let mut keep: HashSet<&str> = HashSet::new();
        for entry in entries {
            let matches = entry.name.to_ascii_lowercase().contains(&needle)
                || entry.path.to_ascii_lowercase().contains(&needle);
            if matches {
                keep.insert(entry.path.as_str());
                let mut parent = entry.parent_path.as_str();
                while !parent.is_empty() {
                    keep.insert(parent);
                    parent = parent.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
                }
            }
        }
        Some(keep)
    } else {
        None
    };

    let mut children_by_parent: HashMap<&str, Vec<&WorkspaceFileEntryRow>> = HashMap::new();
    for entry in entries {
        if let Some(keep) = &included_paths
            && !keep.contains(entry.path.as_str())
        {
            continue;
        }
        children_by_parent
            .entry(entry.parent_path.as_str())
            .or_default()
            .push(entry);
    }

    let Some(roots) = children_by_parent.get("") else {
        return Vec::new();
    };

    let mut tasks: Vec<BuildTask<'_>> = roots.iter().rev().copied().map(BuildTask::Enter).collect();
    let mut completed: Vec<TreeNode<Arc<str>>> = Vec::new();

    while let Some(task) = tasks.pop() {
        match task {
            BuildTask::Enter(entry) => {
                if entry.is_dir {
                    let kids = children_by_parent
                        .get(entry.path.as_str())
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    tasks.push(BuildTask::ExitBranch {
                        id: Arc::from(entry.path.as_str()),
                        label: entry.name.clone(),
                        expanded: filtering || expanded.contains(&entry.path),
                        child_count: kids.len(),
                    });
                    for kid in kids.iter().rev() {
                        tasks.push(BuildTask::Enter(kid));
                    }
                } else {
                    completed.push(
                        TreeNode::leaf(Arc::from(entry.path.as_str()), entry.name.clone())
                            .icon(file_icon_for_name(&entry.name)),
                    );
                }
            }
            BuildTask::ExitBranch {
                id,
                label,
                expanded: is_expanded,
                child_count,
            } => {
                let split_at = completed.len().saturating_sub(child_count);
                let children: Vec<_> = completed.drain(split_at..).collect();
                completed
                    .push(TreeNode::branch(id, label, is_expanded, children).icon(tabler::FOLDER));
            }
        }
    }

    completed
}

fn file_icon_for_name(name: &str) -> nana_ui::Icon {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".rs")
        || lower.ends_with(".toml")
        || lower.ends_with(".ts")
        || lower.ends_with(".tsx")
        || lower.ends_with(".js")
        || lower.ends_with(".jsx")
        || lower.ends_with(".json")
        || lower.ends_with(".py")
        || lower.ends_with(".go")
        || lower.ends_with(".sh")
        || lower.ends_with(".yml")
        || lower.ends_with(".yaml")
    {
        tabler::FILE_CODE
    } else if lower.ends_with(".md") || lower.ends_with(".txt") || lower.ends_with(".log") {
        tabler::FILE_TEXT
    } else {
        tabler::FILE
    }
}

fn normalize_diag_path(path: &str) -> String {
    let replaced = path.trim().replace('\\', "/");
    replaced.strip_prefix("./").unwrap_or(&replaced).to_owned()
}

fn diagnostic_paths_match(diag_path: &str, selected_path: &str) -> bool {
    let selected = normalize_diag_path(selected_path);
    if selected.is_empty() {
        return false;
    }
    let diag = normalize_diag_path(diag_path);
    if diag == selected {
        return true;
    }
    if diag.starts_with("file://") {
        return diag
            .strip_suffix(&selected)
            .is_some_and(|prefix| prefix.ends_with('/'));
    }
    false
}

fn diagnostic_severity(label: &str) -> TextDiagnosticSeverity {
    match label {
        "错误" => TextDiagnosticSeverity::Error,
        "警告" => TextDiagnosticSeverity::Warning,
        "提示" => TextDiagnosticSeverity::Information,
        _ => TextDiagnosticSeverity::Hint,
    }
}

/// Converts 1-based LSP `(line, character)` coordinates into UTF-8 `(offset, length)`
/// byte offsets expected by NanaUI [`TextDiagnosticSpan`].
pub fn lsp_position_to_byte_span(text: &str, line_1based: u32, col_1based: u32) -> (usize, usize) {
    if text.is_empty() {
        return (0, 0);
    }
    let target_line = usize::try_from(line_1based.saturating_sub(1)).unwrap_or(usize::MAX);
    let target_utf16_col = usize::try_from(col_1based.saturating_sub(1)).unwrap_or(usize::MAX);

    let mut line_start_byte = 0usize;
    for (idx, raw_line) in text.split('\n').enumerate() {
        let line_str = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if idx == target_line {
            let mut utf16_pos = 0usize;
            let mut col_byte = line_str.len();
            for (byte_idx, ch) in line_str.char_indices() {
                if utf16_pos >= target_utf16_col {
                    col_byte = byte_idx;
                    break;
                }
                utf16_pos += ch.len_utf16();
            }

            if col_byte < line_str.len() {
                let rest = &line_str[col_byte..];
                let first = rest.chars().next().expect("non-empty slice");
                let length = if first.is_alphanumeric() || first == '_' {
                    rest.char_indices()
                        .take_while(|&(_, ch)| ch.is_alphanumeric() || ch == '_')
                        .last()
                        .map(|(i, ch)| i + ch.len_utf8())
                        .unwrap_or(first.len_utf8())
                } else {
                    first.len_utf8()
                };
                return (line_start_byte + col_byte, length);
            }

            if let Some((last_idx, last_ch)) = line_str.char_indices().next_back() {
                return (line_start_byte + last_idx, last_ch.len_utf8());
            }
            let len = usize::from(line_start_byte < text.len());
            return (line_start_byte, len);
        }
        line_start_byte = line_start_byte.saturating_add(raw_line.len() + 1);
    }

    if let Some((last_idx, last_ch)) = text.char_indices().next_back() {
        (last_idx, last_ch.len_utf8())
    } else {
        (0, 0)
    }
}

pub fn map_lsp_diagnostics_for_file(
    selected_path: &str,
    text: &str,
    rows: &[LspDiagnosticRow],
) -> Arc<[TextDiagnosticSpan]> {
    let spans: Vec<TextDiagnosticSpan> = rows
        .iter()
        .filter(|row| diagnostic_paths_match(&row.path, selected_path))
        .map(|row| {
            let (offset, fallback_len) = lsp_position_to_byte_span(text, row.line, row.character);
            let length = if row.end_line > 0 && row.end_character > 0 {
                let (end_offset, _) =
                    lsp_position_to_byte_span(text, row.end_line, row.end_character);
                if end_offset > offset {
                    end_offset - offset
                } else {
                    fallback_len
                }
            } else {
                fallback_len
            };
            TextDiagnosticSpan::new(offset, length, diagnostic_severity(&row.severity))
                .with_message(row.message.clone())
        })
        .collect();
    Arc::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_tree_filter_keeps_and_expands_ancestors() {
        let entries = vec![
            WorkspaceFileEntryRow {
                path: String::from("src"),
                name: String::from("src"),
                parent_path: String::new(),
                is_dir: true,
                depth: 0,
            },
            WorkspaceFileEntryRow {
                path: String::from("src/app"),
                name: String::from("app"),
                parent_path: String::from("src"),
                is_dir: true,
                depth: 1,
            },
            WorkspaceFileEntryRow {
                path: String::from("src/app/coding.rs"),
                name: String::from("coding.rs"),
                parent_path: String::from("src/app"),
                is_dir: false,
                depth: 2,
            },
            WorkspaceFileEntryRow {
                path: String::from("README.md"),
                name: String::from("README.md"),
                parent_path: String::new(),
                is_dir: false,
                depth: 0,
            },
        ];
        let expanded = HashSet::new();
        let nodes = build_workspace_tree_nodes(&entries, &expanded, "coding");
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].id.as_ref(), "src");
        assert!(nodes[0].expanded);
        assert_eq!(nodes[0].children.len(), 1);
        assert_eq!(nodes[0].children[0].id.as_ref(), "src/app");
        assert!(nodes[0].children[0].expanded);
        assert_eq!(nodes[0].children[0].children.len(), 1);
        assert_eq!(
            nodes[0].children[0].children[0].id.as_ref(),
            "src/app/coding.rs"
        );
    }
}
