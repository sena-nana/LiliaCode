//! 挂载在真实工作台上的测试窗口。

use std::path::Path;
use std::sync::Arc;

use lilia_harness::{LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode, LiliaPermissionMode};
use nana_ui::NanaTextShaper;
use nana_ui::runtime::host::RuntimeDocument;
use nana_ui::runtime::view::Store;
use nana_ui::runtime::{
    Activate, Button, ComponentView, DocumentId, Entity, LayoutViewport, ScrollView,
};
use nana_ui_devtools::offscreen::{OffscreenSnapshots, Size};
use nana_ui_platform::WindowId;
use serde_json::json;

use super::support::{ScriptedAdapter, text, tool_call, writer};
use crate::app::{DesktopError, LiliaDesktopApp};
use crate::messages::{CodingMsg, DesktopMessage};
use crate::store::{WorkbenchStore, WorkbenchTab};

pub(super) const VIEWPORT: Size = Size {
    width: 1360,
    height: 800,
};

/// The application without a window yet, with one project.
pub(super) fn open_app(
    home: &Path,
    workspace: &Path,
    adapter: &Arc<ScriptedAdapter>,
    edit: impl FnOnce(&mut LiliaHarnessOptions),
) -> LiliaDesktopApp {
    let mut options = LiliaHarnessOptions {
        workspace_root: Some(workspace.to_path_buf()),
        providers: vec![adapter.config("scripted", "scripted-model")],
        default_provider_id: Some("scripted".into()),
        ..Default::default()
    };
    edit(&mut options);
    let runtime = LiliaHarnessRuntime::open_with_options(writer(home), LiliaMode::Code, options)
        .expect("open runtime");
    if runtime.list_projects().unwrap().is_empty() {
        runtime
            .create_project("demo", Some(&workspace.display().to_string()))
            .unwrap();
    }
    let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
    app.open_address = |_| Ok(());
    app
}

pub(super) struct Desk {
    pub(super) app: LiliaDesktopApp,
    pub(super) document: RuntimeDocument,
    shaper: NanaTextShaper,
    clock: std::time::Duration,
    pub(super) viewport: Size,
}

impl Desk {
    pub(super) fn open(home: &Path, workspace: &Path, adapter: &Arc<ScriptedAdapter>) -> Self {
        Self::open_with(home, workspace, adapter, |_| {})
    }

    pub(super) fn open_with(
        home: &Path,
        workspace: &Path,
        adapter: &Arc<ScriptedAdapter>,
        edit: impl FnOnce(&mut LiliaHarnessOptions),
    ) -> Self {
        let mut app = open_app(home, workspace, adapter, edit);
        let id = DocumentId::new(9_100).unwrap();
        let mut document = super::open_document(id);
        app.mount_window(WindowId::PRIMARY, document.context_mut(), id)
            .expect("mount");
        Self {
            app,
            document,
            shaper: NanaTextShaper::default(),
            clock: std::time::Duration::ZERO,
            viewport: VIEWPORT,
        }
    }

    pub(super) fn store(&self) -> Store<WorkbenchStore> {
        self.app.window_session(WindowId::PRIMARY).unwrap().store
    }

    pub(super) fn send(&mut self, message: impl Into<DesktopMessage>) {
        self.try_send(message).expect("message");
    }

    pub(super) fn try_send(
        &mut self,
        message: impl Into<DesktopMessage>,
    ) -> Result<(), DesktopError> {
        let cx = self.document.context_mut();
        let handled = self
            .app
            .process_desktop_message(WindowId::PRIMARY, cx, None, message.into());
        self.layout();
        handled.map(|_| ())
    }

    pub(super) fn layout(&mut self) {
        self.document.context_mut().flush_reactive().unwrap();
        self.document
            .flush(
                LayoutViewport::new(self.viewport.width as f32, self.viewport.height as f32),
                &mut self.shaper,
            )
            .unwrap();
    }

    /// A conversation whose one turn writes `files`.
    pub(super) fn conversation(
        &mut self,
        adapter: &ScriptedAdapter,
        title: &str,
        files: &[(&str, &str)],
    ) -> String {
        let conversation = {
            let harness = self.app.harness_arc();
            let harness = harness.read().unwrap();
            let project = harness.list_projects().unwrap()[0].id.clone();
            let conversation = harness.create_conversation(Some(&project), title).unwrap();
            harness
                .set_conversation_lilia_permission_mode(
                    &conversation.id,
                    LiliaPermissionMode::Bypass,
                )
                .unwrap();
            let mut calls = files
                .iter()
                .map(|(path, content)| {
                    tool_call(
                        &format!("write-{path}"),
                        "workspace.write_file",
                        json!({ "path": path, "content": content }),
                    )
                })
                .collect::<Vec<_>>()
                .into_iter();
            adapter.set_script(move |_| calls.next().unwrap_or_else(|| text("完成")));
            harness
                .run_conversation_prompt(&conversation.id, title)
                .unwrap();
            conversation.id.as_str().to_owned()
        };
        self.show(&conversation);
        conversation
    }

    pub(super) fn show(&mut self, conversation: &str) {
        let cx = self.document.context_mut();
        self.app
            .select_conversation(WindowId::PRIMARY, cx, conversation)
            .expect("select conversation");
        self.app
            .open_activity_detail(WindowId::PRIMARY, cx, WorkbenchTab::Diff, None)
            .expect("open changes");
        self.send(CodingMsg::RefreshDiff);
    }

    /// Emits `event` as the view mounted at `target` would and handles what it sends.
    pub(super) fn emit<V: ComponentView, E: Send + 'static>(&mut self, target: &str, event: E) {
        let node = self
            .app
            .window_session(WindowId::PRIMARY)
            .unwrap()
            .targets
            .mounted_node_id(self.document.context().world(), target)
            .unwrap_or_else(|| panic!("{target} is not mounted"));
        let cx = self.document.context_mut();
        cx.update_component(Entity::<V>::from_stable_id(node), |_, cx| cx.emit(event))
            .expect("emit");
        for message in cx.take_program_messages() {
            let message = message.downcast::<DesktopMessage>().expect("message");
            self.send(*message);
        }
    }

    /// Whether the scrolled row around the control at `target` shows it whole.
    pub(super) fn is_in_row(&self, target: &str) -> bool {
        let context = self.document.context();
        let world = context.world();
        let session = self.app.window_session(WindowId::PRIMARY).unwrap();
        let node = session.targets.mounted_node_id(world, target).unwrap();
        let at = world.layout_box(node).unwrap();
        let mut row = world.parent_id(node).unwrap();
        while context
            .read(Entity::<ScrollView>::from_stable_id(row), |_| ())
            .is_err()
        {
            row = world.parent_id(row).unwrap();
        }
        let port = world.layout_box(row).unwrap();
        let left = at.x - world.scroll_offset(row).unwrap().x;
        left >= port.x - 0.5 && left + at.width <= port.x + port.width + 0.5
    }

    /// Whether nothing around the control at `target` cuts off its sides.
    pub(super) fn is_whole(&self, target: &str) -> bool {
        let world = self.document.context().world();
        let session = self.app.window_session(WindowId::PRIMARY).unwrap();
        let node = session.targets.mounted_node_id(world, target).unwrap();
        let at = world.node_viewport_bounds(node).unwrap();
        assert!(at.width > 0.0, "{target} is not laid out");
        std::iter::successors(world.parent_id(node), |node| world.parent_id(*node))
            .filter_map(|node| world.node_viewport_bounds(node))
            .all(|around| {
                at.x >= around.x - 0.5 && at.x + at.width <= around.x + around.width + 0.5
            })
    }

    pub(super) fn press(&mut self, target: &str) {
        self.emit::<Button, _>(target, Activate);
    }
}

pub(super) fn git(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

pub(super) fn repository() -> tempfile::TempDir {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.name", "Test"]);
    git(root, &["config", "user.email", "test@example.com"]);
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(root.join("src/a.rs"), "one\ntwo\nthree\nfour\n").unwrap();
    std::fs::write(root.join("src/b.rs"), "b\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "base"]);
    workspace
}

/// Paints what the window shows; `variable` names the directory to keep the image in.
pub(super) fn snapshot(
    desk: &mut Desk,
    snapshots: &mut OffscreenSnapshots,
    variable: &str,
    name: &str,
) {
    // Overlays fade in: one step starts the animation, the next one is past its end.
    for _ in 0..2 {
        desk.clock += std::time::Duration::from_secs(1);
        desk.document.context_mut().advance_animations(desk.clock);
        desk.layout();
    }
    let image = snapshots
        .paint_image(desk.document.scene(), desk.viewport, [0.0; 4], None, None)
        .unwrap();
    let pixels = image.pixels();
    assert!(
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px != &pixels[..4])
    );
    if let Some(out) = std::env::var_os(variable).map(std::path::PathBuf::from) {
        std::fs::create_dir_all(&out).unwrap();
        nana_ui_devtools::offscreen::write_png(
            &out.join(format!("{name}.png")),
            desk.viewport,
            pixels,
        )
        .unwrap();
    }
}
