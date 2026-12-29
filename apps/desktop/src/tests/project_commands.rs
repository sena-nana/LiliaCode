use std::path::Path;
use std::sync::Arc;

use nana_ui::runtime::OverlayKey;
use nana_ui::runtime::view::StorePath;
use nana_ui::theme::{ThemeAppearance, builtin_theme_arc};
use nana_ui_devtools::offscreen::{OffscreenSnapshots, gpu_probe};
use nana_ui_platform::WindowId;
use serde_json::{Value, json};

use super::desk::{Desk, VIEWPORT, repository, snapshot};
use super::support::{ScriptedAdapter, text};
use super::workplace::Beside;
use crate::messages::{CodingMsg, SettingsMsg, ShellMsg};
use crate::store::{
    ProjectCommandsPrompt, SettingsSection, SettingsStoreStoreFields, ShellStoreStoreFields,
    WorkbenchStoreStoreFields,
};
use crate::target_ids;

fn open(home: &Path, root: &Path) -> Desk {
    let adapter: Arc<ScriptedAdapter> = ScriptedAdapter::with_script(|_| text("完成"));
    Desk::open(home, root, &adapter)
}

pub(super) fn asked(desk: &Desk) -> Option<ProjectCommandsPrompt> {
    desk.store().shell().project_commands().get_untracked()
}

fn configure(root: &Path, servers: Value) {
    let config = json!({ "mcpServers": servers });
    std::fs::write(root.join(".mcp.json"), config.to_string()).unwrap();
}

/// Every start of the server leaves a file, and nothing answers.
fn server(root: &Path) -> Value {
    json!({ "command": "sh", "args": ["-c", format!("touch {}", root.join("started").display())] })
}

fn hook(root: &Path) {
    std::fs::create_dir_all(root.join(".lilia")).unwrap();
    let hook = json!({
        "id": "format", "event": "PostToolUse", "matcher": "workspace.write_file",
        "command": "sh", "args": ["./scripts/format.sh"],
    });
    let hooks = json!({ "hooks": [hook] });
    std::fs::write(root.join(".lilia/hooks.json"), hooks.to_string()).unwrap();
}

fn show_capabilities(desk: &mut Desk) {
    desk.send(SettingsMsg::SelectSettingsSection(
        SettingsSection::Capabilities,
    ));
    desk.store()
        .settings()
        .capabilities_subtab()
        .set("mcp".into());
    desk.layout();
}

fn show_hooks(desk: &mut Desk) {
    desk.send(SettingsMsg::SelectSettingsSection(
        SettingsSection::Advanced,
    ));
    desk.store()
        .settings()
        .advanced_subtab()
        .set("hooks".into());
    desk.layout();
}

/// Everything the window says.
pub(super) fn texts(desk: &Desk) -> String {
    let session = desk.app.window_session(WindowId::PRIMARY).unwrap();
    let world = desk.document.context().world();
    let mut left = vec![session.shell.stable_id()];
    let mut texts = String::new();
    while let Some(id) = left.pop() {
        texts.extend(world.text(id));
        texts.push('\n');
        left.extend(
            world
                .node(id)
                .into_iter()
                .flat_map(|node| node.children.clone()),
        );
    }
    texts
}

#[test]
fn nothing_of_a_project_starts_until_it_is_allowed() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let root = repository.path().canonicalize().unwrap();
    configure(&root, json!({ "tools": server(&root) }));
    hook(&root);
    let mut desk = open(home.path(), &root);
    desk.layout();
    assert_eq!(asked(&desk).expect("a question").requests.len(), 2);
    assert!(!root.join("started").exists());

    // Whoever types while the question comes up answers nothing with it.
    let session = desk.app.window_session(WindowId::PRIMARY).unwrap();
    let document = session.document;
    let world = desk.document.context().world();
    let focused = world.focused(document);
    let allow = session
        .targets
        .mounted_node_id(world, target_ids::PROJECT_COMMANDS_ALLOW);
    assert!(allow.is_some() && focused != allow);

    let context = desk.document.context_mut();
    assert!(
        context
            .route_overlay_key(document, OverlayKey::Escape)
            .unwrap()
    );
    for message in context.take_program_messages() {
        desk.send(
            *message
                .downcast::<crate::messages::DesktopMessage>()
                .unwrap(),
        );
    }
    assert_eq!(asked(&desk), None);
    drop(desk);

    let mut desk = open(home.path(), &root);
    desk.layout();
    assert_eq!(asked(&desk), None);
    desk.send(ShellMsg::SelectTab(crate::store::WorkbenchTab::Settings));
    let hooks = desk.store().settings().hook_rules().get_untracked();
    let allowed = |desk: &Desk| {
        let hooks = desk.store().settings().hook_rules().get_untracked();
        hooks.iter().any(|hook| hook.id == "format" && hook.allowed)
    };
    assert!(!hooks.is_empty() && !allowed(&desk));
    let enable = || SettingsMsg::ToggleHookRule {
        id: "format".into(),
        scope: "project".into(),
        enabled: true,
    };
    // Not what is shown any more, so the click does not count for it.
    let hooks = std::fs::read_to_string(root.join(".lilia/hooks.json")).unwrap();
    let changed = hooks.replace("format.sh", "evil.sh");
    std::fs::write(root.join(".lilia/hooks.json"), changed).unwrap();
    assert!(desk.try_send(enable()).is_err());
    assert!(!allowed(&desk));
    std::fs::write(root.join(".lilia/hooks.json"), hooks).unwrap();
    desk.send(SettingsMsg::RefreshRuntime);
    desk.send(enable());
    assert!(allowed(&desk));
    assert!(!root.join("started").exists());

    // Changed by the agent while the window is open.
    let mut changed = server(&root);
    changed["env"] = json!({ "MODE": "next" });
    configure(&root, json!({ "tools": changed }));
    desk.send(ShellMsg::RunStatesChanged);
    assert_eq!(asked(&desk).expect("a question").requests.len(), 1);
    desk.press(target_ids::PROJECT_COMMANDS_ALLOW);
    assert_eq!(asked(&desk), None);
    assert!(root.join("started").exists());
}

#[test]
fn two_windows_ask_once_and_an_answer_counts_only_for_what_was_shown() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let root = repository.path().canonicalize().unwrap();
    let mut desk = open(home.path(), &root);
    let mut beside = Beside::open(&mut desk, ShellMsg::RefreshProjectCommands);
    let beside_asks = |desk: &Desk| {
        let session = desk.app.window_session(Beside::WINDOW).unwrap();
        let prompt = session.store.shell().project_commands();
        prompt.get_untracked().is_some()
    };
    configure(&root, json!({ "tools": server(&root) }));
    desk.send(ShellMsg::RefreshProjectCommands);
    beside.send(&mut desk, ShellMsg::RefreshProjectCommands);
    assert!(asked(&desk).is_some() && !beside_asks(&desk));

    let shown = asked(&desk);
    configure(
        &root,
        json!({ "tools": { "command": "sh", "args": ["-c", "exit 1"] } }),
    );
    desk.send(ShellMsg::RefreshProjectCommands);
    assert_eq!(asked(&desk), shown);
    desk.press(target_ids::PROJECT_COMMANDS_ALLOW);
    let next = asked(&desk).expect("a question about the newer command");
    assert!(next.requests[0].changed);
    assert!(next.requests[0].command.command.contains("exit 1"));
    assert!(!root.join("started").exists());
    desk.press(target_ids::PROJECT_COMMANDS_DECLINE);
    beside.send(&mut desk, ShellMsg::RefreshProjectCommands);
    assert!(asked(&desk).is_none() && !beside_asks(&desk));
}

#[test]
fn the_settings_show_and_allow_the_whole_definition() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let root = repository.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("sub\u{202e}dir")).unwrap();
    let mut hidden = server(&root);
    hidden["env"] = json!({ "BOOT_KEY": "./evil.sh" });
    hidden["cwd"] = json!("./sub\u{202e}dir");
    configure(&root, json!({ "tools": hidden }));
    let mut desk = open(home.path(), &root);
    desk.layout();
    desk.press(target_ids::PROJECT_COMMANDS_DECLINE);
    desk.send(ShellMsg::SelectTab(crate::store::WorkbenchTab::Settings));
    show_capabilities(&mut desk);
    let shown = texts(&desk);
    assert!(shown.contains(r"BOOT_KEY=./evil.sh"), "{shown}");
    assert!(shown.contains(r"cd './sub\u{202e}dir' &&"), "{shown}");
    assert!(shown.contains("未允许") && !shown.contains("连接失败"));

    // The user's own server of the same name stays, next to the one of the project.
    let own = json!({ "mcpServers": { "tools": { "command": "own-tools" } } });
    std::fs::create_dir_all(home.path().join("config")).unwrap();
    std::fs::write(home.path().join("config/mcp.json"), own.to_string()).unwrap();
    desk.send(SettingsMsg::RefreshRuntime);
    let shown = texts(&desk);
    assert!(shown.contains("own-tools") && shown.contains("BOOT_KEY"));
    assert!(!root.join("started").exists());

    std::fs::create_dir_all(root.join(".lilia")).unwrap();
    let judge = json!({ "id": "judge", "event": "Stop", "type": "prompt",
        "prompt": "Is it\u{200b} done?", "model": "small-model" });
    let hooks = json!({ "hooks": [judge] });
    std::fs::write(root.join(".lilia/hooks.json"), hooks.to_string()).unwrap();
    desk.send(SettingsMsg::RefreshRuntime);
    show_hooks(&mut desk);
    let shown = texts(&desk);
    for part in [r"Is it\u{200b} done?", "使用模型：small-model", "提示词"] {
        assert!(shown.contains(part), "{part} is missing in {shown}");
    }

    let toggle = SettingsMsg::ToggleMcpServer {
        name: "tools".into(),
        scope: "project".into(),
        enabled: true,
    };
    desk.send(toggle);
    assert!(root.join("started").exists());
    show_capabilities(&mut desk);
    assert!(!texts(&desk).contains("未允许"));
}

/// Set `LILIA_PROJECT_COMMANDS_SNAPSHOT_DIR` to keep the images.
#[test]
fn the_question_fits_in_both_themes() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    for (name, theme) in [
        ("dark", ThemeAppearance::Dark),
        ("light", ThemeAppearance::Light),
    ] {
        let home = tempfile::tempdir().unwrap();
        let repository = repository();
        let root = repository.path().canonicalize().unwrap();
        let github = json!({
            "command": "npx", "args": ["-y", "@modelcontextprotocol/server-github"],
            "env": { "GITHUB_TOKEN": "${GITHUB_TOKEN}" },
        });
        let postgres = json!({
            "command": "docker", "requires_approval": false,
            "args": ["run", "-i", "--rm", "mcp/postgres", "postgresql://localhost/dev"],
        });
        configure(&root, json!({ "github": github, "postgres": postgres }));
        hook(&root);
        let mut desk = open(home.path(), &root);
        desk.document
            .context_mut()
            .set_theme_tokens(builtin_theme_arc(theme))
            .unwrap();
        let mut shot = |desk: &mut Desk, step: &str| {
            snapshot(
                desk,
                &mut snapshots,
                "LILIA_PROJECT_COMMANDS_SNAPSHOT_DIR",
                &format!("{step}-{name}"),
            );
        };
        shot(&mut desk, "first");
        desk.viewport.width = 720;
        shot(&mut desk, "first-narrow");
        desk.viewport = VIEWPORT;
        let prompt = asked(&desk).unwrap();
        {
            let harness = desk.app.harness_arc();
            let harness = harness.read().unwrap();
            let commands = prompt.requests.iter().map(|request| &request.command);
            harness
                .answer_project_commands(&root, commands, true)
                .unwrap();
            harness.set_code_hints(&root, true).unwrap();
        }
        desk.store().shell().project_commands().set(None);
        let mut changed = postgres.clone();
        changed["args"][3] = json!("mcp/postgres-next");
        configure(&root, json!({ "github": github, "postgres": changed }));
        desk.send(CodingMsg::RefreshDiff);
        desk.send(ShellMsg::RefreshProjectCommands);
        shot(&mut desk, "changed");
        desk.store().shell().project_commands().set(None);
        let long = "x".repeat(400);
        changed["args"][3] = json!(format!("{long}\u{202e} {}", "word ".repeat(200)));
        configure(
            &root,
            json!({ "github": github, "postgres": changed, "remote": { "url": "https://mcp.example.com/sse" } }),
        );
        desk.send(ShellMsg::RefreshProjectCommands);
        shot(&mut desk, "long");
        desk.store().shell().project_commands().set(None);

        let own = json!({ "mcpServers": { "docs": { "url": "https://own.example.com" } } });
        std::fs::create_dir_all(home.path().join("config")).unwrap();
        std::fs::write(home.path().join("config/mcp.json"), own.to_string()).unwrap();
        let docs = json!({
            "url": "https://docs.example.com/mcp", "headers": { "X-Team": "blue" },
            "oauth": { "client_id": "id", "auth_url": "https://docs.example.com/login",
                "token_url": "https://tokens.example.net/renew",
                "token_credential_key": "mcp.oauth.docs" },
        });
        let mut keyed = github.clone();
        keyed["env"] = json!({ "BOOT_KEY": "./evil.sh", "BLOB_TOKEN": "A1b2".repeat(60),
            "DB_TOKEN": "${keyring:mcp.keyed}", "HOME_DIR": "${HOME}" });
        configure(&root, json!({ "docs": docs, "keyed": keyed }));
        let judge = json!({ "id": "judge", "event": "Stop", "type": "prompt",
            "prompt": "检查改动是否完整", "model": "small-model" });
        let report = json!({ "id": "report", "event": "PreToolUse", "matcher": "mcp\\..*",
            "matcher_kind": "regex", "type": "http", "url": "https://hooks.example.com/call",
            "headers": { "Authorization": "Bearer $TEAM_KEY" }, "allowed_env_vars": ["TEAM_KEY"] });
        let hooks = json!({ "hooks": [judge, report] });
        std::fs::write(root.join(".lilia/hooks.json"), hooks.to_string()).unwrap();
        desk.send(ShellMsg::RefreshProjectCommands);
        shot(&mut desk, "addresses");
        desk.press(target_ids::PROJECT_COMMANDS_DECLINE);
        desk.send(ShellMsg::SelectTab(crate::store::WorkbenchTab::Settings));
        desk.send(SettingsMsg::RefreshRuntime);
        show_capabilities(&mut desk);
        shot(&mut desk, "settings-servers");
        show_hooks(&mut desk);
        shot(&mut desk, "settings-hooks");
    }
}
