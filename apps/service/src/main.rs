use std::env;

use lilia_harness::{LiliaHarnessRuntime, LiliaMode, LiliaTrajectoryView, ProjectId, TaskId};
use lilia_storage::LiliaDataPaths;
use serde_json::{Value, json};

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
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedArgs {
    mode: LiliaMode,
    command: ServiceCommand,
}

fn parse_args(args: &[String]) -> Result<ParsedArgs, Box<dyn std::error::Error>> {
    let mut mode = LiliaMode::Standard;
    let mut command: Option<ServiceCommand> = None;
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
            other => {
                return Err(format!("unsupported lilia-service argument: {other}").into());
            }
        }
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

fn execute_cli(
    args: &[String],
    paths: LiliaDataPaths,
) -> Result<Value, Box<dyn std::error::Error>> {
    let parsed = parse_args(args)?;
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
                "cache_read_tokens": view.cache_read_tokens(),
                "cache_creation_tokens": view.cache_creation_tokens(),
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
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0]["id"], project_id);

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
        assert_eq!(status["project_count"], 1);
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

    #[test]
    fn cli_rejects_invalid_or_conflicting_arguments() {
        let home = tempfile::tempdir().expect("temp home");

        assert!(
            execute_cli(
                &argv(&["--mode", "nonexistent"]),
                LiliaDataPaths::from_home(home.path()),
            )
            .is_err()
        );

        assert!(
            execute_cli(
                &argv(&["--create-project", "OnlyName"]),
                LiliaDataPaths::from_home(home.path()),
            )
            .is_err()
        );

        assert!(
            execute_cli(
                &argv(&["--list-projects", "--list-tasks"]),
                LiliaDataPaths::from_home(home.path()),
            )
            .is_err()
        );

        assert!(
            execute_cli(
                &argv(&["--unknown-flag"]),
                LiliaDataPaths::from_home(home.path()),
            )
            .is_err()
        );

        assert!(
            execute_cli(
                &argv(&["--git-status"]),
                LiliaDataPaths::from_home(home.path()),
            )
            .is_err()
        );

        assert!(
            execute_cli(
                &argv(&["--subagents"]),
                LiliaDataPaths::from_home(home.path()),
            )
            .is_err()
        );

        assert!(
            execute_cli(
                &argv(&["--validate-plugin"]),
                LiliaDataPaths::from_home(home.path()),
            )
            .is_err()
        );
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
            })
            .expect("save provider");
        drop(runtime);

        let listed = execute_cli(&argv(&["--list-providers"]), paths).expect("list providers");
        let providers = listed["providers"].as_array().expect("providers array");
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0]["id"], "openai-main");
        assert_eq!(providers[0]["protocol_family"], "openai.chat-completions");
        assert_eq!(providers[0]["endpoint"], "https://api.openai.com/v1");
        assert_eq!(providers[0]["model"], "gpt-4o-mini");
        assert_eq!(providers[0]["credential_key"], "provider.openai-main");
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
        assert!(git_status["branch"].is_string());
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
        assert_eq!(plugins[0]["name"], "Demo Helper");
        assert_eq!(plugins[0]["valid"], true);

        let validation = execute_cli(&argv(&["--validate-plugin", "demo-helper"]), paths.clone())
            .expect("validate valid plugin");
        assert_eq!(validation["plugin_id"], "demo-helper");
        assert_eq!(validation["valid"], true);
        assert!(
            validation["errors"]
                .as_array()
                .expect("errors array")
                .is_empty()
        );

        // Add a forbidden JS file to confirm --validate-plugin reports valid=false cleanly.
        let bad_dir = home.path().join("plugins").join("bad-web-plugin");
        std::fs::create_dir_all(bad_dir.join("src")).expect("create bad dir");
        std::fs::write(
            bad_dir.join("manifest.json"),
            serde_json::json!({
                "plugin_id": "bad-web-plugin",
                "name": "Bad Web",
                "version": "0.1.0",
                "description": "Invalid web asset test",
                "protocol_id": "lilia.user.bad/execute@1",
                "tools": [],
                "context_providers": []
            })
            .to_string(),
        )
        .expect("write manifest");
        std::fs::write(
            bad_dir.join("Cargo.toml"),
            "[package]\nname = \"bad-web-plugin\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .expect("write Cargo.toml");
        std::fs::write(bad_dir.join("src").join("lib.rs"), "").expect("write lib.rs");
        std::fs::write(bad_dir.join("index.js"), "console.log('bad');").expect("write js");

        let invalid_report = execute_cli(
            &argv(&["--validate-plugin", "bad-web-plugin"]),
            paths.clone(),
        )
        .expect("validate invalid plugin");
        assert_eq!(invalid_report["plugin_id"], "bad-web-plugin");
        assert_eq!(invalid_report["valid"], false);
        assert!(
            !invalid_report["errors"]
                .as_array()
                .expect("errors array")
                .is_empty()
        );

        let introspection = execute_cli(&argv(&["--mode", "creator", "--inspect-runtime"]), paths)
            .expect("inspect runtime");
        assert_eq!(introspection["active_mode"], "creator");
        assert!(
            introspection["registered_tools"]
                .as_array()
                .expect("registered_tools")
                .iter()
                .any(|tool| tool == "creator.inspect_runtime")
        );
        assert!(
            introspection["mounted_context_providers"]
                .as_array()
                .expect("mounted_context_providers")
                .iter()
                .any(|provider| provider == "lilia.context.plugins")
        );
        assert_eq!(
            introspection["user_plugins"]
                .as_array()
                .expect("user_plugins")
                .len(),
            2
        );
    }

    #[test]
    fn cli_reports_browser_status_and_remote_status_json() {
        let home = tempfile::tempdir().expect("temp home");
        let paths = LiliaDataPaths::from_home(home.path());

        let browser = execute_cli(&argv(&["--browser-status"]), paths.clone())
            .expect("browser status command");
        assert_eq!(browser["browser_available"], json!(false));
        assert_eq!(browser["browser_backend_name"], json!("unavailable"));
        assert_eq!(
            browser["browser_states"]
                .as_array()
                .expect("browser_states array")
                .len(),
            0
        );
        assert_eq!(
            browser["pending_host_requests"]
                .as_array()
                .expect("pending_host_requests array")
                .len(),
            0
        );

        let remote_initial =
            execute_cli(&argv(&["--remote-status"]), paths.clone()).expect("initial remote status");
        assert_eq!(remote_initial["remote_status"]["hostEnabled"], json!(false));
        assert_eq!(remote_initial["remote_status"]["state"], json!("disabled"));
        assert_eq!(
            remote_initial["remote_status"]["pairedDevices"]
                .as_array()
                .expect("pairedDevices array")
                .len(),
            0
        );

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
        assert_eq!(remote_after["remote_status"]["state"], json!("ready"));
        assert!(remote_after["remote_status"]["activePairing"].is_null());
        let devices = remote_after["remote_status"]["pairedDevices"]
            .as_array()
            .expect("pairedDevices array");
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0]["deviceId"], json!("android-cli-1"));
        assert_eq!(devices[0]["deviceName"], json!("Pixel 9"));
    }
}
