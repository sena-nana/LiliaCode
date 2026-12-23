use std::path::PathBuf;

use lilia_contracts::{
    AgentSessionBinding, AgentSessionRef, BindingId, ConversationId, ProductConversation,
    ProductRevision, Project, ProjectId,
};
use lilia_harness::{LiliaHarnessRuntime, LiliaMode};
use lilia_storage::ProductRepository as _;
use serde_json::json;

const PROJECT_ID: &str = "v2-perf-project";
const TASK_ID: &str = "v2-perf-task";
const BINDING_ID: &str = "v2-perf-binding";
const SESSION_ID: &str = "v2-perf-session";

struct Args {
    home: PathBuf,
    events: usize,
}

fn parse_args() -> Result<Args, String> {
    let mut args = std::env::args().skip(1);
    let mut home: Option<PathBuf> = None;
    let mut events: usize = 1_000;

    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--home" => {
                let value = args
                    .next()
                    .ok_or_else(|| String::from("--home requires a directory path"))?;
                home = Some(PathBuf::from(value));
            }
            "--events" => {
                let value = args
                    .next()
                    .ok_or_else(|| String::from("--events requires a positive integer"))?;
                events = value
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --events value `{value}`"))?;
            }
            other => return Err(format!("unknown argument `{other}`")),
        }
    }

    let home = home.ok_or_else(|| String::from("--home <dir> is required"))?;
    Ok(Args { home, events })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = parse_args()?;
    std::fs::create_dir_all(&args.home)?;

    let runtime = LiliaHarnessRuntime::open_in_dir(&args.home, LiliaMode::Standard)?;
    let project_id = ProjectId::new(PROJECT_ID)?;
    let project = Project::new(project_id.clone(), "Performance Project")?;
    runtime.product_store().create_project(project)?;

    let conversation_id = ConversationId::new(TASK_ID)?;
    let mut conversation =
        ProductConversation::new(conversation_id.clone(), project_id, "Performance Task")?;
    conversation.created_at = 1_700_000_000_000;
    conversation.updated_at = 1_700_000_000_000;
    runtime.product_store().create_conversation(conversation)?;

    let profile_id = runtime.active_profile().profile_id.clone();
    runtime
        .product_store()
        .record_binding(AgentSessionBinding {
            binding_id: BindingId::new(BINDING_ID)?,
            conversation_id: conversation_id.clone(),
            agent_session: AgentSessionRef::new(SESSION_ID)?,
            profile_id: Some(profile_id.clone()),
            revision: ProductRevision::INITIAL,
        })?;

    runtime
        .engine()
        .session_store()
        .create(serde_json::from_value(json!({
            "session_id": SESSION_ID,
            "profile_id": profile_id,
            "title": "Performance Task",
        }))?)?;

    if args.events > 0 {
        let mut envelopes = Vec::with_capacity(args.events);
        let mut messages = Vec::new();

        for idx in 1..=args.events {
            let seq = idx as u64;
            let turn_num = (seq - 1) / 2 + 1;
            let turn_id = format!("turn-{turn_num}");
            let is_user = seq % 2 == 1;
            let event = if is_user {
                if messages.len() < 20 {
                    messages.push(json!({
                        "role": "user",
                        "content": format!("Performance prompt #{turn_num}"),
                    }));
                }
                json!({
                    "type": "user_message",
                    "turn_id": turn_id,
                    "content": format!("Performance prompt #{turn_num}"),
                })
            } else {
                if messages.len() < 20 {
                    messages.push(json!({
                        "role": "assistant",
                        "content": format!("Performance response #{turn_num}"),
                    }));
                }
                json!({
                    "type": "final_response",
                    "turn_id": turn_id,
                    "summary": format!("Performance response #{turn_num}"),
                })
            };

            envelopes.push(json!({
                "session_id": SESSION_ID,
                "sequence": seq,
                "meta": {
                    "event_id": format!("evt-{seq}"),
                    "turn_id": turn_id,
                    "timestamp_unix_ms": 1_700_000_000_000_u64 + seq,
                    "summary": format!("Event #{seq}"),
                    "visibility": "default",
                },
                "event": event,
            }));
        }

        runtime
            .engine()
            .session_store()
            .append(serde_json::from_value(json!({
                "session_id": SESSION_ID,
                "messages": messages,
                "events": envelopes,
                "advance_turn": false,
            }))?)?;
    }

    drop(runtime);

    let reopened = LiliaHarnessRuntime::open_in_dir(&args.home, LiliaMode::Standard)?;
    let sessions_db = reopened.engine().persistence();
    let trajectory = reopened.conversation_trajectory(&conversation_id)?;
    if trajectory.total_events != args.events {
        return Err(format!(
            "expected {} trajectory events, found {}",
            args.events, trajectory.total_events
        )
        .into());
    }
    println!(
        "performance_fixture_v2: seeded {} events in {} ({} session(s))",
        trajectory.total_events,
        sessions_db.path().display(),
        sessions_db.session_count()?
    );
    Ok(())
}
