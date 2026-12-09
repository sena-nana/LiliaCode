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
                let entries = tools.files().workspace_files().get();
                let expanded: HashSet<String> = tools
                    .files()
                    .files_expanded_dirs()
                    .get()
                    .into_iter()
                    .collect();
                let query = tools.files().files_tree_filter().get();
                build_workspace_tree_nodes(&entries, &expanded, &query)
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
                let is_dir = tools
                    .files()
                    .workspace_files()
                    .get_untracked()
                    .iter()
                    .find(|entry| entry.path == target_path)
                    .is_some_and(|entry| entry.is_dir);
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

pub(super) fn build_workspace_tree_nodes(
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
