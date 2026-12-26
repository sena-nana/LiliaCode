use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lilia_harness::{WorkspaceCheckpointStore, WorkspaceSandbox};
use nana_ui::{
    FileDialogError, FileDialogKind, FileDialogRequest, FileFilter, RuntimeProgramContext,
};
use nana_ui_platform::host::WindowCommand;
use nana_ui_platform::{WindowEvent, WindowId};

use crate::messages::{
    CodingMsg, ConversationMsg, DesktopMessage, SettingsMsg, ShellMsg, TerminalBrowserMsg,
};

use super::LiliaDesktopApp;
use super::coding::project_workspace_root;
use super::workbench::write_atomic_trajectory_file;

pub(super) enum FileDialogPurpose {
    ProjectFolder,
    ComposerAttachments,
    LegacyDatabase,
    BrowserUpload { request_id: u64, multiple: bool },
    TrajectoryExport { jsonl: String, file_name: String },
    MarkdownExport { markdown: String, file_name: String },
}

impl FileDialogPurpose {
    fn request(&self, id: u64) -> FileDialogRequest {
        match self {
            Self::ProjectFolder => {
                FileDialogRequest::new(id, FileDialogKind::PickFolder).title("选择本地项目目录")
            }
            Self::ComposerAttachments => {
                FileDialogRequest::new(id, FileDialogKind::OpenFiles).title("选择文件或图片附件")
            }
            Self::LegacyDatabase => FileDialogRequest::new(id, FileDialogKind::OpenFile)
                .title("选择旧版 Lilia 数据库 (lilia.db)")
                .filters([FileFilter::new(
                    "SQLite 数据库",
                    ["db", "sqlite", "sqlite3"],
                )]),
            Self::BrowserUpload { multiple, .. } => {
                let kind = if *multiple {
                    FileDialogKind::OpenFiles
                } else {
                    FileDialogKind::OpenFile
                };
                FileDialogRequest::new(id, kind).title("选择要上传的文件")
            }
            Self::TrajectoryExport { file_name, .. } => {
                FileDialogRequest::new(id, FileDialogKind::SaveFile)
                    .title("导出执行轨迹")
                    .file_name(file_name.as_str())
            }
            Self::MarkdownExport { file_name, .. } => {
                FileDialogRequest::new(id, FileDialogKind::SaveFile)
                    .title("导出对话为 Markdown")
                    .file_name(file_name.as_str())
                    .filters([FileFilter::new("Markdown 文档", ["md", "markdown"])])
            }
        }
    }

    fn complete(
        self,
        paths: Vec<PathBuf>,
        app: &LiliaDesktopApp,
        context: &RuntimeProgramContext<DesktopMessage>,
    ) {
        if paths.is_empty() {
            return;
        }
        match self {
            Self::ProjectFolder => {
                if let Some(path) = paths.into_iter().next() {
                    context.dispatch(
                        ShellMsg::OpenProjectFolder(path.to_string_lossy().into_owned()).into(),
                    );
                }
            }
            Self::ComposerAttachments => {
                context.dispatch(ConversationMsg::AttachComposerFiles(paths).into());
            }
            Self::LegacyDatabase => {
                if let Some(path) = paths.into_iter().next() {
                    context.dispatch(
                        SettingsMsg::LegacyDbPicked(path.to_string_lossy().into_owned()).into(),
                    );
                }
            }
            Self::BrowserUpload { request_id, .. } => {
                let paths = paths
                    .into_iter()
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect();
                context.dispatch(
                    TerminalBrowserMsg::BrowserUploadFilesPicked { request_id, paths }.into(),
                );
            }
            Self::TrajectoryExport { jsonl, .. } => {
                let Some(target) = paths.into_iter().next() else {
                    return;
                };
                let dispatch_ctx = context.clone();
                let export = app.export_to(target);
                std::thread::spawn(move || {
                    let target = &export.target;
                    let result = export
                        .run(&jsonl)
                        .map(|()| Some(target.to_string_lossy().into_owned()));
                    dispatch_ctx.dispatch(CodingMsg::TrajectoryExportCompleted { result }.into());
                });
            }
            Self::MarkdownExport { markdown, .. } => {
                let Some(target) = paths.into_iter().next() else {
                    return;
                };
                let dispatch_ctx = context.clone();
                let export = app.export_to(target);
                std::thread::spawn(move || {
                    let target = &export.target;
                    let result = export
                        .run(&markdown)
                        .map(|()| Some(target.to_string_lossy().into_owned()));
                    dispatch_ctx
                        .dispatch(ConversationMsg::MarkdownExportCompleted { result }.into());
                });
            }
        }
    }
}

struct Export {
    target: PathBuf,
    /// The projects and worktrees that may hold it.
    roots: Vec<PathBuf>,
    checkpoints: Arc<WorkspaceCheckpointStore>,
}

impl Export {
    /// Commands that run at the same time do not take it for their own change.
    fn run(&self, text: &str) -> Result<(), String> {
        let write = || write_atomic_trajectory_file(&self.target, text);
        let root = |dir: &Path| {
            let roots = self
                .roots
                .iter()
                .filter_map(|root| root.canonicalize().ok());
            let inside = roots.filter(|root| dir.starts_with(root));
            inside.max_by_key(|root| root.components().count())
        };
        let dir = self.target.parent().and_then(|dir| dir.canonicalize().ok());
        let sandbox = dir
            .and_then(|dir| root(&dir))
            .and_then(|root| WorkspaceSandbox::new(root).ok());
        match sandbox {
            Some(sandbox) => {
                let target = self.target.to_string_lossy();
                self.checkpoints.watch_user(&sandbox, &[&*target], write)
            }
            None => write(),
        }
    }
}

#[derive(Default)]
pub(super) struct PendingFileDialogs {
    last_request_id: u64,
    purposes: HashMap<u64, FileDialogPurpose>,
    commands: Vec<WindowCommand>,
}

impl LiliaDesktopApp {
    pub(super) fn request_file_dialog(&mut self, window_id: WindowId, purpose: FileDialogPurpose) {
        let dialogs = &mut self.file_dialogs;
        dialogs.last_request_id += 1;
        let request_id = dialogs.last_request_id;
        dialogs.commands.push(WindowCommand::OpenFileDialog {
            id: window_id,
            request: purpose.request(request_id),
        });
        dialogs.purposes.insert(request_id, purpose);
    }

    fn export_to(&self, target: PathBuf) -> Export {
        let harness = self.harness_read();
        let projects = harness.list_projects().unwrap_or_default();
        let worktrees = harness.conversation_worktrees().unwrap_or_default();
        let worktrees = worktrees.into_iter();
        Export {
            target,
            roots: projects
                .iter()
                .filter_map(project_workspace_root)
                .chain(worktrees.map(|(_, worktree)| PathBuf::from(worktree.directory)))
                .collect(),
            checkpoints: harness.engine().checkpoint_store(),
        }
    }

    pub(super) fn take_file_dialog_commands(&mut self) -> Vec<WindowCommand> {
        std::mem::take(&mut self.file_dialogs.commands)
    }

    pub(super) fn resolve_file_dialog(
        &mut self,
        event: &WindowEvent,
        context: &RuntimeProgramContext<DesktopMessage>,
    ) {
        match event {
            WindowEvent::FileDialogCompleted { result, .. } => {
                let Some(purpose) = self.file_dialogs.purposes.remove(&result.id) else {
                    return;
                };
                if result.error.is_some() {
                    context.dispatch(ShellMsg::FileDialogFailed.into());
                } else {
                    purpose.complete(result.paths.clone(), self, context);
                }
            }
            WindowEvent::FileDialogRejected {
                request_id, error, ..
            } if !matches!(error, FileDialogError::DuplicateRequest)
                && self.file_dialogs.purposes.remove(request_id).is_some() =>
            {
                context.dispatch(ShellMsg::FileDialogFailed.into());
            }
            _ => {}
        }
    }

    #[cfg(test)]
    pub(crate) fn pending_file_dialog_count(&self) -> usize {
        self.file_dialogs.purposes.len()
    }
}
