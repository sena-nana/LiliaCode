use std::path::Path;
use std::sync::Arc;

use lilia_harness::{
    CheckKind, CheckOutcome, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode,
    LiliaPermissionMode, TestCount, TurnCheck, TurnSummary,
};
use nana_ui::NanaTextShaper;
use nana_ui::runtime::host::RuntimeDocument;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui::runtime::{Activate, Button, DocumentId, Entity, LayoutViewport, StableNodeId};
use nana_ui::theme::{ThemeAppearance, builtin_theme_arc};
use nana_ui_devtools::offscreen::{OffscreenSnapshots, Size, gpu_probe};
use nana_ui_platform::WindowId;
use serde_json::json;

use super::support::{Reply, ScriptedAdapter, text, tool_call, writer};
use crate::app::LiliaDesktopApp;
use crate::messages::{ConversationMsg, DesktopMessage, ProjectPageMsg};
use crate::store::{
    ComposerStoreStoreFields, ConversationStoreStoreFields, ProjectPageStoreStoreFields,
    ResultState, ShellStoreStoreFields, TurnResult, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkbenchTab,
};
use crate::target_ids::{
    CHECKPOINT_RESTORE_CONFIRM, TASK_DETAIL, turn_result_changes_target_id, turn_result_target_id,
    turn_result_task_target_id, turn_result_undo_target_id,
};

struct Desk {
    app: LiliaDesktopApp,
    document: RuntimeDocument,
    shaper: NanaTextShaper,
}

impl Desk {
    fn open(home: &Path, workspace: &Path, adapter: &Arc<ScriptedAdapter>) -> Self {
        let runtime = LiliaHarnessRuntime::open_with_options(
            writer(home),
            LiliaMode::Code,
            LiliaHarnessOptions {
                workspace_root: Some(workspace.to_path_buf()),
                providers: vec![adapter.config("scripted", "scripted-model")],
                default_provider_id: Some("scripted".into()),
                ..Default::default()
            },
        )
        .expect("open runtime");
        let mut app = LiliaDesktopApp::from_harness(runtime).expect("app");
        let id = DocumentId::new(9_200).unwrap();
        let mut document = RuntimeDocument::new(id);
        app.mount_window(WindowId::PRIMARY, document.context_mut(), id)
            .expect("mount");
        let mut desk = Self {
            app,
            document,
            shaper: NanaTextShaper::default(),
        };
        desk.layout(Size::new(1100, 800));
        desk
    }

    fn new_conversation(&mut self, workspace: &Path) -> String {
        let conversation = {
            let harness = self.app.harness_arc();
            let harness = harness.read().unwrap();
            let project = harness
                .create_project("demo", Some(&workspace.display().to_string()))
                .unwrap();
            let conversation = harness
                .create_conversation(Some(&project.id), "summary")
                .unwrap();
            harness
                .set_conversation_lilia_permission_mode(
                    &conversation.id,
                    LiliaPermissionMode::Bypass,
                )
                .unwrap();
            conversation.id.as_str().to_owned()
        };
        self.show(&conversation);
        conversation
    }

    fn show(&mut self, conversation: &str) {
        self.app
            .select_conversation(WindowId::PRIMARY, self.document.context_mut(), conversation)
            .expect("select conversation");
        self.layout(Size::new(1100, 800));
    }

    fn store(&self) -> Store<WorkbenchStore> {
        self.app.window_session(WindowId::PRIMARY).unwrap().store
    }

    fn layout(&mut self, size: Size) {
        self.document.context_mut().flush_reactive().unwrap();
        self.document
            .flush(
                LayoutViewport::new(size.width as f32, size.height as f32),
                &mut self.shaper,
            )
            .unwrap();
    }

    fn send(&mut self, message: impl Into<DesktopMessage>) {
        self.app
            .process_desktop_message(
                WindowId::PRIMARY,
                self.document.context_mut(),
                None,
                message.into(),
            )
            .expect("message");
        self.layout(Size::new(1100, 800));
    }

    /// Submits `prompt` from the composer; the agent makes `calls` and then answers.
    fn turn(&mut self, adapter: &ScriptedAdapter, prompt: &str, calls: Vec<Reply>) {
        let mut calls = calls.into_iter();
        adapter.set_script(move |_| calls.next().unwrap_or_else(|| text("完成")));
        self.store()
            .conversation()
            .composer()
            .draft_prompt()
            .set(prompt.to_owned());
        self.send(ConversationMsg::SubmitPrompt);
    }

    fn results(&self) -> Vec<TurnResult> {
        let results = self.store().conversation().turn_results().get_untracked();
        results.into_values().collect()
    }

    fn mounted(&self, target: &str) -> Option<StableNodeId> {
        self.app
            .window_session(WindowId::PRIMARY)
            .unwrap()
            .targets
            .mounted_node_id(self.document.context().world(), target)
    }

    fn press(&mut self, target: &str) {
        let node = self
            .mounted(target)
            .unwrap_or_else(|| panic!("{target} is not mounted"));
        let cx = self.document.context_mut();
        cx.update_component(Entity::<Button>::from_stable_id(node), |_, cx| {
            cx.emit(Activate)
        })
        .expect("press");
        for message in cx.take_program_messages() {
            self.send(*message.downcast::<DesktopMessage>().expect("message"));
        }
    }
}

fn write_call(path: &str, content: &str) -> Reply {
    tool_call(
        &format!("write-{path}"),
        "workspace.write_file",
        json!({ "path": path, "content": content }),
    )
}

#[test]
fn the_card_closes_turns_that_did_something_and_survives_later_edits_and_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    std::fs::write(root.join("a.txt"), "one\ntwo\n").unwrap();
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut desk = Desk::open(home.path(), root, &adapter);
    let conversation = desk.new_conversation(root);

    desk.turn(&adapter, "只是提问", Vec::new());
    assert!(desk.results().is_empty());

    desk.turn(&adapter, "改一下", vec![write_call("a.txt", "one\nTWO\n")]);
    let first = desk.results().pop().expect("a result");
    let card = turn_result_target_id(&first.turn_id);
    assert!(desk.mounted(&card).is_some());
    assert_eq!(
        (first.files_changed, first.added_lines, first.removed_lines),
        (1, 1, 1)
    );

    desk.turn(&adapter, "再改", vec![write_call("a.txt", "three\n")]);
    assert_eq!(desk.results().len(), 2);
    assert!(desk.results().contains(&first));
    drop(desk);

    std::fs::write(root.join("a.txt"), "edited by hand\n").unwrap();
    let mut desk = Desk::open(home.path(), root, &adapter);
    desk.show(&conversation);
    assert!(desk.results().contains(&first));
    assert!(desk.mounted(&card).is_some());
}

#[test]
fn the_card_leads_to_the_task_of_the_conversation() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut desk = Desk::open(home.path(), root, &adapter);
    let conversation = desk.new_conversation(root);
    desk.turn(&adapter, "写一个", vec![write_call("a.txt", "one\n")]);
    let turn = desk.results().pop().expect("a result").turn_id;
    let button = turn_result_task_target_id(&turn);
    assert!(desk.mounted(&button).is_none());

    desk.send(ProjectPageMsg::TaskFromConversation(conversation.clone()));
    let task = desk
        .store()
        .project_page()
        .conversation_tasks()
        .get_untracked()[&conversation]
        .clone();
    desk.show(&conversation);
    assert!(
        desk.mounted(&turn_result_changes_target_id(&turn))
            .is_some()
    );
    desk.press(&button);

    let shell = desk.store().shell();
    assert_eq!(shell.active_tab().get_untracked(), WorkbenchTab::Tasks);
    let page = desk.store().project_page();
    assert_eq!(page.selected().get_untracked(), task);
    assert!(desk.mounted(TASK_DETAIL).is_some());
}

#[test]
fn the_card_opens_the_changes_and_undoes_the_turn_after_confirmation() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut desk = Desk::open(home.path(), root, &adapter);
    desk.new_conversation(root);

    let only_command = tool_call(
        "version",
        "terminal.exec",
        json!({ "program": "git", "args": ["--version"] }),
    );
    desk.turn(&adapter, "看版本", vec![only_command]);
    let looked = desk.results().pop().expect("a result").turn_id;
    assert!(desk.mounted(&turn_result_target_id(&looked)).is_some());
    for target in [
        turn_result_changes_target_id(&looked),
        turn_result_undo_target_id(&looked),
    ] {
        assert!(desk.mounted(&target).is_none(), "nothing was changed");
    }

    desk.turn(&adapter, "改一下", vec![write_call("a.txt", "two\n")]);
    let changed = desk
        .results()
        .into_iter()
        .find(|result| result.files_changed > 0)
        .expect("a result")
        .turn_id;
    desk.press(&turn_result_changes_target_id(&changed));
    assert_eq!(
        desk.store().shell().active_tab().get_untracked(),
        WorkbenchTab::Diff
    );

    desk.press(&turn_result_undo_target_id(&changed));
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "two\n",
        "undoing waits for confirmation"
    );
    desk.press(CHECKPOINT_RESTORE_CONFIRM);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "one\n"
    );
}

fn check(command: &str, outcome: CheckOutcome, count: Option<(u64, u64)>) -> TurnCheck {
    TurnCheck {
        command: command.into(),
        kind: if command.contains("test") {
            CheckKind::Tests
        } else {
            CheckKind::Checks
        },
        outcome,
        count: count.map(|(passed, failed)| TestCount { passed, failed }),
    }
}

#[test]
fn passed_commands_never_hide_the_others() {
    let mut checks: Vec<_> = (0..8)
        .map(|n| check(&format!("cargo test {n}"), CheckOutcome::Passed, None))
        .collect();
    checks.push(check("cargo clippy", CheckOutcome::Unknown, None));
    checks.push(check("cargo test last", CheckOutcome::Failed, None));
    let result = TurnResult::from(TurnSummary {
        incomplete: false,
        turn_id: "turn".into(),
        duration_ms: 1,
        cost_usd: None,
        files_changed: 0,
        added_lines: 0,
        removed_lines: 0,
        checks,
        ran_commands: true,
        took_screenshot: false,
        unfinished_todos: Vec::new(),
    });
    let states: Vec<_> = result.lines.iter().map(|line| line.state).collect();
    assert_eq!(states[..2], [ResultState::Failed, ResultState::Unclear]);
    assert_eq!(result.lines.len(), 6, "five commands and one count");
}

#[test]
fn only_a_turn_that_did_nothing_else_is_shown_by_its_screenshot() {
    let alone = TurnSummary {
        incomplete: false,
        turn_id: "turn".into(),
        duration_ms: 1,
        cost_usd: None,
        files_changed: 0,
        added_lines: 0,
        removed_lines: 0,
        checks: Vec::new(),
        ran_commands: false,
        took_screenshot: true,
        unfinished_todos: Vec::new(),
    };
    let states = |summary: &TurnSummary| -> Vec<_> {
        let result = TurnResult::from(summary.clone());
        result.lines.iter().map(|line| line.state).collect()
    };
    assert_eq!(states(&alone), [ResultState::Screenshot]);
    let others = [
        TurnSummary {
            ran_commands: true,
            ..alone.clone()
        },
        TurnSummary {
            files_changed: 1,
            ..alone.clone()
        },
        TurnSummary {
            incomplete: true,
            ..alone
        },
    ];
    for other in &others {
        assert_eq!(states(other), [ResultState::NotRun]);
    }
}

/// Set `LILIA_RESULT_SNAPSHOT_DIR` to keep the images.
#[test]
fn the_card_fits_wide_and_narrow_windows_in_both_themes() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut desk = Desk::open(home.path(), root, &adapter);
    let conversation = desk.new_conversation(root);
    desk.turn(
        &adapter,
        "把界面和代理对任务的修改收到同一个入口，过期的修改要拒绝。",
        vec![write_call("product.rs", "one\n")],
    );
    let turn_id = desk.results().pop().expect("a result").turn_id;
    desk.send(ProjectPageMsg::TaskFromConversation(conversation.clone()));
    desk.show(&conversation);
    let passed = TurnSummary {
        incomplete: false,
        turn_id: turn_id.clone(),
        duration_ms: 252_000,
        cost_usd: Some(0.38),
        files_changed: 3,
        added_lines: 84,
        removed_lines: 31,
        checks: vec![check(
            "cargo test -p lilia-storage",
            CheckOutcome::Passed,
            Some((42, 0)),
        )],
        ran_commands: true,
        took_screenshot: false,
        unfinished_todos: vec!["移除旧的直接写入调用".into()],
    };
    let mixed = TurnSummary {
        incomplete: false,
        cost_usd: None,
        checks: vec![
            check("cargo clippy --all-targets", CheckOutcome::Passed, None),
            check(
                "cargo test -p lilia-desktop --lib -- a_long_filter_that_does_not_fit_beside_its_label --test-threads=1",
                CheckOutcome::Failed,
                Some((40, 2)),
            ),
            check("npm test | tail", CheckOutcome::Unknown, None),
        ],
        ..passed.clone()
    };
    let untested = TurnSummary {
        incomplete: false,
        checks: Vec::new(),
        unfinished_todos: Vec::new(),
        ..passed.clone()
    };
    let screenshot = TurnSummary {
        files_changed: 0,
        ran_commands: false,
        took_screenshot: true,
        ..untested.clone()
    };
    let out = std::env::var_os("LILIA_RESULT_SNAPSHOT_DIR").map(std::path::PathBuf::from);
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    for (theme_name, theme) in [
        ("dark", ThemeAppearance::Dark),
        ("light", ThemeAppearance::Light),
    ] {
        desk.document
            .context_mut()
            .set_theme_tokens(builtin_theme_arc(theme))
            .unwrap();
        for (name, summary, width) in [
            ("passed", &passed, 1100),
            ("mixed", &mixed, 1100),
            ("mixed-narrow", &mixed, 640),
            ("untested", &untested, 1100),
            ("screenshot", &screenshot, 1100),
            ("screenshot-narrow", &screenshot, 640),
        ] {
            let size = Size::new(width, 800);
            let result = TurnResult::from(summary.clone());
            desk.store()
                .conversation()
                .turn_results()
                .set([(turn_id.clone(), result)].into());
            for _ in 0..3 {
                desk.layout(size);
            }
            assert!(desk.mounted(&turn_result_target_id(&turn_id)).is_some());
            let image = snapshots
                .paint_image(desk.document.scene(), size, [0.0; 4], None, None)
                .unwrap();
            if let Some(out) = &out {
                std::fs::create_dir_all(out).unwrap();
                nana_ui_devtools::offscreen::write_png(
                    &out.join(format!("{name}-{theme_name}.png")),
                    size,
                    image.pixels(),
                )
                .unwrap();
            }
        }
    }
}
