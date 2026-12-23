use std::path::Path;

use lilia_harness::LspServerConfig;
use nana_ui::runtime::view::StorePath;
use nana_ui_platform::WindowId;
use serde_json::json;

use super::desk::{Desk, repository};
use super::support::{ScriptedAdapter, text};
use crate::messages::CodingMsg;
use crate::store::{
    FilesStoreStoreFields, ToolsStoreStoreFields, WorkbenchStoreStoreFields, WorkbenchTab,
    active_workspace_id,
};

/// Shows `path` in the editor of the conversation on screen.
fn open_file(desk: &mut Desk, path: &str) {
    let cx = desk.document.context_mut();
    desk.app
        .open_activity_detail(WindowId::PRIMARY, cx, WorkbenchTab::Files, None)
        .expect("open files");
    desk.app
        .select_workspace_file(WindowId::PRIMARY, cx, path)
        .expect("open file");
}

fn type_text(desk: &mut Desk, content: &str) {
    desk.send(CodingMsg::ReplaceSelectedFileContent(content.to_owned()));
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
    let server = home
        .path()
        .join(if cfg!(windows) { "lsp.exe" } else { "lsp" });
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
    std::fs::create_dir(home.path().join("config")).unwrap();
    std::fs::write(
        home.path().join("config/lsp.json"),
        json!({ "servers": [LspServerConfig {
            language_id: String::from("rust"),
            command: server.to_string_lossy().into_owned(),
            args: Vec::new(),
            extensions: vec![String::from("rs")],
            enabled: true,
            timeout_ms: 5_000,
            initialization_options: None,
        }] })
        .to_string(),
    )
    .unwrap();
    std::fs::write(workspace.path().join("src/a.rs"), "fn helper() {}\n").unwrap();
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut desk = Desk::open(home.path(), workspace.path(), &adapter);
    desk.conversation(&adapter, "one", &[]);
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
