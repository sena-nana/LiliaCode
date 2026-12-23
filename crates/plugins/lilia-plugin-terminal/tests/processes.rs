#![cfg(unix)]

mod support;

use std::time::{Duration, Instant};

use lilia_plugin_terminal::{AgentProcessManager, TerminalPluginConfig};
use mutsuki_agent_contracts::AgentPermissionMode;
use serde_json::{Value, json};
use support::{approved, run, unapproved};
use tempfile::{TempDir, tempdir};

const SESSION: &str = "session-a";

fn setup() -> (TempDir, TerminalPluginConfig) {
    let root = tempdir().expect("tempdir");
    let config = TerminalPluginConfig::new(root.path());
    (root, config)
}

fn start_script(config: &TerminalPluginConfig, script: &str) -> Value {
    run(
        config,
        &approved(
            SESSION,
            "terminal.start",
            json!({ "program": "sh", "args": ["-c", script] }),
        ),
    )
    .expect("start")
}

fn process_id(output: &Value) -> &str {
    output["process_id"].as_str().expect("process id")
}

fn read(config: &TerminalPluginConfig, id: &str, wait_ms: u64) -> Value {
    run(
        config,
        &unapproved(
            SESSION,
            "terminal.read",
            json!({ "process_id": id, "wait_ms": wait_ms }),
        ),
    )
    .expect("read")
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn is_alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map(|stat| !stat.contains(") Z "))
        .unwrap_or_else(|_| {
            !cfg!(target_os = "linux")
                && std::process::Command::new("kill")
                    .args(["-0", &pid.to_string()])
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|status| status.success())
        })
}

#[test]
fn shell_keeps_state_between_writes_and_reads_return_only_new_output() {
    let (_root, config) = setup();
    let started = run(
        &config,
        &approved(
            SESSION,
            "terminal.start",
            json!({ "program": "sh", "label": "shell", "wait_ms": 0 }),
        ),
    )
    .expect("start shell");
    let id = process_id(&started);
    assert_eq!(started["running"], true);

    let write = |text: &str| {
        let result = run(
            &config,
            &approved(
                SESSION,
                "terminal.write",
                json!({ "process_id": id, "text": text }),
            ),
        )
        .expect("write");
        assert_eq!(result["delivered"], true);
    };
    write("value=42; echo first\n");
    assert_eq!(read(&config, id, 5_000)["output"], "first\n");
    write("echo again $value\n");
    assert_eq!(read(&config, id, 5_000)["output"], "again 42\n");
    assert_eq!(read(&config, id, 0)["output"], "");

    let replay = run(
        &config,
        &unapproved(
            SESSION,
            "terminal.read",
            json!({ "process_id": id, "cursor": 0 }),
        ),
    )
    .expect("replay");
    assert_eq!(replay["output"], "first\nagain 42\n");

    let stopped = run(
        &config,
        &unapproved(SESSION, "terminal.stop", json!({ "process_id": id })),
    )
    .expect("stop");
    assert_eq!(stopped["running"], false);
    assert_eq!(stopped["stopped"], true);
    let late_write = run(
        &config,
        &approved(
            SESSION,
            "terminal.write",
            json!({ "process_id": id, "text": "echo late\n" }),
        ),
    );
    assert_eq!(
        late_write.expect_err("stopped process").code,
        "terminal.process_input_closed"
    );
}

#[test]
fn closing_stdin_lets_the_process_finish_and_its_output_stays_readable() {
    let (_root, config) = setup();
    let started = run(
        &config,
        &approved(
            SESSION,
            "terminal.start",
            json!({ "program": "sh", "args": ["-c", "cat; exit 3"], "wait_ms": 0 }),
        ),
    )
    .expect("start");
    let id = process_id(&started);
    run(
        &config,
        &approved(
            SESSION,
            "terminal.write",
            json!({ "process_id": id, "text": "payload", "close_stdin": true }),
        ),
    )
    .expect("write and close");
    wait_until("exit", || !config.process_manager().list_all()[0].running);
    let finished = read(&config, id, 0);
    assert_eq!(finished["output"], "payload");
    assert_eq!(finished["exit_code"], 3);
    assert_eq!(finished["stopped"], false);
}

#[test]
fn processes_are_invisible_to_other_sessions_but_the_host_controls_all_of_them() {
    let (_root, config) = setup();
    let started = start_script(&config, "echo mine; exec sleep 30");
    let id = process_id(&started);
    assert_eq!(started["output"], "mine\n");

    for (tool, input) in [
        ("terminal.read", json!({ "process_id": id })),
        ("terminal.stop", json!({ "process_id": id })),
        ("terminal.write", json!({ "process_id": id, "text": "x" })),
    ] {
        let error = run(&config, &approved("session-b", tool, input)).expect_err(tool);
        assert_eq!(error.code, "terminal.process_not_found");
    }
    let list = |session| {
        run(&config, &unapproved(session, "terminal.list", json!({}))).expect("list")["processes"]
            .as_array()
            .expect("array")
            .len()
    };
    assert_eq!((list("session-b"), list(SESSION)), (0, 1));

    let manager = config.process_manager();
    assert_eq!(manager.peek_output(id, 0, 1024).unwrap().output, "mine\n");
    assert_eq!(manager.stop_session("session-b"), 0);
    let pid = manager.list_all()[0].pid;
    assert_eq!(manager.stop_session(SESSION), 1);
    wait_until("process to die", || !is_alive(pid));
    assert!(manager.list_all().is_empty());
}

#[test]
fn starting_and_writing_need_a_matching_approval() {
    let (root, config) = setup();
    let input = json!({ "program": "touch", "args": ["ran"] });
    let missing = run(
        &config,
        &unapproved(SESSION, "terminal.start", input.clone()),
    );
    assert_eq!(
        missing.expect_err("no approval").code,
        "agent.approval_required"
    );

    let mut exec_approval = approved(SESSION, "terminal.exec", input.clone());
    exec_approval.name = "terminal.start".into();
    assert_eq!(
        run(&config, &exec_approval)
            .expect_err("exec approval")
            .code,
        "agent.approval.invalid_binding"
    );

    let mut read_only = approved(SESSION, "terminal.start", input);
    read_only.permission_mode = AgentPermissionMode::ReadOnly;
    assert_eq!(
        run(&config, &read_only).expect_err("read-only").code,
        "agent.permission.read_only"
    );
    assert!(!root.path().join("ran").exists());

    let started = start_script(&config, "cat");
    let write = unapproved(
        SESSION,
        "terminal.write",
        json!({ "process_id": process_id(&started), "text": "secret\n" }),
    );
    assert_eq!(
        run(&config, &write).expect_err("no approval").code,
        "agent.approval_required"
    );
    assert_eq!(read(&config, process_id(&started), 200)["output"], "");
}

#[test]
fn unread_output_beyond_the_buffer_is_dropped_and_accounted_for() {
    let (_root, config) = setup();
    let config = config.with_process_manager(AgentProcessManager::with_limits(16, 100));
    let started = run(
        &config,
        &approved(
            SESSION,
            "terminal.start",
            json!({ "program": "sh", "args": ["-c", "cat"], "wait_ms": 0 }),
        ),
    )
    .expect("start");
    let id = process_id(&started);
    let text = "é".repeat(150);
    run(
        &config,
        &approved(
            SESSION,
            "terminal.write",
            json!({ "process_id": id, "text": text, "close_stdin": true }),
        ),
    )
    .expect("write");
    wait_until("exit", || !config.process_manager().list_all()[0].running);

    let request = |max| {
        unapproved(
            SESSION,
            "terminal.read",
            json!({ "process_id": id, "max_output_bytes": max }),
        )
    };
    let first = run(&config, &request(41)).expect("first read");
    assert_eq!(first["dropped_bytes"], 200);
    assert_eq!(first["output"], "é".repeat(20));
    assert_eq!(first["has_more"], true);
    let second = run(&config, &request(1000)).expect("second read");
    assert_eq!(second["dropped_bytes"], 0);
    assert_eq!(second["output"], "é".repeat(30));
    assert_eq!(second["has_more"], false);
    assert_eq!(second["next_cursor"], 300);
}

#[test]
fn live_process_limit_is_per_session_and_frees_up_on_exit() {
    let (_root, config) = setup();
    let config = config.with_process_manager(AgentProcessManager::with_limits(1, 1024));
    let request = |session| {
        approved(
            session,
            "terminal.start",
            json!({ "program": "sleep", "args": ["30"], "wait_ms": 0 }),
        )
    };
    let first = run(&config, &request(SESSION)).expect("first");
    assert_eq!(
        run(&config, &request(SESSION)).expect_err("limit").code,
        "terminal.process_limit"
    );
    run(&config, &request("session-b")).expect("other session");
    run(
        &config,
        &unapproved(
            SESSION,
            "terminal.stop",
            json!({ "process_id": process_id(&first) }),
        ),
    )
    .expect("stop");
    run(&config, &request(SESSION)).expect("slot is free again");
}

#[test]
fn waiting_read_returns_on_cancel_without_losing_output() {
    let (_root, config) = setup();
    let started = start_script(&config, "read line; echo $line");
    let id = process_id(&started).to_owned();
    let reader = {
        let (config, id) = (config.clone(), id.clone());
        std::thread::spawn(move || read(&config, &id, 30_000))
    };
    let tracker = config.execution_tracker();
    wait_until("read to register", || tracker.active_count() == 1);
    assert_eq!(tracker.cancel_session(SESSION), 1);
    let began = Instant::now();
    assert_eq!(reader.join().unwrap()["cancelled"], true);
    assert!(began.elapsed() < Duration::from_secs(2));

    run(
        &config,
        &approved(
            SESSION,
            "terminal.write",
            json!({ "process_id": id, "text": "still here\n" }),
        ),
    )
    .expect("process survived the cancelled read");
    assert_eq!(read(&config, &id, 5_000)["output"], "still here\n");
}

#[test]
fn dropping_the_manager_kills_whole_process_trees() {
    let (_root, config) = setup();
    let started = start_script(&config, "sleep 60 & echo $!; wait");
    let grandchild: u32 = started["output"].as_str().unwrap().trim().parse().unwrap();
    let child = config.process_manager().list_all()[0].pid;
    assert!(is_alive(child) && is_alive(grandchild));
    drop(config);
    wait_until("tree to die", || !is_alive(child) && !is_alive(grandchild));
}
