use std::ffi::OsString;
use std::path::{Path, PathBuf};

use lilia_platform::launcher::{
    LaunchRequest, SingleInstanceOutcome, acquire_single_instance, enqueue_launch_request,
};
use lilia_storage::LiliaDataPaths;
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
                request.new_task_title = Some(title);
                continue;
            }
            if let Some(value) = arg.strip_prefix("--new-task=") {
                let title = value.trim().to_string();
                if title.is_empty() {
                    return Err("--new-task title cannot be empty".to_string());
                }
                request.new_task_title = Some(title);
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
            if launch_request.new_task_title.is_none() && launch_request.project_path.is_none() {
                let preview: String = trimmed.chars().take(36).collect();
                launch_request.new_task_title = Some(preview);
            }
        }
    }
    let _single_instance_guard = match acquire_single_instance(paths.home(), launch_request.clone())
    {
        Ok(SingleInstanceOutcome::Forwarded) => return Ok(()),
        Ok(SingleInstanceOutcome::Primary(guard)) => Some(guard),
        Err(err) => {
            eprintln!("warning: single-instance IPC unavailable ({err}); continuing standalone");
            if !launch_request.is_empty() {
                enqueue_launch_request(launch_request);
            }
            None
        }
    };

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
    use lilia_platform::launcher::acquire_single_instance_with_handler;
    use std::sync::mpsc;
    use std::time::Duration;
    use tempfile::tempdir;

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
                    new_task_title: Some("Implement remote SSE".to_string()),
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
                    new_task_title: None,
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
                    new_task_title: Some("Build plugin".to_string()),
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

        let primary = acquire_single_instance_with_handler(
            home.path(),
            LaunchRequest::default(),
            move |req| {
                let _ = tx.send(req);
            },
        )
        .expect("primary instance");
        let _guard = match primary {
            SingleInstanceOutcome::Primary(g) => g,
            SingleInstanceOutcome::Forwarded => panic!("expected primary"),
        };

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

        let second = acquire_single_instance_with_handler(home.path(), cli_req.clone(), |_| {
            panic!("secondary must forward");
        })
        .expect("secondary forward");
        assert!(matches!(second, SingleInstanceOutcome::Forwarded));
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), cli_req);
    }
}
