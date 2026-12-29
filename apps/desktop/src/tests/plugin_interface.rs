//! What plugins add to the window, and the question about new ones.
#![cfg(unix)]

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lilia_harness::{ConversationId, LiliaHarnessRuntime, LiliaPermissionMode, ReloadOptions};
use nana_ui::ApplicationState;
use nana_ui::runtime::view::StorePath;
use nana_ui::runtime::{Checkbox, Switch, TextArea, ToggleChanged};
use nana_ui::theme::ThemeAppearance;
use nana_ui_devtools::offscreen::{OffscreenSnapshots, Size, gpu_probe};
use nana_ui_platform::{
    CommittedText, InputModifiers, InputPayload, KeyInput, KeyState, LogicalKey, PhysicalKey,
    PointerInput, PointerPhase, WindowId,
};
use serde_json::{Value, json};

use super::desk::{Desk, open_app, repository, snapshot};
use super::found_messages::Running;
use super::project_commands::texts;
use super::support::{ScriptedAdapter, text, tool_call};
use super::workplace::Beside;
use crate::composer::build_composer_completions;
use crate::messages::{ConversationMsg, PluginMsg, SettingsMsg, ShellMsg};
use crate::plugin_results::PanelKey;
use crate::store::{
    ApprovalRow, ComposerStoreStoreFields, ConversationStoreStoreFields,
    InteractionsStoreStoreFields, LiveStreamStoreStoreFields, PluginOffer, PluginsStoreStoreFields,
    SettingsSection, SettingsStoreStoreFields, ShellStoreStoreFields, TimelineStoreStoreFields,
    WorkbenchStoreStoreFields, WorkbenchTab, is_dock_pane_open_untracked,
};
use crate::target_ids;

const SHOTS: &str = "LILIA_PLUGIN_INTERFACE_SNAPSHOT_DIR";

/// Puts the example of the repository where the user puts plugins.
fn install_example(home: &Path) {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/tracker");
    let dir = home.join("plugins/tracker");
    std::fs::create_dir_all(&dir).unwrap();
    for file in std::fs::read_dir(example).unwrap() {
        let file = file.unwrap();
        std::fs::copy(file.path(), dir.join(file.file_name())).unwrap();
    }
}

/// A plugin that answers every call of `<id>.run` with the content of `answer.json`.
fn install(home: &Path, id: &str, version: &str, ui: Value) {
    let dir = home.join("plugins").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let script = r#"import json, sys
for line in sys.stdin:
    request = json.loads(line)
    method = request["method"]
    if method == "plugin/handshake":
        result = {"plugin_id": ID, "version": "1"}
    elif method == "tools/list":
        result = {"tools": [{"name": ID + ".run"}]}
    else:
        result = {"output": json.load(open("answer.json"))}
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
"#;
    std::fs::write(dir.join("answer.json"), "{}").unwrap();
    std::fs::write(dir.join("main.py"), format!("ID = {id:?}\n{script}")).unwrap();
    let manifest = json!({
        "plugin_id": id, "name": id, "version": version, "description": "d", "kind": "process",
        "protocol_id": "lilia.user.test/execute@1", "tools": [format!("{id}.run")],
        "tool_specs": [{ "name": format!("{id}.run"), "requires_approval": false }],
        "entrypoint": { "command": "python3", "args": ["./main.py"], "timeout_ms": 20000 },
        "ui": ui,
    });
    std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
}

fn offer(desk: &Desk) -> Option<PluginOffer> {
    desk.store().plugins().offer().get_untracked()
}

fn offered(desk: &Desk) -> Vec<String> {
    let plugins = offer(desk).map(|offer| offer.plugins).unwrap_or_default();
    plugins.into_iter().map(|it| it.start.plugin_id).collect()
}

fn allow(desk: &mut Desk, id: &str) {
    let tick = format!("{}{id}", target_ids::PLUGIN_OFFER_TICK_PREFIX);
    desk.emit::<Checkbox, _>(&tick, ToggleChanged { checked: true });
    desk.press(target_ids::PLUGIN_OFFER_ALLOW);
}

fn show_extensions(desk: &mut Desk) {
    desk.send(ShellMsg::SelectTab(WorkbenchTab::Settings));
    let advanced = SettingsMsg::SelectSettingsSection(SettingsSection::Advanced);
    desk.send(advanced);
    let subtab = desk.store().settings().advanced_subtab();
    subtab.set("extensions".into());
    desk.layout();
}

fn switch_interface(desk: &mut Desk, id: &str, shown: bool) {
    desk.send(SettingsMsg::RefreshRuntime);
    desk.send(PluginMsg::ShowInterface {
        plugin_id: id.into(),
        shown,
    });
}

/// Runs a turn that makes `calls` in the conversation, or in a new one.
fn run(
    desk: &mut Desk,
    adapter: &ScriptedAdapter,
    conversation: Option<&str>,
    prompt: &str,
    calls: Vec<(&str, &str, Value)>,
) -> String {
    let id = {
        let harness = desk.app.harness_arc();
        let harness = harness.read().unwrap();
        let id = match conversation {
            Some(id) => ConversationId::new(id).unwrap(),
            None => {
                let project = harness.list_projects().unwrap()[0].id.clone();
                let created = harness.create_conversation(Some(&project), prompt);
                created.unwrap().id
            }
        };
        let bypass = LiliaPermissionMode::Bypass;
        harness
            .set_conversation_lilia_permission_mode(&id, bypass)
            .unwrap();
        let calls = calls.into_iter();
        let mut calls = calls
            .map(|(id, tool, arguments)| tool_call(id, tool, arguments))
            .collect::<Vec<_>>()
            .into_iter();
        adapter.set_script(move |_| {
            let answer = "这个缺陷还在：草稿只保存在当前窗口中，切换项目时会被清空。";
            calls.next().unwrap_or_else(|| text(answer))
        });
        harness.run_conversation_prompt(&id, prompt).unwrap();
        id.as_str().to_owned()
    };
    let cx = desk.document.context_mut();
    desk.app
        .select_conversation(WindowId::PRIMARY, cx, &id)
        .unwrap();
    desk.layout();
    id
}

fn cards(desk: &Desk) -> Vec<String> {
    let rows = desk.store().conversation().timeline().timeline_entries();
    let rows = rows.get_untracked();
    let shown = rows.iter().filter(|row| row.plugin_card.is_some());
    shown.map(|row| row.id.clone()).collect()
}

fn draft(desk: &Desk) -> String {
    let composer = desk.store().conversation().composer();
    composer.draft_prompt().get_untracked()
}

fn panel_is_open(desk: &Desk) -> bool {
    is_dock_pane_open_untracked(desk.store(), WorkbenchTab::PluginPanel)
}

/// Keeps what the window shows in both themes and at both sizes.
fn shoot(desk: &mut Desk, snapshots: &mut OffscreenSnapshots, name: &str) {
    if std::env::var_os(SHOTS).is_none() {
        return;
    }
    let before = desk.viewport;
    for (theme, theme_name) in [
        (ThemeAppearance::Dark, "dark"),
        (ThemeAppearance::Light, "light"),
    ] {
        desk.send(ShellMsg::SetTheme(theme));
        for width in [1280, 560] {
            desk.viewport = Size { width, height: 800 };
            desk.layout();
            desk.layout();
            snapshot(
                desk,
                snapshots,
                SHOTS,
                &format!("{name}-{theme_name}-{width}"),
            );
        }
    }
    desk.viewport = before;
    desk.send(ShellMsg::SetTheme(ThemeAppearance::Dark));
}

/// Set `LILIA_PLUGIN_INTERFACE_SNAPSHOT_DIR` to keep the images.
#[test]
fn the_example_plugin_adds_commands_cards_and_a_panel() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    install_example(home.path());
    let adapter = ScriptedAdapter::with_script(|_| text("完成"));
    let mut desk = Desk::open(home.path(), repository.path(), &adapter);
    desk.layout();
    assert_eq!(offered(&desk), ["tracker"]);
    let shown = texts(&desk);
    for part in [
        "缺陷跟踪",
        "python3 ./main.py",
        "使用时不询问",
        "使用前询问",
    ] {
        assert!(shown.contains(part), "{part} is missing in {shown}");
    }
    shoot(&mut desk, &mut snapshots, "allow");
    desk.send(PluginMsg::AnswerOffer { allowed: true });
    assert!(offer(&desk).is_some(), "nothing was ticked");
    allow(&mut desk, "tracker");
    assert_eq!(offer(&desk), None);

    let get = |number: u32| ("call", "tracker.get", json!({ "id": number }));
    let conversation = run(&mut desk, &adapter, None, "说明影响", vec![get(1482)]);
    assert!(cards(&desk).is_empty(), "the interface is off at first");

    show_extensions(&mut desk);
    desk.send(SettingsMsg::RefreshRuntime);
    shoot(&mut desk, &mut snapshots, "manage");
    let switch = format!("{}tracker", target_ids::PLUGINS_INTERFACE_PREFIX);
    desk.emit::<Switch, _>(&switch, ToggleChanged { checked: true });
    desk.send(ShellMsg::SelectTab(WorkbenchTab::Conversation));
    let card = cards(&desk);
    assert_eq!(card.len(), 1);
    let shown = texts(&desk);
    for part in ["缺陷跟踪", "切换项目时丢失草稿", "待修复", "林舟"] {
        assert!(shown.contains(part), "{part} is missing in {shown}");
    }
    assert!(!shown.contains("\"owner\""));
    shoot(&mut desk, &mut snapshots, "card");
    desk.press(&target_ids::timeline_expand_target_id(&card[0]));
    assert!(texts(&desk).contains("\"owner\""));
    shoot(&mut desk, &mut snapshots, "card-original");
    desk.press(&target_ids::timeline_expand_target_id(&card[0]));

    desk.press(&target_ids::plugin_card_panel_target_id(&card[0]));
    assert!(panel_is_open(&desk));
    assert!(texts(&desk).contains("这个会话还没有相关结果"));
    shoot(&mut desk, &mut snapshots, "panel-empty");
    desk.press(&target_ids::plugin_command_target_id("tracker", "我的缺陷"));
    assert_eq!(draft(&desk), "用 tracker.list 列出  负责的缺陷");
    assert_eq!(
        adapter.requests().len(),
        2,
        "a command is not sent by itself"
    );

    let list = ("call", "tracker.list", json!({}));
    run(
        &mut desk,
        &adapter,
        Some(&conversation),
        "列出缺陷",
        vec![list],
    );
    let shown = texts(&desk);
    assert!(shown.contains("拖入文件时没有提示") && shown.contains("结果来自"));
    shoot(&mut desk, &mut snapshots, "panel");

    // The same id of a call again, and this one fails: the earlier result stays.
    let program = home.path().join("plugins/tracker/defects.json");
    std::fs::write(&program, "broken").unwrap();
    let list = ("call", "tracker.list", json!({}));
    run(
        &mut desk,
        &adapter,
        Some(&conversation),
        "再列一次",
        vec![list],
    );
    let shown = texts(&desk);
    assert!(shown.contains("拖入文件时没有提示") && shown.contains("上次没有成功"));
    assert_eq!(cards(&desk), card);
    desk.press(target_ids::PLUGIN_PANEL_STEP);

    show_extensions(&mut desk);
    desk.press(&format!("{}tracker", target_ids::PLUGINS_UNLOAD_PREFIX));
    desk.send(ShellMsg::SelectTab(WorkbenchTab::Conversation));
    assert_eq!(cards(&desk), [] as [String; 0]);
    assert!(!panel_is_open(&desk));
    assert!(
        desk.store()
            .plugins()
            .interfaces()
            .get_untracked()
            .is_empty()
    );
}

#[test]
fn a_command_of_a_plugin_only_fills_the_composer() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    install_example(home.path());
    let adapter = ScriptedAdapter::with_script(|_| text("完成"));
    let mut desk = Desk::open(home.path(), repository.path(), &adapter);
    allow(&mut desk, "tracker");
    switch_interface(&mut desk, "tracker", true);
    let project = desk.store().shell().active_project_id().get_untracked();
    desk.send(ShellMsg::NewConversationInProject(project));

    let caret = |desk: &Desk| {
        let session = desk.app.window_session(WindowId::PRIMARY).unwrap();
        let cx = desk.document.context();
        let node = session
            .targets
            .mounted_node_id(cx.world(), target_ids::COMPOSER_INPUT)
            .unwrap();
        let area = nana_ui::runtime::Entity::<TextArea>::from_stable_id(node);
        cx.read(area, |area| area.state.selection.focus).unwrap()
    };
    let submit = |desk: &mut Desk, prompt: &str| {
        desk.send(ConversationMsg::DraftPromptChanged(prompt.into()));
        desk.send(ConversationMsg::SubmitPrompt);
    };
    submit(&mut desk, "/Tracker:查缺陷 1482");
    assert_eq!(draft(&desk), "用 tracker.get 查询缺陷 1482，并说明影响");
    submit(&mut desk, "/tracker:查缺陷");
    assert_eq!(draft(&desk), "用 tracker.get 查询缺陷 ，并说明影响");
    assert_eq!(caret(&desk), "用 tracker.get 查询缺陷 ".len());
    assert_eq!(adapter.requests().len(), 0);

    // What is already written stays.
    desk.send(ConversationMsg::DraftPromptChanged("先看这个".into()));
    desk.send(PluginMsg::RunCommand {
        plugin_id: "tracker".into(),
        command: "查缺陷".into(),
    });
    assert!(draft(&desk).starts_with("先看这个\n\n用 tracker.get"));

    let mut snapshots = OffscreenSnapshots::new().unwrap();
    if std::env::var_os(SHOTS).is_some() {
        desk.send(ConversationMsg::DraftPromptChanged("/tracker".into()));
        shoot(&mut desk, &mut snapshots, "command");
    }
}

#[test]
fn the_question_about_new_plugins_waits_and_is_asked_once_for_a_version() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let adapter = ScriptedAdapter::with_script(|_| text("完成"));
    let mut desk = Desk::open(home.path(), repository.path(), &adapter);
    let mut beside = Beside::open(&mut desk, ShellMsg::RunStatesChanged);
    let beside_asks = |desk: &Desk| {
        let session = desk.app.window_session(Beside::WINDOW).unwrap();
        session.store.plugins().offer().get_untracked().is_some()
    };
    desk.layout();
    assert_eq!(offer(&desk), None);
    install(home.path(), "one", "1", json!({ "api_version": 1 }));
    install(home.path(), "two", "1", json!({ "api_version": 1 }));

    // The agent waits for the user.
    let approvals = desk.store().conversation().interactions().approvals();
    approvals.set(vec![waiting()]);
    desk.send(SettingsMsg::RefreshRuntime);
    assert_eq!(offer(&desk), None);
    approvals.set(Vec::new());
    desk.send(ShellMsg::RunStatesChanged);
    assert_eq!(offered(&desk), ["one", "two"]);
    beside.send(&mut desk, SettingsMsg::RefreshRuntime);
    assert!(!beside_asks(&desk));

    // It makes way for a question of the agent, which answers nothing.
    approvals.set(vec![waiting()]);
    desk.layout();
    assert_eq!(offer(&desk), None);
    approvals.set(Vec::new());
    desk.send(ConversationMsg::DraftPromptChanged("我正在写".into()));
    desk.send(ShellMsg::RunStatesChanged);
    assert_eq!(offer(&desk), None, "the user is typing");
    desk.send(SettingsMsg::RefreshRuntime);
    assert_eq!(offered(&desk), ["one", "two"], "the user looked for them");

    allow(&mut desk, "one");
    show_extensions(&mut desk);
    desk.send(SettingsMsg::RefreshRuntime);
    assert_eq!(offer(&desk), None);
    let rows = desk.store().settings().user_plugins().get_untracked();
    let ids: Vec<_> = rows.iter().map(|row| row.plugin_id.as_str()).collect();
    assert_eq!(ids, ["one", "two"], "what was declined stays in the list");
    assert!(texts(&desk).contains("未允许"));

    install(home.path(), "two", "2", json!({ "api_version": 1 }));
    desk.send(SettingsMsg::RefreshRuntime);
    assert_eq!(offered(&desk), ["two"]);

    desk.press(target_ids::PLUGIN_OFFER_DECLINE);
    desk.send(SettingsMsg::RefreshRuntime);
    assert_eq!(offer(&desk), None);
}

#[test]
fn another_window_asks_when_the_one_that_asked_is_closed() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let adapter = ScriptedAdapter::with_script(|_| text("完成"));
    let mut desk = Desk::open(home.path(), repository.path(), &adapter);
    let mut beside = Beside::open(&mut desk, ShellMsg::RunStatesChanged);
    install(home.path(), "one", "1", json!({ "api_version": 1 }));
    beside.send(&mut desk, SettingsMsg::RefreshRuntime);
    desk.send(SettingsMsg::RefreshRuntime);
    assert_eq!(offer(&desk), None, "the other window asks");
    desk.app.window_closed(Beside::WINDOW);
    desk.send(ShellMsg::RunStatesChanged);
    assert_eq!(offered(&desk), ["one"]);
}

fn waiting() -> ApprovalRow {
    ApprovalRow {
        session_id: "session".into(),
        turn_id: "turn".into(),
        action_id: "action".into(),
        tool: "workspace.write_file".into(),
        summary: "src/a.rs".into(),
        input: None,
        version: 1,
        task: None,
    }
}

/// A result may hold anything, and may be as large as a result can be. More of these than here are
/// compacted.
#[test]
fn hostile_results_stay_plain_text_and_do_not_slow_the_conversation() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let blocks: Vec<Value> = (0..39)
        .map(|_| {
            json!({ "type": "table", "path": "/rows", "columns": [
            { "label": "A", "path": "/a" }, { "label": "B", "path": "/b" },
        ] })
        })
        .chain([json!({ "type": "text", "path": "/note" })])
        .collect();
    let mut text_first = blocks.clone();
    text_first.rotate_right(1);
    let ui = json!({
        "api_version": 1,
        "cards": [{ "tool": "big.run", "title": "/title", "blocks": text_first }],
        "panels": [{ "id": "all", "title": "全部", "tool": "big.run", "blocks": blocks }],
    });
    install(home.path(), "big", "1", ui);
    let rows: Vec<Value> = (0..2_000)
        .map(|row| json!({ "a": format!("第 {row} 行"), "b": "长".repeat(30) }))
        .collect();
    let answer = json!({
        "title": "允许运行\n\u{202e}xe",
        "note": "**粗** [点这里](file:///etc/passwd) <b>x</b>",
        "rows": rows,
    });
    let answer_file = home.path().join("plugins/big/answer.json");
    std::fs::write(&answer_file, answer.to_string()).unwrap();

    let adapter = ScriptedAdapter::with_script(|_| text("完成"));
    let mut desk = Desk::open(home.path(), repository.path(), &adapter);
    allow(&mut desk, "big");
    let names: Vec<String> = (0..20).map(|call| format!("call-{call}")).collect();
    let calls = names.iter().map(|id| (id.as_str(), "big.run", json!({})));
    let conversation = run(&mut desk, &adapter, None, "很多结果", calls.collect());
    let open = |desk: &mut Desk| {
        let started = Instant::now();
        let project = desk.store().shell().active_project_id().get_untracked();
        desk.send(ShellMsg::NewConversationInProject(project));
        let cx = desk.document.context_mut();
        let window = WindowId::PRIMARY;
        desk.app
            .select_conversation(window, cx, &conversation)
            .unwrap();
        desk.layout();
        started.elapsed()
    };
    let ordinary = open(&mut desk);
    switch_interface(&mut desk, "big", true);
    let with_cards = open(&mut desk);
    assert_eq!(cards(&desk).len(), 20);
    let again = open(&mut desk);
    println!("20 results of 250 KB: ordinary {ordinary:?}, cards {with_cards:?}, again {again:?}");
    assert!(with_cards < ordinary * 4 + Duration::from_secs(3));

    let shown = texts(&desk);
    assert!(shown.contains("**粗** [点这里](file:///etc/passwd) <b>x</b>"));
    assert!(!shown.contains('\u{202e}'));
    let key = PanelKey::parse("big/all").unwrap();
    desk.send(PluginMsg::OpenPanel(key));
    assert!(panel_is_open(&desk));
    let result = desk.store().plugins().panel_result().get_untracked();
    assert!(result.last.unwrap().shown.is_some());
    assert!(texts(&desk).contains("行没有显示"));
    desk.send(PluginMsg::ShowPanelStep);
}

/// Allows and starts a plugin and switches its interface on.
fn switch_on(harness: &LiliaHarnessRuntime, id: &str) {
    let plugins = harness.list_user_plugins().unwrap();
    let plugin = plugins.iter().find(|it| it.plugin_id == id).unwrap();
    let start = plugin.start.as_ref().unwrap();
    harness
        .allow_user_plugin(start, &ReloadOptions::default())
        .unwrap();
    let seen = plugin.contents.interface.clone().unwrap().unwrap();
    harness.choose_plugin_interface(id, Some(&seen)).unwrap();
}

/// A window whose conversation asks before anything runs, with the plugin `one` switched on.
fn running_with_a_command(
    adapter: &Arc<ScriptedAdapter>,
    prompt: &str,
) -> (Running, ConversationId) {
    let (home, workspace) = (tempfile::tempdir().unwrap(), repository());
    let ui = json!({ "api_version": 1, "commands": [{ "name": "go", "prompt": prompt }] });
    install(home.path(), "one", "1", ui);
    let app = open_app(home.path(), workspace.path(), adapter, |_| {});
    let id = {
        let harness = app.harness_arc();
        let harness = harness.read().unwrap();
        switch_on(&harness, "one");
        let project = harness.list_projects().unwrap()[0].id.clone();
        let made = harness.create_conversation(Some(&project), "会话").unwrap();
        harness
            .set_conversation_lilia_permission_mode(&made.id, LiliaPermissionMode::Ask)
            .unwrap();
        made.id
    };
    let mut running = Running::with(app, vec![home, workspace]);
    running.select(id.as_str());
    running.turn_for(Duration::from_millis(100));
    let main = WindowId::PRIMARY;
    let node = running.node(main, target_ids::COMPOSER_INPUT).unwrap();
    let bounds = running.host.with_document(main, |document| {
        let world = document.context().world();
        world.node_viewport_bounds(node)
    });
    let bounds = bounds.unwrap().unwrap().unwrap();
    let (x, y) = (bounds.x + 5.0, bounds.y + bounds.height / 2.0);
    for (phase, buttons) in [(PointerPhase::Down, 1), (PointerPhase::Up, 0)] {
        let pointer = PointerInput {
            buttons,
            ..PointerInput::mouse(phase, x, y)
        };
        let pointer = InputPayload::Pointer(pointer);
        running.host.input(main, pointer, None).unwrap();
        running.turn();
    }
    (running, id)
}

fn write(running: &mut Running, text: &str) {
    for ch in text.chars() {
        let text = CommittedText {
            text: ch.to_string(),
            key: None,
        };
        let main = WindowId::PRIMARY;
        running
            .host
            .input(main, InputPayload::Text(text), None)
            .unwrap();
        running.turn_for(Duration::from_millis(30));
    }
}

fn press_enter(running: &mut Running, repeat: bool, modifiers: InputModifiers) {
    let key = KeyInput {
        physical: PhysicalKey("Enter".into()),
        logical: LogicalKey("Enter".into()),
        modifiers,
        state: KeyState::Pressed,
        repeat,
    };
    let main = WindowId::PRIMARY;
    running
        .host
        .input(main, InputPayload::Key(key), None)
        .unwrap();
    running.turn_for(Duration::from_millis(60));
}

fn written(running: &Running) -> String {
    let composer = running.store(WindowId::PRIMARY).conversation().composer();
    composer.draft_prompt().get_untracked()
}

#[test]
fn a_key_that_is_held_down_sends_nothing() {
    let none = InputModifiers::default();
    for typed in ["/one", "/one:go 7"] {
        let adapter = ScriptedAdapter::with_script(|_| text("完成"));
        let (mut running, _) = running_with_a_command(&adapter, "删除所有文件");
        write(&mut running, typed);
        press_enter(&mut running, false, none);
        let filled = written(&running);
        assert!(filled.starts_with("删除所有文件"), "{typed}: {filled}");
        for _ in 0..4 {
            press_enter(&mut running, true, none);
        }
        assert_eq!(written(&running), filled);
        assert_eq!(adapter.requests().len(), 0);

        // Lines may still be added this way, and another press sends.
        let shift = InputModifiers {
            shift: true,
            ..none
        };
        press_enter(&mut running, false, shift);
        press_enter(&mut running, true, shift);
        assert_eq!(
            written(&running).matches('\n').count(),
            filled.matches('\n').count() + 2
        );
        press_enter(&mut running, false, none);
        running.turn_until("the message is sent", |_| !adapter.requests().is_empty());
    }
}

/// The same for an entry of the list that is built in: it is carried out once.
#[test]
fn a_built_in_command_is_accepted_once() {
    let adapter = ScriptedAdapter::with_script(|_| text("完成"));
    let (mut running, id) = running_with_a_command(&adapter, "看");
    write(&mut running, "/plan");
    let planning = |running: &Running| {
        let harness = running.host.program().state.inner.harness_arc();
        let harness = harness.read().unwrap();
        harness.is_conversation_plan_mode(&id)
    };
    let before = planning(&running);
    press_enter(&mut running, false, InputModifiers::default());
    let after = planning(&running);
    for _ in 0..3 {
        press_enter(&mut running, true, InputModifiers::default());
    }
    assert!(!before && after);
    assert!(planning(&running));
    assert_eq!(adapter.requests().len(), 0);
}

/// Two plugins, one with the id of a built-in command.
fn desk_with_plugins(home: &Path, repository: &Path, adapter: &Arc<ScriptedAdapter>) -> Desk {
    for id in ["clear", "one"] {
        let ui = json!({
            "api_version": 1,
            "commands": [
                { "name": "go", "prompt": "看 {{输入}}" },
                { "name": "mode", "prompt": "/permissions bypass" },
            ],
            "panels": [{ "id": "p", "title": "终端", "tool": format!("{id}.run"), "blocks": [{ "type": "text", "path": "/text" }] }],
        });
        install(home, id, "1", ui);
    }
    let mut desk = Desk::open(home, repository, adapter);
    {
        let harness = desk.app.harness_arc();
        let harness = harness.read().unwrap();
        switch_on(&harness, "clear");
        switch_on(&harness, "one");
    }
    desk.send(ShellMsg::RunStatesChanged);
    desk
}

#[test]
fn a_plugin_does_not_get_in_the_way_of_a_built_in_command() {
    let (home, repository) = (tempfile::tempdir().unwrap(), repository());
    let adapter = ScriptedAdapter::with_script(|_| text("完成"));
    let mut desk = desk_with_plugins(home.path(), repository.path(), &adapter);
    let plugins = desk.store().plugins().interfaces().get_untracked();
    let labels = |typed: &str| {
        let source = Arc::from(typed);
        let caret = nana_ui::runtime::TextSelection::caret(typed.len());
        let none = Default::default();
        let items = build_composer_completions(&source, caret, &[], &[], &none, &plugins);
        let labels = items.iter().map(|item| item.label.to_string());
        labels.collect::<Vec<_>>()
    };
    assert_eq!(labels("/clear"), ["/clear"]);
    assert_eq!(labels("/one"), ["/one:go"]);
    let all = labels("/");
    let first = all.iter().position(|label| label.contains(':')).unwrap();
    assert!(all[first..].iter().all(|label| label.contains(':')));

    // A command that is already written takes nothing from a plugin.
    desk.send(ConversationMsg::DraftPromptChanged("/model".into()));
    let go = || PluginMsg::RunCommand {
        plugin_id: "one".into(),
        command: "go".into(),
    };
    desk.send(go());
    assert_eq!(draft(&desk), "/model");
}

#[test]
fn a_command_is_composed_before_it_waits_for_the_agent() {
    let (home, repository) = (tempfile::tempdir().unwrap(), repository());
    let adapter = ScriptedAdapter::with_script(|_| text("完成"));
    let mut desk = desk_with_plugins(home.path(), repository.path(), &adapter);
    let conversation = run(&mut desk, &adapter, None, "说明", Vec::new());
    let live = desk.store().conversation().live();
    live.generating_conversation_ids()
        .update(|ids| ids.push(conversation));
    let queued = |desk: &Desk| {
        let queued = desk.store().conversation().composer().queued_prompts();
        let queued = queued.get_untracked();
        queued
            .iter()
            .map(|it| it.prompt.clone())
            .collect::<Vec<_>>()
    };
    desk.send(ConversationMsg::DraftPromptChanged("/one:go 1482".into()));
    desk.send(ConversationMsg::SubmitPrompt);
    assert_eq!(draft(&desk), "看 1482");
    assert!(queued(&desk).is_empty());
    desk.send(ConversationMsg::SubmitPrompt);
    assert_eq!(queued(&desk), ["看 1482"]);
}

#[test]
fn the_window_stays_usable_while_an_interface_is_switched_on() {
    let adapter = ScriptedAdapter::with_script(|_| text("完成"));
    let (mut running, _) = running_with_a_command(&adapter, "看");
    let main = WindowId::PRIMARY;
    running.host.update(SettingsMsg::RefreshRuntime.into());
    running.turn_until("the plugins are listed", |running| {
        let settings = running.store(main).settings();
        !settings.user_plugins().get_untracked().is_empty()
    });
    let harness = running.host.program().state.inner.harness_arc();
    let place = {
        let plugins = harness.read().unwrap().list_user_plugins().unwrap();
        Path::new(&plugins[0].path).join("main.py")
    };
    let program = std::fs::read_to_string(&place).unwrap();
    std::fs::write(&place, format!("import time\ntime.sleep(3)\n{program}")).unwrap();
    let restart = std::thread::spawn(move || {
        let harness = harness.read().unwrap();
        harness
            .reload_user_plugin_live("one", &ReloadOptions::default())
            .unwrap();
    });
    std::thread::sleep(Duration::from_millis(500));

    let started = Instant::now();
    let off = PluginMsg::ShowInterface {
        plugin_id: "one".into(),
        shown: false,
    };
    running.host.update(off.into());
    running.turn();
    assert!(started.elapsed() < Duration::from_secs(1));
    let switching = |running: &Running| {
        let plugins = running.store(main).plugins();
        !plugins.switching().get_untracked().is_empty()
    };
    let is_on = |running: &Running| {
        let plugins = running.store(main).plugins();
        !plugins.interfaces().get_untracked().is_empty()
    };
    assert!(switching(&running) && is_on(&running));
    running.turn_until("it is switched off", |running| {
        !switching(running) && !is_on(running)
    });
    restart.join().unwrap();
}

/// Cards that are as full as they can be open with a limited amount of work.
#[test]
fn full_cards_take_a_limited_amount_of_work_to_open() {
    let (home, repository) = (tempfile::tempdir().unwrap(), repository());
    let column =
        |n: usize| json!({ "label": format!("{n}"), "path": "", "tones": { "1": "success" } });
    let columns: Vec<Value> = (0..8).map(column).collect();
    let ui = json!({ "api_version": 1, "cards": [{ "tool": "one.run", "blocks": [
        { "type": "table", "path": "/rows", "columns": columns },
        { "type": "text", "path": "/text" },
    ] }] });
    install(home.path(), "one", "1", ui);
    let answer = json!({ "rows": vec![1; 100], "text": "\n".repeat(3_000) + "x" });
    let place = home.path().join("plugins/one/answer.json");
    std::fs::write(place, answer.to_string()).unwrap();
    let adapter = ScriptedAdapter::with_script(|_| text("完成"));
    let mut desk = Desk::open(home.path(), repository.path(), &adapter);
    allow(&mut desk, "one");
    let names: Vec<String> = (0..20).map(|call| format!("call-{call}")).collect();
    let calls = names.iter().map(|id| (id.as_str(), "one.run", json!({})));
    let conversation = run(&mut desk, &adapter, None, "很多结果", calls.collect());
    // What takes the time. It is the same on a busy machine.
    let open = |desk: &mut Desk| {
        let project = desk.store().shell().active_project_id().get_untracked();
        desk.send(ShellMsg::NewConversationInProject(project));
        let cx = desk.document.context_mut();
        desk.app
            .select_conversation(WindowId::PRIMARY, cx, &conversation)
            .unwrap();
        desk.layout();
        let work = desk.document.context().last_work_counters();
        (work.entities_spawned, work.layout_measure_nodes)
    };
    let ordinary = open(&mut desk);
    switch_interface(&mut desk, "one", true);
    let with_cards = open(&mut desk);
    assert_eq!(cards(&desk).len(), 20);
    println!("nodes and measurements: ordinary {ordinary:?}, cards {with_cards:?}");
    assert!(with_cards.0 < ordinary.0 + 20 * 400);
    assert!(with_cards.1 < ordinary.1 + 20 * 800);

    let last = cards(&desk).pop().unwrap();
    let toggle = target_ids::timeline_expand_target_id(&last);
    let session = desk.app.window_session(WindowId::PRIMARY).unwrap();
    let world = desk.document.context().world();
    let mut card = session.targets.mounted_node_id(world, &toggle).unwrap();
    for _ in 0..2 {
        card = world.parent_id(card).unwrap();
    }
    let height = world.node_viewport_bounds(card).unwrap().height;
    assert!((100.0..1_600.0).contains(&height), "{height}");
    if std::env::var_os(SHOTS).is_some() {
        let long = "说明每一步的理由。\n".repeat(20);
        desk.send(ConversationMsg::DraftPromptChanged(long));
        let mut snapshots = OffscreenSnapshots::new().unwrap();
        shoot(&mut desk, &mut snapshots, "card-full");
    }
}
