use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Signal, Store, StoreList, StorePath, divider, dynamic, empty_state, signal,
    status_badge, tree_view, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, LengthSpec, PathText, ScrollAxes, ScrollView,
    SelectionGesture, SelectionState, SemanticColorRole, Stack, StatusTone, Text, TreeNode,
    TreeSelectionRequested, TreeViewEvent, WhiteSpaceSpec,
};
use nana_ui::theme::{RadiusTier, TextWeight, TypeRole, space};

use crate::panels::vertical_fill_scroll;
use crate::store::{WorkbenchStore, WorkbenchStoreStoreFields, WorkspaceFileEntryRow};
use crate::view::DesktopMessage;

const WIDE_FILES_THRESHOLD_PX: u32 = 520;
const WIDE_TREE_WIDTH_PX: f32 = 224.0;
const COMPACT_TREE_HEIGHT_PX: f32 = 210.0;

pub fn build_files_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let expanded_dirs = signal(HashSet::<String>::new());
    let selection = signal(Arc::new(SelectionState::<Arc<str>>::single()));

    let toolbar = widget(
        Stack::bar(space::SM)
            .wrap(true)
            .align(AlignSpec::Center)
            .padding_xy(space::XXXL, space::LG)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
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
            Button::new("刷新文件")
                .kind(ButtonKind::Subtle)
                .size(ControlSize::Small)
                .icon(tabler::REFRESH),
        )
        .disabled(move || store.active_project_id().get().is_empty())
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::RefreshWorkspaceFiles);
        }),
    ));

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
                    "未扫描到可展示的工作区文件，可点击右上角“刷新文件”重试。"
                };
                return widget(
                    Stack::fill_column(space::SM)
                        .padding(space::XXXL)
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
            let preview_el = build_file_preview(store);

            if *is_wide {
                let tree_pane = widget(
                    Stack::column(0.0)
                        .width(LengthSpec::Px(WIDE_TREE_WIDTH_PX))
                        .height(LengthSpec::Fill)
                        .shrink(0.0)
                        .min_height(LengthSpec::Px(0.0))
                        .padding_xy(space::XL, space::LG),
                )
                .children(widget(vertical_fill_scroll("工作区文件树")).children(tree_el));

                let v_divider = widget(
                    Stack::column(0.0)
                        .width(LengthSpec::Px(1.0))
                        .height(LengthSpec::Fill)
                        .surface(SemanticColorRole::BorderSoft),
                );

                widget(
                    Stack::fill_row(0.0)
                        .min_width(LengthSpec::Px(0.0))
                        .min_height(LengthSpec::Px(0.0)),
                )
                .children((tree_pane, v_divider, preview_el))
                .into_any()
            } else {
                let tree_pane = widget(
                    Stack::column(0.0)
                        .width(LengthSpec::Fill)
                        .height(LengthSpec::Px(COMPACT_TREE_HEIGHT_PX))
                        .shrink(0.0)
                        .min_width(LengthSpec::Px(0.0))
                        .padding_xy(space::XL, space::LG),
                )
                .children(widget(vertical_fill_scroll("工作区文件树")).children(tree_el));

                widget(
                    Stack::fill_column(0.0)
                        .min_width(LengthSpec::Px(0.0))
                        .min_height(LengthSpec::Px(0.0)),
                )
                .children((tree_pane, divider(), preview_el))
                .into_any()
            }
        },
    );

    widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0))).children((
        toolbar,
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

fn build_file_preview(store: Store<WorkbenchStore>) -> impl IntoView {
    let body = dynamic(
        move || store.selected_file_path().get().is_empty(),
        move |no_file| {
            if *no_file {
                return widget(
                    Stack::fill_column(space::SM)
                        .padding(space::XXXL)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children(
                    empty_state("选择左侧/上方文件查看内容")
                        .message(Some(Arc::from(
                            "点击项目文件树中的文件即可预览源码或文本内容。",
                        )))
                        .compact(true),
                )
                .into_any();
            }

            let preview_header = widget(
                Stack::bar(space::XS)
                    .align(AlignSpec::Center)
                    .padding_xy(space::XXXL, space::LG)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    Text::new("")
                        .role(TypeRole::Meta)
                        .weight(TextWeight::Medium)
                        .color(SemanticColorRole::Text)
                        .truncating(),
                )
                .value(move || store.selected_file_path().get()),
                widget(Stack::spacer()),
                when(
                    move || store.selected_file_truncated().get(),
                    || {
                        status_badge("已截断显示 (64 KiB)")
                            .tone(StatusTone::Warning)
                            .compact(true)
                    },
                ),
            ));

            let mut code_text = Text::new("")
                .role(TypeRole::Meta)
                .color(SemanticColorRole::Text);
            {
                let layout = Arc::make_mut(&mut code_text.style.layout);
                layout.white_space = WhiteSpaceSpec::Pre;
                layout.text_ext.font_family = Some(String::from("Cascadia Mono"));
            }

            let code_card = widget(
                Stack::column(0.0)
                    .width(LengthSpec::Fill)
                    .padding_xy(space::XXXL, space::XL)
                    .surface(SemanticColorRole::Surface)
                    .border(SemanticColorRole::BorderSoft, 1.0)
                    .radius(RadiusTier::Md)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(widget(code_text).value(move || store.selected_file_content().get()));

            let scroll_inner = widget(
                Stack::column(0.0)
                    .width(LengthSpec::Shrink)
                    .min_width(LengthSpec::Percent(100.0))
                    .padding(space::XXXL),
            )
            .children(code_card);

            let preview_scroll = ScrollView::new(ScrollAxes::Both)
                .label("文件内容预览")
                .with_layout(|layout| {
                    layout.width = Some(LengthSpec::Fill);
                    layout.height = Some(LengthSpec::Fill);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.min_height = Some(LengthSpec::Px(0.0));
                    layout.flex_grow = Some(1.0);
                    layout.flex_shrink = Some(1.0);
                    layout.allow_shrink = true;
                });

            widget(
                Stack::fill_column(0.0)
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0)),
            )
            .children((
                preview_header,
                divider(),
                widget(preview_scroll).children(scroll_inner),
            ))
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
