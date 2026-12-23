use std::any::Any;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use keyring_core::api::CredentialStoreApi;
use lilia_harness::{
    AgentMessage, LiliaHarnessRuntime, LiliaMode, LiliaProviderConfig, LiliaProviderProfile,
    profile_to_provider_config, save_provider_profile,
};
use lilia_storage::LiliaDataPaths;
use mutsuki_agent_contracts::{AgentRunRequest, AgentRunStatus};

struct UnavailableStore;

impl CredentialStoreApi for UnavailableStore {
    fn vendor(&self) -> String {
        "unavailable".into()
    }

    fn id(&self) -> String {
        "unavailable".into()
    }

    fn build(
        &self,
        _service: &str,
        _user: &str,
        _modifiers: Option<&HashMap<&str, &str>>,
    ) -> keyring_core::Result<keyring_core::Entry> {
        Err(keyring_core::Error::NoDefaultStore)
    }

    fn search(
        &self,
        _spec: &HashMap<&str, &str>,
    ) -> keyring_core::Result<Vec<keyring_core::Entry>> {
        Err(keyring_core::Error::NoDefaultStore)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The store belongs to the whole process, so one test at a time may replace it.
fn without_a_store() -> MutexGuard<'static, ()> {
    static STORE: Mutex<()> = Mutex::new(());
    let guard = STORE.lock().unwrap_or_else(PoisonError::into_inner);
    lilia_platform::set_credential_store(Arc::new(UnavailableStore));
    guard
}

fn local_profile(endpoint: String, credential_key: &str) -> LiliaProviderProfile {
    LiliaProviderProfile {
        id: "local".into(),
        protocol_family: "openai.chat-completions".into(),
        endpoint,
        model: "local-model".into(),
        credential_key: credential_key.into(),
        is_default: true,
        ..LiliaProviderProfile::default()
    }
}

#[test]
fn a_local_provider_registers_without_a_key_only_when_it_has_none() {
    let _store = without_a_store();
    for credential_key in ["", "local-key"] {
        let profile = local_profile("http://127.0.0.1:11434/v1".into(), credential_key);
        let config = profile_to_provider_config(&profile).expect("config");
        assert_eq!(credential_id(&config.expect("registered")), credential_key);
    }
}

fn credential_id(config: &LiliaProviderConfig) -> &str {
    match config {
        LiliaProviderConfig::WithOptions { base, .. } => credential_id(base),
        LiliaProviderConfig::OpenAi { credential, .. } => &credential.credential_id,
        _ => panic!("unexpected provider"),
    }
}

/// Answers one model request and returns its `authorization` header.
fn serve_one_request(listener: TcpListener) -> Option<String> {
    let (stream, _) = listener.accept().expect("accept model request");
    let mut reader = BufReader::new(stream);
    let (mut authorization, mut length) = (None, 0);
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).expect("read header");
        let Some((name, value)) = line.trim().split_once(": ") else {
            if line.trim().is_empty() {
                break;
            }
            continue;
        };
        match name.to_ascii_lowercase().as_str() {
            "authorization" => authorization = Some(value.to_owned()),
            "content-length" => length = value.parse().expect("content length"),
            _ => {}
        }
    }
    reader
        .read_exact(&mut vec![0; length])
        .expect("read request body");
    let body = r#"{"choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#;
    write!(
        reader.get_mut(),
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .expect("write response");
    authorization
}

#[test]
fn a_provider_opened_without_the_store_works_once_it_is_back() {
    let _store = without_a_store();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind model server");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || serve_one_request(listener));

    let home = tempfile::tempdir().expect("home");
    save_provider_profile(
        &LiliaDataPaths::from_home(home.path()),
        local_profile(endpoint, "local-key"),
    )
    .expect("save profile");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let prompt = || {
        let engine = runtime.engine();
        let session = engine
            .create_session("lilia.profile.standard", None)
            .expect("create session");
        let mut request =
            AgentRunRequest::new("lilia.profile.standard", vec![AgentMessage::user("hello")]);
        request.session_id = Some(session.session_id);
        engine.run_turn(request)
    };

    let failure = prompt().expect_err("the key cannot be read").to_string();
    assert!(
        failure.contains(lilia_platform::CREDENTIAL_STORE_UNAVAILABLE),
        "{failure}"
    );

    let store = keyring_core::mock::Store::new().expect("in-memory store");
    lilia_platform::set_credential_store(store);
    lilia_platform::store_secret("local-key", "sk-local").expect("store key");
    let run = prompt().expect("run turn");
    assert_eq!(run.status, AgentRunStatus::Completed);
    let authorization = server.join().expect("model server");
    assert_eq!(authorization.as_deref(), Some("Bearer sk-local"));
}
