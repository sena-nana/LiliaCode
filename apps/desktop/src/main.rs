use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use lilia_harness::{HarnessError, ensure_home_schema_supported, upgrade_home};
use lilia_platform::launcher::{
    LaunchForwarder, LaunchRequest, SingleInstanceGuard, enqueue_launch_request, publish_instance,
};
use lilia_storage::{DbError, HomeWriter, HomeWriterError, LiliaDataPaths, WriterRole};
use liliacode_host::LiliaDesktopApp;
use nana_ui::{
    ApplicationIdentity, DiagnosticsConfig, FileStore, HostedRunError, NanaApplication,
    RuntimeApplication, WindowDescriptor, shared_store,
};

const VALID_MODES: [&str; 4] = ["standard", "code", "minimal", "creator"];

#[derive(Debug, PartialEq, Eq)]
enum CliAction {
    Help,
    Launch {
        request: LaunchRequest,
        prompt: Option<String>,
    },
}

fn format_help_text() -> &'static str {
    concat!(
        "LiliaCode desktop application\n\n",
        "USAGE:\n",
        "    liliacode [project-path] [OPTIONS]\n\n",
        "OPTIONS:\n",
        "    --open <path>                            Open a project directory on launch\n",
        "    --mode <standard|code|minimal|creator>   Select initial or target harness mode\n",
        "    --new-task <title>                       Create a new task with the given title\n",
        "    --prompt <text>                          Start with an initial prompt to submit\n",
        "    --import-legacy <path>                   Request explicit import from a legacy database path\n",
        "    -h, --help                               Show this help message and exit\n"
    )
}

fn resolve_cli_path(raw: &str, cwd: &Path) -> PathBuf {
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    }
}

fn validate_mode(raw: &str) -> Result<String, String> {
    let normalized = raw.trim().to_ascii_lowercase();
    if VALID_MODES.contains(&normalized.as_str()) {
        Ok(normalized)
    } else {
        Err(format!(
            "invalid --mode value `{raw}` (expected one of: standard, code, minimal, creator)"
        ))
    }
}

fn parse_cli_args<I, S>(args: I, cwd: &Path) -> Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let mut iter = args.into_iter().map(Into::into);
    let mut request = LaunchRequest::default();
    let mut prompt: Option<String> = None;
    let mut positional_only = false;

    while let Some(raw_arg) = iter.next() {
        let arg = raw_arg.to_string_lossy();
        if !positional_only && arg == "--" {
            positional_only = true;
            continue;
        }
        if !positional_only {
            if arg == "--help" || arg == "-h" {
                return Ok(CliAction::Help);
            }
            if arg == "--open" {
                let value = iter
                    .next()
                    .ok_or_else(|| "missing value for --open".to_string())?;
                let trimmed = value.to_string_lossy().trim().to_string();
                if trimmed.is_empty() {
                    return Err("--open path cannot be empty".to_string());
                }
                if request.project_path.is_some() {
                    return Err("at most one project path is allowed".to_string());
                }
                request.project_path = Some(resolve_cli_path(&trimmed, cwd));
                continue;
            }
            if let Some(value) = arg.strip_prefix("--open=") {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    return Err("--open path cannot be empty".to_string());
                }
                if request.project_path.is_some() {
                    return Err("at most one project path is allowed".to_string());
                }
                request.project_path = Some(resolve_cli_path(trimmed, cwd));
                continue;
            }
            if arg == "--mode" {
                let value = iter
                    .next()
                    .ok_or_else(|| "missing value for --mode".to_string())?;
                request.mode = Some(validate_mode(&value.to_string_lossy())?);
                continue;
            }
            if let Some(value) = arg.strip_prefix("--mode=") {
                request.mode = Some(validate_mode(value)?);
                continue;
            }
            if arg == "--new-task" {
                let value = iter
                    .next()
                    .ok_or_else(|| "missing value for --new-task".to_string())?;
                let title = value.to_string_lossy().trim().to_string();
                if title.is_empty() {
                    return Err("--new-task title cannot be empty".to_string());
                }
                request.new_conversation_title = Some(title);
                continue;
            }
            if let Some(value) = arg.strip_prefix("--new-task=") {
                let title = value.trim().to_string();
                if title.is_empty() {
                    return Err("--new-task title cannot be empty".to_string());
                }
                request.new_conversation_title = Some(title);
                continue;
            }
            if arg == "--prompt" {
                let value = iter
                    .next()
                    .ok_or_else(|| "missing value for --prompt".to_string())?;
                let text = value.to_string_lossy().trim().to_string();
                if text.is_empty() {
                    return Err("--prompt text cannot be empty".to_string());
                }
                prompt = Some(text);
                continue;
            }
            if let Some(value) = arg.strip_prefix("--prompt=") {
                let text = value.trim().to_string();
                if text.is_empty() {
                    return Err("--prompt text cannot be empty".to_string());
                }
                prompt = Some(text);
                continue;
            }
            if arg == "--import-legacy" {
                let value = iter
                    .next()
                    .ok_or_else(|| "missing value for --import-legacy".to_string())?;
                let trimmed = value.to_string_lossy().trim().to_string();
                if trimmed.is_empty() {
                    return Err("--import-legacy path cannot be empty".to_string());
                }
                request.import_legacy_path = Some(resolve_cli_path(&trimmed, cwd));
                continue;
            }
            if let Some(value) = arg.strip_prefix("--import-legacy=") {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    return Err("--import-legacy path cannot be empty".to_string());
                }
                request.import_legacy_path = Some(resolve_cli_path(trimmed, cwd));
                continue;
            }
            if arg.starts_with('-') {
                return Err(format!(
                    "unknown option `{arg}` (run `liliacode --help` for usage)"
                ));
            }
        }

        if request.project_path.is_some() {
            return Err(format!(
                "unexpected extra positional argument `{arg}` (at most one project path is allowed)"
            ));
        }
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            return Err("project path cannot be empty".to_string());
        }
        request.project_path = Some(resolve_cli_path(trimmed, cwd));
    }

    Ok(CliAction::Launch { request, prompt })
}

/// How long a launch waits for a desktop that is starting or quitting, or for a short command.
const HOME_PATIENCE: Duration = Duration::from_secs(3);

enum HomeClaim {
    /// A running desktop took over this launch.
    Forwarded,
    Primary(ClaimedHome),
}

/// Fields are dropped in order: the address is withdrawn while the home is still owned, because
/// the next owner publishes its own there.
struct ClaimedHome {
    _instance: Option<SingleInstanceGuard>,
    writer: HomeWriter,
}

/// Forwards to a running desktop, else becomes the only writer of `paths`.
fn claim_home(
    paths: &LiliaDataPaths,
    launch_request: LaunchRequest,
) -> Result<HomeClaim, HarnessError> {
    let mut forwarder = LaunchForwarder::new(paths.home(), &launch_request);
    let Some(writer) =
        HomeWriter::acquire_unless(paths, WriterRole::Desktop, HOME_PATIENCE, || {
            forwarder.try_forward()
        })?
    else {
        return Ok(HomeClaim::Forwarded);
    };
    ensure_home_schema_supported(&writer)?;

    if !launch_request.is_empty() {
        enqueue_launch_request(launch_request);
    }
    let instance = publish_instance(paths.home(), enqueue_launch_request)
        .inspect_err(|err| {
            eprintln!("warning: later launches cannot be forwarded to this one ({err})");
        })
        .ok();
    Ok(HomeClaim::Primary(ClaimedHome {
        _instance: instance,
        writer,
    }))
}

/// What the startup dialog says. Details that only help diagnosis go to stderr instead.
fn startup_refusal(error: &HarnessError) -> String {
    match error {
        HarnessError::HomeWriter(HomeWriterError::Busy { .. })
        | HarnessError::Database(DbError::SchemaTooNew { .. } | DbError::ReadOnlyLocation { .. }) => {
            error.to_string()
        }
        HarnessError::HomeWriter(HomeWriterError::Io { .. })
        | HarnessError::Database(DbError::Unwritable { .. }) => {
            String::from("无法使用数据文件夹。请检查磁盘空间和文件夹权限，再重试。")
        }
        _ => String::from("无法读取已保存的数据，数据没有被修改。请重试。"),
    }
}

fn main() -> Result<(), HostedRunError> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let (mut launch_request, cli_prompt) = match parse_cli_args(std::env::args_os().skip(1), &cwd) {
        Ok(CliAction::Help) => {
            print!("{}", format_help_text());
            return Ok(());
        }
        Ok(CliAction::Launch { request, prompt }) => (request, prompt),
        Err(err) => {
            eprintln!("error: {err}\n\n{}", format_help_text());
            std::process::exit(2);
        }
    };

    let paths = LiliaDataPaths::resolve();
    if let Some(prompt) = cli_prompt.as_deref() {
        let trimmed = prompt.trim();
        if !trimmed.is_empty() {
            launch_request.prompt = Some(trimmed.to_owned());
            if launch_request.new_conversation_title.is_none()
                && launch_request.project_path.is_none()
            {
                let preview: String = trimmed.chars().take(36).collect();
                launch_request.new_conversation_title = Some(preview);
            }
        }
    }
    // After claiming, so that launches during a long upgrade are still forwarded to this one.
    let claim = claim_home(&paths, launch_request).and_then(|claim| {
        if let HomeClaim::Primary(claimed) = &claim {
            upgrade_home(&claimed.writer)?;
        }
        Ok(claim)
    });
    let claimed = match claim {
        Ok(HomeClaim::Forwarded) => return Ok(()),
        Ok(HomeClaim::Primary(claimed)) => claimed,
        Err(err) => {
            eprintln!("{err}");
            if let Err(alert) =
                lilia_platform::show_error_alert("LiliaCode 无法启动", &startup_refusal(&err))
            {
                eprintln!("warning: {alert}");
            }
            std::process::exit(1);
        }
    };
    LiliaDesktopApp::set_startup_writer(claimed.writer.clone());

    let identity =
        ApplicationIdentity::new("dev.lilia.code", "LiliaCode", env!("CARGO_PKG_VERSION"));
    let mut descriptor = WindowDescriptor::new("LiliaCode")
        .initial_size(
            f64::from(liliacode_host::app::DEFAULT_WINDOW_WIDTH),
            f64::from(liliacode_host::app::DEFAULT_WINDOW_HEIGHT),
        )
        .persist_key("main");
    apply_legacy_window_frame(paths.home(), &mut descriptor);
    let application = NanaApplication::builder(identity).diagnostics(DiagnosticsConfig::default());
    match FileStore::open(paths.home().join("view-state")) {
        Ok(store) => application
            .run_with_store::<RuntimeApplication<LiliaDesktopApp>>(descriptor, shared_store(store)),
        Err(err) => {
            eprintln!(
                "warning: view state store unavailable ({err}); window geometry will not be remembered"
            );
            application.run::<RuntimeApplication<LiliaDesktopApp>>(descriptor)
        }
    }
}

fn apply_legacy_window_frame(home: &Path, descriptor: &mut WindowDescriptor) {
    let Some(legacy) = std::fs::read_to_string(home.join("main-window-state.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
    else {
        return;
    };
    let field = |name: &str| legacy.get(name).and_then(serde_json::Value::as_f64);
    if let (Some(width), Some(height)) = (field("width"), field("height"))
        && width > 100.0
        && height > 100.0
    {
        descriptor.initial_size = (width, height);
    }
    if let (Some(x), Some(y)) = (field("x"), field("y")) {
        descriptor.initial_position = Some((x, y));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::sync::{Arc, Barrier};
    use std::time::Instant;
    use tempfile::tempdir;

    #[test]
    fn a_second_desktop_launch_is_forwarded_although_the_first_holds_the_home() {
        let home = tempdir().unwrap();
        let paths = LiliaDataPaths::from_home(home.path());
        let first = claim_home(&paths, LaunchRequest::default()).unwrap();
        assert!(matches!(first, HomeClaim::Primary(_)));

        let request = LaunchRequest {
            new_conversation_title: Some("forwarded".to_string()),
            ..LaunchRequest::default()
        };
        assert!(matches!(
            claim_home(&paths, request.clone()),
            Ok(HomeClaim::Forwarded)
        ));
        assert!(
            lilia_platform::launcher::take_pending_launch_requests().contains(&request),
            "the first desktop receives the launch"
        );
    }

    #[test]
    fn desktop_refuses_a_home_the_service_holds_and_leaves_nothing_claimed() {
        let home = tempdir().unwrap();
        let paths = LiliaDataPaths::from_home(home.path());
        let service = HomeWriter::acquire(&paths, WriterRole::Service).unwrap();

        assert!(matches!(
            claim_home(&paths, LaunchRequest::default()),
            Err(HarnessError::HomeWriter(HomeWriterError::Busy { holder: Some(holder), .. }))
                if holder.role == WriterRole::Service
        ));
        assert!(!paths.home().join("run").join("instance.json").exists());

        drop(service);
        assert!(matches!(
            claim_home(&paths, LaunchRequest::default()),
            Ok(HomeClaim::Primary(_))
        ));
    }

    #[test]
    fn a_home_without_room_for_the_upgrade_says_what_to_check() {
        let home = tempdir().unwrap();
        let paths = LiliaDataPaths::from_home(home.path());
        std::fs::create_dir_all(paths.db_dir()).unwrap();
        rusqlite::Connection::open(paths.product_db())
            .unwrap()
            .execute_batch(
                "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY NOT NULL);
                 INSERT INTO schema_migrations VALUES (7);",
            )
            .unwrap();
        // The backup cannot take this name.
        std::fs::create_dir(paths.db_dir().join("product.db.v7.bak.partial")).unwrap();
        let writer = HomeWriter::acquire(&paths, WriterRole::Desktop).unwrap();

        let error = upgrade_home(&writer).unwrap_err();

        assert!(startup_refusal(&error).contains("请检查磁盘空间和文件夹权限"));
    }

    #[test]
    fn simultaneous_launches_leave_one_desktop_that_later_launches_can_reach() {
        for round in 0..60 {
            let home = tempdir().unwrap();
            let paths = LiliaDataPaths::from_home(home.path());
            if round % 2 == 1 {
                let run_dir = paths.home().join("run");
                std::fs::create_dir_all(&run_dir).unwrap();
                std::fs::write(
                    run_dir.join("instance.json"),
                    r#"{"pid":4294967292,"port":1,"token":"crashed","started_at_unix_ms":1}"#,
                )
                .unwrap();
            }

            let start = Arc::new(Barrier::new(4));
            let launches: Vec<_> = (0..4)
                .map(|_| {
                    let (paths, start) = (paths.clone(), Arc::clone(&start));
                    std::thread::spawn(move || {
                        start.wait();
                        claim_home(&paths, LaunchRequest::default())
                    })
                })
                .collect();
            let mut desktops = Vec::new();
            for launch in launches {
                match launch.join().unwrap() {
                    Ok(HomeClaim::Forwarded) => {}
                    Ok(HomeClaim::Primary(claimed)) => desktops.push(claimed),
                    Err(err) => panic!("round {round}: {err}"),
                }
            }
            assert_eq!(desktops.len(), 1, "round {round}");
            assert!(
                matches!(
                    claim_home(&paths, LaunchRequest::default()),
                    Ok(HomeClaim::Forwarded)
                ),
                "round {round}: the desktop is no longer reachable"
            );
        }
    }

    #[test]
    fn a_desktop_that_does_not_answer_keeps_its_address() {
        let home = tempdir().unwrap();
        let paths = LiliaDataPaths::from_home(home.path());
        let _writer = HomeWriter::acquire(&paths, WriterRole::Desktop).unwrap();
        let frozen = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let instance_file = paths.home().join("run").join("instance.json");
        let address = format!(
            r#"{{"pid":{},"port":{},"token":"frozen","started_at_unix_ms":1}}"#,
            std::process::id(),
            frozen.local_addr().unwrap().port()
        );
        std::fs::write(&instance_file, &address).unwrap();

        let started = Instant::now();
        assert!(matches!(
            claim_home(&paths, LaunchRequest::default()),
            Err(HarnessError::HomeWriter(HomeWriterError::Busy { .. }))
        ));
        assert!(started.elapsed() < HOME_PATIENCE * 3);
        assert_eq!(std::fs::read_to_string(&instance_file).unwrap(), address);
    }

    #[test]
    fn a_launch_waits_for_a_command_that_is_about_to_finish() {
        let home = tempdir().unwrap();
        let paths = LiliaDataPaths::from_home(home.path());
        let command = HomeWriter::acquire(&paths, WriterRole::Command).unwrap();
        let finish = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(command);
        });
        assert!(matches!(
            claim_home(&paths, LaunchRequest::default()),
            Ok(HomeClaim::Primary(_))
        ));
        finish.join().unwrap();
    }

    #[test]
    fn parse_cli_args_handles_help_flags_and_full_launch_options() {
        let cwd = PathBuf::from(r"C:\workspace");

        assert_eq!(parse_cli_args(["--help"], &cwd).unwrap(), CliAction::Help);
        assert_eq!(parse_cli_args(["-h"], &cwd).unwrap(), CliAction::Help);
        assert_eq!(
            parse_cli_args(Vec::<&str>::new(), &cwd).unwrap(),
            CliAction::Launch {
                request: LaunchRequest::default(),
                prompt: None,
            }
        );

        let full = parse_cli_args(
            [
                "repo-a",
                "--mode",
                "Code",
                "--new-task",
                "Implement remote SSE",
                "--prompt",
                "Check build status",
                "--import-legacy",
                "backup/lilia.db",
            ],
            &cwd,
        )
        .expect("parse full args");
        assert_eq!(
            full,
            CliAction::Launch {
                request: LaunchRequest {
                    project_path: Some(cwd.join("repo-a")),
                    mode: Some("code".to_string()),
                    new_conversation_title: Some("Implement remote SSE".to_string()),
                    import_legacy_path: Some(cwd.join("backup/lilia.db")),
                    prompt: None,
                },
                prompt: Some("Check build status".to_string()),
            }
        );

        let open_flag = parse_cli_args(["--open", "repo-open"], &cwd).expect("parse --open");
        assert_eq!(
            open_flag,
            CliAction::Launch {
                request: LaunchRequest {
                    project_path: Some(cwd.join("repo-open")),
                    mode: None,
                    new_conversation_title: None,
                    import_legacy_path: None,
                    prompt: None,
                },
                prompt: None,
            }
        );

        let equals_syntax = parse_cli_args(
            [
                "--mode=creator",
                "--new-task=Build plugin",
                "--prompt=Summarize repo",
                "--import-legacy=old.db",
                "--",
                "-weird-dir",
            ],
            &cwd,
        )
        .expect("parse equals syntax");
        assert_eq!(
            equals_syntax,
            CliAction::Launch {
                request: LaunchRequest {
                    project_path: Some(cwd.join("-weird-dir")),
                    mode: Some("creator".to_string()),
                    new_conversation_title: Some("Build plugin".to_string()),
                    import_legacy_path: Some(cwd.join("old.db")),
                    prompt: None,
                },
                prompt: Some("Summarize repo".to_string()),
            }
        );
    }

    #[test]
    fn parse_cli_args_rejects_invalid_modes_unknown_flags_and_missing_values() {
        let cwd = PathBuf::from(r"C:\workspace");
        assert!(parse_cli_args(["--mode", "turbo"], &cwd).is_err());
        assert!(parse_cli_args(["--mode"], &cwd).is_err());
        assert!(parse_cli_args(["--new-task"], &cwd).is_err());
        assert!(parse_cli_args(["--new-task", "   "], &cwd).is_err());
        assert!(parse_cli_args(["--prompt"], &cwd).is_err());
        assert!(parse_cli_args(["--prompt", "   "], &cwd).is_err());
        assert!(parse_cli_args(["--import-legacy"], &cwd).is_err());
        assert!(parse_cli_args(["--unknown-flag"], &cwd).is_err());
        assert!(parse_cli_args(["path-1", "path-2"], &cwd).is_err());
    }

    #[test]
    fn cli_parsed_request_forwards_between_primary_and_secondary_instance() {
        let home = tempdir().expect("tempdir");
        let cwd = home.path().to_path_buf();
        let (tx, rx) = mpsc::channel();

        let _guard = publish_instance(home.path(), move |req| {
            let _ = tx.send(req);
        })
        .expect("primary instance");

        let CliAction::Launch {
            request: cli_req, ..
        } = parse_cli_args(
            ["my-project", "--mode", "minimal", "--new-task", "Quick fix"],
            &cwd,
        )
        .expect("parse second cli")
        else {
            panic!("expected launch action");
        };

        assert!(LaunchForwarder::new(home.path(), &cli_req).try_forward());
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), cli_req);
    }
}
