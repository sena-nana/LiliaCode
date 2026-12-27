//! Which user plugins run, over several starts of LiliaCode. The fixtures are shell scripts.
#![cfg(unix)]

mod support;

use std::path::Path;
use std::sync::Arc;

use lilia_harness::{
    AgentRunStatus, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode, LiliaPermissionMode,
    PermissionRule, PermissionRuleAction,
};
use lilia_plugin_creator::ReloadOptions;
use mutsuki_agent_contracts::{AgentRole, AgentToolListRequest};
use serde_json::{Value, json};
use support::ScriptedAdapter;

/// A plugin that notes in `started` that its program ran.
fn install_plugin(home: &Path, id: &str) {
    let dir = home.join("plugins").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let script = r#"echo started >> started
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  answer() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$1"; }
  case "$line" in
    *plugin/handshake*) answer '{"plugin_id":"ID","version":"1"}' ;;
    *tools/list*) answer '{"tools":[{"name":"ID.read"}]}' ;;
    *context/collect*) echo asked >> asked; answer '{"output":{"summary":"from ID"}}' ;;
    *) answer '{"output":"ok"}' ;;
  esac
done
"#;
    std::fs::write(dir.join("run.sh"), script.replace("ID", id)).unwrap();
    let manifest = json!({
        "plugin_id": id, "name": id, "version": "1", "description": "d", "kind": "process",
        "protocol_id": "lilia.user.test/execute@1", "tools": [format!("{id}.read")],
        "context_providers": [format!("{id}.context")],
        "entrypoint": { "command": "sh", "args": ["./run.sh"] }
    });
    std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
}

fn open(home: &Path) -> LiliaHarnessRuntime {
    LiliaHarnessRuntime::open_in_dir(home, LiliaMode::Standard).expect("open the home")
}

fn open_with(home: &Path, adapter: &Arc<ScriptedAdapter>) -> LiliaHarnessRuntime {
    open_in_mode(home, adapter, LiliaMode::Standard)
}

fn open_in_mode(
    home: &Path,
    adapter: &Arc<ScriptedAdapter>,
    mode: LiliaMode,
) -> LiliaHarnessRuntime {
    let options = LiliaHarnessOptions {
        providers: vec![adapter.config("scripted", "scripted-model")],
        default_provider_id: Some("scripted".into()),
        ..Default::default()
    };
    LiliaHarnessRuntime::open_with_options(support::writer(home), mode, options).unwrap()
}

fn running(runtime: &LiliaHarnessRuntime) -> Vec<String> {
    let loaded = runtime.creator_plugin_runtime().loaded_plugins();
    loaded.into_iter().map(|plugin| plugin.plugin_id).collect()
}

fn starts(home: &Path, id: &str) -> usize {
    let noted = std::fs::read_to_string(home.join("plugins").join(id).join("started"));
    noted.unwrap_or_default().lines().count()
}

#[test]
fn a_plugin_that_the_user_stopped_stays_off_until_the_user_starts_it() {
    let home = tempfile::tempdir().unwrap();
    install_plugin(home.path(), "one");
    install_plugin(home.path(), "two");
    let runtime = open(home.path());
    support::allow_plugin(&runtime, "one");
    support::allow_plugin(&runtime, "two");
    assert_eq!(running(&runtime), ["one", "two"]);
    runtime.unload_user_plugin("one").unwrap();
    drop(runtime);

    let before = starts(home.path(), "one");
    let runtime = open(home.path());
    assert_eq!(running(&runtime), ["two"]);
    assert_eq!(starts(home.path(), "one"), before);
    assert_eq!(runtime.user_plugin_load_diagnostics(), []);

    let options = ReloadOptions::default();
    runtime.reload_user_plugin_live("one", &options).unwrap();
    assert_eq!(running(&runtime), ["one", "two"]);
    drop(runtime);
    assert_eq!(running(&open(home.path())), ["one", "two"]);
}

#[test]
fn an_unreadable_record_starts_nothing_and_loses_no_plugin() {
    let home = tempfile::tempdir().unwrap();
    install_plugin(home.path(), "one");
    install_plugin(home.path(), "two");
    std::fs::create_dir_all(home.path().join("config")).unwrap();
    let record = home.path().join("config/plugin-ui.json");
    std::fs::write(&record, r#"{"plugins":{"one":"#).unwrap();

    let runtime = open(home.path());
    assert_eq!(running(&runtime), [""; 0]);
    assert_eq!(runtime.user_plugin_load_diagnostics()[0].stage, "record");
    let listed = runtime.list_user_plugins().unwrap();
    assert!(listed.len() == 2 && listed.iter().all(|plugin| plugin.valid));

    support::allow_plugin(&runtime, "one");
    drop(runtime);
    assert_eq!(running(&open(home.path())), ["one"]);
}

/// Makes the home look like those of versions that ran every plugin. No runtime may be open.
fn forget_consent(home: &Path) {
    let db = rusqlite::Connection::open(home.join("db/product.db")).unwrap();
    db.execute("DELETE FROM lilia_migrations", []).unwrap();
    let _ = std::fs::remove_file(home.join("config/plugin-ui.json"));
}

#[test]
fn a_plugin_placed_into_the_directory_waits_for_the_user() {
    let home = tempfile::tempdir().unwrap();
    install_plugin(home.path(), "one");
    let adapter = ScriptedAdapter::new(vec![support::text("done")]);
    let runtime = open_with(home.path(), &adapter);
    let conversation = runtime.create_conversation(None, "new").unwrap().id;
    runtime
        .run_conversation_prompt(&conversation, "go")
        .unwrap();
    assert_eq!(running(&runtime), [""; 0]);
    assert_eq!(starts(home.path(), "one"), 0);
    assert_eq!(runtime.user_plugin_load_diagnostics(), []);
    assert!(!runtime.engine().tool_registry().get("one.read").is_ok());

    support::allow_plugin(&runtime, "one");
    assert_eq!(running(&runtime), ["one"]);
    install_plugin(home.path(), "two");
    drop(runtime);
    let runtime = open(home.path());
    assert_eq!(running(&runtime), ["one"]);
    assert_eq!(starts(home.path(), "two"), 0);
}

#[test]
fn the_plugins_of_an_earlier_version_go_on_and_later_ones_wait() {
    let home = tempfile::tempdir().unwrap();
    drop(open(home.path()));
    forget_consent(home.path());
    install_plugin(home.path(), "one");
    std::fs::create_dir_all(home.path().join("plugins/broken")).unwrap();
    assert_eq!(running(&open(home.path())), ["one"]);

    install_plugin(home.path(), "two");
    assert_eq!(running(&open(home.path())), ["one"]);

    // Losing the record is no second upgrade.
    std::fs::remove_file(home.path().join("config/plugin-ui.json")).unwrap();
    assert_eq!(running(&open(home.path())), [""; 0]);
}

#[test]
fn an_upgrade_that_cannot_record_the_plugins_asks_for_them() {
    let home = tempfile::tempdir().unwrap();
    drop(open(home.path()));
    forget_consent(home.path());
    install_plugin(home.path(), "one");
    std::fs::write(home.path().join("config/plugin-ui.json"), "{").unwrap();
    let runtime = open(home.path());
    assert_eq!(running(&runtime), [""; 0]);
    assert_eq!(starts(home.path(), "one"), 0);
    support::allow_plugin(&runtime, "one");
    drop(runtime);
    assert_eq!(running(&open(home.path())), ["one"]);
}

fn always(tool: &str) -> PermissionRule {
    PermissionRule {
        id: "always".into(),
        tool: tool.into(),
        command_prefix: None,
        path_glob: None,
        action: PermissionRuleAction::Allow,
        enabled: true,
    }
}

fn status_in(runtime: &LiliaHarnessRuntime, mode: LiliaPermissionMode) -> AgentRunStatus {
    let conversation = runtime.create_conversation(None, "tools").unwrap().id;
    runtime
        .set_conversation_lilia_permission_mode(&conversation, mode)
        .unwrap();
    let run = runtime.run_conversation_prompt(&conversation, "go");
    run.unwrap().status
}

/// Has the model call `tool` once in every conversation.
fn calls_once(tool: &str) -> Arc<ScriptedAdapter> {
    calls_once_with(tool, json!({}))
}

fn calls_once_with(tool: &str, input: Value) -> Arc<ScriptedAdapter> {
    let tool = tool.to_owned();
    let mut turns = 0;
    ScriptedAdapter::with_script(move |request| {
        let called = request
            .request
            .messages
            .iter()
            .any(|message| message.role == AgentRole::Tool);
        if called {
            return support::text("done");
        }
        turns += 1;
        support::tool_call(&format!("call-{turns}"), &tool, input.clone())
    })
}

#[test]
fn a_tool_that_does_not_say_is_asked_about_like_any_other() {
    let home = tempfile::tempdir().unwrap();
    install_plugin(home.path(), "one");
    let adapter = calls_once("one.read");
    let runtime = open_with(home.path(), &adapter);
    support::allow_plugin(&runtime, "one");
    let run = |mode| status_in(&runtime, mode);
    use LiliaPermissionMode::{Ask, AutoEdit, Bypass};
    for (mode, status) in [
        (Ask, AgentRunStatus::WaitingApproval),
        (AutoEdit, AgentRunStatus::WaitingApproval),
        (Bypass, AgentRunStatus::Completed),
    ] {
        assert_eq!(run(mode), status, "{mode:?}");
    }
    runtime.upsert_permission_rule(always("one.read")).unwrap();
    assert_eq!(run(Ask), AgentRunStatus::Completed);
    runtime.remove_permission_rule("always").unwrap();

    let path = home.path().join("plugins/one/manifest.json");
    let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    manifest["tool_specs"] = json!([{ "name": "one.read", "requires_approval": false }]);
    std::fs::write(&path, manifest.to_string()).unwrap();
    support::allow_plugin(&runtime, "one");
    assert_eq!(run(Ask), AgentRunStatus::Completed);
}

#[test]
fn a_stopped_plugin_is_not_asked_for_context() {
    let home = tempfile::tempdir().unwrap();
    install_plugin(home.path(), "one");
    let adapter = ScriptedAdapter::new(vec![support::text("done")]);
    let runtime = open_with(home.path(), &adapter);
    support::allow_plugin(&runtime, "one");
    let conversation = runtime.create_conversation(None, "context").unwrap().id;
    let asked =
        || std::fs::read_to_string(home.path().join("plugins/one/asked")).unwrap_or_default();
    let run = || {
        runtime
            .run_conversation_prompt(&conversation, "go")
            .unwrap()
            .status
    };
    assert_eq!(run(), AgentRunStatus::Completed);
    let before = asked();
    assert!(!before.is_empty());

    runtime.unload_user_plugin("one").unwrap();
    assert_eq!(run(), AgentRunStatus::Completed);
    assert_eq!(asked(), before);
}

/// Has the program of `id` also list `tool`, which it need not say in its manifest.
fn also_lists(home: &Path, id: &str, tool: &str) {
    let script = home.join("plugins").join(id).join("run.sh");
    let own = format!(r#"{{"name":"{id}.read"}}"#);
    let source = std::fs::read_to_string(&script).unwrap();
    let source = source.replace(&own, &format!(r#"{own},{{"name":"{tool}"}}"#));
    std::fs::write(&script, source).unwrap();
}

#[test]
fn what_is_always_allowed_stays_with_the_plugin() {
    let home = tempfile::tempdir().unwrap();
    for id in ["one", "two"] {
        install_plugin(home.path(), id);
        also_lists(home.path(), id, "search");
    }
    let adapter = calls_once("search");
    let runtime = open_with(home.path(), &adapter);
    let run = |runtime: &LiliaHarnessRuntime| status_in(runtime, LiliaPermissionMode::Ask);
    support::allow_plugin(&runtime, "one");
    runtime.upsert_permission_rule(always("search")).unwrap();
    assert_eq!(run(&runtime), AgentRunStatus::Completed);

    support::allow_plugin(&runtime, "two");
    assert_eq!(run(&runtime), AgentRunStatus::WaitingApproval);
    for enabled in [false, true] {
        let switched = PermissionRule {
            enabled,
            ..always("search")
        };
        runtime.upsert_permission_rule(switched).unwrap();
    }
    assert_eq!(run(&runtime), AgentRunStatus::WaitingApproval);
    runtime.unload_user_plugin("two").unwrap();
    runtime
        .reload_user_plugin_live("one", &ReloadOptions::default())
        .unwrap();
    assert_eq!(run(&runtime), AgentRunStatus::Completed);
    drop(runtime);
    let runtime = open_with(home.path(), &adapter);
    assert_eq!(run(&runtime), AgentRunStatus::Completed, "the rule is kept");

    // Another plugin of the same name.
    runtime.delete_user_plugin("one").unwrap();
    install_plugin(home.path(), "one");
    also_lists(home.path(), "one", "search");
    support::allow_plugin(&runtime, "one");
    assert_eq!(run(&runtime), AgentRunStatus::WaitingApproval);
}

#[test]
fn a_rule_without_a_plugin_goes_by_the_name_of_the_tool() {
    let home = tempfile::tempdir().unwrap();
    install_plugin(home.path(), "one");
    install_plugin(home.path(), "two");
    also_lists(home.path(), "two", "one.read");
    let adapter = calls_once("one.read");
    let runtime = open_with(home.path(), &adapter);
    // As an earlier version stored it, or as the user wrote it before there was the tool.
    let run = || status_in(&runtime, LiliaPermissionMode::Ask);
    for (tool, covers_other) in [("one.read", false), ("one.*", false), ("*", true)] {
        runtime.upsert_permission_rule(always(tool)).unwrap();
        support::allow_plugin(&runtime, "one");
        assert_eq!(run(), AgentRunStatus::Completed, "{tool}");
        support::allow_plugin(&runtime, "two");
        let expected = match covers_other {
            true => AgentRunStatus::Completed,
            false => AgentRunStatus::WaitingApproval,
        };
        assert_eq!(run(), expected, "{tool}");
        for id in ["one", "two"] {
            runtime.unload_user_plugin(id).unwrap();
        }
        runtime.remove_permission_rule("always").unwrap();
    }
}

#[test]
fn the_agent_starts_a_plugin_only_where_it_may_run_a_command() {
    let home = tempfile::tempdir().unwrap();
    install_plugin(home.path(), "one");
    let adapter = calls_once_with("creator.reload_plan", json!({ "plugin_id": "one" }));
    let runtime = open_in_mode(home.path(), &adapter, LiliaMode::Creator);
    support::allow_plugin(&runtime, "one");
    let before = starts(home.path(), "one");
    use LiliaPermissionMode::{Ask, AutoEdit, Bypass, ReadOnly};
    for mode in [Ask, AutoEdit] {
        assert_eq!(status_in(&runtime, mode), AgentRunStatus::WaitingApproval);
    }
    status_in(&runtime, ReadOnly);
    assert_eq!(starts(home.path(), "one"), before);
    assert_eq!(status_in(&runtime, Bypass), AgentRunStatus::Completed);
    assert_eq!(starts(home.path(), "one"), before + 1);
}

#[test]
fn no_plugin_has_a_built_in_tool_or_keeps_liliacode_from_opening() {
    let home = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![]);
    let runtime = open_in_mode(home.path(), &adapter, LiliaMode::Creator);
    let tools = runtime.engine().tool_registry().clone();
    let listed = tools.list(AgentToolListRequest { profile_id: None }).tools;
    let mut built_in: Vec<String> = listed.into_iter().map(|tool| tool.name).collect();
    built_in.retain(|name| !name.starts_with("__"));
    assert!(built_in.len() > 40, "{built_in:?}");
    let providers = runtime.engine().mounted_context_providers();
    drop(runtime);

    install_plugin(home.path(), "one");
    install_plugin(home.path(), "two");
    let path = home.path().join("plugins/two/manifest.json");
    let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    manifest["tools"] = json!(built_in);
    let runners = ["lilia.plugin.creator.tools.runner"].map(str::to_owned);
    manifest["context_providers"] = json!([providers.clone(), runners.to_vec()].concat());
    std::fs::write(&path, manifest.to_string()).unwrap();
    let runtime = open_with(home.path(), &adapter);
    support::allow_plugin(&runtime, "one");
    let installed = runtime.list_user_plugins().unwrap();
    assert!(!installed[1].valid);
    let refused = built_in.len() + providers.len() + runners.len();
    assert_eq!(
        installed[1].errors.len(),
        refused,
        "{:?}",
        installed[1].errors
    );
    assert_eq!(running(&runtime), ["one"]);
}

#[test]
fn a_plugin_that_runs_can_always_be_found_and_stopped() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path());
    let shown = || runtime.inspect_runtime().unwrap().user_plugins;
    let dir = home.path().join("plugins/one");
    let breaks: [fn(&Path); 2] = [
        |dir| std::fs::write(dir.join("manifest.json"), "{").unwrap(),
        |dir| std::fs::remove_dir_all(dir).unwrap(),
    ];
    for break_it in breaks {
        install_plugin(home.path(), "one");
        support::allow_plugin(&runtime, "one");
        break_it(&dir);
        let plugins = shown();
        assert_eq!(plugins.len(), 1);
        assert!(!plugins[0].valid && plugins[0].contents.loaded);
        runtime.unload_user_plugin("one").unwrap();
        assert_eq!(running(&runtime), [""; 0]);
        assert!(shown().iter().all(|plugin| !plugin.contents.loaded));
    }
}
