use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use lilia_plugin_extensions::{
    ExtensionsError, HookConfigStore, HookDecisionKind, HookEngine, HookEvent, HookMatcherKind,
    HookRule, HookScope, SKILLS_ACTIVE_CONTEXT_PLUGIN_ID, SKILLS_ACTIVE_CONTEXT_PROVIDER_ID,
    SKILLS_CONTEXT_PLUGIN_ID, SKILLS_CONTEXT_PROVIDER_ID, SkillRegistry, SkillScope,
    SkillsContextConfig, skills_active_context_plugin, skills_context_plugin,
};
use mutsuki_agent_contracts::{
    AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL, CONTEXT_SOURCE_PROVIDER, ContextInjectionPlacement,
    ContextItemRef, ContextProviderRequest, ContextProviderResult,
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

    // Mutsuki ContextProvider plugin (`lilia.context.skills`) stays Prefix + catalog-only.
    let ctx_cfg = SkillsContextConfig::new(
        Some(home.path().to_path_buf()),
        Some(workspace.path().to_path_buf()),
    );
    let mut loaded = skills_context_plugin(ctx_cfg.clone()).build();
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
    assert_eq!(decoded.placement, ContextInjectionPlacement::Prefix);
    assert!(decoded.summary.contains("/code-review"));
    assert!(decoded.summary.contains("/changelog"));
    assert!(!decoded.summary.contains("Check clippy and tests."));

    let items: Vec<ContextItemRef> =
        serde_json::from_value(res.events[0].payload["items"].clone()).expect("decode items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].item_id, "skills:catalog");
    assert_eq!(items[0].provenance.provider_id, SKILLS_CONTEXT_PROVIDER_ID);
    assert_eq!(items[0].provenance.source_kind, CONTEXT_SOURCE_PROVIDER);

    // Separate `lilia.context.skills_active` emits full body in Trailing without altering Prefix.
    let mut active_loaded = skills_active_context_plugin(ctx_cfg).build();
    assert_eq!(
        active_loaded.manifest.plugin_id.as_str(),
        SKILLS_ACTIVE_CONTEXT_PLUGIN_ID
    );
    let mut active_runner = active_loaded.runners.pop().expect("skills active runner");
    let active_req = ContextProviderRequest {
        session_id: "sess-skills".into(),
        turn_id: "turn-1".into(),
        provider_id: SKILLS_ACTIVE_CONTEXT_PROVIDER_ID.into(),
        input: json!({
            "source_version": "3",
            "slash_command": "/code-review inspect diff"
        }),
        query: None,
    };
    let active_res = run_single_task(
        &mut active_runner,
        Task::new(
            "ctx-skills-active-1",
            AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL,
            serde_json::to_value(&active_req).unwrap(),
        ),
    )
    .expect("skills active collect succeeds");
    let active_decoded: ContextProviderResult =
        serde_json::from_value(active_res.output.expect("active output")).unwrap();
    assert_eq!(active_decoded.provider_id, SKILLS_ACTIVE_CONTEXT_PROVIDER_ID);
    assert_eq!(active_decoded.placement, ContextInjectionPlacement::Trailing);
    assert!(active_decoded.summary.contains("Active skill `code-review`"));
    assert!(active_decoded.summary.contains("Check clippy and tests."));

    // Empty home + workspace returns non-empty summaries for both Prefix and Trailing.
    let empty_home = tempdir().expect("empty home");
    let empty_ws = tempdir().expect("empty ws");
    let empty_cfg = SkillsContextConfig::new(
        Some(empty_home.path().to_path_buf()),
        Some(empty_ws.path().to_path_buf()),
    );
    let mut empty_runner = skills_context_plugin(empty_cfg.clone())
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

    let mut empty_active_runner = skills_active_context_plugin(empty_cfg)
        .build()
        .runners
        .pop()
        .expect("empty skills active runner");
    let empty_active_res = run_single_task(
        &mut empty_active_runner,
        Task::new(
            "ctx-skills-active-empty",
            AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL,
            serde_json::to_value(&ContextProviderRequest {
                session_id: "sess-empty".into(),
                turn_id: "turn-1".into(),
                provider_id: SKILLS_ACTIVE_CONTEXT_PROVIDER_ID.into(),
                input: serde_json::Value::Null,
                query: None,
            })
            .unwrap(),
        ),
    )
    .expect("empty active skills collect succeeds");
    let empty_active_decoded: ContextProviderResult =
        serde_json::from_value(empty_active_res.output.expect("empty active output")).unwrap();
    assert_eq!(
        empty_active_decoded.placement,
        ContextInjectionPlacement::Trailing
    );
    assert!(!empty_active_decoded.summary.trim().is_empty());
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
                ..Default::default()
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
                ..Default::default()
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
                ..Default::default()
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
                ..Default::default()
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
                ..Default::default()
            },
        )
        .expect("upsert slow turn end hook");

    let engine =
        HookEngine::from_store(&store, Some(&allow_all(&store))).expect("load hook engine");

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
                ..Default::default()
            },
        )
        .expect("upsert post hook");
    let engine2 =
        HookEngine::from_store(&store, Some(&allow_all(&store))).expect("reload hook engine");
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
            ..Default::default()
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
            ..Default::default()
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
            ..Default::default()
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

#[test]
fn skill_frontmatter_preservation_disabled_toggle_warnings_scoped_delete_and_policy_work() {
    use lilia_plugin_extensions::{
        create_global_skill, delete_skill, load_skills_config, save_skill, set_skill_enabled,
    };

    let dir = tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let ws = dir.path().join("ws");

    // 1. Write a global skill with allowed-tools, command, and custom frontmatter keys
    let global_skill_dir = home.join("skills").join("reviewer");
    fs::create_dir_all(&global_skill_dir).unwrap();
    fs::write(
        global_skill_dir.join("SKILL.md"),
        "---\nname: reviewer\ndescription: Initial desc\ncommand: /rev\nallowed-tools:\n  - workspace.read_file\n  - coding.*\ncustom_tag: security-v2\n---\n\nInitial instructions\n",
    )
    .unwrap();

    // Editing via create_global_skill preserves allowed-tools, command, and custom_tag
    let updated = create_global_skill(&home, "reviewer", "Updated desc", "Updated body")
        .expect("update global skill");
    assert_eq!(updated.description, "Updated desc");
    assert_eq!(updated.slash_command, "/rev");
    assert_eq!(
        updated.allowed_tools,
        vec!["workspace.read_file".to_owned(), "coding.*".to_owned()]
    );
    assert_eq!(
        updated.metadata.get("custom_tag").map(String::as_str),
        Some("security-v2")
    );

    // 2. Malformed SKILL.md emits parse warnings instead of silently disappearing
    let broken_dir = ws.join(".lilia").join("skills").join("broken");
    fs::create_dir_all(&broken_dir).unwrap();
    fs::write(broken_dir.join("SKILL.md"), "no frontmatter here").unwrap();

    // Also add a valid workspace skill
    let ws_skill = save_skill(
        Some(&home),
        Some(&ws),
        SkillScope::Workspace,
        "ws-only",
        "Workspace skill",
        "Run workspace audit",
        Some(&["workspace.read_file".to_owned()]),
        None,
    )
    .expect("save workspace skill");
    assert_eq!(ws_skill.scope, SkillScope::Workspace);

    let report = SkillRegistry::discover_with_report(Some(&home), Some(&ws)).expect("discover");
    assert_eq!(report.warnings.len(), 1);
    assert_eq!(report.warnings[0].scope, SkillScope::Workspace);
    assert!(report.warnings[0].path.ends_with("SKILL.md"));
    assert_eq!(report.registry.len(), 2);

    // 3. Active skill allowed-tools policy enforcement helper
    let policy = report
        .registry
        .active_allowed_tools_policy(&["reviewer".to_owned(), "ws-only".to_owned()]);
    assert!(policy.restricted);
    assert!(policy.allows_tool("workspace.read_file"));
    assert!(!policy.allows_tool("workspace.write_file"));
    assert!(
        report
            .registry
            .enforce_active_skills_tool(&["reviewer".to_owned()], "coding.get_diff")
            .is_ok()
    );
    assert!(
        report
            .registry
            .enforce_active_skills_tool(&["reviewer".to_owned()], "terminal.exec")
            .is_err()
    );

    // 4. disabled_skills persisted toggle in $LILIA_HOME/config/skills.json
    let cfg = set_skill_enabled(&home, "reviewer", false).expect("disable reviewer");
    assert_eq!(cfg.disabled_skills, vec!["reviewer".to_owned()]);
    assert_eq!(
        load_skills_config(&home).unwrap().disabled_skills,
        vec!["reviewer".to_owned()]
    );
    let report_after_disable =
        SkillRegistry::discover_with_report(Some(&home), Some(&ws)).expect("discover disabled");
    assert!(report_after_disable.registry.get("reviewer").is_none());
    assert!(report_after_disable.registry.get("ws-only").is_some());
    assert!(
        report_after_disable
            .all_skills
            .iter()
            .any(|s| s.name == "reviewer" && !s.enabled)
    );

    // Re-enable
    set_skill_enabled(&home, "reviewer", true).expect("re-enable reviewer");
    assert!(
        SkillRegistry::discover(Some(&home), Some(&ws))
            .unwrap()
            .get("reviewer")
            .is_some()
    );

    // 5. Explicitly scope-qualified deletion does not delete wrong scope
    assert!(
        !delete_skill(Some(&home), Some(&ws), SkillScope::Global, "ws-only")
            .expect("global delete of workspace skill is false")
    );
    assert!(
        SkillRegistry::discover(Some(&home), Some(&ws))
            .unwrap()
            .get("ws-only")
            .is_some()
    );
    assert!(
        delete_skill(Some(&home), Some(&ws), SkillScope::Workspace, "ws-only")
            .expect("workspace delete removes ws-only")
    );
    assert!(
        SkillRegistry::discover(Some(&home), Some(&ws))
            .unwrap()
            .get("ws-only")
            .is_none()
    );
}

#[test]
fn hooks_extended_events_claude_settings_import_dry_run_and_scope_change_work() {
    use lilia_plugin_extensions::{
        HookConfigStore, HookPayload, import_claude_settings_hooks, test_hook_dry_run,
    };

    let dir = tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let ws = dir.path().join("ws");
    let scripts = dir.path().join("scripts");
    fs::create_dir_all(&scripts).unwrap();
    fs::create_dir_all(ws.join(".claude")).unwrap();

    let (cmd, args) = write_hook_script(
        &scripts,
        "new_events_hook",
        r#"{"decision":"allow","injected_message":"event-ok"}"#,
    );
    let cmd_str = if args.is_empty() {
        cmd.clone()
    } else {
        format!(
            "{} {}",
            cmd,
            args.iter()
                .map(|a| if a.contains(' ') {
                    format!("\"{a}\"")
                } else {
                    a.clone()
                })
                .collect::<Vec<_>>()
                .join(" ")
        )
    };

    // 1. .claude/settings.json discovery & import including new lifecycle events
    let claude_settings_path = ws.join(".claude").join("settings.json");
    fs::write(
        &claude_settings_path,
        serde_json::to_string_pretty(&serde_json::json!({
            "hooks": {
                "UserPromptSubmit": [{
                    "hooks": [{ "type": "command", "command": cmd_str }]
                }],
                "PermissionRequest": [{
                    "matcher": "terminal.*",
                    "hooks": [{ "type": "command", "command": cmd_str }]
                }],
                "SubagentStart": [{
                    "hooks": [{ "type": "command", "command": cmd_str }]
                }],
                "SubagentStop": [{
                    "hooks": [{ "type": "command", "command": cmd_str }]
                }],
                "Stop": [{
                    "hooks": [{ "type": "command", "command": cmd_str }]
                }],
                "Notification": [{
                    "hooks": [{ "type": "command", "command": cmd_str }]
                }],
                "PreCompact": [{
                    "hooks": [{ "type": "command", "command": cmd_str }]
                }]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let imported = import_claude_settings_hooks(&claude_settings_path, HookScope::Project)
        .expect("import claude settings");
    assert_eq!(imported.len(), 7);

    let store = HookConfigStore::new(&home, Some(ws.clone()));
    let merged = store.load_merged().expect("load merged with .claude/settings.json");
    assert_eq!(merged.len(), 7);

    let engine =
        HookEngine::from_store(&store, Some(&allow_all(&store))).expect("engine from store");
    assert_eq!(
        engine
            .run_user_prompt_submit(Some("s1"), Some("t1"), "hi")
            .unwrap()
            .injected_messages,
        vec!["event-ok"]
    );
    assert_eq!(
        engine
            .run_permission_request(Some("s1"), Some("t1"), "terminal.exec", serde_json::json!({}))
            .unwrap()
            .injected_messages,
        vec!["event-ok"]
    );
    assert_eq!(
        engine
            .run_subagent_start(Some("s1"), "sub-1", serde_json::json!({}))
            .unwrap()
            .injected_messages,
        vec!["event-ok"]
    );
    assert_eq!(
        engine
            .run_subagent_stop(Some("s1"), "sub-1", serde_json::json!({}))
            .unwrap()
            .injected_messages,
        vec!["event-ok"]
    );
    assert_eq!(
        engine
            .run_stop(Some("s1"), Some("t1"), serde_json::json!({}))
            .unwrap()
            .injected_messages,
        vec!["event-ok"]
    );
    assert_eq!(
        engine
            .run_notification(Some("s1"), "ping")
            .unwrap()
            .injected_messages,
        vec!["event-ok"]
    );
    assert_eq!(
        engine
            .run_pre_compact(Some("s1"), serde_json::json!({}))
            .unwrap()
            .injected_messages,
        vec!["event-ok"]
    );

    // 2. test_hook_dry_run preview & live execution
    let perm_rule = imported
        .iter()
        .find(|r| r.event == HookEvent::PermissionRequest)
        .unwrap();
    let sample_payload = HookPayload {
        event: HookEvent::PermissionRequest,
        session_id: Some("s1".into()),
        turn_id: Some("t1".into()),
        tool_name: Some("terminal.exec".into()),
        tool_input: Some(serde_json::json!({"command":"ls"})),
        tool_output: None,
        workspace_root: Some(ws.to_string_lossy().into_owned()),
        metadata: serde_json::json!({}),
    };
    let preview =
        test_hook_dry_run(perm_rule, &sample_payload, Some(&ws), false).expect("dry run preview");
    assert!(preview.valid && preview.matched && !preview.executed);
    let executed =
        test_hook_dry_run(perm_rule, &sample_payload, Some(&ws), true).expect("dry run exec");
    assert!(executed.executed);
    assert_eq!(executed.decision, Some(HookDecisionKind::Allow));
    assert_eq!(executed.injected_message.as_deref(), Some("event-ok"));

    // 3. Scope change on edit removes cleanly from old scope
    let rule = HookRule {
        id: "movable-hook".into(),
        event: HookEvent::Stop,
        matcher: None,
        matcher_kind: HookMatcherKind::Glob,
        command: cmd,
        args,
        timeout_ms: 5_000,
        enabled: true,
        env: BTreeMap::new(),
        cwd: None,
        scope: HookScope::Global,
        ..Default::default()
    };
    store.upsert_hook(HookScope::Global, rule.clone()).unwrap();
    assert!(
        store
            .load_scope(HookScope::Global)
            .unwrap()
            .iter()
            .any(|r| r.id == "movable-hook")
    );

    store
        .upsert_hook_with_previous_scope(
            Some(HookScope::Global),
            Some("movable-hook"),
            HookScope::Project,
            rule,
        )
        .expect("move hook from global to project");
    assert!(
        !store
            .load_scope(HookScope::Global)
            .unwrap()
            .iter()
            .any(|r| r.id == "movable-hook")
    );
    assert!(
        store
            .load_scope(HookScope::Project)
            .unwrap()
            .iter()
            .any(|r| r.id == "movable-hook")
    );
}

#[test]
fn skill_frontmatter_roundtrip_source_dir_preservation_disabled_filter_and_policy_intersection() {
    use lilia_plugin_extensions::{parse_skill_markdown, save_skill};

    let dir = tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let ws = dir.path().join("ws");

    // 1. Create a workspace skill inside `.agents/skills/agent-skill/SKILL.md` with multiline `|`/`|+`/`>+`
    //    blocks, blank lines, relative indentation, and escaped `\\n`.
    let agent_skill_dir = ws.join(".agents/skills/agent-skill");
    fs::create_dir_all(&agent_skill_dir).unwrap();
    let agent_skill_path = agent_skill_dir.join("SKILL.md");
    fs::write(
        &agent_skill_path,
        concat!(
            "---\n",
            "name: agent-skill\n",
            "description: \"Line one\\nLiteral\\\\nTwo\"\n",
            "command: /agentcmd\n",
            "notes: |+\n",
            "  first line\n",
            "\n",
            "    indented line\n",
            "\n",
            "summary: >+\n",
            "  alpha\n",
            "  beta\n",
            "\n",
            "  gamma\n",
            "overridable_block: |\n",
            "  old child line 1\n",
            "  old child line 2\n",
            "overridable_list:\n",
            "  - old_a\n",
            "  - old_b\n",
            "---\n",
            "Original body.\n",
        ),
    )
    .unwrap();

    let parsed = parse_skill_markdown(
        &agent_skill_path,
        &fs::read_to_string(&agent_skill_path).unwrap(),
        SkillScope::Workspace,
    )
    .expect("parse complex YAML frontmatter");
    assert_eq!(parsed.description, "Line one\nLiteral\\nTwo");
    assert_eq!(
        parsed.metadata.get("notes").map(String::as_str),
        Some("first line\n\n  indented line\n\n")
    );
    assert_eq!(
        parsed.metadata.get("summary").map(String::as_str),
        Some("alpha beta\ngamma\n")
    );

    // Override `overridable_block` and `overridable_list` with multiline + YAML metacharacters,
    // editing the `.agents/skills` file in-place (not creating a shadowed `.lilia/skills` copy).
    let mut overrides = BTreeMap::new();
    overrides.insert(
        "overridable_block".to_owned(),
        "new: line1\nnew # line2".to_owned(),
    );
    overrides.insert("overridable_list".to_owned(), "single [value]".to_owned());
    let saved = save_skill(
        Some(&home),
        Some(&ws),
        SkillScope::Workspace,
        "agent-skill",
        "Updated: desc #1\nsecond line",
        "Updated body.",
        None,
        Some(&overrides),
    )
    .expect("save updated .agents skill");
    assert_eq!(saved.path, agent_skill_path);
    assert!(!ws.join(".lilia/skills/agent-skill/SKILL.md").exists());

    let raw_saved = fs::read_to_string(&agent_skill_path).unwrap();
    assert!(!raw_saved.contains("old child line"));
    assert!(!raw_saved.contains("old_a"));

    let reloaded = SkillRegistry::discover(Some(&home), Some(&ws)).expect("rediscover");
    let found = reloaded
        .get("agentcmd")
        .expect("match by slash_command");
    assert_eq!(found.name, "agent-skill");
    assert_eq!(found.description, "Updated: desc #1\nsecond line");
    assert_eq!(
        found.metadata.get("overridable_block").map(String::as_str),
        Some("new: line1\nnew # line2")
    );
    assert_eq!(
        found.metadata.get("overridable_list").map(String::as_str),
        Some("single [value]")
    );

    // 2. SkillRegistry::from_skills filters `enabled == false` and matches name OR slash_command
    let mut disabled = found.clone();
    disabled.name = "disabled-skill".into();
    disabled.slash_command = "/disabled-cmd".into();
    disabled.enabled = false;

    let mut broad = found.clone();
    broad.name = "broad-skill".into();
    broad.slash_command = "/broad".into();
    broad.allowed_tools = vec!["workspace.*".into(), "coding.*".into()];

    let mut narrow = found.clone();
    narrow.name = "narrow-skill".into();
    narrow.slash_command = "/narrow".into();
    narrow.allowed_tools = vec!["*.read_file".into()];

    let reg = SkillRegistry::from_skills(vec![disabled, broad, narrow]);
    assert!(reg.get("disabled-skill").is_none());
    assert!(reg.get("/disabled-cmd").is_none());
    assert!(reg.get("/broad").is_some());

    // Order-independent intersection of `["workspace.*", "coding.*"]` AND `["*.read_file"]`
    let p_ab = reg.active_allowed_tools_policy(&["broad-skill".into(), "narrow-skill".into()]);
    let p_ba = reg.active_allowed_tools_policy(&["narrow-skill".into(), "broad-skill".into()]);
    for p in [&p_ab, &p_ba] {
        assert!(p.restricted);
        assert!(p.allows_tool("workspace.read_file"));
        assert!(p.allows_tool("coding.read_file"));
        assert!(!p.allows_tool("workspace.write_file"));
        assert!(!p.allows_tool("terminal.read_file"));
    }
}

#[test]
fn hooks_dry_run_event_check_local_settings_ids_regex_and_decision_explicit_work() {
    use lilia_plugin_extensions::{HookPayload, import_claude_settings_hooks, test_hook_dry_run};

    let dir = tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let ws = dir.path().join("ws");
    let scripts = dir.path().join("scripts");
    fs::create_dir_all(&scripts).unwrap();
    fs::create_dir_all(ws.join(".claude")).unwrap();

    let (empty_json_cmd, empty_json_args) =
        write_hook_script(&scripts, "empty_json", r#"{"injected_message":"note-only"}"#);
    let (explicit_perm_cmd, explicit_perm_args) = write_hook_script(
        &scripts,
        "explicit_perm",
        r#"{"hookSpecificOutput":{"permissionDecision":"deny","permissionDecisionReason":"blocked by policy"}}"#,
    );

    let store = HookConfigStore::new(&home, Some(ws.clone()));

    // 1. Validate & save new hook BEFORE removing old hook in upsert_hook_with_previous_scope
    let valid_rule = HookRule {
        id: "keep-me".into(),
        event: HookEvent::PreToolUse,
        matcher: Some("*".into()),
        matcher_kind: HookMatcherKind::Glob,
        command: empty_json_cmd.clone(),
        args: empty_json_args.clone(),
        timeout_ms: 5_000,
        enabled: true,
        env: BTreeMap::new(),
        cwd: None,
        scope: HookScope::Global,
        ..Default::default()
    };
    store.upsert_hook(HookScope::Global, valid_rule.clone()).unwrap();
    let invalid_replacement = HookRule {
        id: "broken-new".into(),
        command: "   ".into(), // invalid!
        ..valid_rule.clone()
    };
    let err = store
        .upsert_hook_with_previous_scope(
            Some(HookScope::Global),
            Some("keep-me"),
            HookScope::Project,
            invalid_replacement,
        )
        .unwrap_err();
    assert_eq!(err.code(), "extensions.invalid_hook_config");
    assert!(
        store
            .load_scope(HookScope::Global)
            .unwrap()
            .iter()
            .any(|r| r.id == "keep-me"),
        "old hook must not be removed when new hook fails validation"
    );

    // 2. Distinguish .claude/settings.local.json vs .claude/settings.json IDs + regex matchers
    let settings_json = ws.join(".claude/settings.json");
    let settings_local_json = ws.join(".claude/settings.local.json");
    let cmd_line = if empty_json_args.is_empty() {
        empty_json_cmd.clone()
    } else {
        format!(
            "{} {}",
            empty_json_cmd,
            empty_json_args
                .iter()
                .map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() })
                .collect::<Vec<_>>()
                .join(" ")
        )
    };
    fs::write(
        &settings_json,
        serde_json::to_string_pretty(&json!({
            "hooks": {
                "PreToolUse": [
                    { "matcher": "Edit.*", "hooks": [{ "type": "command", "command": cmd_line }] },
                    { "matcher": "mcp__.*", "hooks": [{ "type": "command", "command": cmd_line }] }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &settings_local_json,
        serde_json::to_string_pretty(&json!({
            "hooks": {
                "PreToolUse": [
                    { "matcher": "Bash\\(.*\\)", "hooks": [{ "type": "command", "command": cmd_line }] },
                    { "matcher": "[EW]rite", "hooks": [{ "type": "command", "command": cmd_line }] }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let imported_shared = import_claude_settings_hooks(&settings_json, HookScope::Project).unwrap();
    let imported_local =
        import_claude_settings_hooks(&settings_local_json, HookScope::Project).unwrap();
    assert_eq!(imported_shared.len(), 2);
    assert_eq!(imported_local.len(), 2);
    assert!(imported_shared.iter().all(|r| r.matcher_kind == HookMatcherKind::Regex));
    assert!(imported_local.iter().all(|r| r.matcher_kind == HookMatcherKind::Regex));
    assert!(imported_shared[0].matches(Some("EditFile")).unwrap());
    assert!(imported_shared[1].matches(Some("mcp__github__create_issue")).unwrap());
    assert!(imported_local[0].matches(Some("Bash(ls)")).unwrap());
    assert!(imported_local[1].matches(Some("Write")).unwrap());
    assert!(imported_local[1].matches(Some("Erite")).unwrap());
    assert_ne!(imported_shared[0].id, imported_local[0].id);

    let merged_proj = store.load_scope(HookScope::Project).unwrap();
    assert_eq!(merged_proj.len(), 4);

    // Toggle & remove external Claude settings hook cleanly
    let local_id = imported_local[0].id.clone();
    let disabled = store
        .set_hook_enabled(HookScope::Project, &local_id, false)
        .expect("disable external local claude hook");
    assert!(!disabled.enabled);
    assert!(
        !store
            .load_scope(HookScope::Project)
            .unwrap()
            .into_iter()
            .find(|r| r.id == local_id)
            .unwrap()
            .enabled
    );
    assert!(store.remove_hook(HookScope::Project, &local_id).unwrap());
    assert!(
        !store
            .load_scope(HookScope::Project)
            .unwrap()
            .iter()
            .any(|r| r.id == local_id)
    );

    // 3. test_hook_dry_run enforces normalized.event == payload.event
    let post_rule = HookRule {
        id: "post-only".into(),
        event: HookEvent::PostToolUse,
        matcher: Some("*".into()),
        matcher_kind: HookMatcherKind::Glob,
        command: empty_json_cmd.clone(),
        args: empty_json_args.clone(),
        timeout_ms: 5_000,
        enabled: true,
        env: BTreeMap::new(),
        cwd: None,
        scope: HookScope::Project,
        ..Default::default()
    };
    let pre_payload = HookPayload {
        event: HookEvent::PreToolUse,
        session_id: None,
        turn_id: None,
        tool_name: Some("workspace.read_file".into()),
        tool_input: None,
        tool_output: None,
        workspace_root: None,
        metadata: json!({}),
    };
    let dry = test_hook_dry_run(&post_rule, &pre_payload, None, true).unwrap();
    assert!(!dry.matched);
    assert!(!dry.executed);

    // 4. decision_explicit flag on HookExecutionOutcome & SingleHookResult
    assert!(!lilia_plugin_extensions::HookExecutionOutcome::allow_empty().decision_explicit);
    let implicit_engine = HookEngine::from_rules(
        vec![HookRule {
            id: "implicit-allow".into(),
            event: HookEvent::PreToolUse,
            matcher: Some("*".into()),
            matcher_kind: HookMatcherKind::Glob,
            command: empty_json_cmd,
            args: empty_json_args,
            timeout_ms: 5_000,
            enabled: true,
            env: BTreeMap::new(),
            cwd: None,
            scope: HookScope::Project,
            ..Default::default()
        }],
        Some(ws.clone()),
    )
    .unwrap();
    let implicit_out = implicit_engine
        .run_pre_tool_use(None, None, "workspace.read_file", json!({}))
        .unwrap();
    assert_eq!(implicit_out.decision, HookDecisionKind::Allow);
    assert!(!implicit_out.decision_explicit);
    assert!(!implicit_out.hook_results[0].decision_explicit);

    let explicit_engine = HookEngine::from_rules(
        vec![HookRule {
            id: "explicit-perm".into(),
            event: HookEvent::PreToolUse,
            matcher: Some("*".into()),
            matcher_kind: HookMatcherKind::Glob,
            command: explicit_perm_cmd,
            args: explicit_perm_args,
            timeout_ms: 5_000,
            enabled: true,
            env: BTreeMap::new(),
            cwd: None,
            scope: HookScope::Project,
            ..Default::default()
        }],
        Some(ws),
    )
    .unwrap();
    let explicit_out = explicit_engine
        .run_pre_tool_use(None, None, "workspace.read_file", json!({}))
        .unwrap();
    assert_eq!(explicit_out.decision, HookDecisionKind::Deny);
    assert!(explicit_out.decision_explicit);
    assert!(explicit_out.hook_results[0].decision_explicit);
    assert_eq!(explicit_out.reason.as_deref(), Some("blocked by policy"));
}

/// Lets everything that the project of `store` configures run.
fn allow_all(store: &HookConfigStore) -> lilia_storage::ProjectConsent {
    let hooks = store.project_config_path().unwrap();
    let project = hooks.parent().unwrap().parent().unwrap();
    let home = store.global_config_path();
    let home = home.parent().unwrap().parent().unwrap();
    let consent = lilia_storage::ProjectConsent::new(home, project);
    consent
        .record(&store.project_commands().unwrap(), true)
        .unwrap();
    consent
}
