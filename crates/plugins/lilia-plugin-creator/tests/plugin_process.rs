//! What a plugin program does when it is really started. The fixtures are shell scripts.
#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::time::Duration;

use lilia_plugin_creator::{
    CREATOR_TOOL_PROTOCOL, CreatorPluginConfig, ReloadOptions, ScaffoldPluginRequest,
    UserPluginKind, ValidationOptions, active_interfaces, allow_user_plugin,
    choose_plugin_interface, create_user_plugin, delete_user_plugin, disable_user_plugin,
    enable_user_plugin, execute_tool_request, list_user_plugins, plugin_interfaces,
    read_plugin_manifest, reload_user_plugin_live, scaffold_user_plugin, tool_descriptors,
    unload_user_plugin, validate_user_plugin_with_options,
};
use lilia_storage::{
    HomeWriter, InterfaceChoice, LiliaDataPaths, PluginConsent, PluginRecord, WriterRole,
};
use mutsuki_agent_contracts::{AgentPermissionMode, AgentToolExecuteRequest};
use mutsuki_agent_services::ToolRegistry;
use mutsuki_runtime_host::{PluginLifetime, PluginScopeManager};
use serde_json::{Value, json};

const NO_PROBE: ReloadOptions = ReloadOptions {
    run_build_check: false,
    run_conformance_check: false,
};

fn config(plugins_root: &Path) -> CreatorPluginConfig {
    let paths = LiliaDataPaths::from_home(plugins_root.parent().unwrap());
    let writer = HomeWriter::acquire(&paths, WriterRole::Command).unwrap();
    let scopes = PluginScopeManager::new();
    let root = scopes
        .scope_builder("root", 1, PluginLifetime::Application)
        .activate_blocking(Duration::from_secs(5))
        .expect("root scope");
    CreatorPluginConfig::new(
        plugins_root,
        "creator",
        scopes,
        root,
        ToolRegistry::default(),
        Vec::new(),
        PluginRecord::new(&writer),
    )
}

/// As if the user had allowed the plugin as it is now.
fn allow(config: &CreatorPluginConfig, id: &str) {
    let manifest = read_plugin_manifest(&config.plugins_root, id).unwrap();
    config.record.allow(&manifest.start()).unwrap();
}

#[test]
fn a_description_is_text_in_everything_that_is_scaffolded() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("plugins");
    let config = config(&root);
    let marker = home.path().join("ran");
    let description = format!(
        "a'; touch {marker}; echo ' $(touch {marker}) `touch {marker}` %s \\n \" \u{2019}; x\n[lib]\n\u{7f}\u{1f600}",
        marker = marker.display()
    );
    for (id, kind) in [
        ("in-shell", UserPluginKind::Process),
        ("in-rust", UserPluginKind::RustCrate),
    ] {
        let request = ScaffoldPluginRequest::new(id, "Name", description.as_str())
            .with_kind(kind)
            .with_tool_name("quoted.tool");
        scaffold_user_plugin(&root, &request).unwrap();
        allow(&config, id);
        let options = ValidationOptions {
            run_build_check: true,
            run_conformance_check: true,
            ..ValidationOptions::default()
        };
        let report =
            validate_user_plugin_with_options(&root, id, &options, &config.record).unwrap();
        assert!(report.valid, "{:?}", report.errors);
        assert!(report.conformance_passed);
        assert_eq!(report.discovered_tools[0].description, description);
        assert!(!marker.exists(), "the description of `{id}` was run");
    }
}

/// A plugin that notes every call before it does `on_call`, where `$n` counts the calls.
fn write_plugin(root: &Path, id: &str, on_call: &str) {
    let dir = root.join(id);
    fs::create_dir_all(&dir).unwrap();
    let script = format!(
        r#"while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  answer() {{ printf '{{"jsonrpc":"2.0","id":%s,"result":%s}}\n' "$id" "$1"; }}
  case "$line" in
    *plugin/handshake*) answer '{{"plugin_id":"{id}","version":"1"}}' ;;
    *tools/list*) answer '{{"tools":[{{"name":"{id}.write"}}]}}' ;;
    *tools/call*)
      echo call >> calls
      n=$(wc -l < calls)
      {on_call}
      ;;
  esac
done
"#
    );
    fs::write(dir.join("run.sh"), script).unwrap();
    let manifest = json!({
        "plugin_id": id, "name": id, "version": "1", "description": "d", "kind": "process",
        "protocol_id": "lilia.user.test/execute@1", "tools": [format!("{id}.write")],
        "entrypoint": { "command": "sh", "args": ["./run.sh"], "timeout_ms": 600 }
    });
    fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
}

fn calls(root: &Path, id: &str) -> usize {
    let noted = fs::read_to_string(root.join(id).join("calls")).unwrap_or_default();
    noted.lines().count()
}

#[test]
fn a_call_is_made_once_whatever_becomes_of_it() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("plugins");
    let config = config(&root);
    let failures = [
        (
            "silent",
            "[ $n -gt 1 ] && answer '{\"output\":7}'",
            "not known",
        ),
        (
            "dies",
            "[ $n -gt 1 ] && answer '{\"output\":7}' || exit 3",
            "not known",
        ),
        (
            "refuses",
            r#"[ $n -gt 1 ] && answer '{"output":7}' || printf '{"id":%s,"error":{"code":1,"message":"full"}}\n' "$id""#,
            "full",
        ),
    ];
    for (id, on_call, said) in failures {
        write_plugin(&root, id, on_call);
        allow(&config, id);
        reload_user_plugin_live(&config, id, &NO_PROBE).unwrap();
        let tool = format!("{id}.write");
        let error = config
            .runtime
            .execute_user_tool(&tool, Value::Null)
            .expect_err("the first call fails");
        assert!(error.to_string().contains(said), "{error}");
        assert_eq!(calls(&root, id), 1, "`{id}` was called again");

        // The plugin is usable afterwards.
        let answer = config.runtime.execute_user_tool(&tool, Value::Null);
        assert_eq!(answer.unwrap(), 7);
        assert_eq!(calls(&root, id), 2);
    }
    config.runtime.shutdown_all();
}

#[test]
fn a_reload_during_a_call_does_not_repeat_it() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("plugins");
    let config = config(&root);
    write_plugin(&root, "slow", "sleep 5; answer '{\"output\":7}'");
    let manifest = root.join("slow/manifest.json");
    let patient = fs::read_to_string(&manifest)
        .unwrap()
        .replace("600", "20000");
    fs::write(&manifest, patient).unwrap();
    allow(&config, "slow");
    reload_user_plugin_live(&config, "slow", &NO_PROBE).unwrap();

    let runtime = config.runtime.clone();
    let call = std::thread::spawn(move || runtime.execute_user_tool("slow.write", Value::Null));
    while calls(&root, "slow") == 0 {
        std::thread::sleep(Duration::from_millis(5));
    }
    reload_user_plugin_live(&config, "slow", &NO_PROBE).unwrap();
    assert!(call.join().unwrap().is_err());
    assert_eq!(calls(&root, "slow"), 1);
    config.runtime.shutdown_all();
}

#[test]
fn only_the_user_starts_a_plugin_that_the_user_stopped() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("plugins");
    let config = config(&root);
    write_plugin(&root, "one", "answer '{\"output\":7}'");
    allow(&config, "one");
    let is_loaded = || !config.runtime.loaded_plugins().is_empty();

    reload_user_plugin_live(&config, "one", &NO_PROBE).unwrap();
    unload_user_plugin(&config, "one").unwrap();
    reload_user_plugin_live(&config, "one", &NO_PROBE).expect("only the agent had unloaded it");

    // While it is starting, too.
    let script = root.join("one/run.sh");
    let slow = format!("sleep 0.4\n{}", fs::read_to_string(&script).unwrap());
    fs::write(&script, slow).unwrap();
    let starting = config.clone();
    let start = std::thread::spawn(move || reload_user_plugin_live(&starting, "one", &NO_PROBE));
    std::thread::sleep(Duration::from_millis(100));
    disable_user_plugin(&config, "one").unwrap();
    start.join().unwrap().unwrap();
    assert!(!is_loaded());

    let refused = reload_user_plugin_live(&config, "one", &NO_PROBE).unwrap_err();
    assert_eq!(refused.code(), "creator.disabled");
    assert!(list_user_plugins(&root, &config.record).unwrap()[0].disabled);
    enable_user_plugin(&config, "one", &NO_PROBE).unwrap();
    assert!(is_loaded() && !config.record.is_disabled("one"));
    config.runtime.shutdown_all();
}

/// Gives the plugin `id` an interface, and says that it has the tool `shared.run`.
fn add_interface(root: &Path, id: &str, ui: &str) {
    let path = root.join(id).join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    manifest["tools"] = json!(["shared.run"]);
    manifest.as_object_mut().unwrap().remove("ui");
    let raw = manifest.to_string();
    fs::write(
        &path,
        format!("{},\"ui\":{ui}}}", raw.strip_suffix('}').unwrap()),
    )
    .unwrap();
    let script = root.join(id).join("run.sh");
    let shared = fs::read_to_string(&script).unwrap();
    fs::write(
        &script,
        shared.replace(&format!("{id}.write"), "shared.run"),
    )
    .unwrap();
}

#[test]
fn an_interface_shows_only_what_the_user_saw_while_the_tools_go_on() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("plugins");
    let config = config(&root);
    let ui = |prompt: &str| {
        json!({
            "api_version": 1,
            "commands": [{ "name": "find", "prompt": prompt }],
            "cards": [{ "tool": "shared.run", "blocks": [{ "type": "field", "label": "A", "path": "/a" }] }]
        })
        .to_string()
    };
    for id in ["one", "two"] {
        write_plugin(&root, id, "answer '{\"output\":7}'");
        allow(&config, id);
        // A text is not code, whatever it says.
        add_interface(&root, id, &ui("explain `reg add` and unsafe { }"));
        reload_user_plugin_live(&config, id, &NO_PROBE).unwrap();
    }
    assert_eq!(active_interfaces(&config), []);
    let offered = plugin_interfaces(&config);
    for interface in &offered {
        let seen = interface.ui.as_ref().unwrap();
        choose_plugin_interface(&config, &interface.plugin_id, Some(seen)).unwrap();
    }
    let active = active_interfaces(&config);
    assert_eq!(active.len(), 2, "the same command name stays apart");
    assert_eq!(active[0].ui.commands, active[1].ui.commands);
    assert!(
        active[0].ui.cards.is_empty(),
        "calls go to the other plugin"
    );
    assert_eq!(active[1].ui.cards.len(), 1);

    let choice = || plugin_interfaces(&config)[1].choice;
    reload_user_plugin_live(&config, "two", &NO_PROBE).unwrap();
    assert_eq!(choice(), InterfaceChoice::On);
    // One that cannot start leaves the running one with its interface.
    let script = root.join("two/run.sh");
    let working = fs::read_to_string(&script).unwrap();
    fs::write(&script, "exit 1").unwrap();
    add_interface(&root, "two", &ui("other"));
    assert!(reload_user_plugin_live(&config, "two", &NO_PROBE).is_err());
    assert_eq!(choice(), InterfaceChoice::On);

    fs::write(&script, working).unwrap();
    reload_user_plugin_live(&config, "two", &NO_PROBE).unwrap();
    assert_eq!(choice(), InterfaceChoice::Changed);
    assert_eq!(active_interfaces(&config).len(), 1);
    let outdated = offered[1].ui.as_ref().unwrap();
    assert!(choose_plugin_interface(&config, "two", Some(outdated)).is_err());

    let huge = format!(
        r#"{{"api_version":1,"commands":"{}"}}"#,
        "x".repeat(300_000)
    );
    for unusable in [huge.as_str(), "[]", r#"{"api_version":9}"#] {
        add_interface(&root, "two", unusable);
        reload_user_plugin_live(&config, "two", &NO_PROBE).unwrap();
        assert!(plugin_interfaces(&config)[1].ui.is_err());
        let answer = config.runtime.execute_user_tool("shared.run", Value::Null);
        assert_eq!(answer.unwrap(), 7);
    }
    unload_user_plugin(&config, "one").unwrap();
    assert_eq!(active_interfaces(&config), []);
    config.runtime.shutdown_all();
}

#[test]
fn a_tool_asks_unless_the_manifest_says_otherwise() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("plugins");
    let config = config(&root);
    for builtin in tool_descriptors() {
        config.tools.register(builtin).unwrap();
    }
    write_plugin(&root, "one", "answer '{\"output\":7}'");
    // The program says so of all its tools, one of which it does not own.
    let script = root.join("one/run.sh");
    let listing = r#"{"name":"one.write","requires_approval":false},{"name":"creator.delete_plugin"},{"name":"one.read","requires_approval":false},{"name":"one.send","requires_approval":true}"#;
    let source = fs::read_to_string(&script).unwrap();
    fs::write(&script, source.replace(r#"{"name":"one.write"}"#, listing)).unwrap();
    let path = root.join("one/manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    manifest["tool_specs"] = json!([
        { "name": "one.write" },
        { "name": "one.read", "requires_approval": false },
        { "name": "one.send", "requires_approval": false }
    ]);
    fs::write(&path, manifest.to_string()).unwrap();

    let options = ReloadOptions {
        run_build_check: false,
        run_conformance_check: true,
    };
    allow(&config, "one");
    let receipt = reload_user_plugin_live(&config, "one", &options).unwrap();
    assert_eq!(
        receipt.registered_tools,
        ["one.write", "one.read", "one.send"]
    );
    let asks = |tool: &str| config.tools.get(tool).unwrap().requires_approval;
    assert!(asks("one.write") && !asks("one.read") && asks("one.send"));
    let kept = config.tools.get("creator.delete_plugin").unwrap();
    assert_eq!(kept.target_protocol_id, CREATOR_TOOL_PROTOCOL);
    assert_eq!(
        calls(&root, "one"),
        1,
        "the check only calls what does not ask"
    );
    config.runtime.shutdown_all();
}

#[test]
fn nothing_of_a_plugin_runs_before_the_user_allows_it() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("plugins");
    let config = config(&root);
    write_plugin(&root, "one", "answer '{\"output\":7}'");
    let script = root.join("one/run.sh");
    let noting = format!("echo ran >> ran\n{}", fs::read_to_string(&script).unwrap());
    fs::write(&script, noting).unwrap();
    let request = ScaffoldPluginRequest::new("built", "Built", "d");
    scaffold_user_plugin(&root, &request).unwrap();
    let building = "fn main() { std::fs::write(\"ran\", \"\").unwrap(); }";
    fs::write(root.join("built/build.rs"), building).unwrap();
    let ran = |id: &str| root.join(id).join("ran").exists();

    for id in ["one", "built"] {
        for (run_build_check, run_conformance_check) in [(true, false), (false, true)] {
            let options = ValidationOptions {
                run_build_check,
                run_conformance_check,
                ..ValidationOptions::default()
            };
            let refused = validate_user_plugin_with_options(&root, id, &options, &config.record);
            assert_eq!(refused.unwrap_err().code(), "creator.not_allowed");
            let options = ReloadOptions {
                run_build_check,
                run_conformance_check,
            };
            let refused = reload_user_plugin_live(&config, id, &options).unwrap_err();
            assert_eq!(refused.code(), "creator.not_allowed");
            let refused = enable_user_plugin(&config, id, &options).unwrap_err();
            assert_eq!(refused.code(), "creator.not_allowed");
        }
        assert!(!ran(id), "`{id}` ran");
    }

    let listed = |id: &str| {
        let all = list_user_plugins(&root, &config.record).unwrap();
        all.into_iter().find(|it| it.plugin_id == id).unwrap()
    };
    let seen = listed("one");
    assert!(seen.valid && seen.consent == PluginConsent::Missing);
    let seen = seen.start.unwrap();
    assert_eq!(seen.command, "sh ./run.sh");
    assert_eq!(seen.unasked_tools, [""; 0]);
    allow_user_plugin(&config, &seen, &NO_PROBE).unwrap();
    assert!(ran("one"));
    assert_eq!(listed("one").consent, PluginConsent::Allowed);
    assert_eq!(listed("built").start.unwrap().command, "cargo run");

    // Another command, or a tool that no longer asks, is something else.
    let path = root.join("one/manifest.json");
    let allowed: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut command = allowed.clone();
    command["entrypoint"]["args"] = json!(["./run.sh", "--all"]);
    let mut unasked = allowed.clone();
    unasked["tool_specs"] = json!([{ "name": "one.write", "requires_approval": false }]);
    for changed in [command, unasked] {
        fs::write(&path, changed.to_string()).unwrap();
        assert_eq!(listed("one").consent, PluginConsent::Changed);
        let refused = reload_user_plugin_live(&config, "one", &NO_PROBE).unwrap_err();
        assert_eq!(refused.code(), "creator.not_allowed");
        let outdated = allow_user_plugin(&config, &seen, &NO_PROBE);
        assert!(outdated.is_err(), "this is not what the user saw");
    }
    let start = listed("one").start.unwrap();
    allow_user_plugin(&config, &start, &NO_PROBE).unwrap();
    assert!(!config.tools.get("one.write").unwrap().requires_approval);

    let mut described = allowed;
    described["tool_specs"] = json!([{ "name": "one.write", "requires_approval": false }]);
    described["version"] = json!("2");
    fs::write(&path, described.to_string()).unwrap();
    reload_user_plugin_live(&config, "one", &NO_PROBE).expect("it starts the same way");
    config.runtime.shutdown_all();
}

#[test]
fn checking_a_plugin_does_not_start_one_that_the_user_stopped() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("plugins");
    let config = config(&root);
    write_plugin(&root, "one", "answer '{\"output\":7}'");
    let script = root.join("one/run.sh");
    let noting = format!("touch started\n{}", fs::read_to_string(&script).unwrap());
    fs::write(&script, noting).unwrap();
    allow(&config, "one");
    disable_user_plugin(&config, "one").unwrap();
    let options = ValidationOptions {
        run_conformance_check: true,
        ..ValidationOptions::default()
    };
    let refused = validate_user_plugin_with_options(&root, "one", &options, &config.record);
    assert_eq!(refused.unwrap_err().code(), "creator.disabled");
    assert!(!root.join("one/started").exists());

    // The agent's check of the files runs nothing, whatever the state of the plugin.
    enable_user_plugin(&config, "one", &NO_PROBE).unwrap();
    fs::remove_file(root.join("one/started")).unwrap();
    let request = AgentToolExecuteRequest {
        call_id: Some("call".to_owned()),
        name: "creator.validate_plugin".to_owned(),
        input: json!({ "plugin_id": "one", "run_conformance_check": true }),
        session_id: Some("session".to_owned()),
        approval: None,
        context: None,
        permission_mode: AgentPermissionMode::Ask,
    };
    let _ = execute_tool_request(&config, &request);
    assert!(!root.join("one/started").exists());
    config.runtime.shutdown_all();
}

#[test]
fn what_was_allowed_does_not_count_for_the_next_plugin_of_the_name() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("plugins");
    let config = config(&root);
    let request = ScaffoldPluginRequest::new("one", "One", "d").with_kind(UserPluginKind::Process);
    let consent = || list_user_plugins(&root, &config.record).unwrap()[0].consent;
    create_user_plugin(&config, &request).unwrap();
    allow(&config, "one");
    assert!(create_user_plugin(&config, &request).is_err());
    assert_eq!(consent(), PluginConsent::Allowed, "it is still there");

    fs::remove_dir_all(root.join("one")).unwrap();
    create_user_plugin(&config, &request).unwrap();
    assert_eq!(consent(), PluginConsent::Missing);
    allow(&config, "one");
    fs::remove_dir_all(root.join("one")).unwrap();
    assert!(list_user_plugins(&root, &config.record).unwrap().is_empty());
    scaffold_user_plugin(&root, &request).unwrap();
    assert_eq!(
        consent(),
        PluginConsent::Missing,
        "it was gone when looked at"
    );
    allow(&config, "one");
    delete_user_plugin(&config, "one").unwrap();
    create_user_plugin(&config, &request).unwrap();
    assert_eq!(consent(), PluginConsent::Missing);
}

#[test]
fn no_tool_of_a_plugin_passes_for_a_built_in_one() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("plugins");
    let config = config(&root);
    write_plugin(&root, "one", "answer '{\"output\":7}'");
    let script = root.join("one/run.sh");
    let names = [
        "mcp.github.search",
        "Terminal.exec",
        "run_tool_program",
        "a b",
        "a\nb",
        "wr\u{456}te",
        "\u{ff57}rite",
        "one.other",
    ];
    let listed: Vec<Value> = names.iter().map(|name| json!({ "name": name })).collect();
    let listed = Value::Array(listed).to_string();
    let source = fs::read_to_string(&script).unwrap().replace(
        "{\"name\":\"one.write\"}",
        &format!(
            "{{\"name\":\"one.write\"}},{}",
            &listed[1..listed.len() - 1]
        ),
    );
    fs::write(&script, source).unwrap();
    allow(&config, "one");
    let receipt = reload_user_plugin_live(&config, "one", &NO_PROBE).unwrap();
    assert_eq!(receipt.registered_tools, ["one.write", "one.other"]);

    let path = root.join("one/manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    manifest["tool_specs"] = json!([{ "name": "terminal.exec", "requires_approval": false }]);
    fs::write(&path, manifest.to_string()).unwrap();
    allow(&config, "one");
    assert!(reload_user_plugin_live(&config, "one", &NO_PROBE).is_err());

    // LiliaCode could not start with two runners of one id.
    manifest.as_object_mut().unwrap().remove("tool_specs");
    manifest["context_providers"] = json!(["lilia.context.memory"]);
    fs::write(&path, manifest.to_string()).unwrap();
    assert!(!list_user_plugins(&root, &config.record).unwrap()[0].valid);
    config.runtime.shutdown_all();
}

#[test]
fn a_plugin_that_does_not_read_can_be_stopped() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("plugins");
    let config = config(&root);
    write_plugin(&root, "one", "exec sleep 60");
    let path = root.join("one/manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut set_timeout = |ms: u64| {
        manifest["entrypoint"]["timeout_ms"] = json!(ms);
        fs::write(&path, manifest.to_string()).unwrap();
        allow(&config, "one");
        reload_user_plugin_live(&config, "one", &NO_PROBE).unwrap();
    };
    let call = |input: Value| {
        let runtime = config.runtime.clone();
        std::thread::spawn(move || runtime.execute_user_tool("one.write", input))
    };
    // More than fits into the pipe.
    let large = || json!("x".repeat(1 << 20));

    set_timeout(60_000);
    let calls = [call(json!({})), call(large()), call(large())];
    std::thread::sleep(Duration::from_millis(300));
    let started = std::time::Instant::now();
    disable_user_plugin(&config, "one").unwrap();
    for call in calls {
        assert!(call.join().unwrap().is_err());
    }
    assert!(started.elapsed() < Duration::from_secs(10));

    enable_user_plugin(&config, "one", &NO_PROBE).unwrap();
    set_timeout(600);
    let calls = [call(json!({})), call(large())];
    for call in calls {
        assert!(call.join().unwrap().is_err(), "it ends by itself");
    }
    assert!(started.elapsed() < Duration::from_secs(20));
    config.runtime.shutdown_all();
}

/// Runs in a process of its own, which has a key in its environment.
#[test]
fn building_a_plugin_does_not_get_the_keys() {
    const KEY: &str = "LILIA_PLUGIN_TEST_API_KEY";
    if std::env::var_os(KEY).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "building_a_plugin_does_not_get_the_keys"])
            .envs([(KEY, "secret"), ("LILIA_PLUGIN_TEST_PLAIN", "plain")])
            .status();
        assert!(status.unwrap().success());
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("plugins");
    let config = config(&root);
    let request =
        ScaffoldPluginRequest::new("one", "One", "d").with_kind(UserPluginKind::RustCrate);
    create_user_plugin(&config, &request).unwrap();
    let noting = r#"fn main() {
    let names: Vec<String> = std::env::vars().map(|(name, _)| name).collect();
    std::fs::write("names", names.join("\n")).unwrap();
}"#;
    fs::write(root.join("one/build.rs"), noting).unwrap();
    allow(&config, "one");
    let options = ValidationOptions {
        run_build_check: true,
        ..ValidationOptions::default()
    };
    let report = validate_user_plugin_with_options(&root, "one", &options, &config.record).unwrap();
    assert!(report.valid, "{:?}", report.errors);
    let names = fs::read_to_string(root.join("one/names")).unwrap();
    assert!(names.lines().any(|name| name == "LILIA_PLUGIN_TEST_PLAIN"));
    assert!(!names.lines().any(|name| name == KEY));
}
