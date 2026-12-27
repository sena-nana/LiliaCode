use nana_ui::runtime::view::TreeViewElExt;
use std::collections::BTreeMap;

use super::*;

pub(super) fn build_file_tree(
    store: Store<WorkbenchStore>,
    selection: Signal<Arc<SelectionState<Arc<str>>>>,
) -> impl IntoView {
    let tools = store.tools();
    bind_target(
        tree_view()
            .label("工作区文件")
            .nodes(move || {
                let expanded: HashSet<String> = tools
                    .files()
                    .files_expanded_dirs()
                    .get()
                    .into_iter()
                    .collect();
                let query = tools.files().files_tree_filter().get();
                let trimmed = query.trim();
                let snapshot = tools.files().workspace_tree().get();
                if !trimmed.is_empty() {
                    if snapshot.filter_query == trimmed
                        || (snapshot.filter_loading && !snapshot.filter_entries.is_empty())
                    {
                        return build_filtered_workspace_tree_nodes(&snapshot.filter_entries);
                    }
                    return Vec::new();
                }
                build_lazy_workspace_tree_nodes(&snapshot.dir_children, &expanded)
            })
            .selection(move || selection.get())
            .on_cx(move |_, event: &TreeViewEvent<Arc<str>>, cx| {
                if let TreeViewEvent::Toggle(id) = event {
                    cx.dispatch_program_all(DesktopMessage::from(
                        CodingMsg::ToggleFilesExpandedDir(id.to_string()),
                    ));
                }
            })
            .on_cx(move |tree, event: &TreeSelectionRequested, cx| {
                let mut next = SelectionState::clone(&selection.get_untracked());
                if event.apply_to(&mut next, &tree.nodes) {
                    selection.set(Arc::new(next));
                }
                let target_path = event.id.to_string();
                let is_dir = tree_node_is_branch(&tree.nodes, event.id.as_ref());
                if is_dir {
                    if matches!(event.gesture, SelectionGesture::Press(_)) {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::ToggleFilesExpandedDir(target_path.clone()),
                        ));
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

fn tree_node_is_branch(nodes: &[TreeNode<Arc<str>>], id: &str) -> bool {
    let mut stack: Vec<&TreeNode<Arc<str>>> = nodes.iter().collect();
    while let Some(node) = stack.pop() {
        if node.id.as_ref() == id {
            return node.branch;
        }
        if !node.children.is_empty() {
            stack.extend(node.children.iter());
        }
    }
    false
}

fn build_tree_nodes_iter<'a, F>(
    roots: &[&'a WorkspaceFileEntryRow],
    get_children: F,
    expanded: &HashSet<String>,
    auto_expand_branches: bool,
) -> Vec<TreeNode<Arc<str>>>
where
    F: Fn(&str) -> Vec<&'a WorkspaceFileEntryRow>,
{
    enum BuildTask<'a> {
        Enter(&'a WorkspaceFileEntryRow),
        ExitBranch {
            id: Arc<str>,
            label: String,
            expanded: bool,
            child_count: usize,
        },
    }

    let mut tasks: Vec<BuildTask<'_>> = roots.iter().rev().copied().map(BuildTask::Enter).collect();
    let mut completed: Vec<TreeNode<Arc<str>>> = Vec::new();

    while let Some(task) = tasks.pop() {
        match task {
            BuildTask::Enter(entry) => {
                if entry.is_dir {
                    let is_expanded = auto_expand_branches || expanded.contains(&entry.path);
                    let kids = if is_expanded {
                        get_children(entry.path.as_str())
                    } else {
                        Vec::new()
                    };
                    tasks.push(BuildTask::ExitBranch {
                        id: Arc::from(entry.path.as_str()),
                        label: entry.name.clone(),
                        expanded: is_expanded,
                        child_count: kids.len(),
                    });
                    for kid in kids.into_iter().rev() {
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

pub(super) fn build_lazy_workspace_tree_nodes(
    dir_children: &BTreeMap<String, Arc<[WorkspaceFileEntryRow]>>,
    expanded: &HashSet<String>,
) -> Vec<TreeNode<Arc<str>>> {
    let Some(roots) = dir_children.get("") else {
        return Vec::new();
    };
    let root_refs: Vec<&WorkspaceFileEntryRow> = roots.iter().collect();
    build_tree_nodes_iter(
        &root_refs,
        |dir| {
            dir_children
                .get(dir)
                .map(|slice| slice.iter().collect())
                .unwrap_or_default()
        },
        expanded,
        false,
    )
}

pub(super) fn build_filtered_workspace_tree_nodes(
    entries: &[WorkspaceFileEntryRow],
) -> Vec<TreeNode<Arc<str>>> {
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
    build_tree_nodes_iter(
        roots,
        |dir| children_by_parent.get(dir).cloned().unwrap_or_default(),
        &HashSet::new(),
        true,
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_tree_filter_keeps_and_expands_ancestors() {
        let entries = [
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
        let nodes = build_filtered_workspace_tree_nodes(&entries[..3]);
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

    #[test]
    fn workspace_tree_skips_children_of_collapsed_dirs_until_expanded() {
        let mut dir_children: BTreeMap<String, Arc<[WorkspaceFileEntryRow]>> = BTreeMap::new();
        dir_children.insert(
            String::new(),
            Arc::from(vec![
                WorkspaceFileEntryRow {
                    path: String::from("src"),
                    name: String::from("src"),
                    parent_path: String::new(),
                    is_dir: true,
                    depth: 0,
                },
                WorkspaceFileEntryRow {
                    path: String::from("README.md"),
                    name: String::from("README.md"),
                    parent_path: String::new(),
                    is_dir: false,
                    depth: 0,
                },
            ]),
        );
        dir_children.insert(
            String::from("src"),
            Arc::from(vec![WorkspaceFileEntryRow {
                path: String::from("src/app"),
                name: String::from("app"),
                parent_path: String::from("src"),
                is_dir: true,
                depth: 1,
            }]),
        );
        dir_children.insert(
            String::from("src/app"),
            Arc::from(vec![WorkspaceFileEntryRow {
                path: String::from("src/app/coding.rs"),
                name: String::from("coding.rs"),
                parent_path: String::from("src/app"),
                is_dir: false,
                depth: 2,
            }]),
        );

        let collapsed = build_lazy_workspace_tree_nodes(&dir_children, &HashSet::new());
        assert_eq!(collapsed.len(), 2);
        assert!(collapsed[0].branch);
        assert!(!collapsed[0].expanded);
        assert!(collapsed[0].children.is_empty());

        let mut expanded = HashSet::new();
        expanded.insert(String::from("src"));
        let one_level = build_lazy_workspace_tree_nodes(&dir_children, &expanded);
        assert!(one_level[0].expanded);
        assert_eq!(one_level[0].children.len(), 1);
        assert!(one_level[0].children[0].branch);
        assert!(!one_level[0].children[0].expanded);
        assert!(one_level[0].children[0].children.is_empty());
    }

    #[test]
    fn lazy_workspace_tree_renders_root_empty_dirs_and_expanded_children() {
        let mut dir_children: BTreeMap<String, Arc<[WorkspaceFileEntryRow]>> = BTreeMap::new();
        dir_children.insert(
            String::new(),
            Arc::from(vec![
                WorkspaceFileEntryRow {
                    path: String::from("empty_dir"),
                    name: String::from("empty_dir"),
                    parent_path: String::new(),
                    is_dir: true,
                    depth: 0,
                },
                WorkspaceFileEntryRow {
                    path: String::from("src"),
                    name: String::from("src"),
                    parent_path: String::new(),
                    is_dir: true,
                    depth: 0,
                },
                WorkspaceFileEntryRow {
                    path: String::from("Cargo.toml"),
                    name: String::from("Cargo.toml"),
                    parent_path: String::new(),
                    is_dir: false,
                    depth: 0,
                },
            ]),
        );
        dir_children.insert(
            String::from("src"),
            Arc::from(vec![WorkspaceFileEntryRow {
                path: String::from("src/lib.rs"),
                name: String::from("lib.rs"),
                parent_path: String::from("src"),
                is_dir: false,
                depth: 1,
            }]),
        );

        let root_only = build_lazy_workspace_tree_nodes(&dir_children, &HashSet::new());
        assert_eq!(root_only.len(), 3);
        assert!(root_only[0].branch && !root_only[0].expanded);
        assert!(root_only[1].branch && !root_only[1].expanded);
        assert!(!root_only[2].branch);

        let mut expanded = HashSet::new();
        expanded.insert(String::from("src"));
        let with_src = build_lazy_workspace_tree_nodes(&dir_children, &expanded);
        assert!(with_src[1].expanded);
        assert_eq!(with_src[1].children.len(), 1);
        assert_eq!(with_src[1].children[0].id.as_ref(), "src/lib.rs");
    }
}
