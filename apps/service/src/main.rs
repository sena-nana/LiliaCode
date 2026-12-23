use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use lilia_harness::{
    LiliaHarnessRuntime, LiliaMode, LiliaTrajectoryView, ProductWorkflowRunStatus, ProjectId,
    TaskId,
};
use lilia_platform::launcher::{INSTANCE_LOCK_FILE_NAME, INSTANCE_LOCK_REL_DIR};
use lilia_platform::notification::send_desktop_notification_with_tag;
use lilia_platform::power::KeepAwakeGuard;
use lilia_storage::{
    LiliaDataPaths, SqliteProductStore, execute_legacy_import, list_migration_runs,
    preview_legacy_import,
};
use serde_json::{Value, json};

const DEFAULT_TICK_INTERVAL_MS: u64 = 5_000;
const SERVICE_LOCK_FILE_NAME: &str = "service.json";

#[derive(Clone, Debug, PartialEq, Eq)]
struct ServeOptions {
    bind_addr: Option<SocketAddr>,
    keep_awake: bool,
    tick_interval_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ServiceCommand {
    Status,
    ListProjects,
    ListTasks,
    ListProviders,
    InspectRuntime,
    ListPlugins,
    ValidatePlugin { plugin_id: String },
    CreateProject { name: String, root: String },
    CreateTask { project_id: String, title: String },
    Trajectory { task_id: String },
    GitStatus { project_id: String },
    Subagents { task_id: String },
    BrowserStatus,
    RemoteStatus,
    ImportLegacy { path: PathBuf, dry_run: bool },
    MigrationRuns,
    Serve(ServeOptions),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedArgs {
    mode: LiliaMode,
    command: ServiceCommand,
}

fn parse_args(args: &[String]) -> Result<ParsedArgs, Box<dyn std::error::Error>> {
    let mut mode = LiliaMode::Standard;
    let mut command: Option<ServiceCommand> = None;
    let mut serve_requested = false;
    let mut serve_bind: Option<SocketAddr> = None;
    let mut serve_keep_awake = false;
    let mut serve_tick_ms: Option<u64> = None;
    let mut import_legacy_path: Option<PathBuf> = None;
    let mut import_dry_run = false;
    let mut index = 0;

    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "--mode" => {
                let raw = args
                    .get(index + 1)
                    .ok_or("missing value for --mode (expected standard|code|minimal|creator)")?;
                mode = LiliaMode::from_str_id(raw).ok_or_else(|| {
                    format!("invalid --mode `{raw}` (expected standard|code|minimal|creator)")
                })?;
                index += 2;
            }
            "--status" => {
                set_command(&mut command, ServiceCommand::Status)?;
                index += 1;
            }
            "--list-projects" => {
                set_command(&mut command, ServiceCommand::ListProjects)?;
                index += 1;
            }
            "--list-tasks" => {
                set_command(&mut command, ServiceCommand::ListTasks)?;
                index += 1;
            }
            "--list-providers" => {
                set_command(&mut command, ServiceCommand::ListProviders)?;
                index += 1;
            }
            "--inspect-runtime" => {
                set_command(&mut command, ServiceCommand::InspectRuntime)?;
                index += 1;
            }
            "--list-plugins" => {
                set_command(&mut command, ServiceCommand::ListPlugins)?;
                index += 1;
            }
            "--validate-plugin" => {
                let plugin_id = args
                    .get(index + 1)
                    .ok_or("missing <id> for --validate-plugin <id>")?
                    .clone();
                set_command(&mut command, ServiceCommand::ValidatePlugin { plugin_id })?;
                index += 2;
            }
            "--create-project" => {
                let name = args
                    .get(index + 1)
                    .ok_or("missing <name> for --create-project <name> <root>")?
                    .clone();
                let root = args
                    .get(index + 2)
                    .ok_or("missing <root> for --create-project <name> <root>")?
                    .clone();
                set_command(&mut command, ServiceCommand::CreateProject { name, root })?;
                index += 3;
            }
            "--create-task" => {
                let project_id = args
                    .get(index + 1)
                    .ok_or("missing <project_id> for --create-task <project_id> <title>")?
                    .clone();
                let title = args
                    .get(index + 2)
                    .ok_or("missing <title> for --create-task <project_id> <title>")?
                    .clone();
                set_command(
                    &mut command,
                    ServiceCommand::CreateTask { project_id, title },
                )?;
                index += 3;
            }
            "--trajectory" => {
                let task_id = args
                    .get(index + 1)
                    .ok_or("missing <task_id> for --trajectory <task_id>")?
                    .clone();
                set_command(&mut command, ServiceCommand::Trajectory { task_id })?;
                index += 2;
            }
            "--git-status" => {
                let project_id = args
                    .get(index + 1)
                    .ok_or("missing <project_id> for --git-status <project_id>")?
                    .clone();
                set_command(&mut command, ServiceCommand::GitStatus { project_id })?;
                index += 2;
            }
            "--subagents" => {
                let task_id = args
                    .get(index + 1)
                    .ok_or("missing <task_id> for --subagents <task_id>")?
                    .clone();
                set_command(&mut command, ServiceCommand::Subagents { task_id })?;
                index += 2;
            }
            "--browser-status" => {
                set_command(&mut command, ServiceCommand::BrowserStatus)?;
                index += 1;
            }
            "--remote-status" => {
                set_command(&mut command, ServiceCommand::RemoteStatus)?;
                index += 1;
            }
            "--migration-runs" => {
                set_command(&mut command, ServiceCommand::MigrationRuns)?;
                index += 1;
            }
            "--import-legacy" => {
                let raw_path = args
                    .get(index + 1)
                    .ok_or("missing <path> for --import-legacy <path>")?;
                if raw_path.trim().is_empty() {
                    return Err("--import-legacy path cannot be empty".into());
                }
                if import_legacy_path.is_some() {
                    return Err("--import-legacy may only be specified once".into());
                }
                import_legacy_path = Some(PathBuf::from(raw_path));
                index += 2;
            }
            "--dry-run" => {
                import_dry_run = true;
                index += 1;
            }
            "--serve" => {
                serve_requested = true;
                index += 1;
            }
            "--bind" => {
                let raw = args
                    .get(index + 1)
                    .ok_or("missing <addr> for --bind <ip:port>")?;
                let parsed: SocketAddr = raw
                    .parse()
                    .map_err(|err| format!("invalid --bind socket address `{raw}`: {err}"))?;
                serve_bind = Some(parsed);
                index += 2;
            }
            "--keep-awake" => {
                serve_keep_awake = true;
                index += 1;
            }
            "--tick-ms" => {
                let raw = args
                    .get(index + 1)
                    .ok_or("missing <ms> for --tick-ms <ms>")?;
                let parsed: u64 = raw
                    .parse()
                    .map_err(|err| format!("invalid --tick-ms value `{raw}`: {err}"))?;
                if parsed < 50 {
                    return Err("--tick-ms must be at least 50ms".into());
                }
                serve_tick_ms = Some(parsed);
                index += 2;
            }
            other => {
                return Err(format!("unsupported lilia-service argument: {other}").into());
            }
        }
    }

    if let Some(path) = import_legacy_path {
        set_command(
            &mut command,
            ServiceCommand::ImportLegacy {
                path,
                dry_run: import_dry_run,
            },
        )?;
    } else if import_dry_run {
        return Err("--dry-run requires --import-legacy <path>".into());
    }

    if serve_requested {
        set_command(
            &mut command,
            ServiceCommand::Serve(ServeOptions {
                bind_addr: serve_bind,
                keep_awake: serve_keep_awake,
                tick_interval_ms: serve_tick_ms.unwrap_or(DEFAULT_TICK_INTERVAL_MS),
            }),
        )?;
    } else if serve_bind.is_some() || serve_keep_awake || serve_tick_ms.is_some() {
        return Err("--bind, --keep-awake, and --tick-ms require --serve".into());
    }

    Ok(ParsedArgs {
        mode,
        command: command.unwrap_or(ServiceCommand::Status),
    })
}

fn set_command(
    slot: &mut Option<ServiceCommand>,
    next: ServiceCommand,
) -> Result<(), Box<dyn std::error::Error>> {
    if slot.is_some() {
        return Err("only one lilia-service operation may be specified at a time".into());
    }
    *slot = Some(next);
    Ok(())
}

/// Live handle to a running `--serve` background daemon (remote bridge + keep-awake + automation loop).
struct ServiceDaemonHandle {
    startup_info: Value,
    bridge_url: String,
    local_addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl ServiceDaemonHandle {
    fn wait_until_stopped(mut self) {
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }

    #[cfg(test)]
    fn shutdown(mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ServiceDaemonHandle {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn automation_run_notification_content(
    run: &lilia_harness::AutomationRunRecord,
    status_str: &str,
) -> Option<(String, String, String)> {
    let tag = format!("automation:{}:{}", run.automation_id, run.run_id);
    match status_str {
        "completed" => {
            let trimmed = run.summary.trim();
            let body = if trimmed.is_empty() {
                format!("Automation `{}` completed.", run.automation_id)
            } else {
                trimmed.to_owned()
            };
            Some(("LiliaCode Automation Completed".to_owned(), body, tag))
        }
        "waiting_approval" => {
            let trimmed_summary = run.summary.trim();
            let body = if !trimmed_summary.is_empty() {
                trimmed_summary.to_owned()
            } else {
                run.error
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        format!(
                            "Automation `{}` is waiting for approval.",
                            run.automation_id
                        )
                    })
            };
            Some(("LiliaCode Approval Required".to_owned(), body, tag))
        }
        "failed" => {
            let body = run
                .error
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    let s = run.summary.trim();
                    (!s.is_empty()).then(|| s.to_owned())
                })
                .unwrap_or_else(|| format!("Automation `{}` failed.", run.automation_id));
            Some(("LiliaCode Automation Failed".to_owned(), body, tag))
        }
        _ => None,
    }
}

fn publish_automation_run_event(
    bridge: &lilia_harness::RemoteBridgeServer,
    run: &lilia_harness::AutomationRunRecord,
) {
    let waiting_approval = run.is_waiting_approval() || run.status.is_waiting_approval();
    let status_str = if waiting_approval {
        "waiting_approval"
    } else {
        match run.status {
            ProductWorkflowRunStatus::Completed => "completed",
            ProductWorkflowRunStatus::Failed => "failed",
            ProductWorkflowRunStatus::Cancelled => "cancelled",
            ProductWorkflowRunStatus::Waiting => "waiting_approval",
            ProductWorkflowRunStatus::Queued => "queued",
            ProductWorkflowRunStatus::Running => "running",
        }
    };
    bridge.publish_event(
        "automation.run",
        run.task_id.clone(),
        None,
        json!({
            "workflowId": run.automation_id,
            "automationId": run.automation_id,
            "runId": run.run_id,
            "status": status_str,
            "waitingApproval": waiting_approval,
            "summary": run.summary,
            "error": run.error,
            "startedAtUnixMs": run.started_at_ms,
            "finishedAtUnixMs": run.finished_at_ms,
        }),
    );
    if let Some((title, body, tag)) = automation_run_notification_content(run, status_str) {
        let _ = send_desktop_notification_with_tag(&title, &body, Some(&tag));
    }
}

/// RAII lock file (`$LILIA_HOME/run/service.json`) preventing multiple `lilia-service --serve`
/// daemons from sharing and clobbering the same `$LILIA_HOME`.
struct ServiceInstanceGuard {
    lock_path: PathBuf,
    pid: u32,
    bind_addr: String,
    _os_lock: File,
}

impl ServiceInstanceGuard {
    fn acquire(
        paths: &LiliaDataPaths,
        bind_addr: SocketAddr,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let run_dir = paths.home().join(INSTANCE_LOCK_REL_DIR);
        fs::create_dir_all(&run_dir)?;
        let os_lock_path = run_dir.join("service.lock");
        let os_lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&os_lock_path)?;
        if let Err(err) = os_lock.try_lock() {
            let lock_path = run_dir.join(SERVICE_LOCK_FILE_NAME);
            if let Ok(raw) = fs::read_to_string(&lock_path)
                && let Ok(parsed) = serde_json::from_str::<Value>(&raw)
                && let Some(existing_addr_str) = parsed.get("bind_addr").and_then(Value::as_str)
            {
                let existing_pid = parsed.get("pid").and_then(Value::as_u64).unwrap_or(0);
                return Err(format!(
                    "another lilia-service --serve instance (pid={existing_pid}, addr={existing_addr_str}) is already running for `{}`; refusing to start a duplicate daemon",
                    paths.home().display()
                )
                .into());
            }
            return Err(format!(
                "another lilia-service --serve instance holds `{}` ({err}); refusing to start a duplicate daemon",
                os_lock_path.display()
            )
            .into());
        }

        let lock_path = run_dir.join(SERVICE_LOCK_FILE_NAME);
        let pid = std::process::id();
        let bind_addr_str = bind_addr.to_string();
        let payload = serde_json::to_string_pretty(&json!({
            "pid": pid,
            "bind_addr": bind_addr_str,
        }))?;

        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut file) => {
                file.write_all(payload.as_bytes())?;
                file.flush()?;
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                if let Ok(raw) = fs::read_to_string(&lock_path)
                    && let Ok(parsed) = serde_json::from_str::<Value>(&raw)
                    && let Some(existing_addr_str) = parsed.get("bind_addr").and_then(Value::as_str)
                    && let Ok(existing_addr) = existing_addr_str.parse::<SocketAddr>()
                    && TcpStream::connect_timeout(&existing_addr, Duration::from_millis(250))
                        .is_ok()
                {
                    let existing_pid = parsed.get("pid").and_then(Value::as_u64).unwrap_or(0);
                    return Err(format!(
                        "another lilia-service --serve instance (pid={existing_pid}, addr={existing_addr}) is already running for `{}`; refusing to start a duplicate daemon",
                        paths.home().display()
                    )
                    .into());
                }
                // We hold the OS exclusive `service.lock`, so any existing `service.json` whose
                // endpoint is unreachable is guaranteed stale and safe to replace atomically via rename
                // (avoids Windows DELETE_PENDING PermissionDenied if a peer is reading `service.json`).
                let tmp_path = run_dir.join(format!("{SERVICE_LOCK_FILE_NAME}.{pid}.tmp"));
                {
                    let mut file = OpenOptions::new()
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .open(&tmp_path)?;
                    file.write_all(payload.as_bytes())?;
                    file.flush()?;
                }
                if let Err(rename_err) = fs::rename(&tmp_path, &lock_path) {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(rename_err.into());
                }
            }
            Err(err) => return Err(err.into()),
        }

        Ok(Self {
            lock_path,
            pid,
            bind_addr: bind_addr_str,
            _os_lock: os_lock,
        })
    }
}

impl Drop for ServiceInstanceGuard {
    fn drop(&mut self) {
        if let Ok(raw) = fs::read_to_string(&self.lock_path)
            && let Ok(parsed) = serde_json::from_str::<Value>(&raw)
            && parsed.get("pid").and_then(Value::as_u64) == Some(u64::from(self.pid))
            && parsed.get("bind_addr").and_then(Value::as_str) == Some(self.bind_addr.as_str())
        {
            let _ = fs::remove_file(&self.lock_path);
        }
    }
}

/// Checks whether a live LiliaCode Desktop instance currently holds `$LILIA_HOME/run/instance.json`.
fn detect_running_desktop_instance(paths: &LiliaDataPaths) -> Option<(u64, u16)> {
    let lock_path = paths
        .home()
        .join(INSTANCE_LOCK_REL_DIR)
        .join(INSTANCE_LOCK_FILE_NAME);
    let raw = fs::read_to_string(&lock_path).ok()?;
    let parsed: Value = serde_json::from_str(&raw).ok()?;
    let port = u16::try_from(parsed.get("port")?.as_u64()?).ok()?;
    let pid = parsed.get("pid").and_then(Value::as_u64).unwrap_or(0);
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    TcpStream::connect_timeout(&addr, Duration::from_millis(250))
        .ok()
        .map(|_| (pid, port))
}

fn start_service_daemon(
    paths: LiliaDataPaths,
    mode: LiliaMode,
    options: ServeOptions,
    shutdown: Arc<AtomicBool>,
) -> Result<ServiceDaemonHandle, Box<dyn std::error::Error>> {
    // Reject duplicate `--serve` instances before opening SQLite/runtime.
    let pre_check_lock = paths
        .home()
        .join(INSTANCE_LOCK_REL_DIR)
        .join(SERVICE_LOCK_FILE_NAME);
    if let Ok(raw) = fs::read_to_string(&pre_check_lock)
        && let Ok(parsed) = serde_json::from_str::<Value>(&raw)
        && let Some(existing_addr_str) = parsed.get("bind_addr").and_then(Value::as_str)
        && let Ok(existing_addr) = existing_addr_str.parse::<SocketAddr>()
        && TcpStream::connect_timeout(&existing_addr, Duration::from_millis(250)).is_ok()
    {
        let existing_pid = parsed.get("pid").and_then(Value::as_u64).unwrap_or(0);
        return Err(format!(
            "another lilia-service --serve instance (pid={existing_pid}, addr={existing_addr}) is already running for `{}`; refusing to start a duplicate daemon",
            paths.home().display()
        )
        .into());
    }

    let desktop_warning = detect_running_desktop_instance(&paths).map(|(pid, _)| {
        let msg = format!(
            "warning: LiliaCode Desktop (pid={pid}) is already using `{}`; concurrent SQLite session write protection is active, avoid editing the same task simultaneously",
            paths.home().display()
        );
        eprintln!("{msg}");
        msg
    });

    let runtime = LiliaHarnessRuntime::open(paths.clone(), mode)?;
    let remote_status = runtime.remote_status()?;
    let keep_awake_requested = options.keep_awake || remote_status.keep_awake_enabled;
    let keep_awake_guard = if keep_awake_requested {
        Some(KeepAwakeGuard::acquire()?)
    } else {
        None
    };

    let bridge = match options.bind_addr {
        Some(explicit) => runtime.start_remote_bridge(explicit)?,
        None => lilia_harness::RemoteBridgeServer::start_loopback_configured_port(
            runtime.remote_manager(),
            runtime.remote_handler(),
        )?,
    };
    let local_addr = bridge.local_addr();
    let service_guard = ServiceInstanceGuard::acquire(&paths, local_addr)?;
    let bridge_url = bridge.bridge_url();
    let mut startup_info = json!({
        "status": "serving",
        "bridge_url": bridge_url,
        "bind_addr": local_addr.to_string(),
        "mode": mode.as_str(),
        "pid": std::process::id(),
        "home_dir": paths.home().display().to_string(),
        "keep_awake": keep_awake_guard.is_some(),
        "tick_interval_ms": options.tick_interval_ms,
        "desktop_instance_detected": desktop_warning.is_some(),
    });
    if let Some(warning) = desktop_warning
        && let Some(obj) = startup_info.as_object_mut()
    {
        obj.insert("warning".into(), Value::String(warning));
    }

    let worker_shutdown = Arc::clone(&shutdown);
    let tick_interval = Duration::from_millis(options.tick_interval_ms.max(50));

    let worker = std::thread::Builder::new()
        .name("lilia-service-daemon".to_owned())
        .spawn(move || {
            let _keep_awake = keep_awake_guard;
            let _service_guard = service_guard;
            let runtime = runtime;
            let bridge = bridge;

            while !worker_shutdown.load(Ordering::Acquire) {
                if let Ok(runs) = runtime.tick_due_automations() {
                    for run in &runs {
                        publish_automation_run_event(&bridge, run);
                    }
                }
                let mut slept = Duration::ZERO;
                let step = Duration::from_millis(25);
                while slept < tick_interval && !worker_shutdown.load(Ordering::Acquire) {
                    let wait = (tick_interval - slept).min(step);
                    std::thread::sleep(wait);
                    slept += wait;
                }
            }
            bridge.shutdown();
        })?;

    Ok(ServiceDaemonHandle {
        startup_info,
        bridge_url,
        local_addr,
        shutdown,
        worker: Some(worker),
    })
}

fn install_ctrl_c_shutdown_flag() -> Arc<AtomicBool> {
    static GLOBAL_SHUTDOWN: OnceLock<Arc<AtomicBool>> = OnceLock::new();
    let flag = Arc::clone(GLOBAL_SHUTDOWN.get_or_init(|| Arc::new(AtomicBool::new(false))));

    #[cfg(windows)]
    {
        static INSTALLED: OnceLock<()> = OnceLock::new();
        INSTALLED.get_or_init(|| {
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn SetConsoleCtrlHandler(
                    handler_routine: Option<unsafe extern "system" fn(u32) -> i32>,
                    add: i32,
                ) -> i32;
            }
            unsafe extern "system" fn handler(_ctrl_type: u32) -> i32 {
                if let Some(flag) = GLOBAL_SHUTDOWN.get() {
                    flag.store(true, Ordering::SeqCst);
                    return 1;
                }
                0
            }
            unsafe {
                let _ = SetConsoleCtrlHandler(Some(handler), 1);
            }
        });
    }

    #[cfg(unix)]
    {
        static INSTALLED: OnceLock<()> = OnceLock::new();
        INSTALLED.get_or_init(|| {
            const SIGINT: i32 = 2;
            const SIGTERM: i32 = 15;
            unsafe extern "C" {
                fn signal(sig: i32, handler: usize) -> usize;
            }
            extern "C" fn handler(_sig: i32) {
                if let Some(flag) = GLOBAL_SHUTDOWN.get() {
                    flag.store(true, Ordering::SeqCst);
                }
            }
            let fn_ptr = handler as *const () as usize;
            unsafe {
                let _ = signal(SIGINT, fn_ptr);
                let _ = signal(SIGTERM, fn_ptr);
            }
        });
    }

    flag
}

fn execute_cli(
    args: &[String],
    paths: LiliaDataPaths,
) -> Result<Value, Box<dyn std::error::Error>> {
    let parsed = parse_args(args)?;

    match parsed.command {
        ServiceCommand::ImportLegacy { path, dry_run } => {
            if dry_run {
                let preview = preview_legacy_import(&path)?;
                return Ok(json!({
                    "mode": "dry_run",
                    "preview": preview,
                }));
            }
            let store = SqliteProductStore::open(paths.product_db())?;
            let report = execute_legacy_import(&store, &path)?;
            return Ok(json!({
                "mode": "execute",
                "report": report,
            }));
        }
        ServiceCommand::MigrationRuns => {
            let store = SqliteProductStore::open(paths.product_db())?;
            let runs = list_migration_runs(&store)?;
            return Ok(json!({
                "migration_runs": runs,
            }));
        }
        ServiceCommand::Serve(options) => {
            let shutdown = install_ctrl_c_shutdown_flag();
            let daemon = start_service_daemon(paths, parsed.mode, options, Arc::clone(&shutdown))?;
            let bridge_url = daemon.bridge_url.clone();
            let bind_addr = daemon.local_addr.to_string();
            println!("{}", serde_json::to_string(&daemon.startup_info)?);
            daemon.wait_until_stopped();
            return Ok(json!({
                "status": "stopped",
                "bridge_url": bridge_url,
                "bind_addr": bind_addr,
            }));
        }
        _ => {}
    }

    let runtime = LiliaHarnessRuntime::open(paths, parsed.mode)?;

    let output = match parsed.command {
        ServiceCommand::Status => serde_json::to_value(runtime.status()?)?,
        ServiceCommand::ListProjects => {
            let projects = runtime.list_projects()?;
            json!({ "projects": projects })
        }
        ServiceCommand::ListTasks => {
            let tasks = runtime.list_tasks()?;
            json!({ "tasks": tasks })
        }
        ServiceCommand::ListProviders => {
            let providers = runtime.list_provider_profiles()?;
            json!({ "providers": providers })
        }
        ServiceCommand::InspectRuntime => serde_json::to_value(runtime.inspect_runtime()?)?,
        ServiceCommand::ListPlugins => {
            let plugins = runtime.list_user_plugins()?;
            json!({ "plugins": plugins })
        }
        ServiceCommand::ValidatePlugin { plugin_id } => {
            serde_json::to_value(runtime.validate_user_plugin(&plugin_id)?)?
        }
        ServiceCommand::CreateProject { name, root } => {
            let project = runtime.create_project(&name, Some(&root))?;
            json!({ "project": project })
        }
        ServiceCommand::CreateTask { project_id, title } => {
            let project_id = ProjectId::new(&project_id)?;
            let task = runtime.create_task(Some(&project_id), &title)?;
            json!({ "task": task })
        }
        ServiceCommand::Trajectory { task_id } => {
            let task_id = TaskId::new(&task_id)?;
            let view = runtime.task_trajectory(&task_id)?;
            trajectory_json(&view)
        }
        ServiceCommand::GitStatus { project_id } => {
            let project_id = ProjectId::new(&project_id)?;
            let status = runtime.workspace_git_status(&project_id)?;
            json!({
                "project_id": project_id.as_str(),
                "is_git_repo": status.is_git_repo,
                "branch": status.branch,
                "staged": status.staged,
                "unstaged": status.unstaged,
                "untracked": status.untracked,
            })
        }
        ServiceCommand::Subagents { task_id } => {
            let task_id = TaskId::new(&task_id)?;
            let subagents = runtime.task_subagents(&task_id)?;
            json!({
                "task_id": task_id.as_str(),
                "subagents": subagents,
            })
        }
        ServiceCommand::BrowserStatus => {
            json!({
                "browser_available": runtime.browser_available(),
                "browser_backend_name": runtime.browser_backend_name(),
                "browser_states": runtime.browser_states(),
                "pending_host_requests": runtime.browser_pending_host_requests(),
            })
        }
        ServiceCommand::RemoteStatus => {
            let remote_status = runtime.remote_status()?;
            json!({
                "remote_status": remote_status,
            })
        }
        ServiceCommand::ImportLegacy { .. }
        | ServiceCommand::MigrationRuns
        | ServiceCommand::Serve(_) => unreachable!("handled before runtime boot"),
    };

    Ok(output)
}

fn trajectory_json(view: &LiliaTrajectoryView) -> Value {
    json!({
        "session_id": view.session_id,
        "total_events": view.total_events,
        "last_sequence": view.last_sequence,
        "groups": view.groups,
        "pending_approvals": view.pending_approvals,
        "metrics": {
            "total_events": view.metrics.total_events,
            "turn_count": view.metrics.turn_count,
            "tool_call_count": view.metrics.tool_call_count,
            "subagent_event_count": view.metrics.subagent_event_count,
            "started_at_unix_ms": view.metrics.started_at_unix_ms,
            "ended_at_unix_ms": view.metrics.ended_at_unix_ms,
            "duration_ms": view.total_duration_ms(),
            "cache_hit_ratio": view.cache_hit_ratio(),
            "usage": {
                "input_tokens": view.metrics.usage.input_tokens,
                "output_tokens": view.metrics.usage.output_tokens,
                "total_tokens": view.total_tokens(),
                "cache_read_tokens": view.metrics.usage.cache_read_tokens,
                "cache_creation_tokens": view.metrics.usage.cache_creation_tokens,
            }
        }
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    let paths = LiliaDataPaths::resolve();
    let output = execute_cli(&args, paths)?;
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpStream;

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn service_mode_parsing_handles_all_harness_modes() {
        assert_eq!(
            LiliaMode::from_str_id("standard"),
            Some(LiliaMode::Standard)
        );
        assert_eq!(LiliaMode::from_str_id("code"), Some(LiliaMode::Code));
        assert_eq!(LiliaMode::from_str_id("minimal"), Some(LiliaMode::Minimal));
        assert_eq!(LiliaMode::from_str_id("creator"), Some(LiliaMode::Creator));
        assert_eq!(LiliaMode::from_str_id("unknown"), None);
    }

    #[test]
    fn cli_creates_lists_projects_tasks_and_reports_status_across_reopen() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let workspace_str = workspace.path().display().to_string();

        let created_project = execute_cli(
            &argv(&[
                "--mode",
                "code",
                "--create-project",
                "Alpha",
                &workspace_str,
            ]),
            LiliaDataPaths::from_home(home.path()),
        )
        .expect("create project");
        let project_id = created_project["project"]["id"]
            .as_str()
            .expect("project id")
            .to_owned();
        assert_eq!(created_project["project"]["name"], "Alpha");
        assert_eq!(created_project["project"]["workspacePath"], workspace_str);

        let listed_projects = execute_cli(
            &argv(&["--list-projects"]),
            LiliaDataPaths::from_home(home.path()),
        )
        .expect("list projects");
        let projects = listed_projects["projects"]
            .as_array()
            .expect("projects array");
        assert_eq!(projects.len(), 2);
        assert!(projects.iter().any(|p| p["id"] == project_id));

        let created_task = execute_cli(
            &argv(&["--create-task", &project_id, "Wire M1 harness"]),
            LiliaDataPaths::from_home(home.path()),
        )
        .expect("create task");
        let task_id = created_task["task"]["id"]
            .as_str()
            .expect("task id")
            .to_owned();
        assert_eq!(created_task["task"]["title"], "Wire M1 harness");
        assert_eq!(created_task["task"]["projectId"], project_id);

        let listed_tasks = execute_cli(
            &argv(&["--list-tasks"]),
            LiliaDataPaths::from_home(home.path()),
        )
        .expect("list tasks");
        let tasks = listed_tasks["tasks"].as_array().expect("tasks array");
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0]["id"], task_id);

        let status = execute_cli(
            &argv(&["--mode", "creator", "--status"]),
            LiliaDataPaths::from_home(home.path()),
        )
        .expect("status");
        assert_eq!(status["active_mode"], "creator");
        assert_eq!(status["profile_id"], "lilia.profile.creator");
        assert_eq!(status["project_count"], 2);
        assert_eq!(status["task_count"], 1);
    }

    #[test]
    fn cli_trajectory_returns_structured_json_for_persisted_task() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let workspace_str = workspace.path().display().to_string();

        let project = execute_cli(
            &argv(&["--create-project", "Beta", &workspace_str]),
            LiliaDataPaths::from_home(home.path()),
        )
        .expect("create project");
        let project_id = project["project"]["id"].as_str().unwrap().to_owned();

        let task = execute_cli(
            &argv(&["--create-task", &project_id, "Inspect trajectory"]),
            LiliaDataPaths::from_home(home.path()),
        )
        .expect("create task");
        let task_id = task["task"]["id"].as_str().unwrap().to_owned();

        let trajectory = execute_cli(
            &argv(&["--trajectory", &task_id]),
            LiliaDataPaths::from_home(home.path()),
        )
        .expect("trajectory");
        assert!(trajectory["session_id"].is_string());
        assert!(trajectory["groups"].is_array());
        assert!(trajectory["pending_approvals"].is_array());
        assert_eq!(trajectory["total_events"], 0);
        assert_eq!(trajectory["metrics"]["total_events"], 0);
        assert_eq!(trajectory["metrics"]["usage"]["total_tokens"], 0);
        assert_eq!(trajectory["metrics"]["usage"]["cache_read_tokens"], 0);
        assert_eq!(trajectory["metrics"]["usage"]["cache_creation_tokens"], 0);
        assert!(trajectory["metrics"]["cache_hit_ratio"].is_null());
        assert!(trajectory["metrics"]["duration_ms"].is_null());
    }

    #[test]
    fn trajectory_json_surfaces_cache_usage_ratio_and_timing() {
        let mut view = LiliaTrajectoryView::empty("sess-telemetry");
        view.total_events = 4;
        view.metrics.total_events = 4;
        view.metrics.turn_count = 1;
        view.metrics.tool_call_count = 1;
        view.metrics.started_at_unix_ms = Some(1_000);
        view.metrics.ended_at_unix_ms = Some(1_450);
        view.metrics.duration_ms = Some(450);
        view.metrics.usage.input_tokens = 250;
        view.metrics.usage.output_tokens = 50;
        view.metrics.usage.total_tokens = 300;
        view.metrics.usage.cache_read_tokens = 200;
        view.metrics.usage.cache_creation_tokens = 40;
        view.metrics.cache_hit_ratio = Some(0.8);

        let payload = trajectory_json(&view);
        assert_eq!(payload["metrics"]["turn_count"], 1);
        assert_eq!(payload["metrics"]["tool_call_count"], 1);
        assert_eq!(payload["metrics"]["started_at_unix_ms"], 1_000);
        assert_eq!(payload["metrics"]["ended_at_unix_ms"], 1_450);
        assert_eq!(payload["metrics"]["duration_ms"], 450);
        assert_eq!(payload["metrics"]["cache_hit_ratio"], 0.8);
        assert_eq!(payload["metrics"]["usage"]["input_tokens"], 250);
        assert_eq!(payload["metrics"]["usage"]["output_tokens"], 50);
        assert_eq!(payload["metrics"]["usage"]["total_tokens"], 300);
        assert_eq!(payload["metrics"]["usage"]["cache_read_tokens"], 200);
        assert_eq!(payload["metrics"]["usage"]["cache_creation_tokens"], 40);
    }

    fn run_git(repo: &std::path::Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn cli_lists_persisted_non_secret_providers() {
        let home = tempfile::tempdir().expect("temp home");
        let paths = LiliaDataPaths::from_home(home.path());

        let initial =
            execute_cli(&argv(&["--list-providers"]), paths.clone()).expect("list empty providers");
        assert_eq!(
            initial["providers"]
                .as_array()
                .expect("providers array")
                .len(),
            0
        );

        let runtime = LiliaHarnessRuntime::open(paths.clone(), LiliaMode::Standard).expect("open");
        runtime
            .save_provider_profile(lilia_harness::LiliaProviderProfile {
                id: "openai-main".into(),
                label: "OpenAI Main".into(),
                protocol_family: "openai.chat-completions".into(),
                endpoint: "https://api.openai.com/v1".into(),
                model: "gpt-4o-mini".into(),
                credential_key: "provider.openai-main".into(),
                is_default: true,
                ..Default::default()
            })
            .expect("save provider");
        drop(runtime);

        let listed = execute_cli(&argv(&["--list-providers"]), paths).expect("list providers");
        let providers = listed["providers"].as_array().expect("providers array");
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0]["id"], "openai-main");
        assert_eq!(providers[0]["is_default"], true);
    }

    #[test]
    fn cli_git_status_and_subagents_return_real_project_and_task_json() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        run_git(workspace.path(), &["init"]);
        run_git(workspace.path(), &["config", "user.name", "Lilia Test"]);
        run_git(
            workspace.path(),
            &["config", "user.email", "lilia@example.com"],
        );
        std::fs::write(workspace.path().join("README.md"), "# Lilia\n").expect("write README");
        run_git(workspace.path(), &["add", "."]);
        run_git(workspace.path(), &["commit", "-m", "initial"]);

        std::fs::write(workspace.path().join("README.md"), "# Lilia Updated\n")
            .expect("modify README");
        std::fs::write(workspace.path().join("notes.txt"), "untracked\n").expect("write untracked");

        let paths = LiliaDataPaths::from_home(home.path());
        let workspace_str = workspace.path().display().to_string();
        let created_project = execute_cli(
            &argv(&["--create-project", "GitRepo", &workspace_str]),
            paths.clone(),
        )
        .expect("create project");
        let project_id = created_project["project"]["id"]
            .as_str()
            .expect("project id")
            .to_owned();

        let git_status =
            execute_cli(&argv(&["--git-status", &project_id]), paths.clone()).expect("git status");
        assert_eq!(git_status["project_id"], project_id);
        assert_eq!(git_status["is_git_repo"], true);
        assert_eq!(git_status["unstaged"], json!(["README.md"]));
        assert_eq!(git_status["untracked"], json!(["notes.txt"]));

        let created_task = execute_cli(
            &argv(&["--create-task", &project_id, "Check subagents"]),
            paths.clone(),
        )
        .expect("create task");
        let task_id = created_task["task"]["id"]
            .as_str()
            .expect("task id")
            .to_owned();

        let subagents = execute_cli(&argv(&["--subagents", &task_id]), paths).expect("subagents");
        assert_eq!(subagents["task_id"], task_id);
        assert_eq!(
            subagents["subagents"].as_array().expect("subagents").len(),
            0
        );
    }

    #[test]
    fn cli_inspects_runtime_lists_and_validates_user_plugins() {
        let home = tempfile::tempdir().expect("temp home");
        let paths = LiliaDataPaths::from_home(home.path());

        let initial_plugins =
            execute_cli(&argv(&["--list-plugins"]), paths.clone()).expect("list empty plugins");
        assert_eq!(
            initial_plugins["plugins"]
                .as_array()
                .expect("plugins array")
                .len(),
            0
        );

        let runtime = LiliaHarnessRuntime::open(paths.clone(), LiliaMode::Creator).expect("open");
        runtime
            .scaffold_user_plugin(lilia_harness::ScaffoldPluginRequest::new(
                "demo-helper",
                "Demo Helper",
                "Inspects workspace helpers",
            ))
            .expect("scaffold plugin");
        drop(runtime);

        let listed = execute_cli(&argv(&["--list-plugins"]), paths.clone()).expect("list plugins");
        let plugins = listed["plugins"].as_array().expect("plugins array");
        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0]["plugin_id"], "demo-helper");

        let validation = execute_cli(&argv(&["--validate-plugin", "demo-helper"]), paths.clone())
            .expect("validate valid plugin");
        assert_eq!(validation["valid"], true);

        let introspection = execute_cli(&argv(&["--mode", "creator", "--inspect-runtime"]), paths)
            .expect("inspect runtime");
        assert_eq!(introspection["active_mode"], "creator");
    }

    #[test]
    fn cli_reports_browser_status_and_remote_status_json() {
        let home = tempfile::tempdir().expect("temp home");
        let paths = LiliaDataPaths::from_home(home.path());

        let browser = execute_cli(&argv(&["--browser-status"]), paths.clone())
            .expect("browser status command");
        let browser_available = browser["browser_available"]
            .as_bool()
            .expect("browser_available boolean");
        let browser_backend = browser["browser_backend_name"]
            .as_str()
            .expect("browser_backend_name string");
        if browser_available {
            assert_eq!(browser_backend, "chromium-cdp");
        } else {
            assert_eq!(browser_backend, "unavailable");
        }

        let runtime = LiliaHarnessRuntime::open(paths.clone(), LiliaMode::Standard).expect("open");
        runtime.remote_set_host_enabled(true).expect("enable host");
        let ticket = runtime
            .remote_start_pairing("http://127.0.0.1:41478")
            .expect("start pairing");
        runtime
            .remote_pair_device(lilia_harness::PairDeviceInput {
                ticket_id: ticket.ticket_id,
                challenge: ticket.challenge,
                device_name: "Pixel 9".to_owned(),
                protocol_version: lilia_harness::PROTOCOL_VERSION,
                android_endpoint: lilia_harness::AndroidEndpoint {
                    endpoint_id: "android-cli-1".to_owned(),
                    relay_url: None,
                    direct_addresses: Vec::new(),
                },
            })
            .expect("pair device");
        drop(runtime);

        let remote_after =
            execute_cli(&argv(&["--remote-status"]), paths).expect("remote status after pairing");
        assert_eq!(remote_after["remote_status"]["hostEnabled"], json!(true));
        let devices = remote_after["remote_status"]["pairedDevices"]
            .as_array()
            .expect("pairedDevices array");
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0]["deviceId"], json!("android-cli-1"));
    }

    #[test]
    fn cli_rejects_invalid_or_conflicting_arguments() {
        let home = tempfile::tempdir().expect("temp home");

        for bad in [
            vec!["--mode", "nonexistent"],
            vec!["--create-project", "OnlyName"],
            vec!["--list-projects", "--list-tasks"],
            vec!["--unknown-flag"],
            vec!["--git-status"],
            vec!["--subagents"],
            vec!["--validate-plugin"],
            vec!["--dry-run"],
            vec!["--bind", "127.0.0.1:0"],
            vec!["--serve", "--bind", "not-an-addr"],
        ] {
            assert!(
                execute_cli(&argv(&bad), LiliaDataPaths::from_home(home.path())).is_err(),
                "expected error for args {bad:?}"
            );
        }
    }

    #[test]
    fn cli_import_legacy_dry_run_and_execute_records_migration_run_without_modifying_source() {
        let home = tempfile::tempdir().expect("temp home");
        let paths = LiliaDataPaths::from_home(home.path());
        let legacy_path = home.path().join("legacy-lilia.db");

        {
            let conn = rusqlite::Connection::open(&legacy_path).expect("create legacy db");
            conn.execute_batch(
                r#"
                CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT, workspace_path TEXT);
                CREATE TABLE tasks (id TEXT PRIMARY KEY, project_id TEXT, title TEXT, status TEXT, legacy_source TEXT, session_id TEXT);
                INSERT INTO projects VALUES ('p-leg', 'Legacy App', NULL);
                INSERT INTO tasks VALUES ('t-leg', 'p-leg', 'Legacy Task', 'waiting', 'claude', 'claude-old-1');
                "#,
            )
            .expect("seed legacy db");
        }
        let original_bytes = std::fs::read(&legacy_path).expect("read legacy bytes");
        let legacy_str = legacy_path.display().to_string();

        // 1. Dry-run preview must NOT write to product.db.
        let dry_run = execute_cli(
            &argv(&["--import-legacy", &legacy_str, "--dry-run"]),
            paths.clone(),
        )
        .expect("dry run");
        assert_eq!(dry_run["mode"], json!("dry_run"));
        assert_eq!(dry_run["preview"]["counts"]["projects"], json!(1));
        assert_eq!(dry_run["preview"]["counts"]["tasks"], json!(1));
        assert!(!paths.product_db().exists());

        // 2. Execute import and verify migration_runs + imported tasks.
        let executed = execute_cli(&argv(&["--import-legacy", &legacy_str]), paths.clone())
            .expect("execute import");
        assert_eq!(executed["mode"], json!("execute"));
        assert_eq!(executed["report"]["status"], json!("completed"));
        assert_eq!(executed["report"]["imported"]["projects"], json!(1));
        assert_eq!(executed["report"]["imported"]["tasks"], json!(1));

        let runs = execute_cli(&argv(&["--migration-runs"]), paths.clone()).expect("runs");
        let run_arr = runs["migration_runs"].as_array().expect("runs array");
        assert_eq!(run_arr.len(), 1);
        assert_eq!(run_arr[0]["status"], json!("completed"));

        let listed_tasks = execute_cli(&argv(&["--list-tasks"]), paths).expect("list tasks");
        assert_eq!(listed_tasks["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(listed_tasks["tasks"][0]["title"], json!("Legacy Task"));

        // 3. Source legacy DB bytes are untouched.
        assert_eq!(std::fs::read(&legacy_path).unwrap(), original_bytes);
    }

    fn start_loopback_openai_server() -> (String, Arc<AtomicBool>, JoinHandle<()>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind model server");
        let addr = listener.local_addr().expect("model addr");
        listener.set_nonblocking(true).expect("nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !stop_srv.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                        let mut buf = Vec::new();
                        let mut chunk = [0u8; 4096];
                        let mut content_len = 0usize;
                        let mut header_end = None;
                        while let Ok(n) = stream.read(&mut chunk) {
                            if n == 0 {
                                break;
                            }
                            buf.extend_from_slice(&chunk[..n]);
                            if header_end.is_none()
                                && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                header_end = Some(pos + 4);
                                let headers = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                                content_len = headers
                                    .lines()
                                    .find_map(|l| l.strip_prefix("content-length:"))
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                                    .unwrap_or(0);
                            }
                            if let Some(end) = header_end
                                && buf.len() >= end + content_len
                            {
                                break;
                            }
                        }
                        let body = json!({
                            "id": "chatcmpl-auto-tick",
                            "object": "chat.completion",
                            "model": "local-test-model",
                            "choices": [{
                                "index": 0,
                                "message": {
                                    "role": "assistant",
                                    "content": "Daemon heartbeat healthy."
                                },
                                "finish_reason": "stop"
                            }],
                            "usage": { "prompt_tokens": 8, "completion_tokens": 5, "total_tokens": 13 }
                        })
                        .to_string();
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        (format!("http://{addr}/v1"), stop, handle)
    }

    #[test]
    fn service_daemon_serves_http_status_sse_events_runs_due_automation_and_shuts_down_cleanly() {
        let home = tempfile::tempdir().expect("temp home");
        let paths = LiliaDataPaths::from_home(home.path());
        let (model_endpoint, stop_model, model_handle) = start_loopback_openai_server();

        // Pre-enable remote host, pair a device to obtain an auth token for SSE /events,
        // persist a keyless loopback OpenAI provider, and seed an automation via AutomationService.
        let auth_token = {
            let rt = LiliaHarnessRuntime::open(paths.clone(), LiliaMode::Standard).expect("open");
            rt.save_provider_profile(lilia_harness::LiliaProviderProfile {
                id: "local-daemon-test".into(),
                label: "Local Loopback Test".into(),
                protocol_family: "openai.chat-completions".into(),
                endpoint: model_endpoint,
                model: "local-test-model".into(),
                credential_key: String::new(),
                is_default: true,
                ..Default::default()
            })
            .expect("save loopback provider");
            rt.remote_set_host_enabled(true)
                .expect("enable remote host");
            let ticket = rt
                .remote_start_pairing("http://127.0.0.1:41478")
                .expect("start pairing");
            let grant = rt
                .remote_manager()
                .pair_device_with_token(lilia_harness::PairDeviceInput {
                    ticket_id: ticket.ticket_id,
                    challenge: ticket.challenge,
                    device_name: "Daemon SSE Tester".to_owned(),
                    protocol_version: lilia_harness::PROTOCOL_VERSION,
                    android_endpoint: lilia_harness::AndroidEndpoint {
                        endpoint_id: "android-daemon-1".to_owned(),
                        relay_url: None,
                        direct_addresses: Vec::new(),
                    },
                })
                .expect("pair device with token");
            rt.save_automation(lilia_harness::SaveAutomationInput {
                id: Some("auto-service-tick".into()),
                name: "Health Heartbeat".into(),
                prompt: "Report daemon health".into(),
                interval_secs: 1,
                project_id: None,
                task_id: None,
                enabled: true,
                ..Default::default()
            })
            .expect("save automation");
            grant.auth_token
        };

        let baseline_awake = lilia_platform::power::active_keep_awake_count();
        let shutdown = Arc::new(AtomicBool::new(false));
        let daemon = start_service_daemon(
            paths.clone(),
            LiliaMode::Standard,
            ServeOptions {
                bind_addr: Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)),
                keep_awake: true,
                tick_interval_ms: 50,
            },
            Arc::clone(&shutdown),
        )
        .expect("start service daemon");

        assert_eq!(daemon.startup_info["status"], json!("serving"));
        assert_eq!(daemon.startup_info["keep_awake"], json!(true));
        assert!(lilia_platform::power::active_keep_awake_count() > baseline_awake);

        // 1. Verify live HTTP GET /status over loopback TCP.
        {
            let mut tcp = TcpStream::connect(daemon.local_addr).expect("connect /status");
            tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let req = format!(
                "GET /status HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                daemon.local_addr
            );
            tcp.write_all(req.as_bytes()).unwrap();
            let mut resp = String::new();
            tcp.read_to_string(&mut resp).unwrap();
            assert!(resp.starts_with("HTTP/1.1 200 OK"), "got: {resp}");
            let (_, body) = resp.split_once("\r\n\r\n").expect("http split");
            let parsed: Value = serde_json::from_str(body).expect("status json");
            assert_eq!(parsed["ok"], json!(true));
            assert_eq!(parsed["status"]["hostEnabled"], json!(true));
        }

        // 2. Wait for the background automation tick loop (`runtime.tick_due_automations()`)
        // to persist at least one Completed AutomationRunRecord.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut completed_runs = 0usize;
        let store = Arc::new(SqliteProductStore::open(paths.product_db()).expect("reopen store"));
        let automation_service =
            lilia_harness::AutomationService::new(Arc::clone(&store)).expect("automation service");
        while std::time::Instant::now() < deadline {
            let runs = automation_service
                .list_automation_runs(Some("auto-service-tick"))
                .expect("list automation runs");
            completed_runs = runs
                .iter()
                .filter(|r| r.status == ProductWorkflowRunStatus::Completed)
                .count();
            if completed_runs >= 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        assert!(
            completed_runs >= 1,
            "background automation tick loop must execute due automation via AutomationService and persist Completed run"
        );

        // 3. Verify GET /events rejects unauthenticated (401) and streams live automation.run SSE frames when authenticated!
        {
            let mut tcp = TcpStream::connect(daemon.local_addr).expect("connect /events unauth");
            tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let req = format!(
                "GET /events HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                daemon.local_addr
            );
            tcp.write_all(req.as_bytes()).unwrap();
            let mut reader = BufReader::new(tcp);
            let mut status_line = String::new();
            reader.read_line(&mut status_line).unwrap();
            assert!(
                status_line.starts_with("HTTP/1.1 401"),
                "expected 401 on unauthenticated /events, got: {status_line}"
            );
        }
        {
            let mut tcp = TcpStream::connect(daemon.local_addr).expect("connect /events auth");
            tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let timestamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_millis() as u64;
            let signature = lilia_plugin_remote::sign_remote_request(&auth_token, timestamp, b"");
            let req = format!(
                "GET /events HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {auth_token}\r\nX-Lilia-Timestamp: {timestamp}\r\nX-Lilia-Signature: {signature}\r\nAccept: text/event-stream\r\n\r\n",
                daemon.local_addr
            );
            tcp.write_all(req.as_bytes()).unwrap();
            let mut reader = BufReader::new(tcp);
            let mut status_line = String::new();
            reader.read_line(&mut status_line).unwrap();
            assert!(
                status_line.starts_with("HTTP/1.1 200 OK"),
                "got: {status_line}"
            );
            loop {
                let mut hdr = String::new();
                reader.read_line(&mut hdr).unwrap();
                if hdr == "\r\n" || hdr == "\n" || hdr.is_empty() {
                    break;
                }
            }
            let mut saw_connected = false;
            let mut saw_automation_run = false;
            for _ in 0..8 {
                let mut frame = String::new();
                loop {
                    let mut line = String::new();
                    let n = reader.read_line(&mut line).unwrap();
                    if n == 0 {
                        break;
                    }
                    if line == "\n" || line == "\r\n" {
                        if !frame.is_empty() {
                            break;
                        }
                        continue;
                    }
                    frame.push_str(&line);
                }
                if frame.contains("event: connected") {
                    saw_connected = true;
                }
                if frame.contains("event: automation.run")
                    && frame.contains("auto-service-tick")
                    && frame.contains("\"completed\"")
                {
                    saw_automation_run = true;
                    break;
                }
            }
            assert!(saw_connected, "expected connected SSE frame");
            assert!(saw_automation_run, "expected live automation.run SSE frame");
        }

        // 4. Clean shutdown releases KeepAwakeGuard and stops daemon thread.
        daemon.shutdown();
        stop_model.store(true, Ordering::Release);
        let _ = model_handle.join();
        assert_eq!(
            lilia_platform::power::active_keep_awake_count(),
            baseline_awake
        );
    }

    #[test]
    fn serve_rejects_duplicate_daemon_and_warns_when_desktop_instance_is_running() {
        let home = tempfile::tempdir().expect("temp home");
        let paths = LiliaDataPaths::from_home(home.path());

        // Simulate a running Desktop instance lock (`run/instance.json` with reachable port).
        let desktop_listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock desktop ipc");
        let desktop_port = desktop_listener.local_addr().unwrap().port();
        let run_dir = paths.home().join(INSTANCE_LOCK_REL_DIR);
        fs::create_dir_all(&run_dir).expect("create run dir");
        fs::write(
            run_dir.join(INSTANCE_LOCK_FILE_NAME),
            json!({ "pid": 4242, "port": desktop_port, "token": "mock" }).to_string(),
        )
        .expect("write desktop instance lock");

        let shutdown1 = Arc::new(AtomicBool::new(false));
        let daemon1 = start_service_daemon(
            paths.clone(),
            LiliaMode::Standard,
            ServeOptions {
                bind_addr: Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)),
                keep_awake: false,
                tick_interval_ms: 200,
            },
            Arc::clone(&shutdown1),
        )
        .expect("first daemon starts");
        assert_eq!(daemon1.startup_info["desktop_instance_detected"], true);
        assert!(
            daemon1.startup_info["warning"]
                .as_str()
                .is_some_and(|w| w.contains("4242")),
            "expected warning referencing desktop pid, got: {}",
            daemon1.startup_info
        );

        // Second `--serve` on the same LILIA_HOME must be rejected cleanly.
        let shutdown2 = Arc::new(AtomicBool::new(false));
        let dup_err = match start_service_daemon(
            paths.clone(),
            LiliaMode::Standard,
            ServeOptions {
                bind_addr: Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)),
                keep_awake: false,
                tick_interval_ms: 200,
            },
            Arc::clone(&shutdown2),
        ) {
            Ok(_) => panic!("duplicate --serve daemon must be rejected"),
            Err(err) => err,
        };
        assert!(
            dup_err.to_string().contains("already running"),
            "unexpected duplicate error: {dup_err}"
        );

        daemon1.shutdown();
        drop(desktop_listener);
    }

    #[test]
    fn service_instance_guard_acquire_is_atomic_and_recovers_stale_locks() {
        let home = tempfile::tempdir().expect("temp home");
        let paths = LiliaDataPaths::from_home(home.path());

        // Stale lock pointing to an unbound port is recovered atomically.
        let run_dir = paths.home().join(INSTANCE_LOCK_REL_DIR);
        fs::create_dir_all(&run_dir).unwrap();
        let dead_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_addr = dead_listener.local_addr().unwrap();
        drop(dead_listener);
        fs::write(
            run_dir.join(SERVICE_LOCK_FILE_NAME),
            json!({ "pid": 999999, "bind_addr": dead_addr.to_string() }).to_string(),
        )
        .unwrap();

        let live_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let live_addr = live_listener.local_addr().unwrap();

        let barrier = Arc::new(std::sync::Barrier::new(4));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let p = paths.clone();
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                ServiceInstanceGuard::acquire(&p, live_addr).map_err(|e| e.to_string())
            }));
        }

        let mut guards = Vec::new();
        let mut errors = Vec::new();
        for h in handles {
            match h.join().unwrap() {
                Ok(g) => guards.push(g),
                Err(e) => errors.push(e.to_string()),
            }
        }
        assert_eq!(
            guards.len(),
            1,
            "exactly one concurrent acquire must win; errors={errors:?}"
        );
        assert_eq!(errors.len(), 3, "other 3 racers must fail: {errors:?}");
        drop(guards);
        assert!(
            !run_dir.join(SERVICE_LOCK_FILE_NAME).exists(),
            "dropping winner guard removes service lock"
        );
    }

    #[test]
    fn service_daemon_uses_configured_remote_port_when_bind_is_omitted_and_formats_run_notifications()
     {
        let home = tempfile::tempdir().expect("temp home");
        let paths = LiliaDataPaths::from_home(home.path());
        let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("probe free port");
        let configured_port = probe.local_addr().expect("probe addr").port();
        drop(probe);

        {
            let rt = LiliaHarnessRuntime::open(paths.clone(), LiliaMode::Standard)
                .expect("open runtime");
            rt.remote_manager()
                .set_configured_port(configured_port)
                .expect("persist configured remote port");
        }

        let shutdown = Arc::new(AtomicBool::new(false));
        let daemon = start_service_daemon(
            paths,
            LiliaMode::Standard,
            ServeOptions {
                bind_addr: None,
                keep_awake: false,
                tick_interval_ms: 200,
            },
            Arc::clone(&shutdown),
        )
        .expect("start daemon on configured port");
        assert_eq!(daemon.local_addr.port(), configured_port);
        daemon.shutdown();

        let completed_run = lilia_harness::AutomationRunRecord {
            run_id: "run-1".to_owned(),
            automation_id: "auto-1".to_owned(),
            task_id: None,
            status: ProductWorkflowRunStatus::Completed,
            run_status: lilia_harness::automation_service::AutomationRunStatus::Completed,
            started_at_ms: 1,
            finished_at_ms: Some(2),
            summary: "Nightly summary ready".to_owned(),
            error: None,
        };
        let (title, body, tag) = automation_run_notification_content(&completed_run, "completed")
            .expect("completed notification");
        assert!(title.contains("Completed"));
        assert_eq!(body, "Nightly summary ready");
        assert_eq!(tag, "automation:auto-1:run-1");

        let approval_run = lilia_harness::AutomationRunRecord {
            run_id: "run-2".to_owned(),
            automation_id: "auto-1".to_owned(),
            task_id: None,
            status: ProductWorkflowRunStatus::Waiting,
            run_status: lilia_harness::automation_service::AutomationRunStatus::WaitingApproval,
            started_at_ms: 3,
            finished_at_ms: Some(4),
            summary: "Waiting for bash permission".to_owned(),
            error: None,
        };
        let (app_title, app_body, _) =
            automation_run_notification_content(&approval_run, "waiting_approval")
                .expect("approval notification");
        assert!(app_title.contains("Approval"));
        assert_eq!(app_body, "Waiting for bash permission");
    }
}
