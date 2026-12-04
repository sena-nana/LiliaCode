use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Signal, Store, StoreList, StorePath, button, divider, dynamic, empty_state, signal,
    status_badge, text_input, tree_view, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, HighlightRequest, LengthSpec, PathText,
    SelectionGesture, SelectionState, SemanticColorRole, SplitPane, SplitPaneModel, Stack,
    StatusTone, Text, TextArea, TextChanged, TextDiagnosticSeverity, TextDiagnosticSpan,
    TextSubmitted, Toolbar, TreeNode, TreeSelectionRequested, TreeViewEvent,
};
use nana_ui::theme::{SpacingStep, TextWeight, TypeRole};
use nana_ui::{ButtonKind, SplitAxis};

use crate::panels::vertical_fill_scroll;
use crate::store::{
    LspDiagnosticRow, LspDiagnosticRowStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkspaceFileEntryRow,
};
use crate::view::{DesktopMessage, PendingConfirmAction};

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
    let expanded_dirs = signal(HashSet::<String>::new());
    let selection = signal(Arc::new(SelectionState::<Arc<str>>::single()));

    let toolbar = widget(Toolbar::new().label("工作区文件工具栏").chrome(false)).children((
        widget(PathText::new(""))
            .value(move || {
                let active_id = store.active_project_id().get();
                if active_id.is_empty() {
                    return Arc::<str>::from("未选择项目");
                }
                let path = store
                    .projects()
                    .get()
                    .into_iter()
                    .find(|p| p.id == active_id)
                    .map(|p| p.workspace_path)
                    .filter(|p| !p.is_empty())
                    .unwrap_or_else(|| String::from("当前项目"));
                Arc::<str>::from(path)
            })
            .flex_shrink(1.0)
            .min_width(LengthSpec::Px(0.0)),
        status_badge(move || {
            let count = store.workspace_files().len();
            Arc::from(format!("{count} 项"))
        })
        .tone(StatusTone::Neutral)
        .compact(true),
        widget(Stack::spacer()),
        widget(
            Button::new("新建文件")
                .kind(ButtonKind::Subtle)
                .size(ControlSize::Small)
                .icon(tabler::FILE_PLUS),
        )
        .disabled(move || store.active_project_id().get().is_empty())
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::ToggleNewFileForm);
        }),
    ));

    let new_file_bar = when(
        move || store.new_file_form_open().get(),
        move || {
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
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
                .children(
                    text_input()
                        .label("新建文件路径")
                        .placeholder("输入工作区相对路径（如 src/helper.rs）")
                        .model(store.draft_new_file_path())
                        .on_cx(|_, _: &TextSubmitted, cx| {
                            cx.dispatch_program_all(DesktopMessage::CreateWorkspaceFile);
                        }),
                ),
                button("创建")
                    .kind(ButtonKind::Primary)
                    .disabled(move || store.draft_new_file_path().get().trim().is_empty())
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::CreateWorkspaceFile);
                    }),
                button("取消")
                    .kind(ButtonKind::Text)
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::ToggleNewFileForm);
                    }),
            ))
        },
    );

    let content = dynamic(
        move || {
            (
                store.workspace_files().is_empty(),
                store.inspector_width_px().get() >= WIDE_FILES_THRESHOLD_PX,
            )
        },
        move |(is_empty, is_wide)| {
            if *is_empty {
                let message = if store.active_project_id().get_untracked().is_empty() {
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

            let tree_el = build_file_tree(store, expanded_dirs, selection);
            let editor_el = build_file_editor(store);

            if *is_wide {
                let tree_content = widget(
                    Stack::column(0.0)
                        .width(LengthSpec::Fill)
                        .padding_step(SpacingStep::Xl, SpacingStep::Lg)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children(tree_el);
                let tree_pane = widget(vertical_fill_scroll("工作区文件树")).children(tree_content);
                let split_model = SplitPaneModel::new(
                    SplitAxis::Horizontal,
                    WIDE_TREE_WIDTH_PX,
                    160.0,
                    400.0,
                );

                widget(SplitPane::new(&split_model))
                    .first(tree_pane)
                    .second(editor_el)
                    .into_any()
            } else {
                let tree_content = widget(
                    Stack::column(0.0)
                        .width(LengthSpec::Fill)
                        .padding_step(SpacingStep::Xl, SpacingStep::Lg)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children(tree_el);
                let tree_pane = widget(vertical_fill_scroll("工作区文件树")).children(tree_content);
                let split_model = SplitPaneModel::new(
                    SplitAxis::Vertical,
                    COMPACT_TREE_HEIGHT_PX,
                    120.0,
                    420.0,
                );

                widget(SplitPane::new(&split_model))
                    .first(tree_pane)
                    .second(editor_el)
                    .into_any()
            }
        },
    );

    widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0))).children((
        toolbar,
        new_file_bar,
        divider(),
        content,
    ))
}

fn build_file_tree(
    store: Store<WorkbenchStore>,
    expanded_dirs: Signal<HashSet<String>>,
    selection: Signal<Arc<SelectionState<Arc<str>>>>,
) -> impl IntoView {
    tree_view()
        .label("工作区文件")
        .nodes(move || {
            let entries = store.workspace_files().get();
            let expanded = expanded_dirs.get();
            build_workspace_tree_nodes(&entries, &expanded)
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
            let is_dir = store
                .workspace_files()
                .get_untracked()
                .iter()
                .find(|entry| entry.path == target_path)
                .is_some_and(|entry| entry.is_dir);
            if is_dir {
                if matches!(event.gesture, SelectionGesture::Press(_)) {
                    expanded_dirs.update(|dirs| {
                        if !dirs.remove(&target_path) {
                            dirs.insert(target_path);
                        }
                    });
                }
            } else {
                cx.dispatch_program_all(DesktopMessage::SelectWorkspaceFile(target_path));
            }
        })
}

fn build_file_editor(store: Store<WorkbenchStore>) -> impl IntoView {
    let body = dynamic(
        move || {
            (
                store.selected_file_path().get(),
                store.selected_file_readonly().get(),
                store.selected_file_truncated().get(),
                store.selected_file_language().get(),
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

            let delete_target = selected_path.clone();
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
                widget(PathText::new(selected_path.clone()))
                    .flex_shrink(1.0)
                    .min_width(LengthSpec::Px(0.0)),
                (!lang_label.is_empty()).then(|| {
                    status_badge(Arc::<str>::from(lang_label))
                        .tone(StatusTone::Neutral)
                        .compact(true)
                }),
                when(
                    move || store.selected_file_dirty().get(),
                    || {
                        status_badge("未保存")
                            .tone(StatusTone::Warning)
                            .compact(true)
                    },
                ),
                when(
                    move || store.selected_file_truncated().get(),
                    || {
                        status_badge("只读（文件过大已截断）")
                            .tone(StatusTone::Warning)
                            .compact(true)
                    },
                ),
                widget(Stack::spacer()),
                (!*readonly && !*truncated).then(|| {
                    widget(
                        Button::new("保存")
                            .kind(ButtonKind::Primary)
                            .size(ControlSize::Small)
                            .icon(tabler::DEVICE_FLOPPY),
                    )
                    .disabled(move || !store.selected_file_dirty().get())
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::SaveWorkspaceFile);
                    })
                }),
                widget(
                    Button::new("删除")
                        .kind(ButtonKind::Subtle)
                        .size(ControlSize::Small)
                        .icon(tabler::TRASH),
                )
                .on_cx(move |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::RequestConfirm(
                        PendingConfirmAction::DeleteWorkspaceFile(delete_target.clone()),
                    ));
                }),
            ));

            let is_readonly = *readonly || *truncated;
            let mut editor = TextArea::new("")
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

            let diag_path = selected_path.clone();
            let bind_diagnostics = move |ta: &mut TextArea| {
                let rows = store.lsp_diagnostics().get();
                let content = store.selected_file_content().get();
                let normalized: Cow<'_, str> = if content.contains("\r\n") {
                    Cow::Owned(content.replace("\r\n", "\n"))
                } else {
                    Cow::Borrowed(content.as_str())
                };
                let next = map_lsp_diagnostics_for_file(&diag_path, &normalized, &rows);
                if ta.diagnostics.as_ref() != next.as_ref() {
                    ta.diagnostics = next;
                }
            };

            let content_body = widget(
                Stack::fill_column(0.0)
                    .padding_step(SpacingStep::Xl, SpacingStep::Lg)
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0)),
            )
            .children(if is_readonly {
                widget(editor)
                    .value(store.selected_file_content())
                    .bind(bind_diagnostics)
                    .into_any()
            } else {
                widget(editor)
                    .model(store.selected_file_content())
                    .bind(bind_diagnostics)
                    .on_cx(|_, _: &TextChanged, cx| {
                        cx.dispatch_program_all(DesktopMessage::MarkWorkspaceFileDirty);
                    })
                    .into_any()
            });

            let diagnostics_section = when(
                move || !store.lsp_diagnostics().is_empty(),
                move || {
                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Xs)
                            .padding_step(SpacingStep::Xxxl, SpacingStep::Sm)
                            .surface(SemanticColorRole::Subtle)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Text::new("代码诊断")
                                .role(TypeRole::Hint)
                                .weight(TextWeight::Semibold)
                                .color(SemanticColorRole::Text),
                        ),
                        store
                            .lsp_diagnostics()
                            .keyed(|d| {
                                format!("{}:{}:{}:{}", d.path, d.line, d.character, d.message)
                            })
                            .each(|diag| {
                                widget(
                                    Stack::bar(0.0)
                                        .gap_step(SpacingStep::Xs)
                                        .wrap(true)
                                        .align(AlignSpec::Center)
                                        .min_width(LengthSpec::Px(0.0)),
                                )
                                .children((
                                    status_badge(move || Arc::<str>::from(diag.severity().get()))
                                        .tone(move || match diag.severity().get().as_str() {
                                            "错误" => StatusTone::Danger,
                                            "警告" => StatusTone::Warning,
                                            _ => StatusTone::Info,
                                        })
                                        .compact(true),
                                    widget(
                                        Text::new(format!(
                                            "{}:{}:{}",
                                            diag.path().get_untracked(),
                                            diag.line().get_untracked(),
                                            diag.character().get_untracked()
                                        ))
                                        .role(TypeRole::Hint)
                                        .color(SemanticColorRole::Muted),
                                    ),
                                    widget(
                                        Text::new(diag.message().get_untracked())
                                            .role(TypeRole::Hint)
                                            .color(SemanticColorRole::Text),
                                    ),
                                ))
                            })
                            .container(widget(
                                Stack::column(0.0)
                                    .gap_step(SpacingStep::Xxs)
                                    .min_width(LengthSpec::Px(0.0)),
                            )),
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
    );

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

    let mut children_by_parent: HashMap<&str, Vec<&WorkspaceFileEntryRow>> = HashMap::new();
    for entry in entries {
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
                        expanded: expanded.contains(&entry.path),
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
    replaced
        .strip_prefix("./")
        .unwrap_or(&replaced)
        .to_owned()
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
