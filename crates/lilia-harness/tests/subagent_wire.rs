use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use lilia_harness::{LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode, LiliaProviderConfig};
use lilia_storage::{HomeWriter, LiliaDataPaths, WriterRole};
use mutsuki_agent_adapter_api::{CredentialBroker, CredentialFuture, CredentialValue};
use mutsuki_agent_contracts::CredentialRef;
use serde_json::{Value, json};

const PARENT: &str = "PARENTTASK";
const CHILD: &str = "CHILDTASK";

struct Key;

impl CredentialBroker for Key {
    fn resolve(&self, _: CredentialRef) -> CredentialFuture {
        Box::pin(async { CredentialValue::new("key") })
    }
}

#[derive(Clone, Copy)]
enum Api {
    Anthropic,
    Chat,
}

type Call = (&'static str, String, Value);

fn read_json(stream: &mut TcpStream) -> Option<Value> {
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        let read = stream.read(&mut chunk).ok().filter(|read| *read > 0)?;
        bytes.extend_from_slice(&chunk[..read]);
        let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .map_or(0, |length| length.trim().parse::<usize>().unwrap());
        if bytes.len() >= end + 4 + length {
            return serde_json::from_slice(&bytes[end + 4..end + 4 + length]).ok();
        }
    }
}

fn anthropic_events(calls: &[Call]) -> Vec<Value> {
    let mut blocks = vec![(
        json!({"type": "text", "text": ""}),
        json!({"type": "text_delta", "text": "ok"}),
    )];
    blocks.extend(calls.iter().map(|(id, name, input)| {
        (
            json!({"type": "tool_use", "id": id, "name": name, "input": {}}),
            json!({"type": "input_json_delta", "partial_json": input.to_string()}),
        )
    }));
    let usage = json!({"input_tokens": 1, "output_tokens": 1});
    let mut events = vec![json!({"type": "message_start", "message":
        {"id": "m", "role": "assistant", "content": [], "usage": usage}})];
    for (index, (block, delta)) in blocks.into_iter().enumerate() {
        events.push(json!({"type": "content_block_start", "index": index, "content_block": block}));
        events.push(json!({"type": "content_block_delta", "index": index, "delta": delta}));
        events.push(json!({"type": "content_block_stop", "index": index}));
    }
    let stop = if calls.is_empty() {
        "end_turn"
    } else {
        "tool_use"
    };
    events.push(
        json!({"type": "message_delta", "delta": {"stop_reason": stop},
        "usage": {"output_tokens": 1}}),
    );
    events.push(json!({"type": "message_stop"}));
    events
}

fn chat_events(calls: &[Call]) -> Vec<Value> {
    let mut delta = json!({"role": "assistant", "content": "ok"});
    if !calls.is_empty() {
        delta["tool_calls"] = calls
            .iter()
            .enumerate()
            .map(|(index, (id, name, input))| {
                json!({"index": index, "id": id, "type": "function",
                    "function": {"name": name, "arguments": input.to_string()}})
            })
            .collect();
    }
    let stop = if calls.is_empty() {
        "stop"
    } else {
        "tool_calls"
    };
    vec![
        json!({"choices": [{"index": 0, "delta": delta, "finish_reason": null}]}),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": stop}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}}),
    ]
}

fn streamed_answer(api: Api, calls: &[Call]) -> String {
    let events = match api {
        Api::Anthropic => anthropic_events(calls),
        Api::Chat => chat_events(calls),
    };
    let mut text = String::new();
    for event in events {
        if let Some(kind) = event["type"].as_str() {
            text += &format!("event: {kind}\n");
        }
        text += &format!("data: {event}\n\n");
    }
    if matches!(api, Api::Chat) {
        text += "data: [DONE]\n\n";
    }
    text
}

/// Answers in one piece, as sub-agents ask for it.
fn whole_answer(api: Api, calls: &[Call]) -> Value {
    match api {
        Api::Anthropic => {
            let mut content = vec![
                json!({"type": "thinking", "thinking": "hm", "signature": "SIGNATURE"}),
                json!({"type": "text", "text": "ok"}),
            ];
            content.extend(calls.iter().map(|(id, name, input)| {
                json!({"type": "tool_use", "id": id, "name": name, "input": input})
            }));
            json!({"id": "m", "type": "message", "role": "assistant", "model": "claude-sonnet-4",
                "content": content,
                "stop_reason": if calls.is_empty() { "end_turn" } else { "tool_use" },
                "usage": {"input_tokens": 1, "output_tokens": 1}})
        }
        Api::Chat => {
            let events = chat_events(calls);
            json!({"id": "c", "object": "chat.completion", "model": "gpt-4o-mini",
                "choices": [{"index": 0, "message": events[0]["choices"][0]["delta"],
                    "finish_reason": events[1]["choices"][0]["finish_reason"]}],
                "usage": events[1]["usage"]})
        }
    }
}

/// Serves the parent, which delegates once, and the child, which reads two files at once. With a
/// token limit the child is stopped before it reads, and the parent asks it to go on.
fn serve(
    listener: TcpListener,
    api: Api,
    limit: Option<u64>,
    child_requests: Arc<Mutex<Vec<Value>>>,
) {
    for stream in listener.incoming() {
        let mut stream = stream.unwrap();
        let Some(body) = read_json(&mut stream) else {
            continue;
        };
        let messages = body["messages"].to_string();
        let tool = |part: &str| {
            let tools = body["tools"].as_array().into_iter().flatten();
            tools
                .filter_map(|tool| tool["name"].as_str().or(tool["function"]["name"].as_str()))
                .find(|name| name.contains(part))
                .unwrap_or(part)
                .to_owned()
        };
        let answered = messages.contains("tool_result") || messages.contains("\"role\":\"tool\"");
        let calls = if messages.contains(PARENT) {
            let spawned = messages
                .split("sub-")
                .nth(1)
                .and_then(|rest| rest.split(['"', '\\']).next());
            if !body["tools"].to_string().contains("spawn") {
                vec![]
            } else if !answered {
                let mut task =
                    json!({"prompt": format!("{CHILD} read both files"), "role": "explorer"});
                if let Some(limit) = limit {
                    task["max_total_tokens"] = json!(limit);
                }
                vec![("spawn_1", tool("spawn"), task)]
            } else if limit.is_some() && !messages.contains("go on") {
                vec![(
                    "send_1",
                    tool("send_message"),
                    json!({"subagent_id": format!("sub-{}", spawned.unwrap()), "message": "go on"}),
                )]
            } else {
                vec![]
            }
        } else if messages.contains(CHILD) {
            child_requests.lock().unwrap().push(body.clone());
            match answered {
                true => vec![],
                false => vec![
                    ("call_1", tool("read_file"), json!({"path": "a.txt"})),
                    ("call_2", tool("read_file"), json!({"path": "b.txt"})),
                ],
            }
        } else {
            vec![]
        };
        let (kind, text) = if body["stream"] == true {
            ("text/event-stream", streamed_answer(api, &calls))
        } else {
            ("application/json", whole_answer(api, &calls).to_string())
        };
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
            text.len()
        );
    }
}

/// The messages of the request that follows the child's first tool calls.
fn messages_after_the_tool_calls(api: Api, limit: Option<u64>) -> Vec<Value> {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("a.txt"), "AAA").unwrap();
    std::fs::write(workspace.path().join("b.txt"), "BBB").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let child_requests = Arc::<Mutex<Vec<Value>>>::default();
    let log = child_requests.clone();
    std::thread::spawn(move || serve(listener, api, limit, log));

    let provider_id = "p".to_owned();
    let credential = CredentialRef {
        credential_id: "k".into(),
        revision: 1,
    };
    let credentials = Arc::new(Key);
    let provider = match api {
        Api::Anthropic => LiliaProviderConfig::Anthropic {
            provider_id,
            endpoint: address,
            model: "claude-sonnet-4".into(),
            credential,
            credentials,
            set_as_default: true,
        },
        Api::Chat => LiliaProviderConfig::OpenAi {
            provider_id,
            endpoint: format!("{address}/v1"),
            model: "gpt-4o-mini".into(),
            credential,
            credentials,
            set_as_default: true,
        },
    };
    let writer =
        HomeWriter::acquire(&LiliaDataPaths::from_home(home.path()), WriterRole::Desktop).unwrap();
    let runtime = LiliaHarnessRuntime::open_with_options(
        writer,
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: None,
            providers: vec![provider],
            default_provider_id: Some("p".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let project = runtime
        .create_project("P", Some(&workspace.path().display().to_string()))
        .unwrap();
    let conversation = runtime.create_conversation(Some(&project.id), "T").unwrap();
    runtime
        .run_conversation_prompt(&conversation.id, &format!("{PARENT} delegate"))
        .unwrap();
    let requests = child_requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "the sub-agent was not asked again");
    requests[1]["messages"].as_array().unwrap().clone()
}

fn ids(items: &Value, kind: &str, id: &str) -> Vec<String> {
    let items = items.as_array().into_iter().flatten();
    items
        .filter(|item| item["type"] == kind)
        .map(|item| item[id].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn a_subagent_sends_its_tool_calls_with_their_results_to_anthropic() {
    let messages = messages_after_the_tool_calls(Api::Anthropic, None);
    let [.., calls, results] = messages.as_slice() else {
        panic!("{messages:?}");
    };
    assert_eq!(calls["content"][0]["signature"], "SIGNATURE");
    assert_eq!(
        ids(&calls["content"], "tool_use", "id"),
        ["call_1", "call_2"]
    );
    assert_eq!(
        ids(&results["content"], "tool_result", "tool_use_id"),
        ["call_1", "call_2"]
    );
}

#[test]
fn a_subagent_sends_its_tool_calls_with_their_results_to_chat_services() {
    let messages = messages_after_the_tool_calls(Api::Chat, None);
    let [.., calls, first, second] = messages.as_slice() else {
        panic!("{messages:?}");
    };
    assert_eq!(
        ids(&calls["tool_calls"], "function", "id"),
        ["call_1", "call_2"]
    );
    assert_eq!(first["tool_call_id"], "call_1");
    assert_eq!(second["tool_call_id"], "call_2");
}

#[test]
fn a_subagent_stopped_before_its_tool_calls_can_go_on() {
    let messages = messages_after_the_tool_calls(Api::Anthropic, Some(1));
    let [.., calls, results] = messages.as_slice() else {
        panic!("{messages:?}");
    };
    assert_eq!(
        ids(&calls["content"], "tool_use", "id"),
        ["call_1", "call_2"]
    );
    assert_eq!(
        ids(&results["content"], "tool_result", "tool_use_id"),
        ["call_1", "call_2"]
    );
    assert!(results.to_string().contains("go on"));
}
