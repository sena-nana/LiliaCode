use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::{Result, XtaskError, repo_root, run as run_command};

pub(crate) use lilia_contracts as contracts;

pub use contracts::{
    AGENT_DEBUG_PROTOCOL_V2, AgentDebugObservation, AgentDebugRequest, AgentDebugResponse,
    AgentDebugUiSnapshot,
};
const READY_TIMEOUT: Duration = Duration::from_secs(30);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(15);
const QUIT_TIMEOUT: Duration = Duration::from_secs(5);
const SECRET_CANARY_ENV: &str = "LILIA_AGENT_DEBUG_SECRET_CANARY";
const SECRET_CANARY_VALUE: &str = "sk-lilia-v2-secret-canary-9f8e7d6c";
const PERF_FIXTURE_MANIFEST: &str = "tests/desktop/performance-v2.json";

const V2_TABS: &[(&str, &[&str])] = &[
    (
        "conversation",
        &[
            "lilia.task-session.timeline",
            "lilia.task-session.composer.input",
            "lilia.task-session.composer.send",
            "lilia.task-session.composer.mode-menu",
            "lilia.workbench.tab.diff",
            "lilia.workbench.tab.files",
            "lilia.workbench.tab.terminal",
            "lilia.workbench.titlebar.more-panels",
            "lilia.workbench.tab.settings",
        ],
    ),
    (
        "diff",
        &[
            "lilia.task-session.inspector",
            "lilia.diff.refresh",
            "lilia.task-session.inspector.close",
            "lilia.diff.view.unstaged",
            "lilia.diff.view.staged",
        ],
    ),
    (
        "files",
        &[
            "lilia.task-session.inspector",
            "lilia.files.refresh",
            "lilia.files.new-toggle",
        ],
    ),
    (
        "terminal",
        &[
            "lilia.task-session.inspector",
            "lilia.terminal.subtab.interactive",
            "lilia.terminal.subtab.agent",
        ],
    ),
    (
        "subagents",
        &[
            "lilia.task-session.inspector",
            "lilia.subagents.subtab.list",
            "lilia.subagents.subtab.trajectory",
        ],
    ),
    (
        "browser",
        &[
            "lilia.task-session.inspector",
            "lilia.browser.nav.new-tab",
            "lilia.browser.nav.address",
        ],
    ),
    (
        "settings",
        &[
            "lilia.settings.back",
            "lilia.settings.appearance.section",
            "lilia.settings.layout.sidebar",
        ],
    ),
];

#[path = "agent_debug_source.rs"]
mod source;

pub(crate) fn verify_same_binary(first_run: &Path, second_run: &Path) -> Result<()> {
    let load_artifacts = |run: &Path| -> Result<Value> {
        let file = fs::File::open(run.join("build-artifact.json")).map_err(|error| {
            XtaskError::io(
                "debug_binary_missing",
                "read desktop build-artifact evidence",
                error,
            )
        })?;
        serde_json::from_reader(file)
            .map_err(|error| XtaskError::failure("debug_binary_invalid", error.to_string()))
    };
    let first_artifacts = load_artifacts(first_run)?;
    let second_artifacts = load_artifacts(second_run)?;
    let first_exe = first_artifacts
        .pointer("/executableSha256")
        .and_then(Value::as_str);
    if first_exe.is_none()
        || first_exe
            != second_artifacts
                .pointer("/executableSha256")
                .and_then(Value::as_str)
    {
        return Err(XtaskError::failure(
            "debug_binary_changed",
            "desktop artifact changed between validation sessions",
        ));
    }
    let first_host = first_artifacts
        .pointer("/hostLibrary/sha256")
        .and_then(Value::as_str);
    let second_host = second_artifacts
        .pointer("/hostLibrary/sha256")
        .and_then(Value::as_str);
    if first_host != second_host {
        return Err(XtaskError::failure(
            "debug_binary_changed",
            "desktop host library changed between validation sessions",
        ));
    }
    Ok(())
}

pub struct Session {
    child: Child,
    address: String,
    pub run_dir: PathBuf,
    /// Process spawn to debug-service ready file; excludes build, fixture setup,
    /// and artifact verification. This is not a content-first-present measurement.
    pub startup_ms: f64,
    capture_enabled: bool,
}

impl Session {
    pub(crate) fn verify_runtime_artifact(&self) -> Result {
        let artifact = read_json(&self.run_dir.join("build-artifact.json"))?;
        source::verify_runtime_artifact(&artifact)?;
        write_json(
            &self.run_dir.join("runtime-artifact-verified.json"),
            &json!({
                "verified": true,
                "verifiedAt": timestamp(),
                "executable": artifact["executable"],
                "executableSha256": artifact["executableSha256"],
                "hostLibrary": artifact["hostLibrary"],
            }),
        )
    }

    pub fn start(profile: &str) -> Result<Self> {
        Self::start_with_viewport(profile, None)
    }

    pub fn start_with_viewport(profile: &str, viewport: Option<(u32, u32, &str)>) -> Result<Self> {
        let root = repo_root()?;
        let run_dir = root
            .join("agent-debug-runs")
            .join(format!("lilia-{profile}-{}", timestamp()));
        fs::create_dir_all(&run_dir).map_err(|error| {
            XtaskError::io(
                "artifact_directory_failed",
                "create Agent Debug artifact directory",
                error,
            )
        })?;
        let ready = run_dir.join("ready.txt");
        let home = run_dir.join("home");
        fs::create_dir_all(&home).map_err(|error| {
            XtaskError::io("debug_home_failed", "create isolated LILIA_HOME", error)
        })?;
        if let Some((_, _, theme)) = viewport {
            fs::write(home.join("appearance.theme"), theme).map_err(|error| {
                XtaskError::io("debug_theme_failed", "prepare screenshot theme", error)
            })?;
        }
        let revision = Command::new("git")
            .current_dir(&root)
            .args(["rev-parse", "HEAD"])
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned());
        let dirty = Command::new("git")
            .current_dir(&root)
            .args(["status", "--porcelain"])
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned());
        let nana_checkout = root.parent().map(|parent| parent.join("NanaUI"));
        let nana_revision = nana_checkout
            .as_ref()
            .and_then(|path| {
                Command::new("git")
                    .current_dir(path)
                    .args(["rev-parse", "HEAD"])
                    .output()
                    .ok()
            })
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned());
        let local_path = source::local_nana_path(&root)?;
        let source_before = local_path.as_deref().map(source::fingerprint).transpose()?;
        let mut source_evidence = json!({
            "revision": revision,
            "workingTree": dirty,
            "platform": std::env::consts::OS,
            "nanaUi": {
                "localPatch": local_path.is_some(),
                "localPath": local_path,
                "siblingRevision": nana_revision,
                "sourceFingerprint": source_before,
                "verifiedAfterBuild": false,
            },
            "requestedViewport": viewport.map(|(width, height, theme)| {
                json!({"width": width, "height": height, "theme": theme})
            }),
        });
        if profile == "performance" {
            source_evidence["performanceFixture"] = json!({
                "id": "v2-perf",
                "manifest": PERF_FIXTURE_MANIFEST,
                "sha256": source::file_sha256(&root.join(PERF_FIXTURE_MANIFEST))?,
            });
        }
        write_json(&run_dir.join("source.json"), &source_evidence)?;

        if profile == "performance" {
            run_command(
                crate::command("cargo").current_dir(&root).args([
                    "run",
                    "--locked",
                    "--quiet",
                    "-p",
                    "lilia-desktop",
                    "--example",
                    "performance_fixture_v2",
                    "--",
                    "--home",
                    home.to_string_lossy().as_ref(),
                    "--events",
                    "1000",
                ]),
                "seed native v2 performance corpus",
            )?;
        }

        // 调试 socket 只在 debug_assertions 下存在，所以门禁只能测 dev profile。
        // 这意味着帧阈值判定的是未优化构建的成本。
        let build_output = crate::output(
            crate::command("cargo").current_dir(&root).args([
                "build",
                "--locked",
                "-p",
                "lilia-desktop",
                "--example",
                "agent_debug_offscreen",
                "--message-format=json-render-diagnostics",
            ]),
            "build native offscreen desktop",
        );
        let after_build = source::local_nana_path(&root).and_then(|path| {
            let fingerprint = path.as_deref().map(source::fingerprint).transpose()?;
            Ok((path, fingerprint))
        });
        let (path_after, source_after) = match after_build {
            Ok(source) => source,
            Err(error) => {
                source_evidence["nanaUi"]["sourceFingerprintErrorAfterBuild"] =
                    Value::String(error.to_string());
                write_json(&run_dir.join("source.json"), &source_evidence)?;
                return Err(XtaskError::failure(
                    "source_changed_during_build",
                    format!("cannot verify local NanaUI source after Cargo build: {error}"),
                ));
            }
        };
        source_evidence["nanaUi"]["sourceFingerprintAfterBuild"] =
            serde_json::to_value(&source_after).map_err(|error| {
                XtaskError::failure("artifact_serialize_failed", error.to_string())
            })?;
        let unchanged = if local_path == path_after {
            source::verify_unchanged(&source_before, &source_after)
        } else {
            Err(XtaskError::failure(
                "source_changed_during_build",
                "local NanaUI Cargo patch path changed during build",
            ))
        };
        source_evidence["nanaUi"]["verifiedAfterBuild"] = Value::Bool(unchanged.is_ok());
        write_json(&run_dir.join("source.json"), &source_evidence)?;
        unchanged?;

        let build_output = build_output?;
        let mut artifact = build_output
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|value| {
                value["reason"] == "compiler-artifact"
                    && value["target"]["name"] == "agent_debug_offscreen"
                    && value["executable"].is_string()
            })
            .ok_or_else(|| {
                XtaskError::failure(
                    "desktop_artifact_missing",
                    "Cargo did not report the agent_debug_offscreen executable",
                )
            })?;
        let binary = PathBuf::from(
            artifact["executable"]
                .as_str()
                .expect("artifact executable"),
        );
        artifact["executableSha256"] = Value::String(source::file_sha256(&binary)?);
        source::record_host_artifact(&mut artifact, &build_output)?;
        write_json(&run_dir.join("build-artifact.json"), &artifact)?;

        let stdout = fs::File::create(run_dir.join("desktop.stdout.log")).map_err(|error| {
            XtaskError::io("debug_log_failed", "create desktop stdout log", error)
        })?;
        let stderr = fs::File::create(run_dir.join("desktop.stderr.log")).map_err(|error| {
            XtaskError::io("debug_log_failed", "create desktop stderr log", error)
        })?;

        let mut desktop = Command::new(&binary);
        desktop
            .current_dir(&root)
            .env("LILIA_HOME", &home)
            .env("LILIA_AGENT_DEBUG", "1")
            .env("LILIA_AGENT_DEBUG_OFFSCREEN", "1")
            .env("LILIA_AGENT_DEBUG_ADDR", "127.0.0.1:0")
            .env("LILIA_AGENT_DEBUG_READY", &ready)
            // An inherited stdin would outlive a leaked desktop and wedge the caller's pipeline.
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr));
        if profile == "agent-debug" {
            desktop.env(SECRET_CANARY_ENV, SECRET_CANARY_VALUE);
        }
        if let Some((width, height, _)) = viewport {
            desktop.env("LILIA_AGENT_DEBUG_VIEWPORT", format!("{width}x{height}"));
        }

        source::verify_runtime_artifact(&artifact)?;
        let started = Instant::now();
        let mut child = desktop.spawn().map_err(|error| {
            XtaskError::io(
                "desktop_launch_failed",
                &format!("launch {}", binary.display()),
                error,
            )
        })?;
        let address = match wait_ready(&ready) {
            Ok(address) => address,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(describe_startup_failure(error, &run_dir));
            }
        };
        let startup_ms = started.elapsed().as_secs_f64() * 1_000.0;
        Ok(Self {
            child,
            address,
            run_dir,
            startup_ms,
            capture_enabled: true,
        })
    }

    pub fn request(&self, payload: &Value) -> Result<Value> {
        request(&self.address, payload)
    }

    pub fn send(&self, payload: &AgentDebugRequest) -> Result<AgentDebugResponse> {
        let encoded = serde_json::to_value(payload).map_err(|error| {
            XtaskError::failure("agent_debug_serialize_failed", error.to_string())
        })?;
        let raw = self.request(&encoded)?;
        serde_json::from_value(raw)
            .map_err(|error| XtaskError::failure("agent_debug_response_invalid", error.to_string()))
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub(crate) fn set_capture_enabled(&mut self, capture_enabled: bool) {
        self.capture_enabled = capture_enabled;
    }

    pub(crate) fn capture(&self, output: &Path) -> Result {
        if !self.capture_enabled {
            return Ok(());
        }
        let response = self.send(&AgentDebugRequest::Capture {
            path: output.display().to_string(),
        })?;
        require_ok(&response, "capture")?;
        if !output.is_file() || output.metadata().map(|value| value.len()).unwrap_or(0) == 0 {
            return Err(XtaskError::failure(
                "agent_debug_screenshot_missing",
                format!("screenshot was not created: {}", output.display()),
            ));
        }
        let image = image::open(output)
            .map_err(|error| XtaskError::failure("capture_image_invalid", error.to_string()))?;
        validate_capture_content(&image)?;
        let value = serde_json::to_value(&response)
            .map_err(|error| XtaskError::failure("artifact_serialize_failed", error.to_string()))?;
        write_json(&output.with_extension("window.json"), &value)
    }

    pub(crate) fn quit(&mut self) -> Result {
        let reply = self.send(&AgentDebugRequest::Quit)?;
        require_ok(&reply, "quit")?;
        let deadline = Instant::now() + QUIT_TIMEOUT;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    if status.success() {
                        return Ok(());
                    }
                    return Err(XtaskError::failure(
                        "desktop_quit_nonzero",
                        format!("desktop exited after quit with {status}"),
                    ));
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = self.child.kill();
                        let _ = self.child.wait();
                        return Err(XtaskError::failure(
                            "desktop_quit_timeout",
                            "desktop did not exit cleanly within 5s after quit",
                        ));
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                Err(error) => {
                    return Err(XtaskError::io(
                        "desktop_wait_failed",
                        "wait for desktop exit after quit",
                        error,
                    ));
                }
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None) | Err(_)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

pub fn run() -> Result {
    run_with_capture(true)
}

pub fn run_with_capture(capture_enabled: bool) -> Result {
    run_with_viewport(capture_enabled, None).map(|_| ())
}

pub fn run_matrix() -> Result {
    let mut first_run: Option<PathBuf> = None;
    for (width, height) in [(960, 600), (1440, 900)] {
        for theme in ["light", "dark"] {
            let run_dir = run_with_viewport(true, Some((width, height, theme)))?;
            if let Some(baseline) = &first_run {
                verify_same_binary(baseline, &run_dir)?;
            } else {
                first_run = Some(run_dir);
            }
        }
    }
    Ok(())
}

fn run_with_viewport(capture_enabled: bool, viewport: Option<(u32, u32, &str)>) -> Result<PathBuf> {
    let mut session = Session::start_with_viewport("agent-debug", viewport)?;
    session.set_capture_enabled(capture_enabled);
    session.verify_runtime_artifact()?;

    // 1) Initial observe + ui-snapshot + desktop.png
    let observe = session.send(&AgentDebugRequest::Observe)?;
    require_ok(&observe, "observe")?;
    if observe.protocol.as_deref() != Some(AGENT_DEBUG_PROTOCOL_V2) {
        return Err(XtaskError::failure(
            "agent_debug_protocol_mismatch",
            format!(
                "expected protocol `{AGENT_DEBUG_PROTOCOL_V2}`, got {:?}",
                observe.protocol
            ),
        ));
    }
    write_value(&session.run_dir.join("observe.json"), &observe)?;
    let ui_before = wait_ui(&session)?;
    write_value(&session.run_dir.join("ui-before.json"), &ui_before)?;
    session.capture(&session.run_dir.join("desktop.png"))?;

    // 2) Create task via lilia.workbench.new-task
    let task_created = ui_click(&session, "lilia.workbench.new-task")?;
    let task_obs = task_created
        .observation
        .as_ref()
        .ok_or_else(|| XtaskError::failure("agent_debug_missing_observation", "new-task"))?;
    let task_count = task_obs.task_count;
    let project_count = task_obs.project_count;
    if task_count < 1 {
        return Err(XtaskError::failure(
            "agent_debug_new_task_failed",
            format!(
                "expected taskCount >= 1, got taskCount={task_count}, projectCount={project_count}"
            ),
        ));
    }
    write_value(&session.run_dir.join("task-created.json"), &task_created)?;

    // 2b) Open a local project directory explicitly via status bar project picker menu
    let sample_project = session.run_dir.join("sample-project");
    std::fs::create_dir_all(&sample_project).map_err(|err| {
        XtaskError::failure(
            "agent_debug_sample_project_failed",
            format!("failed creating sample project dir: {err}"),
        )
    })?;
    std::fs::write(sample_project.join("README.md"), "# Sample Project\n").map_err(|err| {
        XtaskError::failure(
            "agent_debug_sample_project_failed",
            format!("failed writing sample project README.md: {err}"),
        )
    })?;
    let before_project_count = project_count;
    ui_click(&session, "lilia.status-bar.project-picker")?;
    let open_project_reply = session.send(&AgentDebugRequest::UiClick {
        target_id: String::from("lilia.status-bar.project-open"),
        path: Some(sample_project.display().to_string()),
    })?;
    require_ok(
        &open_project_reply,
        "ui_click lilia.status-bar.project-open",
    )?;
    let project_deadline = Instant::now() + Duration::from_secs(5);
    let mut project_opened_reply = open_project_reply;
    while project_opened_reply
        .observation
        .as_ref()
        .is_none_or(|obs| obs.project_count <= before_project_count)
    {
        if Instant::now() >= project_deadline {
            let observed = project_opened_reply
                .observation
                .as_ref()
                .map(|obs| obs.project_count)
                .unwrap_or(0);
            return Err(XtaskError::failure(
                "agent_debug_open_project_failed",
                format!(
                    "expected projectCount > {before_project_count} after opening project, got {observed}"
                ),
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
        project_opened_reply = session.send(&AgentDebugRequest::Observe)?;
        require_ok(&project_opened_reply, "observe after open-project")?;
    }
    write_value(
        &session.run_dir.join("project-opened.json"),
        &project_opened_reply,
    )?;

    // 3) Switch modes Code -> Creator -> Standard via real composer mode menu
    let mut mode_steps = Vec::new();
    for (expected_mode, target_id) in [
        ("code", "lilia.workbench.mode.code"),
        ("creator", "lilia.workbench.mode.creator"),
        ("standard", "lilia.workbench.mode.standard"),
    ] {
        ui_click(&session, "lilia.task-session.composer.mode-menu")?;
        let reply = ui_click(&session, target_id)?;
        let active_mode = reply
            .observation
            .as_ref()
            .map(|obs| obs.active_mode.as_str());
        if active_mode != Some(expected_mode) {
            return Err(XtaskError::failure(
                "agent_debug_mode_mismatch",
                format!(
                    "clicked {target_id}, expected activeMode={expected_mode}, got {active_mode:?}"
                ),
            ));
        }
        mode_steps.push(json!({
            "targetId": target_id,
            "expectedMode": expected_mode,
            "observation": reply.observation,
        }));
    }
    write_json(
        &session.run_dir.join("modes.json"),
        &Value::Array(mode_steps),
    )?;

    // 4) Sweep all 7 v2 tabs via real visible controls (3 titlebar triggers + more-panels menu + settings + conversation)
    for &(tab, expected_targets) in V2_TABS {
        let tab_target = format!("lilia.workbench.tab.{tab}");
        let reply = if tab == "conversation" {
            let reply = session.send(&AgentDebugRequest::Observe)?;
            require_ok(&reply, "observe conversation tab")?;
            reply
        } else {
            if matches!(tab, "subagents" | "browser") {
                ui_click(&session, "lilia.workbench.titlebar.more-panels")?;
            }
            ui_click(&session, &tab_target)?
        };
        let active_tab = reply
            .observation
            .as_ref()
            .map(|obs| obs.active_tab.as_str());
        if active_tab != Some(tab) {
            return Err(XtaskError::failure(
                "agent_debug_tab_mismatch",
                format!("clicked {tab_target}, expected activeTab={tab}, got {active_tab:?}"),
            ));
        }
        let snapshot_resp = session.send(&AgentDebugRequest::UiSnapshot)?;
        require_ok(&snapshot_resp, "ui-snapshot")?;
        let snapshot = snapshot_resp
            .snapshot
            .as_ref()
            .ok_or_else(|| XtaskError::failure("agent_debug_missing_snapshot", "ui-snapshot"))?;
        if matches!(tab, "diff" | "terminal") {
            assert_snapshot_contains(snapshot, &tab_target)?;
        }
        for required_target in expected_targets {
            assert_snapshot_contains(snapshot, required_target)?;
        }
        write_json(
            &session.run_dir.join(format!("tab-{tab}.json")),
            &json!({
                "tab": tab,
                "observation": reply.observation,
                "snapshot": snapshot,
            }),
        )?;
        session.capture(&session.run_dir.join(format!("tab-{tab}.png")))?;
        if tab == "subagents" {
            ui_click(&session, "lilia.subagents.subtab.trajectory")?;
            let traj_resp = session.send(&AgentDebugRequest::UiSnapshot)?;
            require_ok(&traj_resp, "ui-snapshot subagents trajectory")?;
            let traj_snapshot = traj_resp
                .snapshot
                .as_ref()
                .ok_or_else(|| XtaskError::failure("agent_debug_missing_snapshot", "trajectory"))?;
            assert_snapshot_contains(traj_snapshot, "lilia.subagents.export")?;
            session.capture(&session.run_dir.join("tab-subagents-trajectory.png"))?;
        }
    }

    // 5) Settings sections (Providers -> Advanced/Extensions -> Remote Control UI)
    ui_click(&session, "lilia.settings.section.providers")?;
    let providers_list_resp = session.send(&AgentDebugRequest::UiSnapshot)?;
    require_ok(&providers_list_resp, "ui-snapshot providers list")?;
    assert_snapshot_contains(
        providers_list_resp
            .snapshot
            .as_ref()
            .ok_or_else(|| XtaskError::failure("agent_debug_missing_snapshot", "providers"))?,
        "lilia.settings.provider.presets",
    )?;
    session.capture(&session.run_dir.join("settings-providers.png"))?;

    ui_click(&session, "lilia.settings.provider.preset.custom")?;
    let providers_resp = session.send(&AgentDebugRequest::UiSnapshot)?;
    require_ok(&providers_resp, "ui-snapshot provider inline editor")?;
    let providers_snapshot = providers_resp.snapshot.as_ref().ok_or_else(|| {
        XtaskError::failure("agent_debug_missing_snapshot", "provider inline editor")
    })?;
    assert_snapshot_contains(providers_snapshot, "lilia.settings.provider.save")?;
    assert_snapshot_contains(providers_snapshot, "lilia.settings.provider.new")?;
    session.capture(&session.run_dir.join("settings-provider-editor.png"))?;
    ui_click(&session, "lilia.settings.provider.cancel-edit")?;

    ui_click(&session, "lilia.settings.section.advanced")?;
    ui_click(&session, "lilia.settings.advanced.extensions")?;
    let extensions_resp = session.send(&AgentDebugRequest::UiSnapshot)?;
    require_ok(&extensions_resp, "ui-snapshot extensions")?;
    let extensions_snapshot = extensions_resp
        .snapshot
        .as_ref()
        .ok_or_else(|| XtaskError::failure("agent_debug_missing_snapshot", "extensions"))?;
    assert_snapshot_contains(extensions_snapshot, "lilia.plugins.refresh")?;
    assert_snapshot_contains(extensions_snapshot, "lilia.plugins.scaffold")?;

    ui_click(&session, "lilia.settings.section.remote")?;
    let remote_resp = session.send(&AgentDebugRequest::UiSnapshot)?;
    require_ok(&remote_resp, "ui-snapshot remote")?;
    let remote_snapshot = remote_resp
        .snapshot
        .as_ref()
        .ok_or_else(|| XtaskError::failure("agent_debug_missing_snapshot", "remote"))?;
    assert_snapshot_contains(remote_snapshot, "lilia.settings.remote.toggle")?;
    assert_snapshot_contains(remote_snapshot, "lilia.settings.remote.start-pairing")?;
    assert_snapshot_contains(remote_snapshot, "lilia.settings.remote.cancel-pairing")?;

    ui_click(&session, "lilia.settings.remote.toggle")?;
    let toggle = wait_observation(&session, |obs| obs.remote_host_enabled)?;
    ui_click(&session, "lilia.settings.remote.start-pairing")?;
    let start_pairing = wait_observation(&session, |obs| obs.remote_pairing_active)?;
    ui_click(&session, "lilia.settings.remote.cancel-pairing")?;
    let cancel_pairing = wait_observation(&session, |obs| !obs.remote_pairing_active)?;
    write_json(
        &session.run_dir.join("remote.json"),
        &json!({
            "toggle": toggle.observation,
            "startPairing": start_pairing.observation,
            "cancelPairing": cancel_pairing.observation,
        }),
    )?;

    // 6) Return to conversation via real Settings back control & test Chinese multiline draft input
    let back_to_conv = ui_click(&session, "lilia.settings.back")?;
    if back_to_conv
        .observation
        .as_ref()
        .map(|obs| obs.active_tab.as_str())
        != Some("conversation")
    {
        return Err(XtaskError::failure(
            "agent_debug_tab_mismatch",
            "failed to return to conversation tab",
        ));
    }
    let composer = ui_input(
        &session,
        "lilia.task-session.composer.input",
        "中文草稿\n第二行",
    )?;
    let draft_length = composer
        .observation
        .as_ref()
        .map(|obs| obs.draft_length)
        .unwrap_or(0);
    if draft_length == 0 {
        return Err(XtaskError::failure(
            "agent_debug_composer_input_failed",
            "expected draftLength > 0 after ui-input",
        ));
    }
    write_value(&session.run_dir.join("composer.json"), &composer)?;

    // 7) Switch theme light and dark via set-theme
    let light_png = session.run_dir.join("task-light.png");
    let light = set_theme(&session, "light")?;
    write_value(&session.run_dir.join("task-light.json"), &light)?;
    session.capture(&light_png)?;

    let dark_png = session.run_dir.join("task-dark.png");
    let dark = set_theme(&session, "dark")?;
    write_value(&session.run_dir.join("task-dark.json"), &dark)?;
    session.capture(&dark_png)?;

    if capture_enabled {
        let light_bytes = fs::read(&light_png).map_err(|error| {
            XtaskError::io(
                "agent_debug_screenshot_missing",
                "read task-light.png",
                error,
            )
        })?;
        let dark_bytes = fs::read(&dark_png).map_err(|error| {
            XtaskError::io(
                "agent_debug_screenshot_missing",
                "read task-dark.png",
                error,
            )
        })?;
        if light_bytes == dark_bytes {
            return Err(XtaskError::failure(
                "agent_debug_theme_capture_identical",
                "task-light.png and task-dark.png are byte-identical; theme switch did not alter rendered pixels",
            ));
        }
    }

    // Collect runtime errors and close cleanly before checking logs and JSON artifacts.
    let final_observe = session.send(&AgentDebugRequest::Observe)?;
    require_ok(&final_observe, "observe final errors")?;
    let debug_errors = final_observe
        .observation
        .as_ref()
        .map(|obs| obs.errors.clone())
        .unwrap_or_default();
    let debug_errors_json = serde_json::to_value(&debug_errors)
        .map_err(|error| XtaskError::failure("artifact_serialize_failed", error.to_string()))?;
    write_json(&session.run_dir.join("errors.json"), &debug_errors_json)?;
    if !debug_errors.is_empty() {
        return Err(XtaskError::failure(
            "agent_debug_runtime_errors",
            format!("desktop reported debug errors: {debug_errors:?}"),
        ));
    }

    // 9a) Send quit cleanly so stdout/stderr logs are flushed before canary scan.
    session.quit()?;

    // 8) Secret canary check across all written JSON artifacts + stdout/stderr logs.
    let canary_report = scan_secret_canary(&session.run_dir, SECRET_CANARY_VALUE)?;
    write_json(&session.run_dir.join("secret-canary.json"), &canary_report)?;

    // 9b) Write summary.json
    write_json(
        &session.run_dir.join("summary.json"),
        &json!({
            "ok": true,
            "passed": true,
            "protocol": AGENT_DEBUG_PROTOCOL_V2,
            "artifacts": session.run_dir,
            "platform": std::env::consts::OS,
            "interactionPath": "mounted-runtime-control",
            "renderMode": "offscreen-wgpu",
            "visualEvidence": if capture_enabled { "captured-offscreen" } else { "not_collected" },
        }),
    )?;
    println!("agent-debug: ok ({})", session.run_dir.display());
    Ok(session.run_dir.clone())
}

fn scan_secret_canary(run_dir: &Path, canary: &str) -> Result<Value> {
    let mut files_to_check = Vec::new();
    for entry in fs::read_dir(run_dir).map_err(|error| {
        XtaskError::io(
            "secret_canary_scan_failed",
            "read agent-debug run dir",
            error,
        )
    })? {
        let entry = entry.map_err(|error| {
            XtaskError::io("secret_canary_scan_failed", "read run dir entry", error)
        })?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        if path.extension().and_then(|ext| ext.to_str()) == Some("json")
            || matches!(name, "desktop.stdout.log" | "desktop.stderr.log")
        {
            files_to_check.push(path);
        }
    }
    files_to_check.sort();

    let mut checked_names = Vec::new();
    for path in files_to_check {
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_owned();
        let contents = fs::read_to_string(&path).map_err(|error| {
            XtaskError::io(
                "secret_canary_scan_failed",
                &path.display().to_string(),
                error,
            )
        })?;
        if contents.contains(canary) {
            return Err(XtaskError::failure(
                "agent_debug_secret_leak",
                format!("artifact {name} contains the secret canary"),
            ));
        }
        checked_names.push(name);
    }

    Ok(json!({
        "envVar": SECRET_CANARY_ENV,
        "leakCount": 0,
        "checkedFiles": checked_names,
        "passed": true,
    }))
}

fn set_theme(session: &Session, theme: &str) -> Result<AgentDebugResponse> {
    let response = session.send(&AgentDebugRequest::SetTheme {
        theme: theme.to_owned(),
    })?;
    require_ok(&response, &format!("set-theme {theme}"))?;
    let actual = response.observation.as_ref().map(|obs| obs.theme.as_str());
    if actual != Some(theme) {
        return Err(XtaskError::failure(
            "agent_debug_theme_mismatch",
            format!("expected theme `{theme}`, got {actual:?}"),
        ));
    }
    Ok(response)
}

pub(crate) fn ui_click(session: &Session, target: &str) -> Result<AgentDebugResponse> {
    wait_target(session, target)?;
    let response = session.send(&AgentDebugRequest::UiClick {
        target_id: target.to_owned(),
        path: None,
    })?;
    if !response.ok {
        let ui = session.send(&AgentDebugRequest::UiSnapshot).ok();
        let state = session.send(&AgentDebugRequest::Observe).ok();
        let _ = write_json(
            &session.run_dir.join("ui-click-failure.json"),
            &json!({
                "targetId": target,
                "response": response,
                "ui": ui,
                "state": state,
            }),
        );
        let _ = session.capture(&session.run_dir.join("ui-click-failure.png"));
    }
    require_ok(&response, target)?;
    Ok(response)
}

fn ui_input(session: &Session, target: &str, text: &str) -> Result<AgentDebugResponse> {
    wait_target(session, target)?;
    let response = session.send(&AgentDebugRequest::UiInput {
        target_id: target.to_owned(),
        text: text.to_owned(),
    })?;
    require_ok(&response, target)?;
    Ok(response)
}

pub(crate) fn assert_snapshot_contains(snapshot: &AgentDebugUiSnapshot, target_id: &str) -> Result {
    let found = snapshot.targets.iter().any(|entry| entry.id == target_id);
    if !found {
        return Err(XtaskError::failure(
            "ui_target_not_visible",
            format!("{target_id} is missing from ui-snapshot"),
        ));
    }
    Ok(())
}

fn wait_ui(session: &Session) -> Result<AgentDebugResponse> {
    let deadline = Instant::now() + RESPONSE_TIMEOUT;
    loop {
        let response = session.send(&AgentDebugRequest::UiSnapshot)?;
        require_ok(&response, "observe mounted UI")?;
        if response
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| !snapshot.targets.is_empty())
        {
            return Ok(response);
        }
        if Instant::now() >= deadline {
            return Err(XtaskError::failure(
                "ui_not_ready",
                "no mounted controls became visible",
            ));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

pub(crate) fn wait_target(session: &Session, target: &str) -> Result<AgentDebugResponse> {
    let deadline = Instant::now() + RESPONSE_TIMEOUT;
    loop {
        let response = session.send(&AgentDebugRequest::UiSnapshot)?;
        require_ok(&response, "observe target")?;
        if response
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.targets.iter().any(|entry| entry.id == target))
        {
            return Ok(response);
        }
        if Instant::now() >= deadline {
            let _ = write_value(&session.run_dir.join("ui-failure.json"), &response);
            let _ = session.capture(&session.run_dir.join("ui-failure.png"));
            return Err(XtaskError::failure(
                "ui_target_not_visible",
                format!("{target} is not exposed in the window"),
            ));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

pub(crate) fn wait_observation(
    session: &Session,
    predicate: impl Fn(&AgentDebugObservation) -> bool,
) -> Result<AgentDebugResponse> {
    let deadline = Instant::now() + RESPONSE_TIMEOUT;
    loop {
        let response = session.send(&AgentDebugRequest::Observe)?;
        require_ok(&response, "observe product state")?;
        if response.observation.as_ref().is_some_and(&predicate) {
            return Ok(response);
        }
        if Instant::now() >= deadline {
            let _ = write_value(&session.run_dir.join("state-failure.json"), &response);
            let _ = session.capture(&session.run_dir.join("state-failure.png"));
            return Err(XtaskError::failure(
                "ui_action_no_effect",
                "mounted action did not produce the expected product state",
            ));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

pub(crate) fn require_ok(response: &AgentDebugResponse, command: &str) -> Result {
    if response.ok {
        Ok(())
    } else {
        let detail = serde_json::to_string(response).unwrap_or_else(|_| String::from("<invalid>"));
        Err(XtaskError::failure(
            "agent_debug_command_failed",
            format!("{command}: {detail}"),
        ))
    }
}

fn write_value<T: serde::Serialize>(path: &Path, value: &T) -> Result {
    let encoded = serde_json::to_value(value)
        .map_err(|error| XtaskError::failure("artifact_serialize_failed", error.to_string()))?;
    write_json(path, &encoded)
}

/// A readiness timeout on its own hides the reason the desktop never came up, so
/// fold whatever the process reported on stderr into the error.
fn describe_startup_failure(error: XtaskError, run_dir: &Path) -> XtaskError {
    let Ok(log) = fs::read_to_string(run_dir.join("desktop.stderr.log")) else {
        return error;
    };
    let reason = log.trim();
    if reason.is_empty() {
        return error;
    }
    XtaskError::blocker(error.code, format!("{}: {reason}", error.message))
}

fn wait_ready(path: &Path) -> Result<String> {
    let started = Instant::now();
    loop {
        if let Ok(value) = fs::read_to_string(path) {
            let address = value.trim();
            if !address.is_empty() {
                return Ok(address.to_owned());
            }
        }
        if started.elapsed() >= READY_TIMEOUT {
            return Err(XtaskError::blocker(
                "agent_debug_ready_timeout",
                format!(
                    "desktop did not create {} within {READY_TIMEOUT:?}",
                    path.display()
                ),
            ));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn request(address: &str, request: &Value) -> Result<Value> {
    let mut stream = TcpStream::connect(address)
        .map_err(|error| XtaskError::io("agent_debug_connect_failed", address, error))?;
    stream
        .set_read_timeout(Some(RESPONSE_TIMEOUT))
        .map_err(|error| {
            XtaskError::io(
                "agent_debug_timeout_failed",
                "set debug socket timeout",
                error,
            )
        })?;
    writeln!(stream, "{request}").map_err(|error| {
        XtaskError::io("agent_debug_write_failed", "write debug request", error)
    })?;
    stream.flush().map_err(|error| {
        XtaskError::io("agent_debug_write_failed", "flush debug request", error)
    })?;
    let mut response = String::new();
    BufReader::new(stream)
        .read_line(&mut response)
        .map_err(|error| XtaskError::io("agent_debug_read_failed", "read debug response", error))?;
    serde_json::from_str(response.trim())
        .map_err(|error| XtaskError::failure("agent_debug_response_invalid", error.to_string()))
}

fn read_json(path: &Path) -> Result<Value> {
    let bytes = fs::read(path).map_err(|error| {
        XtaskError::io("artifact_read_failed", &path.display().to_string(), error)
    })?;
    serde_json::from_slice(&bytes)
        .map_err(|error| XtaskError::failure("artifact_parse_failed", error.to_string()))
}

fn write_json(path: &Path, value: &Value) -> Result {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| XtaskError::failure("artifact_serialize_failed", error.to_string()))?;
    fs::write(path, bytes).map_err(|error| {
        XtaskError::io("artifact_write_failed", &path.display().to_string(), error)
    })
}

fn timestamp() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn validate_capture_content(image: &image::DynamicImage) -> Result {
    let pixels = image.to_rgba8();
    let margin = (pixels.width() / 50).max(1);
    let top = (pixels.height() / 10).max(40).min(pixels.height() - 1);
    let bottom = pixels.height() - (pixels.height() / 50).max(1);
    let mut first = None;
    let mut varied = false;
    let mut visible = 0_u64;
    let mut sampled = 0_u64;
    for y in top..bottom {
        for x in margin..pixels.width().saturating_sub(margin) {
            let pixel = pixels.get_pixel(x, y).0;
            visible += u64::from(pixel[3] != 0);
            sampled += 1;
            if let Some(first) = first {
                varied |= first != pixel;
            } else {
                first = Some(pixel);
            }
        }
    }
    if sampled == 0 || visible * 10 < sampled * 9 || !varied {
        return Err(XtaskError::failure(
            "capture_content_empty",
            "native client area is mostly transparent or uniform; control observations and native child views do not prove a rendered WGPU frame",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v2_tabs_cover_all_seven_workbench_tabs() {
        let tabs: Vec<&str> = V2_TABS.iter().map(|&(tab, _)| tab).collect();
        assert_eq!(
            tabs,
            vec![
                "conversation",
                "diff",
                "files",
                "terminal",
                "subagents",
                "browser",
                "settings",
            ]
        );
    }

    #[test]
    fn verify_same_binary_validates_executable_and_host_library_hashes() {
        let temp = tempfile::tempdir().unwrap();
        let run_a = temp.path().join("run-a");
        let run_b = temp.path().join("run-b");
        let run_c = temp.path().join("run-c");
        fs::create_dir_all(&run_a).unwrap();
        fs::create_dir_all(&run_b).unwrap();
        fs::create_dir_all(&run_c).unwrap();

        let artifact = json!({
            "executableSha256": "aaa",
            "hostLibrary": { "sha256": "bbb" }
        });
        write_json(&run_a.join("build-artifact.json"), &artifact).unwrap();
        write_json(&run_b.join("build-artifact.json"), &artifact).unwrap();
        verify_same_binary(&run_a, &run_b).unwrap();

        let changed = json!({
            "executableSha256": "aaa",
            "hostLibrary": { "sha256": "ccc" }
        });
        write_json(&run_c.join("build-artifact.json"), &changed).unwrap();
        assert_eq!(
            verify_same_binary(&run_a, &run_c).unwrap_err().code,
            "debug_binary_changed"
        );

        let static_offscreen = json!({
            "executableSha256": "ddd",
            "hostLibrary": null
        });
        let run_d = temp.path().join("run-d");
        let run_e = temp.path().join("run-e");
        fs::create_dir_all(&run_d).unwrap();
        fs::create_dir_all(&run_e).unwrap();
        write_json(&run_d.join("build-artifact.json"), &static_offscreen).unwrap();
        write_json(&run_e.join("build-artifact.json"), &static_offscreen).unwrap();
        verify_same_binary(&run_d, &run_e).unwrap();
        assert_eq!(
            verify_same_binary(&run_a, &run_d).unwrap_err().code,
            "debug_binary_changed"
        );
    }

    #[test]
    fn secret_canary_scan_rejects_leaks_and_ignores_non_artifact_files() {
        let temp = tempfile::tempdir().unwrap();
        write_json(&temp.path().join("observe.json"), &json!({"ok": true})).unwrap();
        fs::write(temp.path().join("desktop.stdout.log"), "ready\n").unwrap();
        fs::write(temp.path().join("desktop.stderr.log"), "").unwrap();
        fs::write(temp.path().join("notes.txt"), SECRET_CANARY_VALUE).unwrap();

        let report = scan_secret_canary(temp.path(), SECRET_CANARY_VALUE).unwrap();
        assert_eq!(report["passed"], true);
        assert_eq!(report["leakCount"], 0);
        assert!(!report.to_string().contains(SECRET_CANARY_VALUE));

        fs::write(
            temp.path().join("desktop.stderr.log"),
            format!("leaked {SECRET_CANARY_VALUE}"),
        )
        .unwrap();
        assert_eq!(
            scan_secret_canary(temp.path(), SECRET_CANARY_VALUE)
                .unwrap_err()
                .code,
            "agent_debug_secret_leak"
        );
    }

    #[test]
    fn snapshot_assertion_checks_exact_target_presence() {
        let snapshot = AgentDebugUiSnapshot {
            targets: vec![contracts::AgentDebugSnapshotTarget {
                id: String::from("lilia.workbench.tab.settings"),
                kind: contracts::AgentDebugTargetKind::Tab,
                visible: true,
                enabled: true,
                node_id: None,
            }],
        };
        assert_snapshot_contains(&snapshot, "lilia.workbench.tab.settings").unwrap();
        assert_eq!(
            assert_snapshot_contains(&snapshot, "lilia.settings.remote.toggle")
                .unwrap_err()
                .code,
            "ui_target_not_visible"
        );
    }

    #[test]
    fn capture_requires_content_beyond_native_window_chrome() {
        let mut empty = image::RgbaImage::new(200, 120);
        for x in 4..35 {
            empty.put_pixel(x, 10, image::Rgba([255, 0, 0, 255]));
        }
        assert!(validate_capture_content(&image::DynamicImage::ImageRgba8(empty)).is_err());
        let mut native_child_only = image::RgbaImage::new(200, 120);
        for y in 40..118 {
            for x in 130..198 {
                native_child_only.put_pixel(
                    x,
                    y,
                    image::Rgba([100 + (y % 20) as u8, 140, 160, 255]),
                );
            }
        }
        assert!(
            validate_capture_content(&image::DynamicImage::ImageRgba8(native_child_only)).is_err()
        );
        let blank = image::RgbaImage::from_pixel(200, 120, image::Rgba([30, 30, 30, 255]));
        assert!(validate_capture_content(&image::DynamicImage::ImageRgba8(blank.clone())).is_err());
        let mut content = blank;
        for y in 60..100 {
            for x in 50..150 {
                content.put_pixel(x, y, image::Rgba([180, 180, 180, 255]));
            }
        }
        assert!(validate_capture_content(&image::DynamicImage::ImageRgba8(content)).is_ok());
    }
}
