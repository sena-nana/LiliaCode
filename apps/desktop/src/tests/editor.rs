use std::path::Path;

use lilia_harness::LspServerConfig;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui::runtime::{Activate, Entity, IconButton, TextArea, TextSelection};
use nana_ui::theme::{ThemeAppearance, builtin_theme_arc};
use nana_ui_devtools::offscreen::OffscreenSnapshots;
use nana_ui_platform::WindowId;
use serde_json::json;

use super::desk::{Desk, repository, snapshot};
use super::support::{ScriptedAdapter, text};
use crate::messages::{CodingMsg, ConversationMsg, DesktopMessage, ParallelChoice, WorkplaceMsg};
use crate::store::{
    ComposerEditorFile, ComposerStoreStoreFields, ConversationStoreStoreFields,
    FilesStoreStoreFields, LiveStreamStoreStoreFields, ShellStoreStoreFields,
    TimelineStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkbenchTab, active_workspace_id, composer_editor_files_untracked,
};
use crate::target_ids;

/// Shows `path` in the editor of the conversation on screen.
pub(super) fn open_file(desk: &mut Desk, path: &str) {
    let cx = desk.document.context_mut();
    desk.app
        .open_activity_detail(WindowId::PRIMARY, cx, WorkbenchTab::Files, None)
        .expect("open files");
    desk.app
        .select_workspace_file(WindowId::PRIMARY, cx, path)
        .expect("open file");
}

/// Sets up a language server for Rust that leaves a line in `language-server.log` when it starts and
/// when it ends.
pub(super) fn language_server(home: &Path) {
    let server = home.join(if cfg!(windows) { "lsp.exe" } else { "lsp" });
    let compiled =
        std::process::Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../crates/plugins/lilia-plugin-coding/tests/fixtures/lsp_server.rs"
            ))
            .arg("-o")
            .arg(&server)
            .status()
            .unwrap();
    assert!(compiled.success());
    std::fs::create_dir_all(home.join("config")).unwrap();
    std::fs::write(
        home.join("config/lsp.json"),
        json!({ "servers": [LspServerConfig {
            language_id: String::from("rust"),
            command: server.to_string_lossy().into_owned(),
            args: vec![home.join("language-server.log").to_string_lossy().into_owned()],
            extensions: vec![String::from("rs")],
            enabled: true,
            timeout_ms: 20_000,
            initialization_options: None,
        }] })
        .to_string(),
    )
    .unwrap();
}

/// The editor itself does this and then sends [`CodingMsg::MarkWorkspaceFileDirty`].
pub(crate) fn type_into_store(store: Store<WorkbenchStore>, content: &str) {
    let files = store.tools().files();
    files.selected_file_content().set(content.to_owned());
}

pub(super) fn type_text(desk: &mut Desk, content: &str) {
    type_into_store(desk.store(), content);
    desk.send(CodingMsg::MarkWorkspaceFileDirty);
}

fn read(root: &Path, path: &str) -> String {
    std::fs::read_to_string(root.join(path)).unwrap()
}

#[test]
fn the_agent_waits_for_a_file_with_unsaved_edits_to_be_saved() {
    let home = tempfile::tempdir().unwrap();
    let workspace = repository();
    let root = workspace.path();
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut desk = Desk::open(home.path(), root, &adapter);
    desk.conversation(&adapter, "one", &[]);
    open_file(&mut desk, "src/a.rs");
    type_text(&mut desk, "mine\n");

    let agent = &[("src/a.rs", "agent\n"), ("src/b.rs", "agent\n")];
    desk.conversation(&adapter, "two", agent);
    assert_eq!(read(root, "src/a.rs"), "one\ntwo\nthree\nfour\n");
    assert_eq!(read(root, "src/b.rs"), "agent\n");

    open_file(&mut desk, "src/a.rs");
    desk.send(CodingMsg::SaveWorkspaceFile);
    assert_eq!(read(root, "src/a.rs"), "mine\n");
    desk.conversation(&adapter, "three", agent);
    assert_eq!(read(root, "src/a.rs"), "agent\n");
}

#[test]
fn text_typed_during_a_save_stays_unsaved() {
    let home = tempfile::tempdir().unwrap();
    let workspace = repository();
    let root = workspace.path();
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut desk = Desk::open(home.path(), root, &adapter);
    desk.conversation(&adapter, "one", &[]);
    open_file(&mut desk, "src/a.rs");
    type_text(&mut desk, "saved, and more\n");
    std::fs::write(root.join("src/a.rs"), "saved\n").unwrap();
    let project_id = active_workspace_id(desk.store());
    desk.send(CodingMsg::WorkspaceFileSaved {
        project_id,
        rel_path: String::from("src/a.rs"),
        result: Ok(String::from("saved\n")),
    });
    let store = desk.store().tools().files();
    assert!(store.selected_file_dirty().get_untracked());

    // The disk holds what was saved, so this is not a conflict.
    desk.send(CodingMsg::SaveWorkspaceFile);
    assert!(!store.selected_file_disk_conflict().get_untracked());
    assert!(!store.selected_file_dirty().get_untracked());
    assert_eq!(read(root, "src/a.rs"), "saved, and more\n");
}

#[test]
fn a_definition_is_looked_up_in_the_text_of_the_editor() {
    let home = tempfile::tempdir().unwrap();
    let workspace = repository();
    language_server(home.path());
    std::fs::write(workspace.path().join("src/a.rs"), "fn helper() {}\n").unwrap();
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut desk = Desk::open(home.path(), workspace.path(), &adapter);
    desk.conversation(&adapter, "one", &[]);
    desk.send(CodingMsg::SetCodeHints(true));
    open_file(&mut desk, "src/a.rs");
    type_text(&mut desk, "// new\n// lines\nfn helper() {}\n");

    desk.send(CodingMsg::LspGotoDefinition {
        path: String::from("src/a.rs"),
        cursor: Some((2, 3)),
    });
    let jump = desk
        .store()
        .tools()
        .files()
        .pending_editor_jump()
        .get_untracked();
    let (path, line, column, _) = jump.expect("a place to go to");
    assert_eq!((path.as_str(), line, column), ("src/a.rs", 3, 4));
}

/// Selects the text between two byte offsets of the editor.
fn select(desk: &mut Desk, anchor: usize, focus: usize) {
    desk.layout();
    let node = desk
        .app
        .window_session(WindowId::PRIMARY)
        .unwrap()
        .targets
        .mounted_node_id(desk.document.context().world(), target_ids::FILES_EDITOR)
        .expect("editor");
    desk.document
        .context_mut()
        .update_component(Entity::<TextArea>::from_stable_id(node), |editor, _| {
            editor.state.selection = TextSelection {
                anchor,
                focus,
                ..TextSelection::caret(focus)
            };
        })
        .expect("select");
}

fn turn_to_composer(desk: &mut Desk) {
    let session = desk.app.window_session(WindowId::PRIMARY).unwrap();
    let document = session.document;
    let node = session
        .targets
        .mounted_node_id(desk.document.context().world(), target_ids::COMPOSER_INPUT)
        .expect("composer");
    let cx = desk.document.context_mut();
    cx.focus_node(document, node).expect("focus");
    for message in cx.take_program_messages() {
        desk.send(*message.downcast::<DesktopMessage>().expect("message"));
    }
}

fn send_prompt(desk: &mut Desk, prompt: &str) {
    desk.send(ConversationMsg::DraftPromptChanged(prompt.to_owned()));
    desk.send(ConversationMsg::SubmitPrompt);
}

/// Everything the model was shown in its latest request.
fn shown_to_the_model(adapter: &ScriptedAdapter) -> String {
    let request = adapter.requests().pop().expect("request");
    request
        .request
        .messages
        .iter()
        .map(|message| message.content.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

fn chip(path: &str, lines: Option<(u32, u32)>, unsaved: bool) -> ComposerEditorFile {
    ComposerEditorFile {
        path: path.to_owned(),
        lines,
        unsaved,
    }
}

#[test]
fn what_the_user_edits_goes_along_with_a_message() {
    let home = tempfile::tempdir().unwrap();
    let workspace = repository();
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut desk = Desk::open(home.path(), workspace.path(), &adapter);
    desk.conversation(&adapter, "one", &[]);
    open_file(&mut desk, "src/b.rs");
    type_text(&mut desk, "b edited\n");
    open_file(&mut desk, "src/a.rs");
    type_text(&mut desk, "one\nTWO\nthree\nfour\n");
    // From the middle of line 2 to the start of line 4.
    select(&mut desk, 5, 14);
    turn_to_composer(&mut desk);
    let store = desk.store();
    let a = chip("src/a.rs", Some((2, 3)), true);
    let b = chip("src/b.rs", None, true);
    assert_eq!(
        composer_editor_files_untracked(store),
        [a.clone(), b.clone()]
    );

    desk.emit::<IconButton, _>(
        &target_ids::composer_editor_file_skip_target_id("src/b.rs"),
        Activate,
    );
    assert_eq!(
        composer_editor_files_untracked(store),
        std::slice::from_ref(&a)
    );
    send_prompt(&mut desk, "看看这里");
    let shown = shown_to_the_model(&adapter);
    assert!(shown.contains("```\nTWO\nthree\n```"), "{shown}");
    assert!(shown.contains("-two\n+TWO"), "{shown}");
    assert!(!shown.contains("b edited"), "{shown}");

    let sent = store
        .conversation()
        .timeline()
        .timeline_entries()
        .get_untracked()
        .into_iter()
        .rfind(|row| row.can_edit())
        .expect("message");
    assert_eq!(sent.markdown, "看看这里");
    assert_eq!(sent.attached_files.len(), 1);
    assert_eq!(sent.attached_files[0].lines, Some((2, 3)));
    assert!(sent.attached_files[0].unsaved);

    // Taking a file off counts for one message.
    assert_eq!(composer_editor_files_untracked(store), [a, b]);
}

/// Edits a file while no conversation exists yet and takes it off the message.
fn take_edited_file_off_a_new_message(desk: &mut Desk) {
    assert_eq!(desk.active(), "");
    open_file(desk, "src/a.rs");
    type_text(desk, "not for the agent\n");
    let store = desk.store();
    assert_eq!(
        composer_editor_files_untracked(store),
        [chip("src/a.rs", None, true)]
    );
    desk.send(ConversationMsg::SkipEditorFile(String::from("src/a.rs")));
    assert_eq!(composer_editor_files_untracked(store), []);
}

#[test]
fn a_file_taken_off_stays_off_when_the_conversation_is_created() {
    let home = tempfile::tempdir().unwrap();
    let workspace = repository();
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut desk = Desk::open(home.path(), workspace.path(), &adapter);
    take_edited_file_off_a_new_message(&mut desk);
    desk.send(WorkplaceMsg::Choose { worktree: true });
    assert_ne!(desk.active(), "");
    assert_eq!(composer_editor_files_untracked(desk.store()), []);
    send_prompt(&mut desk, "开始");
    let shown = shown_to_the_model(&adapter);
    assert!(!shown.contains("not for the agent"), "{shown}");
}

#[test]
fn a_file_taken_off_stays_off_while_another_conversation_is_at_work() {
    for choice in [ParallelChoice::Wait, ParallelChoice::Worktree] {
        let home = tempfile::tempdir().unwrap();
        let workspace = repository();
        let adapter = ScriptedAdapter::new(vec![text("完成")]);
        let mut desk = Desk::open(home.path(), workspace.path(), &adapter);
        // Another window started a conversation in the project meanwhile.
        let busy = desk.conversation(&adapter, "one", &[]);
        let shown = desk.store().shell().active_conversation_id();
        shown.set(String::new());
        take_edited_file_off_a_new_message(&mut desk);
        let live = desk.store().conversation().live();
        live.generating_conversation_ids().set(vec![busy]);
        send_prompt(&mut desk, "开始");
        assert_eq!(desk.active(), "", "the user is asked first");
        desk.send(WorkplaceMsg::Parallel(choice));
        let queued = desk.store().conversation().composer().queued_prompts();
        if choice == ParallelChoice::Wait {
            assert_eq!(queued.get_untracked()[0].editor, None);
        } else {
            let shown = shown_to_the_model(&adapter);
            assert!(shown.contains("开始"), "{shown}");
            assert!(!shown.contains("not for the agent"), "{shown}");
        }
    }
}

#[test]
fn a_newer_file_on_disk_is_not_told_as_an_edit_of_the_user() {
    let home = tempfile::tempdir().unwrap();
    let workspace = repository();
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut desk = Desk::open(home.path(), workspace.path(), &adapter);
    desk.conversation(&adapter, "one", &[]);
    open_file(&mut desk, "src/a.rs");
    type_text(&mut desk, "one\nTWO\nthree\nfour\n");
    let note = "also changed after the user opened it";
    send_prompt(&mut desk, "一");
    assert!(!shown_to_the_model(&adapter).contains(note));
    std::fs::write(
        workspace.path().join("src/a.rs"),
        "one\ntwo\nthree\nfour\nfive\n",
    )
    .unwrap();
    send_prompt(&mut desk, "二");
    let shown = shown_to_the_model(&adapter);
    assert!(shown.contains(note), "{shown}");
}

#[test]
fn a_queued_message_keeps_the_editor_as_it_was_when_sent() {
    let home = tempfile::tempdir().unwrap();
    let workspace = repository();
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut desk = Desk::open(home.path(), workspace.path(), &adapter);
    let conversation = desk.conversation(&adapter, "one", &[]);
    open_file(&mut desk, "src/a.rs");
    type_text(&mut desk, "when sent\n");
    desk.send(ConversationMsg::DraftPromptChanged(String::from("稍后")));
    let cx = desk.document.context_mut();
    desk.app
        .enqueue_active_composer_prompt(WindowId::PRIMARY, cx)
        .unwrap();
    type_text(&mut desk, "typed later\n");
    let item = desk
        .store()
        .conversation()
        .composer()
        .queued_prompts()
        .get_untracked()
        .remove(0);
    let cx = desk.document.context_mut();
    desk.app
        .dispatch_queued_prompt_sync(WindowId::PRIMARY, cx, &conversation, item)
        .unwrap();
    let shown = shown_to_the_model(&adapter);
    assert!(shown.contains("+when sent"), "{shown}");
    assert!(!shown.contains("typed later"), "{shown}");
}

#[test]
fn only_what_the_user_has_in_front_or_unsaved_is_offered() {
    let home = tempfile::tempdir().unwrap();
    let workspace = repository();
    std::fs::write(workspace.path().join(".env"), "TOKEN=1\n").unwrap();
    std::fs::write(workspace.path().join(".gitignore"), "ignored.txt\n").unwrap();
    std::fs::write(workspace.path().join("ignored.txt"), "TOKEN=1\n").unwrap();
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut desk = Desk::open(home.path(), workspace.path(), &adapter);
    desk.conversation(&adapter, "one", &[]);
    let store = desk.store();
    open_file(&mut desk, "src/a.rs");
    assert_eq!(
        composer_editor_files_untracked(store),
        [chip("src/a.rs", None, false)]
    );
    let cx = desk.document.context_mut();
    desk.app
        .toggle_right_panel(WindowId::PRIMARY, cx, WorkbenchTab::Files)
        .unwrap();
    assert_eq!(composer_editor_files_untracked(store), []);
    for path in [".env", "ignored.txt"] {
        open_file(&mut desk, path);
        type_text(&mut desk, "TOKEN=2\n");
        assert_eq!(composer_editor_files_untracked(store), [], "{path}");
    }
}

/// Set `LILIA_EDITOR_SNAPSHOT_DIR` to keep the images.
#[test]
fn attached_files_fit_in_both_themes() {
    let home = tempfile::tempdir().unwrap();
    let workspace = repository();
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut desk = Desk::open(home.path(), workspace.path(), &adapter);
    desk.conversation(&adapter, "one", &[]);
    let long = format!("src/{}.rs", "a_rather_long_module_name".repeat(4));
    std::fs::write(workspace.path().join(&long), "x\n").unwrap();
    for path in ["src/b.rs", long.as_str(), "src/a.rs"] {
        open_file(&mut desk, path);
        type_text(&mut desk, "one\nTWO\nthree\nfour\n");
    }
    select(&mut desk, 5, 14);
    send_prompt(&mut desk, "过期的修改要返回当前版本号。");
    desk.send(ConversationMsg::DraftPromptChanged(String::from(
        "这个判断要不要放进事务里？",
    )));
    let mut snapshots = OffscreenSnapshots::new().expect("offscreen");
    for (name, theme) in [
        ("dark", ThemeAppearance::Dark),
        ("light", ThemeAppearance::Light),
    ] {
        desk.document
            .context_mut()
            .set_theme_tokens(builtin_theme_arc(theme))
            .unwrap();
        desk.layout();
        snapshot(
            &mut desk,
            &mut snapshots,
            "LILIA_EDITOR_SNAPSHOT_DIR",
            &format!("editor-context-{name}"),
        );
    }
}
