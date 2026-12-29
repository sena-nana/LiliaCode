use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nana_ui::runtime::view::StorePath;
use nana_ui::runtime::{ActionMenu, ActionMenuItem, Activate, Entity};
use nana_ui::theme::{ThemeAppearance, builtin_theme_arc};
use nana_ui_devtools::offscreen::OffscreenSnapshots;
use nana_ui_platform::WindowId;
use serde_json::json;

use super::desk::{Desk, VIEWPORT, repository, snapshot};
use super::editor::{language_server, open_file, type_text};
use super::project_commands::{asked, texts};
use super::support::{ScriptedAdapter, text};
use super::workplace::Beside;
use crate::messages::{CodingMsg, ShellMsg};
use crate::store::{
    CodeHints, FilesStoreStoreFields, ShellStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields,
};
use crate::target_ids;

const QUESTION: &str = "代码提示没有开启";

fn open(home: &Path, root: &Path) -> Desk {
    let adapter: Arc<ScriptedAdapter> = ScriptedAdapter::with_script(|_| text("完成"));
    let mut desk = Desk::open(home, root, &adapter);
    desk.conversation(&adapter, "one", &[]);
    desk
}

/// What the language servers did.
fn log(home: &Path) -> Vec<String> {
    let log = std::fs::read_to_string(home.join("language-server.log")).unwrap_or_default();
    log.lines().map(str::to_owned).collect()
}

fn hints(store: nana_ui::runtime::view::Store<WorkbenchStore>) -> CodeHints {
    store.tools().files().code_hints().get_untracked()
}

/// Whether the strip above the text of the file asks.
fn is_asked(desk: &Desk) -> bool {
    let world = desk.document.context().world();
    let session = desk.app.window_session(WindowId::PRIMARY).unwrap();
    let button = session
        .targets
        .mounted_node_id(world, target_ids::FILES_CODE_HINTS_ASK_ON);
    assert_eq!(button.is_some(), texts(desk).contains(QUESTION));
    button.is_some()
}

fn look_up(desk: &mut Desk) -> bool {
    desk.send(CodingMsg::LspGotoDefinition {
        path: String::from("src/a.rs"),
        cursor: Some((0, 3)),
    });
    let jump = desk.store().tools().files().pending_editor_jump();
    let found = jump.get_untracked().is_some();
    jump.set(None);
    found
}

#[test]
fn a_language_server_starts_only_after_code_hints_were_turned_on() {
    let home = tempfile::tempdir().unwrap();
    language_server(home.path());
    let workspace = repository();
    let root = workspace.path().canonicalize().unwrap();
    std::fs::write(root.join("notes.txt"), "notes\n").unwrap();
    let mut desk = open(home.path(), &root);
    assert_eq!(asked(&desk), None);

    // Files open, change and are saved without any.
    open_file(&mut desk, "notes.txt");
    desk.layout();
    assert!(!is_asked(&desk));
    open_file(&mut desk, "src/a.rs");
    desk.layout();
    assert!(is_asked(&desk));
    type_text(&mut desk, "fn helper() {}\n");
    desk.send(CodingMsg::LspSyncUnsavedBuffer);
    desk.send(CodingMsg::SaveWorkspaceFile);
    let saved = std::fs::read_to_string(root.join("src/a.rs")).unwrap();
    assert_eq!(saved, "fn helper() {}\n");
    assert!(!look_up(&mut desk));
    let toast = desk.store().shell().toast_message().get_untracked();
    assert_eq!(toast, QUESTION);

    // Once is enough, also after a restart.
    desk.press(target_ids::FILES_CODE_HINTS_ASK_OFF);
    assert!(!is_asked(&desk));
    drop(desk);
    let mut desk = open(home.path(), &root);
    open_file(&mut desk, "src/a.rs");
    desk.layout();
    assert!(!is_asked(&desk) && !look_up(&mut desk));
    assert_eq!(log(home.path()), Vec::<String>::new());

    let mut beside = Beside::open(&mut desk, ShellMsg::RefreshProjectCommands);
    choose(&mut desk, target_ids::FILES_CODE_HINTS_ON);
    assert_eq!(log(home.path()), [format!("started {}", root.display())]);
    assert!(look_up(&mut desk));
    let window = |desk: &Desk| desk.app.window_session(Beside::WINDOW).unwrap().store;
    beside.send(&mut desk, ShellMsg::RefreshProjectCommands);
    assert_eq!(hints(window(&desk)), CodeHints::On);

    desk.send(CodingMsg::LspRefreshDiagnostics("src/a.rs".into()));
    let diagnostics = desk.store().tools().files().lsp_diagnostics();
    assert!(!diagnostics.get_untracked().is_empty());
    choose(&mut desk, target_ids::FILES_CODE_HINTS_OFF);
    assert!(diagnostics.get_untracked().is_empty());
    let deadline = Instant::now() + Duration::from_secs(60);
    while log(home.path()).len() < 2 {
        assert!(Instant::now() < deadline, "the server still runs");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!look_up(&mut desk) && !is_asked(&desk));
    assert_eq!(log(home.path()).len(), 2);
}

#[test]
fn a_question_about_commands_also_answers_for_code_hints() {
    for allowed in [true, false] {
        let home = tempfile::tempdir().unwrap();
        language_server(home.path());
        let workspace = repository();
        let root = workspace.path().canonicalize().unwrap();
        let server = json!({ "mcpServers": { "tools": { "command": "true" } } });
        std::fs::write(root.join(".mcp.json"), server.to_string()).unwrap();
        let mut desk = open(home.path(), &root);
        desk.layout();
        assert!(asked(&desk).unwrap().code_hints);
        assert!(texts(&desk).contains("打开代码文件时"));
        desk.press(if allowed {
            target_ids::PROJECT_COMMANDS_ALLOW
        } else {
            target_ids::PROJECT_COMMANDS_DECLINE
        });
        assert_eq!(asked(&desk), None);
        open_file(&mut desk, "src/a.rs");
        desk.layout();
        assert!(!is_asked(&desk));
        assert_eq!(hints(desk.store()) == CodeHints::On, allowed);

        // A command that comes later does not bring it up again.
        let server = json!({ "mcpServers": { "other": { "command": "true" } } });
        std::fs::write(root.join(".mcp.json"), server.to_string()).unwrap();
        desk.send(ShellMsg::RefreshProjectCommands);
        assert!(!asked(&desk).unwrap().code_hints);
    }
}

#[test]
fn a_dialog_does_not_replace_a_newer_answer_from_another_window() {
    let home = tempfile::tempdir().unwrap();
    language_server(home.path());
    let workspace = repository();
    let root = workspace.path().canonicalize().unwrap();
    let server = json!({ "mcpServers": { "tools": { "command": "true" } } });
    std::fs::write(root.join(".mcp.json"), server.to_string()).unwrap();
    let mut desk = open(home.path(), &root);
    assert!(asked(&desk).unwrap().code_hints);
    let mut beside = Beside::open(&mut desk, ShellMsg::RefreshProjectCommands);
    beside.send(&mut desk, CodingMsg::SetCodeHints(false));
    desk.send(ShellMsg::RefreshProjectCommands);
    desk.press(target_ids::PROJECT_COMMANDS_ALLOW);
    assert_eq!(asked(&desk), None);
    assert_eq!(hints(desk.store()), CodeHints::Off);
}

#[test]
fn a_dialog_does_not_answer_for_a_project_that_was_removed() {
    let home = tempfile::tempdir().unwrap();
    language_server(home.path());
    let (workspace, elsewhere) = (repository(), repository());
    let mut desk = open(home.path(), workspace.path());
    let root = elsewhere.path().canonicalize().unwrap();
    let server = json!({ "mcpServers": { "tools": { "command": "true" } } });
    std::fs::write(root.join(".mcp.json"), server.to_string()).unwrap();
    let harness = desk.app.harness_arc();
    let path = root.display().to_string();
    let create = || harness.read().unwrap().create_project("other", Some(&path));
    let project = create().unwrap().id;
    desk.send(ShellMsg::SelectProject(project.as_str().to_owned()));
    assert!(asked(&desk).unwrap().code_hints);
    harness.read().unwrap().delete_project(&project).unwrap();
    desk.send(ShellMsg::AnswerProjectCommands(true));
    assert_eq!(asked(&desk), None);
    assert_eq!(hints(desk.store()), CodeHints::Off);

    let project = create().unwrap().id;
    desk.send(ShellMsg::SelectProject(project.as_str().to_owned()));
    let asked = asked(&desk).unwrap();
    assert!(asked.code_hints && !asked.requests.is_empty());
}

#[test]
fn a_missing_language_server_is_named() {
    let home = tempfile::tempdir().unwrap();
    language_server(home.path());
    let server = home
        .path()
        .join(if cfg!(windows) { "lsp.exe" } else { "lsp" });
    std::fs::remove_file(&server).unwrap();
    let workspace = repository();
    let mut desk = open(home.path(), &workspace.path().canonicalize().unwrap());
    desk.send(CodingMsg::SetCodeHints(true));
    open_file(&mut desk, "src/a.rs");
    assert!(!look_up(&mut desk));
    let toast = desk.store().shell().toast_message().get_untracked();
    let missing = format!("这台电脑没有安装 {}", server.display());
    assert!(toast.ends_with(&missing), "{toast}");
}

fn open_menu(desk: &mut Desk) {
    let session = desk.app.window_session(WindowId::PRIMARY).unwrap();
    let context = desk.document.context_mut();
    let menu = session
        .targets
        .mounted_node_id(context.world(), target_ids::FILES_CODE_HINTS_MENU)
        .unwrap();
    context
        .update_component(Entity::<ActionMenu>::from_stable_id(menu), |menu, _| {
            menu.popover.open = true;
        })
        .unwrap();
}

fn choose(desk: &mut Desk, item: &str) {
    open_menu(desk);
    desk.layout();
    desk.emit::<ActionMenuItem, _>(item, Activate);
}

#[test]
fn every_action_of_a_file_is_in_sight_in_a_narrow_window() {
    let home = tempfile::tempdir().unwrap();
    language_server(home.path());
    let workspace = repository();
    let mut desk = open(home.path(), &workspace.path().canonicalize().unwrap());
    let actions = [
        target_ids::FILES_CODE_HINTS_MENU,
        target_ids::FILES_SAVE,
        target_ids::FILES_REVEAL_IN_FM,
        target_ids::FILES_RENAME,
        target_ids::FILES_DELETE,
    ];
    for width in [VIEWPORT.width, 760] {
        desk.viewport.width = width;
        open_file(&mut desk, "src/a.rs");
        desk.layout();
        desk.layout();
        for action in actions {
            assert!(desk.is_whole(action), "{action} at {width}");
        }
    }
}

/// Set `LILIA_CODE_HINTS_SNAPSHOT_DIR` to keep the images.
#[test]
fn code_hints_fit_in_both_themes_and_a_narrow_window() {
    const VARIABLE: &str = "LILIA_CODE_HINTS_SNAPSHOT_DIR";
    let mut snapshots = OffscreenSnapshots::new().expect("offscreen GPU adapter unavailable");
    for (theme_name, theme) in [
        ("dark", ThemeAppearance::Dark),
        ("light", ThemeAppearance::Light),
    ] {
        for width in [VIEWPORT.width, 760] {
            let name = |step: &str| format!("{step}-{theme_name}-{width}");
            let home = tempfile::tempdir().unwrap();
            language_server(home.path());
            let workspace = repository();
            let root = workspace.path().canonicalize().unwrap();
            let source = "use crate::store::Store;\n\npub fn save(task: &Task) -> Result<()> {\n    let entry = writer();\n    entry.save(task)?;\n    Ok(())\n}\n";
            std::fs::write(root.join("src/a.rs"), source).unwrap();
            let mut desk = open(home.path(), &root);
            desk.viewport.width = width;
            desk.document
                .context_mut()
                .set_theme_tokens(builtin_theme_arc(theme))
                .unwrap();
            open_file(&mut desk, "src/a.rs");
            snapshot(&mut desk, &mut snapshots, VARIABLE, &name("asks"));
            open_menu(&mut desk);
            snapshot(&mut desk, &mut snapshots, VARIABLE, &name("asks-menu"));
            desk.press(target_ids::FILES_CODE_HINTS_ASK_ON);
            snapshot(&mut desk, &mut snapshots, VARIABLE, &name("on"));
            open_menu(&mut desk);
            snapshot(&mut desk, &mut snapshots, VARIABLE, &name("on-menu"));
            desk.send(CodingMsg::SetCodeHints(false));
            snapshot(&mut desk, &mut snapshots, VARIABLE, &name("off"));
            look_up(&mut desk);
            snapshot(&mut desk, &mut snapshots, VARIABLE, &name("off-look-up"));
        }
    }
}
