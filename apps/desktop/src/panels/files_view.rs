use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use nana_ui::icons_tabler as tabler;
use nana_ui::path::display_path;
use nana_ui::runtime::view::{
    IntoView, Signal, Store, StoreList, StorePath, divider, dynamic, empty_state, node_ref, signal,
    status_badge, text_input, tree_view, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, FindReplaceBar, FindReplaceEvent, HighlightRequest,
    LengthSpec, ListItem, ListItemRole, PathText, ScrollAxes, ScrollView, SelectionGesture,
    SelectionState, SemanticColorRole, SplitPane, SplitPaneModel, Stack, StatusTone, Text,
    TextArea, TextChanged, TextDiagnosticSeverity, TextDiagnosticSpan, TextMatchSpan,
    TextSearchOptions, TextSelection, TextSubmitted, Toolbar, TreeNode, TreeSelectionRequested,
    TreeViewEvent, find_matches, replace_all_matches,
};
use nana_ui::theme::{
    HAIRLINE, RadiusTier, SpacingStep, TextWeight, ThemeExpr, ThemeToken, TypeRole,
};
use nana_ui::{ButtonKind, SplitAxis};

use crate::messages::{CodingMsg, PendingConfirmAction, ShellMsg};
use crate::panels::vertical_fill_scroll;
use crate::store::{
    LspDiagnosticRow, LspDiagnosticRowStoreFields, ShellStoreStoreFields, ToolsStoreStoreFields,
    WorkbenchStore, WorkbenchStoreStoreFields, WorkspaceFileEntryRow,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};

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
        bind_target_dynamic(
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
            String::from("lilia.files.new-dir-toggle"),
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
                .children(bind_target_dynamic(
                    text_input()
                        .label("新建文件夹路径")
                        .placeholder("输入工作区相对目录路径（如 src/utils）")
                        .model(tools.draft_new_dir_path())
                        .on_cx(|_, _: &TextSubmitted, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                CodingMsg::CreateWorkspaceDir,
                            ));
                        }),
                    String::from("lilia.files.new-dir.input"),
                )),
                bind_target_dynamic(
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
                    String::from("lilia.files.new-dir.create"),
                ),
                bind_target_dynamic(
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
                    String::from("lilia.files.new-dir.cancel"),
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
                .children(bind_target_dynamic(
                    text_input()
                        .label("新路径名称")
                        .placeholder("输入新的工作区相对路径")
                        .model(tools.draft_rename_path())
                        .on_cx(|_, _: &TextSubmitted, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                CodingMsg::CommitRenameWorkspacePath,
                            ));
                        }),
                    String::from("lilia.files.rename.input"),
                )),
                bind_target_dynamic(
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
                    String::from("lilia.files.rename.submit"),
                ),
                bind_target_dynamic(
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
                    String::from("lilia.files.rename.cancel"),
                ),
            ))
        },
    );

    let content = dynamic(
        move || {
            (
                tools.workspace_files().is_empty(),
                shell.active_project_id().get().is_empty(),
                shell.inspector_width_px().get() >= WIDE_FILES_THRESHOLD_PX,
            )
        },
        move |(is_empty, no_project, is_wide)| {
            if *is_empty {
                let message = if *no_project {
                    "请先在左侧选择或打开一个项目工作区。"
                } else {
                    "未扫描到可展示的工作区文件，可点击右上角“新建文件”或“刷新文件”。"
                };
                return widget(
                    Stack::fill_column(0.0)
                        .gap_step(SpacingStep::Sm)
                        .padding_step(SpacingStep::Xxxl, SpacingStep::Xxxl)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children(
                    empty_state("当前项目暂无可浏览文件")
                        .message(Some(Arc::from(message)))
                        .compact(true),
                )
                .into_any();
            }

            let tree_el = build_file_tree(store, expanded_dirs, selection, tree_filter);
            let editor_el = build_file_editor(store);
            let filter_header =
                widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Xs)
                        .padding_step(SpacingStep::Lg, SpacingStep::Sm)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    bind_target_dynamic(
                        text_input()
                            .label("筛选文件")
                            .placeholder("筛选文件名或路径...")
                            .value(move || tree_filter.get())
                            .on_cx(move |_, ev: &TextChanged, _| {
                                tree_filter.set(ev.value.to_string());
                            }),
                        String::from("lilia.files.filter"),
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
                                bind_target_dynamic(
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
                                    String::from("lilia.files.dir.rename"),
                                ),
                                bind_target_dynamic(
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
                                                    PendingConfirmAction::DeleteWorkspaceDir(dir),
                                                ),
                                            ),
                                        );
                                            }
                                        },
                                    ),
                                    String::from("lilia.files.dir.delete"),
                                ),
                            ))
                        },
                    ),
                    when(
                        move || tools.workspace_files_truncated().get(),
                        || {
                            widget(
                                Text::new("目录项较多，已截断显示前 800 项")
                                    .role(TypeRole::Hint)
                                    .color(SemanticColorRole::Muted),
                            )
                        },
                    ),
                ));

            let build_tree_pane = move |tree_widget| {
                let tree_content = widget(
                    Stack::column(0.0)
                        .width(LengthSpec::Fill)
                        .padding_step(SpacingStep::Xl, SpacingStep::Sm)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    tree_widget,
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

            if *is_wide {
                let tree_pane = build_tree_pane(tree_el);
                let split_model =
                    SplitPaneModel::new(SplitAxis::Horizontal, WIDE_TREE_WIDTH_PX, 160.0, 400.0);

                widget(SplitPane::new(&split_model))
                    .first(tree_pane)
                    .second(editor_el)
                    .into_any()
            } else {
                let tree_pane = build_tree_pane(tree_el);
                let split_model =
                    SplitPaneModel::new(SplitAxis::Vertical, COMPACT_TREE_HEIGHT_PX, 120.0, 420.0);

                widget(SplitPane::new(&split_model))
                    .first(tree_pane)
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

    let body = dynamic(
        move || {
            (
                tools.selected_file_path().get(),
                tools.selected_file_readonly().get(),
                tools.selected_file_truncated().get(),
                tools.selected_file_language().get(),
            )
        },
        move |(selected_path, readonly, truncated, language)| {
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
            let lang_label = language.clone();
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
            ));

            let is_readonly = *readonly || *truncated;
            let editor_ref = node_ref();
            let mut editor = TextArea::new(tools.selected_file_content().get_untracked())
                .accessible_name(if is_readonly {
                    "文件内容只读预览"
                } else {
                    "文件内容编辑器"
                })
                .read_only(is_readonly)
                .line_numbers(true)
                .code_editor(true)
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

            let find_bar = bind_target(
                widget(FindReplaceBar::new().read_only(is_readonly))
                    .bind(move |bar| {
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
                                let cur = find_match_index.get_untracked().min(matches.len() - 1);
                                let m = &matches[cur];
                                let mut next = String::with_capacity(
                                    content.len() - (m.end - m.start) + replacement.len(),
                                );
                                next.push_str(&content[..m.start]);
                                next.push_str(&replacement);
                                next.push_str(&content[m.end..]);
                                let next_count =
                                    find_matches(&next, &query, TextSearchOptions::default()).len();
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
            let bind_editor_state = move |ta: &mut TextArea| {
                // Subscribe to content changes without cloning the 512KB buffer.
                tools.selected_file_content().with(|_| ());
                let next_diags = tools.lsp_diagnostics().with(|rows| {
                    map_lsp_diagnostics_for_file(&diag_path, ta.state.value.as_ref(), rows)
                });
                if ta.diagnostics.as_ref() != next_diags.as_ref() {
                    ta.diagnostics = next_diags;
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
                            let matches = find_matches(text, &query, TextSearchOptions::default());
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
            };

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

            let content_body = widget(
                Stack::fill_column(0.0)
                    .gap_step(SpacingStep::Sm)
                    .padding_step(SpacingStep::Xl, SpacingStep::Lg)
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0)),
            )
            .children((find_bar, editor_el));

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
            .children((editor_header, divider(), content_body, diagnostics_section))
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
    .children(body)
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
            let (offset, length) = lsp_position_to_byte_span(text, row.line, row.character);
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
