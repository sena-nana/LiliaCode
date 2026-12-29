#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use lilia_contracts::{Actor, IdempotencyKey, MemoryContent, ProductCommandMeta, ProductMemory};
use lilia_harness::{AutomationRunRecord, LiliaHarnessRuntime, LiliaProviderConfig, ReloadOptions};
use lilia_product::{MemoryPlace, NewMemory, ProductCommand};
use lilia_storage::{HomeWriter, LiliaDataPaths, WriterRole};
use mutsuki_agent_adapter_api::{
    ModelAdapterFuture, ModelProtocolAdapter, ModelStreamFuture, ModelStreamSink,
};
use mutsuki_agent_contracts::{
    AgentMessage, AgentModelGenerateResult, AgentModelStopReason, AgentToolCall, AgentUsage,
    CredentialRef, ModelCapability, ModelGenerateRequest, ModelProtocolAdapterDescriptor,
    ProtocolError, ProviderInstanceDescriptor,
};
use serde_json::Value;

/// The session database, which only gives errors for `column` of the logs that `which` selects
/// until this is dropped. Nothing can be stored in the meantime.
pub struct FailingLogs(std::path::PathBuf);

impl FailingLogs {
    pub fn new(home: &std::path::Path, column: &str, which: &str) -> Self {
        let path = home.join("agent/sessions.sqlite3");
        let columns = [
            "rowid",
            "session_id",
            "next_event_sequence",
            "payload_json",
            "updated_at",
        ];
        let columns = columns.map(|one| {
            if one == column {
                // Overflows.
                let fails = "abs(-9223372036854775807 - 1)";
                format!("CASE WHEN {which} THEN {fails} ELSE {one} END AS {one}")
            } else {
                format!("{one} AS {one}")
            }
        });
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(&format!(
                "ALTER TABLE agent_sessions RENAME TO kept_sessions;
                 CREATE VIEW agent_sessions AS SELECT {} FROM kept_sessions;",
                columns.join(", ")
            ))
            .unwrap();
        Self(path)
    }
}

impl Drop for FailingLogs {
    fn drop(&mut self) {
        rusqlite::Connection::open(&self.0)
            .unwrap()
            .execute_batch(
                "DROP VIEW agent_sessions; ALTER TABLE kept_sessions RENAME TO agent_sessions;",
            )
            .unwrap();
    }
}

/// Breaks the session database in the middle of a log that has a very long message of digits. No
/// program may have it open.
pub fn damage_database(home: &std::path::Path) {
    let path = home.join("agent/sessions.sqlite3");
    let logs = rusqlite::Connection::open(&path).unwrap();
    logs.execute_batch("DELETE FROM session_summaries; PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    let page_size: i64 = logs
        .query_row("PRAGMA page_size", [], |row| row.get(0))
        .unwrap();
    drop(logs);
    // Each page of a long log begins with the number of the next one.
    let mut bytes = std::fs::read(&path).unwrap();
    let pages = bytes.chunks_exact_mut(usize::try_from(page_size).unwrap());
    let is_of_log = |page: &&mut [u8]| page[4..].iter().all(u8::is_ascii_digit);
    // Some may not be in use any more.
    pages.filter(is_of_log).for_each(|page| page[..4].fill(0));
    std::fs::write(&path, bytes).unwrap();
}

/// Keeps tests away from the keyring of the machine. The store is shared by the whole test process.
pub fn use_in_memory_credentials() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        lilia_platform::set_credential_store(
            keyring_core::mock::Store::new().expect("in-memory credential store"),
        );
    });
}

pub type Reply = Result<AgentModelGenerateResult, ProtocolError>;

/// Does what is due and waits until that ended or waits.
pub fn run_due(runtime: &LiliaHarnessRuntime) -> Vec<AutomationRunRecord> {
    let (report, reports) = std::sync::mpsc::channel();
    runtime.turn_executor().start_due_automations(move |ended| {
        let _ = report.send(ended);
    });
    reports.iter().filter_map(Result::unwrap).collect()
}

type Script = dyn FnMut(&ModelGenerateRequest) -> Reply + Send;

/// Answers model requests from a script and records them.
pub struct ScriptedAdapter {
    descriptor: ModelProtocolAdapterDescriptor,
    script: Mutex<Box<Script>>,
    requests: Mutex<Vec<ModelGenerateRequest>>,
}

impl ScriptedAdapter {
    /// Replays `replies` in order; the last one repeats.
    pub fn new(mut replies: Vec<Reply>) -> Arc<Self> {
        Self::with_script(move |_| {
            if replies.len() > 1 {
                replies.remove(0)
            } else {
                replies[0].clone()
            }
        })
    }

    pub fn with_script(
        script: impl FnMut(&ModelGenerateRequest) -> Reply + Send + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            descriptor: ModelProtocolAdapterDescriptor {
                adapter_id: "scripted-test".into(),
                protocol: "scripted.test".into(),
                version: "1".into(),
                runner_id: "scripted.test.runner".into(),
                capability: ModelCapability::default(),
            },
            script: Mutex::new(Box::new(script)),
            requests: Mutex::default(),
        })
    }

    pub fn config(self: &Arc<Self>, provider_id: &str, model: &str) -> LiliaProviderConfig {
        LiliaProviderConfig::Adapter {
            descriptor: ProviderInstanceDescriptor {
                provider_id: provider_id.into(),
                adapter_id: self.descriptor.adapter_id.clone(),
                endpoint: "http://127.0.0.1:0".into(),
                credential: CredentialRef {
                    credential_id: "k".into(),
                    revision: 1,
                },
                models: BTreeMap::from([(model.into(), ModelCapability::default())]),
                headers: BTreeMap::new(),
                compatibility: BTreeMap::new(),
                remote_execution_allowed: false,
            },
            adapter: Arc::clone(self) as Arc<dyn ModelProtocolAdapter>,
            set_as_default: false,
        }
    }

    pub fn set_script(&self, script: impl FnMut(&ModelGenerateRequest) -> Reply + Send + 'static) {
        *self.script.lock().unwrap() = Box::new(script);
    }

    pub fn requests(&self) -> Vec<ModelGenerateRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl ModelProtocolAdapter for ScriptedAdapter {
    fn descriptor(&self) -> &ModelProtocolAdapterDescriptor {
        &self.descriptor
    }

    fn generate(
        &self,
        _provider: ProviderInstanceDescriptor,
        request: ModelGenerateRequest,
    ) -> ModelAdapterFuture {
        let reply = (self.script.lock().unwrap())(&request);
        self.requests.lock().unwrap().push(request);
        Box::pin(async move { reply })
    }

    fn stream(
        &self,
        _provider: ProviderInstanceDescriptor,
        _request: ModelGenerateRequest,
    ) -> ModelStreamFuture {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn stream_with_sink(
        &self,
        provider: ProviderInstanceDescriptor,
        request: ModelGenerateRequest,
        _sink: ModelStreamSink,
    ) -> ModelAdapterFuture {
        self.generate(provider, request)
    }
}

pub fn reply(text: &str, tool_calls: Vec<AgentToolCall>, usage: AgentUsage) -> Reply {
    Ok(AgentModelGenerateResult {
        message: AgentMessage::assistant(text),
        reasoning: None,
        stop_reason: if tool_calls.is_empty() {
            AgentModelStopReason::Stop
        } else {
            AgentModelStopReason::ToolCalls
        },
        tool_calls,
        usage,
        cost_microunits: 0,
        raw: None,
        output_resource: None,
    })
}

pub fn text(text: &str) -> Reply {
    reply(text, Vec::new(), AgentUsage::new(10, 5))
}

pub fn tool_call(call_id: &str, name: &str, input: Value) -> Reply {
    reply(
        "",
        vec![AgentToolCall {
            call_id: call_id.into(),
            name: name.into(),
            input,
        }],
        AgentUsage::new(12, 6),
    )
}

/// The writer of a test home, as a host would acquire it before opening a runtime. The runtime
/// reads credentials from memory.
pub fn writer(home: impl AsRef<std::path::Path>) -> HomeWriter {
    use_in_memory_credentials();
    HomeWriter::acquire(
        &LiliaDataPaths::from_home(home.as_ref()),
        WriterRole::Desktop,
    )
    .expect("acquire home writer")
}

/// Waits until nothing in this process can write the home any more. A cancelled run returns before
/// its last request has ended.
pub fn wait_until_released(home: &std::path::Path) {
    let lock = std::fs::File::open(LiliaDataPaths::from_home(home).writer_lock()).unwrap();
    lock.lock().unwrap();
    lock.unlock().unwrap();
}

/// Makes the stored logs look like those of versions that did not record which model answered. No
/// runtime may be open.
pub fn forget_answering_models(home: &std::path::Path) {
    let db = rusqlite::Connection::open(home.join("agent/sessions.sqlite3")).unwrap();
    let sessions: Vec<(String, String)> = db
        .prepare("SELECT session_id, payload_json FROM agent_sessions")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for (id, payload) in sessions {
        let mut session: Value = serde_json::from_str(&payload).unwrap();
        for envelope in session["events"].as_array_mut().unwrap() {
            let meta = envelope["meta"].as_object_mut().unwrap();
            meta.remove("runner_id");
        }
        db.execute(
            "UPDATE agent_sessions SET payload_json = ?2 WHERE session_id = ?1",
            [id, session.to_string()],
        )
        .unwrap();
    }
    db.execute("DELETE FROM session_summaries", []).unwrap();
}

/// Allows the plugin as the user would who sees it in the settings.
pub fn allow_plugin(runtime: &LiliaHarnessRuntime, id: &str) {
    let installed = runtime.list_user_plugins().unwrap();
    let plugin = installed.into_iter().find(|it| it.plugin_id == id).unwrap();
    runtime
        .allow_user_plugin(&plugin.start.unwrap(), &ReloadOptions::default())
        .unwrap();
}

/// A memory the user writes down.
pub fn save_memory(
    runtime: &LiliaHarnessRuntime,
    place: MemoryPlace,
    title: &str,
    text: &str,
) -> ProductMemory {
    let key = uuid::Uuid::new_v4().to_string();
    let mut meta =
        ProductCommandMeta::create(key.clone(), IdempotencyKey::new(key).unwrap()).unwrap();
    meta.actor = Some(Actor::User);
    let new = NewMemory {
        place,
        content: MemoryContent {
            title: title.into(),
            text: text.into(),
            tags: Vec::new(),
        },
        always: true,
        source: None,
        is_extracted: false,
    };
    let command = ProductCommand::CreateMemory(new);
    let outcome = runtime.product_service().execute(&meta, &command).unwrap();
    outcome.memory().unwrap().clone()
}
