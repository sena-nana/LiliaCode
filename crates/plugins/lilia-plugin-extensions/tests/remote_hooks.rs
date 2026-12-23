use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use lilia_plugin_extensions::{
    ExtensionsError, HookConfigStore, HookDecisionKind, HookEngine, HookEvent, HookHandler,
    HookPromptRequest, HookPromptVerdict, HookRule, HookScope, MAX_HOOK_OUTPUT_BYTES,
};
use serde_json::{Value, json};
use tempfile::tempdir;

struct ReceivedRequest {
    head: String,
    body: Value,
}

/// Serves one response on a loopback port and reports the request it answered.
fn serve_once(
    status: &'static str,
    body: String,
    delay: Duration,
) -> (String, mpsc::Receiver<ReceivedRequest>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}/hook", listener.local_addr().expect("address"));
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        let mut reader = BufReader::new(stream);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            if reader.read_line(&mut head).expect("read head") == 0 {
                return;
            }
        }
        let length: usize = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse().ok())?
            })
            .expect("content length");
        let mut raw = vec![0u8; length];
        reader.read_exact(&mut raw).expect("read body");
        let _ = tx.send(ReceivedRequest {
            head,
            body: serde_json::from_slice(&raw).expect("json body"),
        });
        std::thread::sleep(delay);
        let _ = write!(
            reader.get_mut(),
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nLocation: /elsewhere\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    });
    (url, rx)
}

fn http_rule(url: String) -> HookRule {
    HookRule {
        id: "remote".into(),
        handler: HookHandler::Http {
            url,
            headers: BTreeMap::new(),
            allowed_env_vars: Vec::new(),
        },
        ..HookRule::default()
    }
}

fn prompt_rule(prompt: &str) -> HookRule {
    HookRule {
        id: "judge".into(),
        handler: HookHandler::Prompt {
            prompt: prompt.into(),
            model: Some("small".into()),
        },
        ..HookRule::default()
    }
}

fn engine(rule: HookRule) -> HookEngine {
    HookEngine::from_rules(vec![rule], None).expect("engine")
}

#[test]
fn http_hook_posts_event_and_applies_the_returned_decision() {
    let (url, requests) = serve_once(
        "200 OK",
        json!({
            "hookSpecificOutput": {
                "permissionDecision": "ask",
                "permissionDecisionReason": "needs review",
                "updatedInput": { "command": "ls -la" },
                "additionalContext": "checked remotely"
            }
        })
        .to_string(),
        Duration::ZERO,
    );
    let mut rule = http_rule(url);
    rule.env = BTreeMap::from([
        ("HOOK_TOKEN".into(), "granted".into()),
        ("HOOK_PRIVATE".into(), "leaked".into()),
    ]);
    if let HookHandler::Http {
        headers,
        allowed_env_vars,
        ..
    } = &mut rule.handler
    {
        headers.insert("Authorization".into(), "Bearer ${HOOK_TOKEN}".into());
        headers.insert("X-Other".into(), "a$HOOK_PRIVATE-b costs $5".into());
        allowed_env_vars.push("HOOK_TOKEN".into());
    }

    let outcome = engine(rule)
        .run_pre_tool_use(
            Some("s1"),
            None,
            "terminal.exec",
            json!({ "command": "ls" }),
        )
        .expect("hook runs");
    assert_eq!(outcome.decision, HookDecisionKind::Ask);
    assert_eq!(outcome.reason.as_deref(), Some("needs review"));
    assert_eq!(outcome.modified_input, Some(json!({ "command": "ls -la" })));
    assert_eq!(outcome.injected_messages, ["checked remotely"]);

    let request = requests.recv().expect("request");
    assert!(request.head.starts_with("POST /hook "));
    let head = request.head.to_ascii_lowercase();
    assert!(head.contains("content-type: application/json"));
    assert!(head.contains("authorization: bearer granted"));
    assert!(head.contains("x-other: a-b costs $5"));
    assert_eq!(request.body["event"], "PreToolUse");
    assert_eq!(request.body["tool_name"], "terminal.exec");
    assert_eq!(request.body["tool_input"]["command"], "ls");
}

#[test]
fn http_hook_block_decision_denies_and_empty_response_allows() {
    let (url, _requests) = serve_once(
        "200 OK",
        r#"{"decision":"block","reason":"tests missing"}"#.into(),
        Duration::ZERO,
    );
    let mut rule = http_rule(url);
    rule.event = HookEvent::Stop;
    let outcome = engine(rule)
        .run_stop(Some("s1"), None, json!({}))
        .expect("hook runs");
    assert_eq!(outcome.decision, HookDecisionKind::Deny);
    assert_eq!(outcome.reason.as_deref(), Some("tests missing"));

    let (url, _requests) = serve_once("204 No Content", String::new(), Duration::ZERO);
    let outcome = engine(http_rule(url))
        .run_pre_tool_use(None, None, "x", json!({}))
        .expect("hook runs");
    assert_eq!(outcome.decision, HookDecisionKind::Allow);
    assert!(!outcome.decision_explicit);
}

#[test]
fn http_hook_failures_are_reported_as_hook_errors() {
    let oversized = format!("\"{}\"", "x".repeat(MAX_HOOK_OUTPUT_BYTES));
    for (status, body) in [
        ("500 Internal Server Error", "{}".to_owned()),
        ("302 Found", "{}".to_owned()),
        ("200 OK", "not json".to_owned()),
        ("200 OK", oversized),
    ] {
        let (url, _requests) = serve_once(status, body, Duration::ZERO);
        let err = engine(http_rule(url))
            .run_pre_tool_use(None, None, "x", json!({}))
            .expect_err("hook fails");
        assert!(
            matches!(err, ExtensionsError::HookExecution { .. }),
            "{err}"
        );
    }

    let (url, _requests) = serve_once("200 OK", "{}".into(), Duration::from_secs(5));
    let mut rule = http_rule(url);
    rule.timeout_ms = 200;
    let err = engine(rule)
        .run_pre_tool_use(None, None, "x", json!({}))
        .expect_err("hook times out");
    assert!(matches!(err, ExtensionsError::HookTimeout { .. }), "{err}");
}

#[test]
fn only_http_and_https_urls_are_accepted() {
    for url in ["file:///etc/passwd", "ftp://example.com/x", "not a url", ""] {
        assert!(http_rule(url.into()).normalized().is_err(), "{url}");
    }
    assert!(
        http_rule("http://localhost:9000/h".into())
            .normalized()
            .is_ok()
    );
}

#[test]
fn prompt_hook_passes_event_to_the_evaluator_and_follows_its_verdict() {
    let seen: Arc<Mutex<Vec<HookPromptRequest>>> = Arc::default();
    let log = Arc::clone(&seen);
    let evaluate = move |request: &HookPromptRequest| {
        log.lock().unwrap().push(request.clone());
        if request.prompt.contains("rm -rf") {
            HookPromptVerdict::parse("```json\n{\"ok\": false, \"reason\": \"destructive\"}\n```")
        } else {
            HookPromptVerdict::parse("{\"ok\": true}")
        }
    };
    let engine = engine(prompt_rule("Is this safe? $ARGUMENTS Answer."))
        .with_prompt_evaluator(Arc::new(evaluate));
    let run = |command: &str| {
        engine
            .run_pre_tool_use(
                Some("s1"),
                None,
                "terminal.exec",
                json!({ "command": command }),
            )
            .expect("hook runs")
    };

    let denied = run("rm -rf /");
    assert_eq!(denied.decision, HookDecisionKind::Deny);
    assert_eq!(denied.reason.as_deref(), Some("destructive"));
    let allowed = run("ls");
    assert_eq!(allowed.decision, HookDecisionKind::Allow);
    assert!(!allowed.decision_explicit);

    let requests = seen.lock().unwrap();
    assert_eq!(requests[1].model.as_deref(), Some("small"));
    assert_eq!(requests[1].session_id.as_deref(), Some("s1"));
    assert!(requests[1].prompt.starts_with("Is this safe? {"));
    assert!(requests[1].prompt.contains("\"command\":\"ls\""));
    assert!(requests[1].prompt.ends_with("Answer."));
}

#[test]
fn prompt_hook_without_verdict_is_a_hook_error() {
    let run = |engine: HookEngine| {
        engine
            .run_pre_tool_use(None, None, "x", json!({}))
            .expect_err("hook fails")
    };
    let missing = run(engine(prompt_rule("check")));
    let failing = run(engine(prompt_rule("check"))
        .with_prompt_evaluator(Arc::new(|_: &HookPromptRequest| Err("offline".into()))));
    let garbled = run(engine(prompt_rule("check")).with_prompt_evaluator(Arc::new(
        |_: &HookPromptRequest| HookPromptVerdict::parse("Sure, go ahead!"),
    )));
    for err in [missing, failing, garbled] {
        assert!(
            matches!(err, ExtensionsError::HookExecution { .. }),
            "{err}"
        );
    }

    let mut slow = prompt_rule("check");
    slow.timeout_ms = 100;
    let err = run(
        engine(slow).with_prompt_evaluator(Arc::new(|_: &HookPromptRequest| {
            std::thread::sleep(Duration::from_secs(2));
            HookPromptVerdict::parse("{\"ok\": true}")
        })),
    );
    assert!(matches!(err, ExtensionsError::HookTimeout { .. }), "{err}");
}

#[test]
fn handler_types_load_from_claude_settings_and_round_trip_through_hooks_json() {
    let home = tempdir().expect("home");
    let workspace = tempdir().expect("workspace");
    fs::create_dir_all(workspace.path().join(".claude")).expect("claude dir");
    fs::write(
        workspace.path().join(".claude/settings.json"),
        json!({ "hooks": { "PreToolUse": [{ "matcher": "terminal.*", "hooks": [
            { "type": "http", "url": "http://localhost:8080/h", "timeout": 3,
              "headers": { "Authorization": "Bearer $TOKEN" }, "allowedEnvVars": ["TOKEN"] },
            { "type": "prompt", "prompt": "Safe? $ARGUMENTS", "model": "fast" },
            { "type": "agent", "prompt": "unsupported" },
            { "type": "command", "command": "true" }
        ] }] } })
        .to_string(),
    )
    .expect("settings");
    let store = HookConfigStore::new(home.path(), Some(workspace.path().to_path_buf()));
    let rules = store.load_merged().expect("load");
    assert_eq!(rules.len(), 3);
    assert_eq!(
        rules[0].handler,
        HookHandler::Http {
            url: "http://localhost:8080/h".into(),
            headers: BTreeMap::from([("Authorization".into(), "Bearer $TOKEN".into())]),
            allowed_env_vars: vec!["TOKEN".into()],
        }
    );
    assert_eq!(rules[0].timeout_ms, 3_000);
    assert_eq!(rules[0].command, "http://localhost:8080/h");
    assert_eq!(rules[1].timeout_ms, 30_000);
    assert_eq!(rules[2].handler, HookHandler::Command);

    for rule in &rules {
        store
            .upsert_hook(HookScope::Global, rule.clone())
            .expect("persist");
    }
    let saved: Value =
        serde_json::from_str(&fs::read_to_string(store.global_config_path()).expect("hooks.json"))
            .expect("json");
    assert_eq!(saved["hooks"][0]["type"], "http");
    assert!(saved["hooks"][0].get("command").is_none());
    assert!(saved["hooks"][2].get("type").is_none());
    assert_eq!(saved["hooks"][2]["command"], "true");
    let reloaded = store.load_scope(HookScope::Global).expect("reload");
    for (reloaded, original) in reloaded.iter().zip(&rules) {
        assert_eq!(reloaded.handler, original.handler);
        assert_eq!(reloaded.timeout_ms, original.timeout_ms);
    }
}
