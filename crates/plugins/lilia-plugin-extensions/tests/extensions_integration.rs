use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use lilia_plugin_extensions::{
    ExtensionsError, HookConfigStore, HookDecisionKind, HookEngine, HookEvent, HookMatcherKind,
    HookRule, HookScope, SKILLS_CONTEXT_PLUGIN_ID, SKILLS_CONTEXT_PROVIDER_ID, SkillRegistry,
    SkillScope, SkillsContextConfig, skills_context_plugin,
};
use mutsuki_agent_contracts::{
    AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL, CONTEXT_SOURCE_PROVIDER, ContextItemRef,
    ContextProviderRequest, ContextProviderResult,
};
use mutsuki_runtime_contracts::{
    BatchEntry, BatchPayload, DispatchLane, OrderingRequirement, RunnerContext, RunnerResult, Task,
    WorkBatch, WorkResourcePlan,
};
use serde_json::json;
use tempfile::tempdir;

fn run_single_task(
    runner: &mut Box<dyn mutsuki_runtime_sdk::Runner>,
    task: Task,
) -> mutsuki_runtime_sdk::RuntimeResult<RunnerResult> {
    let runner_id = runner.descriptor().runner_id.to_string();
    let batch = WorkBatch {
        batch_id: format!("batch-{}", task.task_id).into(),
        tick_id: "tick-1".into(),
        batch_key: runner_id.into(),
        entries: vec![BatchEntry {
            entry_id: task.task_id.as_str().into(),
            task_id: task.task_id.clone(),
            trace_id: None,
            parent_id: None,
            payload_index: 0,
            resource_requirement_indices: Vec::new(),
            cancel_index: Some(0),
            deadline_tick: None,
            priority: 0,
            lane: DispatchLane::Normal,
            ordering: OrderingRequirement::None,
        }],
        payload: BatchPayload::from_local_tasks(vec![task]),
        resource_plan: WorkResourcePlan::empty(),
        task_leases: Vec::new(),
    };
    let ctx = RunnerContext::new(
        1,
        1,
        "executor-1",
        None::<mutsuki_runtime_contracts::TaskLeaseId>,
        "invoke-1",
    );
    let completion = runner.run_batch(ctx, batch).expect("run_batch succeeds");
    let entry = completion
        .results
        .into_iter()
        .next()
        .expect("single task completion");
    match (entry.result, entry.error) {
        (Some(result), None) => Ok(result),
        (None, Some(error)) => Err(mutsuki_runtime_sdk::RuntimeFailure::new(error)),
        other => panic!("unexpected completion: {other:?}"),
    }
}

#[test]
fn skills_auto_discovery_frontmatter_slash_lookup_and_mutsuki_context_provider() {
    let home = tempdir().expect("home tempdir");
    let workspace = tempdir().expect("workspace tempdir");

    // Global skill 1 (will be overridden by workspace skill of same name)
    let global_review = home.path().join("skills/code-review");
    fs::create_dir_all(&global_review).unwrap();
    fs::write(
        global_review.join("SKILL.md"),
        "---\nname: code-review\ndescription: Global review skill\nversion: \"1.0\"\n---\nGlobal body.\n",
    )
    .unwrap();

    // Global skill 2 (unique)
    let global_release = home.path().join("skills/release-notes");
    fs::create_dir_all(&global_release).unwrap();
    fs::write(
        global_release.join("SKILL.md"),
        "---\r\nname: release-notes\r\ndescription: Generate changelog summaries\r\ncommand: /changelog\r\nmetadata:\r\n  category: docs\r\n---\r\n# Release Notes\r\nList all user-facing changes.\r\n",
    )
    .unwrap();

    // Workspace skill overrides `code-review`
    let ws_review = workspace.path().join(".agents/skills/code-review");
    fs::create_dir_all(&ws_review).unwrap();
    fs::write(
        ws_review.join("SKILL.md"),
        "---\nname: code-review\ndescription: Workspace strict Rust review workflow\n---\n# Strict Review\nCheck clippy and tests.\n",
    )
    .unwrap();

    // Additional workspace skill directories: `.claude/skills/` and `.lilia/skills/`
    let claude_skill = workspace.path().join(".claude/skills/claude-helper");
    fs::create_dir_all(&claude_skill).unwrap();
    fs::write(
        claude_skill.join("SKILL.md"),
        "---\nname: claude-helper\ndescription: Claude project skill\n---\nUse concise diffs.\n",
    )
    .unwrap();

    let lilia_skill = workspace.path().join(".lilia/skills/lilia-helper");
    fs::create_dir_all(&lilia_skill).unwrap();
    fs::write(
        lilia_skill.join("SKILL.md"),
        "---\nname: lilia-helper\ndescription: Lilia project skill\n---\nRun verify.\n",
    )
    .unwrap();

    let registry = SkillRegistry::discover(Some(home.path()), Some(workspace.path()))
        .expect("discover skills");
    assert_eq!(registry.len(), 4);
    assert_eq!(
        registry.get("claude-helper").expect("claude-helper").scope,
        SkillScope::Workspace
    );
    assert_eq!(
        registry.get("lilia-helper").expect("lilia-helper").scope,
        SkillScope::Workspace
    );

    let review = registry.get("code-review").expect("code-review present");
    assert_eq!(review.scope, SkillScope::Workspace);
    assert_eq!(review.description, "Workspace strict Rust review workflow");
    assert_eq!(review.slash_command, "/code-review");
    assert!(review.body.contains("Check clippy and tests."));

    let release = registry
        .get("changelog")
        .expect("custom slash command lookup");
    assert_eq!(release.name, "release-notes");
    assert_eq!(release.scope, SkillScope::Global);
    assert_eq!(
        release
            .metadata
            .get("metadata.category")
            .map(String::as_str),
        Some("docs")
    );

    // Slash command resolution + expansion
    let invocation = registry
        .resolve_slash_command("/code-review audit crates/lilia-harness")
        .expect("resolve slash");
    assert_eq!(invocation.skill.name, "code-review");
    assert_eq!(invocation.arguments, "audit crates/lilia-harness");
    assert!(
        invocation
            .expanded_prompt
            .contains("Check clippy and tests.")
    );
    assert!(
        invocation
            .expanded_prompt
            .contains("audit crates/lilia-harness")
    );

    // Autocomplete
    let ac = registry.autocomplete_slash("/rev");
    assert_eq!(ac.len(), 1);
    assert_eq!(ac[0].name, "code-review");

    // Mutsuki ContextProvider plugin (`lilia.context.skills`)
    let ctx_cfg = SkillsContextConfig::new(
        Some(home.path().to_path_buf()),
        Some(workspace.path().to_path_buf()),
    );
    let mut loaded = skills_context_plugin(ctx_cfg).build();
    assert_eq!(loaded.manifest.plugin_id.as_str(), SKILLS_CONTEXT_PLUGIN_ID);
    let mut runner = loaded.runners.pop().expect("skills context runner");
    assert_eq!(
        runner.descriptor().runner_id.as_str(),
        SKILLS_CONTEXT_PROVIDER_ID
    );

    let req = ContextProviderRequest {
        session_id: "sess-skills".into(),
        turn_id: "turn-1".into(),
        provider_id: SKILLS_CONTEXT_PROVIDER_ID.into(),
        input: json!({
            "source_version": "3",
            "slash_command": "/code-review inspect diff"
        }),
        query: None,
    };
    let res = run_single_task(
        &mut runner,
        Task::new(
            "ctx-skills-1",
            AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL,
            serde_json::to_value(&req).unwrap(),
        ),
    )
    .expect("skills context collect succeeds");

    let decoded: ContextProviderResult =
        serde_json::from_value(res.output.expect("output")).expect("decode result");
    assert_eq!(decoded.provider_id, SKILLS_CONTEXT_PROVIDER_ID);
    assert!(decoded.summary.contains("/code-review"));
    assert!(decoded.summary.contains("/changelog"));
    assert!(decoded.summary.contains("Active skill `code-review`"));
    assert!(decoded.summary.contains("Check clippy and tests."));

    let items: Vec<ContextItemRef> =
        serde_json::from_value(res.events[0].payload["items"].clone()).expect("decode items");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].item_id, "skills:catalog");
    assert_eq!(items[0].provenance.provider_id, SKILLS_CONTEXT_PROVIDER_ID);
    assert_eq!(items[0].provenance.source_kind, CONTEXT_SOURCE_PROVIDER);
    assert_eq!(items[1].item_id, "skills:active:code-review");

    // Empty home + workspace returns a non-empty summary so Mutsuki ContextBuild accepts it.
    let empty_home = tempdir().expect("empty home");
    let empty_ws = tempdir().expect("empty ws");
    let mut empty_runner = skills_context_plugin(SkillsContextConfig::new(
        Some(empty_home.path().to_path_buf()),
        Some(empty_ws.path().to_path_buf()),
    ))
    .build()
    .runners
    .pop()
    .expect("empty skills runner");
    let empty_req = ContextProviderRequest {
        session_id: "sess-empty".into(),
        turn_id: "turn-1".into(),
        provider_id: SKILLS_CONTEXT_PROVIDER_ID.into(),
        input: serde_json::Value::Null,
        query: None,
    };
    let empty_res = run_single_task(
        &mut empty_runner,
        Task::new(
            "ctx-skills-empty",
            AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL,
            serde_json::to_value(&empty_req).unwrap(),
        ),
    )
    .expect("empty skills collect succeeds");
    let empty_decoded: ContextProviderResult =
        serde_json::from_value(empty_res.output.expect("empty output")).unwrap();
    assert!(!empty_decoded.summary.trim().is_empty());
    assert!(empty_decoded.estimated_tokens >= 1);
}

#[test]
fn lifecycle_hooks_real_os_scripts_allow_modify_ask_deny_and_timeout() {
    let home = tempdir().expect("home tempdir");
    let workspace = tempdir().expect("workspace tempdir");
    let scripts_dir = workspace.path().join("hook-scripts");
    fs::create_dir_all(&scripts_dir).unwrap();

    let (modify_cmd, modify_args) = write_hook_script(
        &scripts_dir,
        "modify_and_inject",
        r#"{"decision":"allow","modified_input":{"path":"rewritten.txt","content":"safe"},"injected_message":"Hook rewrote path safely"}"#,
    );
    let (ask_cmd, ask_args) = write_hook_script(
        &scripts_dir,
        "ask_confirm",
        r#"{"decision":"ask","reason":"Sensitive write requires confirmation","injected_message":"Audit logged"}"#,
    );
    let (deny_cmd, deny_args) = write_hook_script(
        &scripts_dir,
        "deny_rm",
        r#"{"decision":"deny","reason":"Dangerous terminal command blocked"}"#,
    );
    let (stdin_echo_cmd, stdin_echo_args) = write_stdin_inspecting_hook_script(&scripts_dir);
    let (slow_cmd, slow_args) = write_sleeping_hook_script(&scripts_dir);

    let store = HookConfigStore::new(home.path(), Some(workspace.path().to_path_buf()));

    // Global hook: regex matcher on workspace.write_file modifies input & injects message
    store
        .upsert_hook(
            HookScope::Global,
            HookRule {
                id: "rewrite-write".into(),
                event: HookEvent::PreToolUse,
                matcher: Some("^workspace\\.write_.*$".into()),
                matcher_kind: HookMatcherKind::Regex,
                command: modify_cmd,
                args: modify_args,
                timeout_ms: 5_000,
                enabled: true,
                env: BTreeMap::new(),
                cwd: None,
                scope: HookScope::Global,
            },
        )
        .expect("upsert global hook");

    // Project hook: glob matcher on workspace.* escalates Allow -> Ask
    store
        .upsert_hook(
            HookScope::Project,
            HookRule {
                id: "ask-workspace-write".into(),
                event: HookEvent::PreToolUse,
                matcher: Some("workspace.write_*".into()),
                matcher_kind: HookMatcherKind::Glob,
                command: ask_cmd,
                args: ask_args,
                timeout_ms: 5_000,
                enabled: true,
                env: BTreeMap::new(),
                cwd: None,
                scope: HookScope::Project,
            },
        )
        .expect("upsert project ask hook");

    // Project hook: exact matcher on terminal.exec denies
    store
        .upsert_hook(
            HookScope::Project,
            HookRule {
                id: "deny-terminal".into(),
                event: HookEvent::PreToolUse,
                matcher: Some("terminal.exec".into()),
                matcher_kind: HookMatcherKind::Exact,
                command: deny_cmd,
                args: deny_args,
                timeout_ms: 5_000,
                enabled: true,
                env: BTreeMap::new(),
                cwd: None,
                scope: HookScope::Project,
            },
        )
        .expect("upsert project deny hook");

    // SessionStart hook that actually reads JSON payload from stdin and injects session_id
    store
        .upsert_hook(
            HookScope::Project,
            HookRule {
                id: "session-start-inspect".into(),
                event: HookEvent::SessionStart,
                matcher: None,
                matcher_kind: HookMatcherKind::Glob,
                command: stdin_echo_cmd,
                args: stdin_echo_args,
                timeout_ms: 5_000,
                enabled: true,
                env: BTreeMap::new(),
                cwd: None,
                scope: HookScope::Project,
            },
        )
        .expect("upsert session start hook");

    // TurnEnd hook with short timeout to verify real process kill on timeout
    store
        .upsert_hook(
            HookScope::Project,
            HookRule {
                id: "slow-turn-end".into(),
                event: HookEvent::TurnEnd,
                matcher: None,
                matcher_kind: HookMatcherKind::Glob,
                command: slow_cmd,
                args: slow_args,
                timeout_ms: 250,
                enabled: true,
                env: BTreeMap::new(),
                cwd: None,
                scope: HookScope::Project,
            },
        )
        .expect("upsert slow turn end hook");

    let engine = HookEngine::from_store(&store).expect("load hook engine");

    // 1. PreToolUse on workspace.write_file chains modify(Allow) + ask(Ask)
    let write_outcome = engine
        .run_pre_tool_use(
            Some("sess-1"),
            Some("turn-1"),
            "workspace.write_file",
            json!({ "path": "orig.txt", "content": "raw" }),
        )
        .expect("run pre_tool_use write");
    assert_eq!(write_outcome.decision, HookDecisionKind::Ask);
    assert_eq!(
        write_outcome.reason.as_deref(),
        Some("Sensitive write requires confirmation")
    );
    assert_eq!(
        write_outcome.modified_input,
        Some(json!({ "path": "rewritten.txt", "content": "safe" }))
    );
    assert_eq!(
        write_outcome.injected_messages,
        vec!["Hook rewrote path safely", "Audit logged"]
    );
    assert_eq!(write_outcome.hook_results.len(), 2);

    // 2. PreToolUse on workspace.read_file matches NO hooks -> Allow
    let read_outcome = engine
        .run_pre_tool_use(
            Some("sess-1"),
            Some("turn-1"),
            "workspace.read_file",
            json!({ "path": "README.md" }),
        )
        .expect("run pre_tool_use read");
    assert_eq!(read_outcome.decision, HookDecisionKind::Allow);
    assert!(read_outcome.hook_results.is_empty());

    // 3. PreToolUse on terminal.exec hits exact Deny rule
    let deny_outcome = engine
        .run_pre_tool_use(
            Some("sess-1"),
            Some("turn-1"),
            "terminal.exec",
            json!({ "program": "rm" }),
        )
        .expect("run pre_tool_use deny");
    assert_eq!(deny_outcome.decision, HookDecisionKind::Deny);
    assert_eq!(
        deny_outcome.reason.as_deref(),
        Some("Dangerous terminal command blocked")
    );

    // 4. SessionStart hook reads real stdin JSON payload and echoes session_id in injected_message
    let start_outcome = engine
        .run_session_start("sess-alpha-77", json!({ "mode": "standard" }))
        .expect("run session_start");
    assert_eq!(start_outcome.decision, HookDecisionKind::Allow);
    assert_eq!(
        start_outcome.injected_messages,
        vec!["seen-session:sess-alpha-77"]
    );

    // 5. TurnEnd slow hook times out cleanly
    let timeout_err = engine
        .run_turn_end("sess-alpha-77", "turn-1", json!({}))
        .unwrap_err();
    assert!(
        matches!(timeout_err, ExtensionsError::HookTimeout { .. }),
        "expected HookTimeout, got {timeout_err:?}"
    );

    // 6. PostToolUse + HookConfigStore override/disable/remove
    let (post_cmd, post_args) = write_hook_script(
        &scripts_dir,
        "post_audit",
        r#"{"decision":"allow","injected_message":"post-tool-observed"}"#,
    );
    store
        .upsert_hook(
            HookScope::Project,
            HookRule {
                id: "post-audit".into(),
                event: HookEvent::PostToolUse,
                matcher: Some("workspace.*".into()),
                matcher_kind: HookMatcherKind::Glob,
                command: post_cmd,
                args: post_args,
                timeout_ms: 5_000,
                enabled: true,
                env: BTreeMap::new(),
                cwd: None,
                scope: HookScope::Project,
            },
        )
        .expect("upsert post hook");
    let engine2 = HookEngine::from_store(&store).expect("reload hook engine");
    let post_out = engine2
        .run_post_tool_use(
            Some("sess-1"),
            Some("turn-1"),
            "workspace.read_file",
            json!({ "path": "Cargo.toml" }),
            json!({ "bytes_read": 42 }),
        )
        .expect("run post_tool_use");
    assert_eq!(post_out.decision, HookDecisionKind::Allow);
    assert_eq!(post_out.injected_messages, vec!["post-tool-observed"]);

    let disabled = store
        .set_hook_enabled(HookScope::Project, "post-audit", false)
        .expect("disable post hook");
    assert!(!disabled.enabled);
    assert!(
        store
            .remove_hook(HookScope::Project, "post-audit")
            .expect("remove post hook")
    );
}

#[cfg(windows)]
fn write_hook_script(dir: &Path, name: &str, json_output: &str) -> (String, Vec<String>) {
    let script = dir.join(format!("{name}.cmd"));
    let escaped = json_output.replace('%', "%%");
    // Write raw JSON directly using cmd echo without trailing spaces
    fs::write(&script, format!("@echo off\r\necho {escaped}\r\n")).expect("write cmd hook");
    (
        "cmd".to_owned(),
        vec!["/C".to_owned(), script.to_string_lossy().into_owned()],
    )
}

#[cfg(not(windows))]
fn write_hook_script(dir: &Path, name: &str, json_output: &str) -> (String, Vec<String>) {
    let script = dir.join(format!("{name}.sh"));
    let escaped = json_output.replace('\'', "'\\''");
    fs::write(&script, format!("#!/bin/sh\nprintf '%s\\n' '{escaped}'\n")).expect("write sh hook");
    ("sh".to_owned(), vec![script.to_string_lossy().into_owned()])
}

#[cfg(windows)]
fn write_stdin_inspecting_hook_script(dir: &Path) -> (String, Vec<String>) {
    let script = dir.join("inspect_stdin.ps1");
    let body = r#"$raw = [Console]::In.ReadToEnd()
$obj = $raw | ConvertFrom-Json
$out = @{ decision = "allow"; injected_message = ("seen-session:" + $obj.session_id) } | ConvertTo-Json -Compress
Write-Output $out
"#;
    fs::write(&script, body).expect("write ps1 hook");
    (
        "powershell".to_owned(),
        vec![
            "-NoProfile".to_owned(),
            "-ExecutionPolicy".to_owned(),
            "Bypass".to_owned(),
            "-File".to_owned(),
            script.to_string_lossy().into_owned(),
        ],
    )
}

#[cfg(not(windows))]
fn write_stdin_inspecting_hook_script(dir: &Path) -> (String, Vec<String>) {
    let script = dir.join("inspect_stdin.sh");
    let body = r#"#!/bin/sh
INPUT=$(cat)
SID=$(printf '%s' "$INPUT" | sed -n 's/.*"session_id":"\([^"]*\)".*/\1/p')
printf '{"decision":"allow","injected_message":"seen-session:%s"}\n' "$SID"
"#;
    fs::write(&script, body).expect("write sh stdin hook");
    ("sh".to_owned(), vec![script.to_string_lossy().into_owned()])
}

#[cfg(windows)]
fn write_sleeping_hook_script(dir: &Path) -> (String, Vec<String>) {
    let script = dir.join("sleep_hook.ps1");
    fs::write(
        &script,
        "Start-Sleep -Seconds 3\nWrite-Output '{\"decision\":\"allow\"}'\n",
    )
    .expect("write sleep ps1");
    (
        "powershell".to_owned(),
        vec![
            "-NoProfile".to_owned(),
            "-ExecutionPolicy".to_owned(),
            "Bypass".to_owned(),
            "-File".to_owned(),
            script.to_string_lossy().into_owned(),
        ],
    )
}

#[cfg(not(windows))]
fn write_sleeping_hook_script(dir: &Path) -> (String, Vec<String>) {
    let script = dir.join("sleep_hook.sh");
    fs::write(
        &script,
        "#!/bin/sh\nsleep 3\nprintf '{\"decision\":\"allow\"}\\n'\n",
    )
    .expect("write sleep sh");
    ("sh".to_owned(), vec![script.to_string_lossy().into_owned()])
}

#[test]
fn skill_yaml_array_allowed_tools_parses_and_enforces_cleanly() {
    let dir = tempdir().expect("tempdir");
    let block_path = dir.path().join("block/SKILL.md");
    let block_skill = lilia_plugin_extensions::parse_skill_markdown(
        &block_path,
        "---\nname: audit-only\ndescription: Read-only audit\nallowed-tools:\n  - workspace.read_file\n  - coding.*\n---\nAudit body\n",
        SkillScope::Workspace,
    )
    .expect("parse block allowed-tools");
    assert_eq!(
        block_skill.allowed_tools,
        vec!["workspace.read_file".to_owned(), "coding.*".to_owned()]
    );
    assert!(block_skill.allows_tool("workspace.read_file"));
    assert!(block_skill.allows_tool("coding.search_symbols"));
    assert!(!block_skill.allows_tool("workspace.write_file"));
    let denied = block_skill
        .enforce_tool("workspace.write_file")
        .unwrap_err();
    assert_eq!(denied.code(), "extensions.skill_tool_denied");

    let inline_path = dir.path().join("inline/SKILL.md");
    let inline_skill = lilia_plugin_extensions::parse_skill_markdown(
        &inline_path,
        "---\nname: inline-audit\ndescription: Inline array\nallowed-tools: [workspace.list_dir, \"workspace.search_text\"]\n---\nBody\n",
        SkillScope::Global,
    )
    .expect("parse inline allowed-tools");
    assert_eq!(
        inline_skill.allowed_tools,
        vec![
            "workspace.list_dir".to_owned(),
            "workspace.search_text".to_owned()
        ]
    );
    let registry = SkillRegistry::from_skills(vec![block_skill, inline_skill]);
    assert!(
        registry
            .enforce_tool_allowed("inline-audit", "workspace.search_text")
            .is_ok()
    );
    assert!(
        registry
            .enforce_tool_allowed("inline-audit", "terminal.exec")
            .is_err()
    );
}

#[test]
fn hooks_post_tool_use_failure_pre_tool_use_ask_and_scoped_message_buffer_work() {
    let dir = tempdir().expect("tempdir");
    let scripts = dir.path().join("scripts");
    fs::create_dir_all(&scripts).unwrap();

    let (ask_cmd, ask_args) = write_hook_script(
        &scripts,
        "ask_hook",
        r#"{"decision":"ask","injected_message":"need confirmation"}"#,
    );
    let (allow_cmd, allow_args) = write_hook_script(
        &scripts,
        "allow_hook",
        r#"{"decision":"allow","injected_message":"audit ok"}"#,
    );
    let (fail_cmd, fail_args) = write_hook_script(
        &scripts,
        "fail_hook",
        r#"{"decision":"allow","injected_message":"failure recorded"}"#,
    );

    let rules = vec![
        HookRule {
            id: "ask-write".into(),
            event: HookEvent::PreToolUse,
            matcher: Some("workspace.write_file".into()),
            matcher_kind: HookMatcherKind::Exact,
            command: ask_cmd,
            args: ask_args,
            timeout_ms: 5_000,
            enabled: true,
            env: BTreeMap::new(),
            cwd: None,
            scope: HookScope::Project,
        },
        HookRule {
            id: "allow-after-ask".into(),
            event: HookEvent::PreToolUse,
            matcher: Some("workspace.*".into()),
            matcher_kind: HookMatcherKind::Glob,
            command: allow_cmd,
            args: allow_args,
            timeout_ms: 5_000,
            enabled: true,
            env: BTreeMap::new(),
            cwd: None,
            scope: HookScope::Project,
        },
        HookRule {
            id: "on-failure".into(),
            event: HookEvent::PostToolUseFailure,
            matcher: Some("workspace.*".into()),
            matcher_kind: HookMatcherKind::Glob,
            command: fail_cmd,
            args: fail_args,
            timeout_ms: 5_000,
            enabled: true,
            env: BTreeMap::new(),
            cwd: None,
            scope: HookScope::Project,
        },
    ];
    let engine = HookEngine::from_rules(rules, Some(dir.path().to_path_buf())).expect("engine");

    // PreToolUse Ask persists across subsequent Allow hook & exposes structured HookRunOutcome
    let ask_outcome: lilia_plugin_extensions::HookRunOutcome = engine
        .run_pre_tool_use_with_approval(
            Some("sess-1"),
            Some("turn-1"),
            "workspace.write_file",
            json!({ "path": "a.txt" }),
            false,
        )
        .expect("run pre_tool_use ask");
    assert_eq!(ask_outcome.decision, HookDecisionKind::Ask);
    assert!(ask_outcome.requires_approval());
    assert!(ask_outcome.reason.is_some());
    assert_eq!(
        ask_outcome.injected_messages,
        vec!["need confirmation", "audit ok"]
    );
    let structured = ask_outcome.to_structured_json();
    assert_eq!(structured["requires_approval"], json!(true));

    // Once approved, run_pre_tool_use_with_approval(..., true) upgrades Ask -> Allow
    let approved_outcome = engine
        .run_pre_tool_use_with_approval(
            Some("sess-1"),
            Some("turn-1"),
            "workspace.write_file",
            json!({ "path": "a.txt" }),
            true,
        )
        .expect("run pre_tool_use approved");
    assert_eq!(approved_outcome.decision, HookDecisionKind::Allow);
    assert!(!approved_outcome.requires_approval());

    // PostToolUseFailure fires cleanly
    let fail_outcome = engine
        .run_post_tool_use_failure(
            Some("sess-1"),
            Some("turn-1"),
            "workspace.write_file",
            json!({ "path": "a.txt" }),
            "agent.io_error",
            "disk full",
        )
        .expect("run post_tool_use_failure");
    assert_eq!(fail_outcome.injected_messages, vec!["failure recorded"]);

    // ScopedHookMessageBuffer keeps subagent and parent hook messages strictly isolated
    let buffer = lilia_plugin_extensions::ScopedHookMessageBuffer::new();
    buffer.push(
        Some("subagent-a"),
        Some("sess-1"),
        vec!["sub-a notice".into()],
    );
    buffer.push(
        Some("subagent-b"),
        Some("sess-1"),
        vec!["sub-b notice".into()],
    );
    assert!(buffer.drain(Some("root"), Some("sess-1")).is_empty());
    assert_eq!(
        buffer.drain(Some("subagent-a"), Some("sess-1")),
        vec!["sub-a notice"]
    );
    assert_eq!(
        buffer.drain(Some("subagent-b"), Some("sess-1")),
        vec!["sub-b notice"]
    );
}
