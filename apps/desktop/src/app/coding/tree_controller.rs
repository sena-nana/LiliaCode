use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lilia_harness::{WorkspaceSandbox, WorkspaceTreeEntry};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::StorePath;
use nana_ui_platform::WindowId;

use crate::app::{DesktopError, LiliaDesktopApp};
use crate::messages::{CodingMsg, DesktopMessage};
use crate::store::{
    FilesStoreStoreFields, ToolsStoreStoreFields, WorkbenchStoreStoreFields, WorkspaceFileEntryRow,
    WorkspaceTreeSnapshot, active_workspace_id,
};

use super::files::{
    collect_workspace_files, compute_workspace_file_mtime_and_hash, read_workspace_file_payload,
};
use super::lsp::collect_lsp_diagnostic_rows;

pub(super) const TREE_FILTER_MAX_MATCHES: usize = 300;
pub(super) const TREE_FILTER_MAX_DEPTH: usize = 12;
const WATCH_MAX_TRACKED_DIRS: usize = 32;
const WATCH_DEBOUNCE_MS: u64 = 350;
const FILTER_DEBOUNCE_MS: u64 = 150;

#[derive(Default)]
pub(in crate::app) struct DirtyWatchDirs {
    pub(super) dirs: HashSet<String>,
    pub(super) invalidate_all: bool,
}

pub(super) struct WorkspaceTreeFilterResult {
    pub(super) generation: u64,
    pub(super) project_id: String,
    pub(super) query: String,
    pub(super) entries: Vec<WorkspaceFileEntryRow>,
    pub(super) truncated: bool,
}

pub(in crate::app) struct WorkspaceTreeController {
    pub(super) generation: u64,
    pub(super) active_project_id: String,
    pub(super) active_root: Option<PathBuf>,
    pub(super) watcher: Option<(PathBuf, notify::RecommendedWatcher)>,
    pub(super) dirty_dirs: Arc<Mutex<DirtyWatchDirs>>,
    pub(super) watch_flush_at: Option<Instant>,
    pub(super) filter_debounce_at: Option<(Instant, String)>,
    pub(super) filter_cancel: Arc<AtomicBool>,
    pub(super) in_flight_dirs: HashSet<String>,
    pub(super) flat_index_in_flight: Arc<AtomicBool>,
    pub(super) flat_index_rescan: Arc<AtomicBool>,
    pub(super) flat_index_dirty: bool,
    pub(super) sandbox: Option<(PathBuf, Arc<WorkspaceSandbox>)>,
}

impl Default for WorkspaceTreeController {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceTreeController {
    pub(in crate::app) fn new() -> Self {
        Self {
            generation: 0,
            active_project_id: String::new(),
            active_root: None,
            watcher: None,
            dirty_dirs: Arc::new(Mutex::new(DirtyWatchDirs::default())),
            watch_flush_at: None,
            filter_debounce_at: None,
            filter_cancel: Arc::new(AtomicBool::new(false)),
            in_flight_dirs: HashSet::new(),
            flat_index_in_flight: Arc::new(AtomicBool::new(false)),
            flat_index_rescan: Arc::new(AtomicBool::new(false)),
            flat_index_dirty: false,
            sandbox: None,
        }
    }

    pub(super) fn cached_sandbox(&mut self, root: &Path) -> Option<Arc<WorkspaceSandbox>> {
        if let Some((cached_root, sandbox)) = self.sandbox.as_ref()
            && cached_root == root
        {
            return Some(Arc::clone(sandbox));
        }
        let sandbox = Arc::new(WorkspaceSandbox::new(root).ok()?);
        self.sandbox = Some((root.to_path_buf(), Arc::clone(&sandbox)));
        Some(sandbox)
    }

    pub(in crate::app) fn clear_watcher(&mut self) {
        self.watcher = None;
        self.watch_flush_at = None;
        if let Ok(mut guard) = self.dirty_dirs.lock() {
            guard.dirs.clear();
            guard.invalidate_all = false;
        }
    }

    pub(in crate::app) fn next_wakeup(&self) -> Option<Instant> {
        [
            self.watch_flush_at,
            self.filter_debounce_at.as_ref().map(|(at, _)| *at),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub(in crate::app) fn schedule_watch_flush(&mut self) {
        self.watch_flush_at = Some(Instant::now() + Duration::from_millis(WATCH_DEBOUNCE_MS));
    }

    pub(in crate::app) fn ensure_watcher(
        &mut self,
        root: &Path,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) {
        let Ok(canonical) = std::fs::canonicalize(root) else {
            return;
        };
        if self
            .watcher
            .as_ref()
            .is_some_and(|(watched, _)| watched == &canonical)
        {
            return;
        }
        self.clear_watcher();
        let dirty_dirs = Arc::clone(&self.dirty_dirs);
        let ctx_opt = context.cloned();
        let watch_root = canonical.clone();
        use notify::Watcher as _;
        let watcher_res = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(event) = res else {
                return;
            };
            let ignored = !event.paths.is_empty()
                && event.paths.iter().all(|p| {
                    p.components().any(|c| {
                        let s = c.as_os_str().to_string_lossy();
                        s == ".git" || s == "target" || s == "node_modules"
                    })
                });
            if ignored {
                return;
            }
            if !matches!(
                event.kind,
                notify::EventKind::Create(_)
                    | notify::EventKind::Modify(_)
                    | notify::EventKind::Remove(_)
            ) {
                return;
            }
            let Ok(mut guard) = dirty_dirs.lock() else {
                return;
            };
            let was_empty = guard.dirs.is_empty() && !guard.invalidate_all;
            if !guard.invalidate_all {
                if event.paths.is_empty() {
                    guard.invalidate_all = true;
                    guard.dirs.clear();
                } else {
                    for path in &event.paths {
                        let rel = path
                            .strip_prefix(&watch_root)
                            .ok()
                            .map(|p| p.to_string_lossy().replace('\\', "/"))
                            .unwrap_or_default();
                        let trimmed = rel.trim_matches('/');
                        let parent = parent_rel_dir(trimmed);
                        guard.dirs.insert(parent);
                        if !trimmed.is_empty() && path.is_dir() {
                            guard.dirs.insert(trimmed.to_owned());
                        }
                        if guard.dirs.len() > WATCH_MAX_TRACKED_DIRS {
                            guard.invalidate_all = true;
                            guard.dirs.clear();
                            break;
                        }
                    }
                }
            }
            if was_empty && let Some(ref dispatch_ctx) = ctx_opt {
                dispatch_ctx.dispatch(CodingMsg::WorkspaceFilesWatchTriggered.into());
            }
        });
        if let Ok(mut watcher) = watcher_res
            && watcher
                .watch(&canonical, notify::RecursiveMode::Recursive)
                .is_ok()
        {
            self.watcher = Some((canonical, watcher));
        }
    }
}

pub(super) fn entry_rows_from_tree_entries(
    entries: Vec<WorkspaceTreeEntry>,
) -> Vec<WorkspaceFileEntryRow> {
    entries
        .into_iter()
        .map(|entry| WorkspaceFileEntryRow {
            path: entry.path,
            name: entry.name,
            parent_path: entry.parent_path,
            is_dir: entry.is_dir,
            depth: entry.depth,
        })
        .collect()
}

pub(super) fn list_single_workspace_dir_with_sandbox(
    sandbox: Option<&WorkspaceSandbox>,
    root: &Path,
    rel_dir: &str,
) -> Vec<WorkspaceFileEntryRow> {
    let owned_sandbox;
    let sandbox = match sandbox {
        Some(existing) => existing,
        None => {
            let Ok(created) = WorkspaceSandbox::new(root) else {
                return Vec::new();
            };
            owned_sandbox = created;
            &owned_sandbox
        }
    };
    let Ok(entries) = sandbox.list_workspace_dir(rel_dir) else {
        return Vec::new();
    };
    entry_rows_from_tree_entries(entries)
}

pub(super) fn list_single_workspace_dir(root: &Path, rel_dir: &str) -> Vec<WorkspaceFileEntryRow> {
    list_single_workspace_dir_with_sandbox(None, root, rel_dir)
}

fn prune_stale_descendants(
    snap: &mut WorkspaceTreeSnapshot,
    parent_dir: &str,
    rows: &[WorkspaceFileEntryRow],
) {
    let surviving_dirs: HashSet<&str> = rows
        .iter()
        .filter(|entry| entry.is_dir)
        .map(|entry| entry.path.as_str())
        .collect();
    let prefix = if parent_dir.is_empty() {
        String::new()
    } else {
        format!("{parent_dir}/")
    };
    snap.dir_children.retain(|key, _| {
        if key.is_empty() || key == parent_dir {
            return true;
        }
        let Some(rest) = key.strip_prefix(&prefix) else {
            return true;
        };
        let immediate_child = rest.split_once('/').map_or(key.as_str(), |(seg, _)| {
            let len = prefix.len() + seg.len();
            &key[..len]
        });
        surviving_dirs.contains(immediate_child)
    });
}

pub(super) fn parent_rel_dir(rel_path: &str) -> String {
    let trimmed = rel_path.trim().trim_matches('/');
    trimmed
        .rsplit_once('/')
        .map(|(parent, _)| parent.to_owned())
        .unwrap_or_default()
}

pub(in crate::app) fn affected_dirs_for_paths(paths: &[&str]) -> Vec<String> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    for raw in paths {
        let normalized = raw.trim().replace('\\', "/");
        let mut cur = normalized.trim_matches('/').to_owned();
        if !cur.is_empty() && seen.insert(cur.clone()) {
            dirs.push(cur.clone());
        }
        loop {
            let parent = parent_rel_dir(&cur);
            if seen.insert(parent.clone()) {
                dirs.push(parent.clone());
            }
            if parent.is_empty() {
                break;
            }
            cur = parent;
        }
    }
    dirs
}

pub(in crate::app) fn build_root_tree_snapshot_sync(
    project_id: &str,
    root: &Path,
) -> WorkspaceTreeSnapshot {
    let mut snapshot = WorkspaceTreeSnapshot {
        project_id: project_id.to_owned(),
        ..Default::default()
    };
    if root.is_dir() {
        let rows = list_single_workspace_dir(root, "");
        snapshot.dir_children.insert(String::new(), Arc::from(rows));
    }
    snapshot
}

impl LiliaDesktopApp {
    pub(super) fn workspace_tree(&mut self, window_id: WindowId) -> &mut WorkspaceTreeController {
        self.workspace_trees.entry(window_id).or_default()
    }

    pub(in crate::app) fn sync_workspace_tree_for_project(
        &mut self,
        window_id: WindowId,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        include_flat_index: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        Self::sync_active_tab_into_open_files(store);
        let active_project = active_workspace_id(store);
        Self::sync_open_files_project_tabs(store, &active_project);

        let root = self.active_workspace_root(store)?;
        if let Some(ref dir) = root
            && dir.is_dir()
        {
            self.workspace_tree(window_id).ensure_watcher(dir, context);
        } else {
            self.workspace_tree(window_id).clear_watcher();
        }

        let root_canon = root
            .as_deref()
            .and_then(|d| std::fs::canonicalize(d).ok())
            .or_else(|| root.clone());
        let tree = self.workspace_tree(window_id);
        let switched = tree.active_project_id != active_project || tree.active_root != root_canon;

        if switched {
            tree.generation = tree.generation.wrapping_add(1);
            tree.active_project_id = active_project.clone();
            tree.active_root = root_canon;
            tree.sandbox = None;
            tree.flat_index_dirty = false;
            tree.in_flight_dirs.clear();
            tree.filter_debounce_at = None;
            tree.filter_cancel.store(true, Ordering::Release);
            tree.filter_cancel = Arc::new(AtomicBool::new(false));
            if !store
                .tools()
                .files()
                .files_expanded_dirs()
                .get_untracked()
                .is_empty()
            {
                store.tools().files().files_expanded_dirs().set(Vec::new());
            }
            if !store
                .tools()
                .files()
                .files_tree_filter()
                .get_untracked()
                .is_empty()
            {
                store.tools().files().files_tree_filter().set(String::new());
            }
            store
                .tools()
                .files()
                .workspace_tree()
                .set(Arc::new(WorkspaceTreeSnapshot {
                    project_id: active_project.clone(),
                    ..Default::default()
                }));
        }

        if root.as_deref().is_some_and(Path::is_dir) {
            let expanded = store.tools().files().files_expanded_dirs().get_untracked();
            let missing_dirs = store.tools().files().workspace_tree().with(|snap| {
                let mut missing = Vec::new();
                if !snap.dir_children.contains_key("") {
                    missing.push(String::new());
                }
                for dir in &expanded {
                    if !dir.is_empty()
                        && !snap.dir_children.contains_key(dir)
                        && !missing.contains(dir)
                    {
                        missing.push(dir.clone());
                    }
                }
                missing
            });
            if !missing_dirs.is_empty() {
                self.load_workspace_tree_dirs(window_id, context, missing_dirs, false)?;
            }
        } else {
            let needs_clear = store
                .tools()
                .files()
                .workspace_tree()
                .with(|snap| !snap.dir_children.is_empty() || !snap.loading_dirs.is_empty());
            if needs_clear {
                store
                    .tools()
                    .files()
                    .workspace_tree()
                    .set(Arc::new(WorkspaceTreeSnapshot {
                        project_id: active_project.clone(),
                        ..Default::default()
                    }));
            }
            if !store
                .tools()
                .files()
                .workspace_files()
                .get_untracked()
                .is_empty()
            {
                store.tools().files().workspace_files().set(Vec::new());
            }
            if store
                .tools()
                .files()
                .workspace_files_truncated()
                .get_untracked()
            {
                store.tools().files().workspace_files_truncated().set(false);
            }
        }

        if include_flat_index {
            self.schedule_flat_workspace_index_refresh(
                window_id,
                context,
                root.as_deref(),
                &active_project,
            )?;
        }
        Ok(())
    }

    pub(in crate::app) fn toggle_workspace_tree_dir(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        dir: String,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let mut dirs = store.tools().files().files_expanded_dirs().get_untracked();
        let expanded_now = if let Some(pos) = dirs.iter().position(|item| item == &dir) {
            dirs.remove(pos);
            false
        } else {
            dirs.push(dir.clone());
            true
        };
        store.tools().files().files_expanded_dirs().set(dirs);

        if expanded_now {
            let needs_load = store
                .tools()
                .files()
                .workspace_tree()
                .with(|snap| !snap.dir_children.contains_key(&dir));
            if needs_load {
                self.load_workspace_tree_dirs(window_id, context, vec![dir], false)?;
            }
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn set_workspace_tree_filter(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        filter: String,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store
            .tools()
            .files()
            .files_tree_filter()
            .set(filter.clone());
        self.workspace_tree(window_id)
            .filter_cancel
            .store(true, Ordering::Release);
        self.workspace_tree(window_id).filter_cancel = Arc::new(AtomicBool::new(false));
        self.workspace_tree(window_id).filter_debounce_at = None;

        let trimmed = filter.trim().to_owned();
        if trimmed.is_empty() {
            let mut snap =
                Arc::unwrap_or_clone(store.tools().files().workspace_tree().get_untracked());
            if !snap.filter_query.is_empty()
                || !snap.filter_entries.is_empty()
                || snap.filter_truncated
                || snap.filter_loading
            {
                snap.filter_query.clear();
                snap.filter_entries = Arc::from([]);
                snap.filter_truncated = false;
                snap.filter_loading = false;
                store.tools().files().workspace_tree().set(Arc::new(snap));
            }
            cx.flush_reactive()?;
            return Ok(());
        }

        if self.dispatch_context_for(window_id, context).is_some() {
            let mut snap =
                Arc::unwrap_or_clone(store.tools().files().workspace_tree().get_untracked());
            if !snap.filter_loading {
                snap.filter_loading = true;
                store.tools().files().workspace_tree().set(Arc::new(snap));
            }
            self.workspace_tree(window_id).filter_debounce_at = Some((
                Instant::now() + Duration::from_millis(FILTER_DEBOUNCE_MS),
                trimmed,
            ));
            cx.flush_reactive()?;
            return Ok(());
        }

        let active_project = active_workspace_id(store);
        let root = self.active_workspace_root(store)?;
        let (entries, truncated) = match root.as_deref() {
            Some(dir) if dir.is_dir() => self
                .workspace_tree(window_id)
                .cached_sandbox(dir)
                .and_then(|sb| {
                    sb.filter_workspace_entries(
                        &trimmed,
                        TREE_FILTER_MAX_MATCHES,
                        TREE_FILTER_MAX_DEPTH,
                        None,
                    )
                    .ok()
                })
                .map(|(list, trunc)| (entry_rows_from_tree_entries(list), trunc))
                .unwrap_or_default(),
            _ => (Vec::new(), false),
        };
        let mut snap = Arc::unwrap_or_clone(store.tools().files().workspace_tree().get_untracked());
        snap.project_id = active_project;
        snap.filter_query = trimmed;
        snap.filter_entries = Arc::from(entries);
        snap.filter_truncated = truncated;
        snap.filter_loading = false;
        store.tools().files().workspace_tree().set(Arc::new(snap));
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn invalidate_workspace_tree_dirs(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        changed_dirs: Option<Vec<String>>,
        refresh_flat_index: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_project = active_workspace_id(store);
        let expanded = store.tools().files().files_expanded_dirs().get_untracked();
        let dirs_to_reload = store.tools().files().workspace_tree().with(|snap| {
            let mut loaded_keys: Vec<String> = Vec::new();
            loaded_keys.push(String::new());
            for key in snap.dir_children.keys() {
                if !loaded_keys.contains(key) {
                    loaded_keys.push(key.clone());
                }
            }
            for exp in &expanded {
                if !loaded_keys.contains(exp) {
                    loaded_keys.push(exp.clone());
                }
            }
            match changed_dirs {
                None => loaded_keys,
                Some(ref changed) => loaded_keys
                    .into_iter()
                    .filter(|loaded| changed.iter().any(|c| c == loaded))
                    .collect(),
            }
        });

        if !dirs_to_reload.is_empty() {
            self.load_workspace_tree_dirs(window_id, context, dirs_to_reload, true)?;
        }

        let current_filter = store.tools().files().files_tree_filter().get_untracked();
        if !current_filter.trim().is_empty() {
            self.set_workspace_tree_filter(window_id, cx, context, current_filter)?;
        }

        if refresh_flat_index {
            let root = self.active_workspace_root(store)?;
            self.schedule_flat_workspace_index_refresh(
                window_id,
                context,
                root.as_deref(),
                &active_project,
            )?;
        }
        Ok(())
    }

    pub(in crate::app) fn prune_workspace_tree_prefix(
        &mut self,
        window_id: WindowId,
        prefix: &str,
    ) {
        let trimmed = prefix.trim().trim_matches('/').replace('\\', "/");
        if trimmed.is_empty() {
            return;
        }
        let child_prefix = format!("{trimmed}/");
        let matches_prefix = |path: &str| path == trimmed || path.starts_with(&child_prefix);

        self.workspace_tree(window_id)
            .in_flight_dirs
            .retain(|dir| !matches_prefix(dir));

        let Some(session) = self.windows.get(&window_id) else {
            return;
        };
        let store = session.store;
        let expanded = store.tools().files().files_expanded_dirs().get_untracked();
        if expanded.iter().any(|dir| matches_prefix(dir)) {
            let next: Vec<String> = expanded
                .into_iter()
                .filter(|dir| !matches_prefix(dir))
                .collect();
            store.tools().files().files_expanded_dirs().set(next);
        }
        let mut snap = Arc::unwrap_or_clone(store.tools().files().workspace_tree().get_untracked());
        let had_cached = snap.dir_children.keys().any(|k| matches_prefix(k))
            || snap.loading_dirs.iter().any(|k| matches_prefix(k));
        if had_cached {
            snap.dir_children.retain(|k, _| !matches_prefix(k));
            snap.loading_dirs.retain(|k| !matches_prefix(k));
            store.tools().files().workspace_tree().set(Arc::new(snap));
        }
    }

    pub(in crate::app) fn ensure_flat_workspace_index_fresh(
        &mut self,
        window_id: WindowId,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        if !self.workspace_tree(window_id).flat_index_dirty {
            return Ok(());
        }
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_project = active_workspace_id(store);
        let root = self.active_workspace_root(store)?;
        self.schedule_flat_workspace_index_refresh(
            window_id,
            context,
            root.as_deref(),
            &active_project,
        )
    }

    fn load_workspace_tree_dirs(
        &mut self,
        window_id: WindowId,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        dirs: Vec<String>,
        force_reload: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_project = active_workspace_id(store);
        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        if !root.is_dir() {
            return Ok(());
        }
        let sandbox = self.workspace_tree(window_id).cached_sandbox(&root);

        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let mut dirs_to_fetch = Vec::new();
            for dir in dirs {
                if !force_reload && self.workspace_tree(window_id).in_flight_dirs.contains(&dir) {
                    continue;
                }
                if self
                    .workspace_tree(window_id)
                    .in_flight_dirs
                    .insert(dir.clone())
                    || (force_reload && !dirs_to_fetch.contains(&dir))
                {
                    dirs_to_fetch.push(dir);
                }
            }
            if dirs_to_fetch.is_empty() {
                return Ok(());
            }
            let mut snap =
                Arc::unwrap_or_clone(store.tools().files().workspace_tree().get_untracked());
            snap.project_id = active_project.clone();
            for dir in &dirs_to_fetch {
                snap.loading_dirs.insert(dir.clone());
            }
            store.tools().files().workspace_tree().set(Arc::new(snap));

            let generation = self.workspace_tree(window_id).generation;
            std::thread::spawn(move || {
                let mut loaded = Vec::with_capacity(dirs_to_fetch.len());
                for dir in dirs_to_fetch {
                    let rows =
                        list_single_workspace_dir_with_sandbox(sandbox.as_deref(), &root, &dir);
                    loaded.push((dir, rows));
                }
                dispatch_ctx.dispatch(
                    CodingMsg::WorkspaceTreeDirsLoaded {
                        generation,
                        project_id: active_project,
                        dirs: loaded,
                    }
                    .into(),
                );
            });
            return Ok(());
        }

        let mut snap = Arc::unwrap_or_clone(store.tools().files().workspace_tree().get_untracked());
        snap.project_id = active_project;
        for dir in dirs {
            let rows = list_single_workspace_dir_with_sandbox(sandbox.as_deref(), &root, &dir);
            snap.loading_dirs.remove(&dir);
            prune_stale_descendants(&mut snap, &dir, &rows);
            snap.dir_children.insert(dir, Arc::from(rows));
        }
        store.tools().files().workspace_tree().set(Arc::new(snap));
        Ok(())
    }

    pub(in crate::app) fn handle_workspace_tree_dirs_loaded(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        generation: u64,
        project_id: String,
        dirs: Vec<(String, Vec<WorkspaceFileEntryRow>)>,
    ) -> Result<(), DesktopError> {
        if generation != self.workspace_tree(window_id).generation {
            return Ok(());
        }
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if active_workspace_id(store) != project_id {
            return Ok(());
        }
        let mut snap = Arc::unwrap_or_clone(store.tools().files().workspace_tree().get_untracked());
        snap.project_id = project_id;
        for (dir, rows) in dirs {
            self.workspace_tree(window_id).in_flight_dirs.remove(&dir);
            snap.loading_dirs.remove(&dir);
            prune_stale_descendants(&mut snap, &dir, &rows);
            snap.dir_children.insert(dir, Arc::from(rows));
        }
        store.tools().files().workspace_tree().set(Arc::new(snap));
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn handle_workspace_tree_filter_loaded(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        result: WorkspaceTreeFilterResult,
    ) -> Result<(), DesktopError> {
        let WorkspaceTreeFilterResult {
            generation,
            project_id,
            query,
            entries,
            truncated,
        } = result;
        if generation != self.workspace_tree(window_id).generation {
            return Ok(());
        }
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if active_workspace_id(store) != project_id {
            return Ok(());
        }
        let current_trimmed = store
            .tools()
            .files()
            .files_tree_filter()
            .get_untracked()
            .trim()
            .to_owned();
        if current_trimmed != query {
            return Ok(());
        }
        let mut snap = Arc::unwrap_or_clone(store.tools().files().workspace_tree().get_untracked());
        snap.project_id = project_id;
        snap.filter_query = query;
        snap.filter_entries = Arc::from(entries);
        snap.filter_truncated = truncated;
        snap.filter_loading = false;
        store.tools().files().workspace_tree().set(Arc::new(snap));
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn poll_workspace_tree_timers(
        &mut self,
        now: Instant,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> bool {
        let Some(context) = self.dispatch_context_for(window_id, None) else {
            return false;
        };
        let context = &context;
        let mut changed = false;
        if self
            .workspace_tree(window_id)
            .watch_flush_at
            .is_some_and(|deadline| now >= deadline)
        {
            self.workspace_tree(window_id).watch_flush_at = None;
            if let Some(session) = self.windows.get(&window_id) {
                self.refresh_project_commands(session.store);
                let _ = cx.flush_reactive();
            }
            let (dirty_dirs, invalidate_all) = self
                .workspace_tree(window_id)
                .dirty_dirs
                .lock()
                .map(|mut guard| {
                    let inv = guard.invalidate_all;
                    guard.invalidate_all = false;
                    let dirs: Vec<String> = guard.dirs.drain().collect();
                    (dirs, inv)
                })
                .unwrap_or_default();
            if invalidate_all {
                self.workspace_tree(window_id).flat_index_dirty = true;
                let _ =
                    self.invalidate_workspace_tree_dirs(window_id, cx, Some(context), None, false);
                changed = true;
            } else if !dirty_dirs.is_empty() {
                self.workspace_tree(window_id).flat_index_dirty = true;
                let _ = self.invalidate_workspace_tree_dirs(
                    window_id,
                    cx,
                    Some(context),
                    Some(dirty_dirs),
                    false,
                );
                changed = true;
            }
            self.schedule_open_tabs_disk_check(window_id, cx, Some(context));
        }

        if self
            .workspace_tree(window_id)
            .filter_debounce_at
            .as_ref()
            .is_some_and(|(deadline, _)| now >= *deadline)
            && let Some((_, query)) = self.workspace_tree(window_id).filter_debounce_at.take()
        {
            let generation = self.workspace_tree(window_id).generation;
            let project_id = self.workspace_tree(window_id).active_project_id.clone();
            let root = self.workspace_tree(window_id).active_root.clone();
            let cached_sandbox = root
                .as_deref()
                .and_then(|dir| self.workspace_tree(window_id).cached_sandbox(dir));
            let cancel = Arc::clone(&self.workspace_tree(window_id).filter_cancel);
            let dispatch_ctx = context.clone();
            std::thread::spawn(move || {
                let (entries, truncated) = match cached_sandbox {
                    Some(sb) => sb
                        .filter_workspace_entries(
                            &query,
                            TREE_FILTER_MAX_MATCHES,
                            TREE_FILTER_MAX_DEPTH,
                            Some(&cancel),
                        )
                        .map(|(list, trunc)| (entry_rows_from_tree_entries(list), trunc))
                        .unwrap_or_default(),
                    None => (Vec::new(), false),
                };
                if !cancel.load(Ordering::Relaxed) {
                    dispatch_ctx.dispatch(
                        CodingMsg::WorkspaceTreeFilterLoaded {
                            generation,
                            project_id,
                            query,
                            entries,
                            truncated,
                        }
                        .into(),
                    );
                }
            });
            changed = true;
        }
        changed
    }

    pub(in crate::app) fn schedule_flat_workspace_index_refresh(
        &mut self,
        window_id: WindowId,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        root: Option<&Path>,
        project_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            if self
                .workspace_tree(window_id)
                .flat_index_in_flight
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                self.workspace_tree(window_id)
                    .flat_index_rescan
                    .store(true, Ordering::Release);
                return Ok(());
            }
            self.workspace_tree(window_id).flat_index_dirty = false;
            let in_flight = Arc::clone(&self.workspace_tree(window_id).flat_index_in_flight);
            let rescan = Arc::clone(&self.workspace_tree(window_id).flat_index_rescan);
            let root_owned = root.map(Path::to_path_buf);
            let project_owned = project_id.to_owned();
            let generation = self.workspace_tree(window_id).generation;
            std::thread::spawn(move || {
                struct FlatIndexGuard {
                    in_flight: Arc<AtomicBool>,
                    rescan: Arc<AtomicBool>,
                    dispatch_ctx: RuntimeProgramContext<DesktopMessage>,
                }
                impl Drop for FlatIndexGuard {
                    fn drop(&mut self) {
                        self.in_flight.store(false, Ordering::Release);
                        if self.rescan.swap(false, Ordering::AcqRel) {
                            self.dispatch_ctx
                                .dispatch(CodingMsg::RefreshWorkspaceFiles.into());
                        }
                    }
                }
                let _guard = FlatIndexGuard {
                    in_flight,
                    rescan,
                    dispatch_ctx: dispatch_ctx.clone(),
                };
                let files = match root_owned.as_deref() {
                    Some(dir) if dir.is_dir() => collect_workspace_files(dir),
                    _ => Vec::new(),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::WorkspaceFilesLoaded {
                        generation,
                        project_id: project_owned,
                        files,
                    }
                    .into(),
                );
            });
            return Ok(());
        }

        self.workspace_tree(window_id).flat_index_dirty = false;
        self.refresh_workspace_files_in_store(store)?;
        Ok(())
    }

    pub(in crate::app) fn schedule_open_tabs_disk_check(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) {
        let Some(session) = self.windows.get(&window_id) else {
            return;
        };
        let store = session.store;
        let active_project = active_workspace_id(store);
        let tracked_tabs: Vec<(String, bool, u64, bool)> = store
            .tools()
            .files()
            .open_files()
            .get_untracked()
            .into_iter()
            .filter(|t| !t.is_image && !t.path.trim().is_empty())
            .take(24)
            .map(|t| (t.path, t.dirty, t.disk_hash, t.readonly))
            .collect();
        let active_clean_path = (!store.tools().files().selected_file_dirty().get_untracked()
            && !store
                .tools()
                .files()
                .selected_file_is_image()
                .get_untracked())
        .then(|| store.tools().files().selected_file_path().get_untracked())
        .filter(|path| !path.trim().is_empty());
        if tracked_tabs.is_empty() && active_clean_path.is_none() {
            return;
        }
        let Ok(Some(dir)) = self.active_workspace_root(store) else {
            return;
        };
        if !dir.is_dir() {
            return;
        }
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let lsp_manager = self.harness_read().lsp_manager();
            std::thread::spawn(move || {
                let mut checked_active = false;
                for (rel_path, is_dirty, known_hash, readonly_hint) in tracked_tabs {
                    if let Ok((mtime_nanos, disk_hash)) =
                        compute_workspace_file_mtime_and_hash(&dir, &rel_path)
                        && known_hash != 0
                        && disk_hash != known_hash
                        && let Ok((content, truncated, readonly, language)) =
                            read_workspace_file_payload(&dir, &rel_path)
                    {
                        if active_clean_path.as_deref() == Some(rel_path.as_str()) {
                            checked_active = true;
                        }
                        if is_dirty {
                            dispatch_ctx.dispatch(
                                CodingMsg::WorkspaceFileDiskConflictDetected {
                                    project_id: active_project.clone(),
                                    rel_path,
                                    disk_content: content,
                                    disk_mtime_nanos: mtime_nanos,
                                    disk_hash,
                                    from_save: false,
                                }
                                .into(),
                            );
                        } else {
                            let diagnostics =
                                if !readonly && !readonly_hint && !active_project.is_empty() {
                                    WorkspaceSandbox::new(&dir).ok().and_then(|sandbox| {
                                        collect_lsp_diagnostic_rows(
                                            &lsp_manager,
                                            &sandbox,
                                            &rel_path,
                                            false,
                                        )
                                    })
                                } else {
                                    None
                                };
                            dispatch_ctx.dispatch(
                                CodingMsg::WorkspaceFileAutoReloaded {
                                    project_id: active_project.clone(),
                                    rel_path,
                                    content,
                                    truncated,
                                    readonly,
                                    language,
                                    diagnostics,
                                }
                                .into(),
                            );
                        }
                    }
                }
                if !checked_active
                    && let Some(rel_path) = active_clean_path
                    && let Ok((content, truncated, readonly, language)) =
                        read_workspace_file_payload(&dir, &rel_path)
                {
                    let diagnostics = if !readonly && !active_project.is_empty() {
                        WorkspaceSandbox::new(&dir).ok().and_then(|sandbox| {
                            collect_lsp_diagnostic_rows(&lsp_manager, &sandbox, &rel_path, false)
                        })
                    } else {
                        None
                    };
                    dispatch_ctx.dispatch(
                        CodingMsg::WorkspaceFileAutoReloaded {
                            project_id: active_project,
                            rel_path,
                            content,
                            truncated,
                            readonly,
                            language,
                            diagnostics,
                        }
                        .into(),
                    );
                }
            });
            return;
        }
        self.check_open_tabs_disk_conflicts_sync(store, &dir);
        let _ = cx.flush_reactive();
    }
}
