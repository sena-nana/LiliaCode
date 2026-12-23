pub mod error;
pub mod fetch;
pub mod html;
pub mod pdf;
pub mod search;
pub mod ssrf;
pub mod tools;

use std::sync::{Arc, RwLock};

pub use error::WebError;
pub use fetch::{
    BrowserRenderFallback, DEFAULT_FETCH_TIMEOUT_MS, DEFAULT_MAX_FETCH_BYTES,
    MAX_PDF_DOWNLOAD_BYTES, WebCitation, WebFetchLimits, WebFetchRequest, WebFetchResult, fetch_url,
    fetch_url_with_browser_fallback,
};
pub use html::{
    ExtractedHtml, decode_html_entities, html_fragment_to_plain_text, html_to_markdown,
};
pub use pdf::extract_pdf_text;
pub use search::{
    CREDENTIAL_SERVICE, DEFAULT_SEARCH_MAX_RESULTS, DEFAULT_SEARCH_TIMEOUT_MS,
    InMemoryWebCredentialResolver, KeyringWebCredentialResolver, MAX_SEARCH_RESULTS,
    WEB_CONFIG_FILE_NAME, WebCredentialResolver, WebSearchConfig, WebSearchHit,
    WebSearchProviderKind, WebSearchRequest, WebSearchResponse, delete_search_api_key,
    has_search_api_key, load_web_search_config, parse_duckduckgo_html, read_search_api_key,
    save_web_search_config,
    search_web, store_search_api_key, web_config_file_path,
};
pub use ssrf::{SsrfPolicy, is_blocked_ip, validate_parsed_url, validate_public_url};
pub use tools::{
    PLUGIN_ID, TOOLS_RUNNER_ID, WEB_FETCH_TOOL_NAME, WEB_SEARCH_TOOL_NAME, WEB_TOOL_PROTOCOL,
    WebToolProtocol, WebToolRunner, execute_tool_request, tool_descriptors, tools_plugin,
};

/// Optional headless browser rendering fallback invoked for sparse JS-shell pages.
pub type WebBrowserFallback = Arc<dyn Fn(&str) -> Result<String, WebError> + Send + Sync>;

/// Configuration for the LiliaCode `lilia-plugin-web` Mutsuki tools plugin.
#[derive(Clone)]
pub struct WebPluginConfig {
    pub max_fetch_bytes: usize,
    pub max_fetch_timeout_ms: u64,
    search: Arc<RwLock<WebSearchConfig>>,
    credentials: Arc<dyn WebCredentialResolver>,
    ssrf_policy: SsrfPolicy,
    browser_fallback: Option<WebBrowserFallback>,
}

impl Default for WebPluginConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for WebPluginConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebPluginConfig")
            .field("max_fetch_bytes", &self.max_fetch_bytes)
            .field("max_fetch_timeout_ms", &self.max_fetch_timeout_ms)
            .field("search", &self.search_config())
            .field("ssrf_policy", &self.ssrf_policy)
            .finish()
    }
}

impl WebPluginConfig {
    pub fn new() -> Self {
        Self {
            max_fetch_bytes: DEFAULT_MAX_FETCH_BYTES,
            max_fetch_timeout_ms: DEFAULT_FETCH_TIMEOUT_MS,
            search: Arc::new(RwLock::new(WebSearchConfig::default())),
            credentials: Arc::new(KeyringWebCredentialResolver),
            ssrf_policy: SsrfPolicy::strict(),
            browser_fallback: None,
        }
    }

    pub fn with_browser_fallback(mut self, fallback: WebBrowserFallback) -> Self {
        self.browser_fallback = Some(fallback);
        self
    }

    pub fn browser_fallback(&self) -> Option<&WebBrowserFallback> {
        self.browser_fallback.as_ref()
    }

    pub fn with_search_config(mut self, search: WebSearchConfig) -> Self {
        self.search = Arc::new(RwLock::new(search));
        self
    }

    pub fn with_shared_search_config(mut self, search: Arc<RwLock<WebSearchConfig>>) -> Self {
        self.search = search;
        self
    }

    pub fn search_config(&self) -> WebSearchConfig {
        self.search
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
    }

    pub fn shared_search_config(&self) -> Arc<RwLock<WebSearchConfig>> {
        Arc::clone(&self.search)
    }

    pub fn update_search_config(&self, search: WebSearchConfig) {
        match self.search.write() {
            Ok(mut guard) => *guard = search,
            Err(poisoned) => *poisoned.into_inner() = search,
        }
    }

    pub fn with_max_fetch_bytes(mut self, max_fetch_bytes: usize) -> Self {
        self.max_fetch_bytes = max_fetch_bytes;
        self
    }

    pub fn with_max_fetch_timeout_ms(mut self, max_fetch_timeout_ms: u64) -> Self {
        self.max_fetch_timeout_ms = max_fetch_timeout_ms;
        self
    }

    pub fn with_credentials(mut self, credentials: Arc<dyn WebCredentialResolver>) -> Self {
        self.credentials = credentials;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_loopback_allowed_for_tests(mut self) -> Self {
        self.ssrf_policy = SsrfPolicy::allow_loopback_for_tests();
        self
    }

    pub fn fetch_limits(&self) -> WebFetchLimits {
        WebFetchLimits {
            max_bytes: self.max_fetch_bytes,
            max_timeout_ms: self.max_fetch_timeout_ms,
            ssrf_policy: self.ssrf_policy,
        }
    }

    pub fn credentials(&self) -> &Arc<dyn WebCredentialResolver> {
        &self.credentials
    }

    pub fn ssrf_policy(&self) -> SsrfPolicy {
        self.ssrf_policy
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use lilia_storage::LiliaDataPaths;
    use mutsuki_agent_contracts::{
        AgentPermissionMode, AgentToolExecuteRequest, ToolSideEffect, ToolTargetPayloadMode,
    };
    use mutsuki_runtime_contracts::{
        BatchEntry, BatchPayload, DispatchLane, OrderingRequirement, RunnerContext, RunnerResult,
        Task, WorkBatch, WorkResourcePlan,
    };
    use serde_json::json;
    use tempfile::tempdir;

    use super::*;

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
        let entry = completion.results.into_iter().next().expect("single entry");
        match (entry.result, entry.error) {
            (Some(result), None) => Ok(result),
            (None, Some(error)) => Err(mutsuki_runtime_sdk::RuntimeFailure::new(error)),
            other => panic!("unexpected completion: {other:?}"),
        }
    }

    fn start_test_http_server<F>(
        handler: F,
    ) -> (String, Arc<AtomicBool>, std::thread::JoinHandle<()>)
    where
        F: Fn(
                &str,
                &str,
                &BTreeMap<String, String>,
                &str,
            ) -> (u16, String, String, Vec<(String, String)>)
            + Send
            + Sync
            + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("addr");
        listener.set_nonblocking(true).expect("nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let server_stop = Arc::clone(&stop);

        let handle = std::thread::spawn(move || {
            while !server_stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                        if let Some((method, target, headers, body)) = read_http(&mut stream) {
                            let (status, content_type, resp_body, extra_headers) =
                                handler(&method, &target, &headers, &body);
                            let reason = match status {
                                200 => "OK",
                                302 => "Found",
                                401 => "Unauthorized",
                                404 => "Not Found",
                                _ => "Error",
                            };
                            let mut raw = format!(
                                "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n",
                                resp_body.len()
                            );
                            for (k, v) in extra_headers {
                                raw.push_str(&format!("{k}: {v}\r\n"));
                            }
                            raw.push_str("\r\n");
                            raw.push_str(&resp_body);
                            let _ = stream.write_all(raw.as_bytes());
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        (format!("http://{addr}"), stop, handle)
    }

    fn read_http(
        stream: &mut std::net::TcpStream,
    ) -> Option<(String, String, BTreeMap<String, String>, String)> {
        let mut reader = BufReader::new(stream.try_clone().ok()?);
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let mut parts = line.split_whitespace();
        let method = parts.next()?.to_owned();
        let target = parts.next()?.to_owned();
        let mut headers = BTreeMap::new();
        let mut content_length = 0usize;
        loop {
            let mut h = String::new();
            if reader.read_line(&mut h).ok()? == 0 {
                break;
            }
            let trimmed = h.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some((k, v)) = trimmed.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim().to_owned();
                if key == "content-length" {
                    content_length = val.parse().unwrap_or(0);
                }
                headers.insert(key, val);
            }
        }
        let mut body = vec![0u8; content_length];
        if content_length > 0 {
            reader.read_exact(&mut body).ok()?;
        }
        Some((
            method,
            target,
            headers,
            String::from_utf8_lossy(&body).into_owned(),
        ))
    }

    #[test]
    fn ssrf_guard_blocks_schemes_private_ips_metadata_and_localhost() {
        let strict = SsrfPolicy::strict();
        for bad_scheme in [
            "file:///etc/passwd",
            "ftp://example.com/a",
            "javascript:alert(1)",
            "http://user:pass@example.com/",
        ] {
            let err = validate_public_url(bad_scheme, strict).unwrap_err();
            assert_eq!(err.code(), "web.invalid_url", "for {bad_scheme}: {err}");
        }

        for blocked in [
            "http://127.0.0.1:8080/secret",
            "http://localhost/admin",
            "http://sub.localhost/admin",
            "http://10.0.0.1/internal",
            "http://172.16.5.4/internal",
            "http://192.168.1.1/router",
            "http://169.254.169.254/latest/meta-data/",
            "http://100.64.0.1/cgnat",
            "http://[::1]:8080/",
            "http://[fc00::1]/",
            "http://[fe80::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://metadata.google.internal/computeMetadata/v1/",
        ] {
            let err = validate_public_url(blocked, strict).unwrap_err();
            assert_eq!(err.code(), "web.ssrf_blocked", "for {blocked}: {err}");
        }

        // Public IP passes strict SSRF policy
        validate_public_url("https://1.1.1.1/dns-query", strict).expect("public IP allowed");
    }

    #[test]
    fn tool_descriptors_match_mutsuki_contract() {
        let descriptors = tool_descriptors();
        assert_eq!(descriptors.len(), 2);
        assert_eq!(descriptors[0].name, WEB_FETCH_TOOL_NAME);
        assert_eq!(descriptors[1].name, WEB_SEARCH_TOOL_NAME);
        for d in &descriptors {
            assert_eq!(d.side_effect, ToolSideEffect::ExternalRead);
            assert!(!d.requires_approval);
            assert_eq!(
                d.target_payload_mode,
                ToolTargetPayloadMode::ExecutionRequest
            );
            assert_eq!(d.target_protocol_id, WEB_TOOL_PROTOCOL);
        }
    }

    #[test]
    fn loopback_web_fetch_extracts_markdown_strips_boilerplate_truncates_and_enforces_ssrf() {
        let (base_url, stop, handle) =
            start_test_http_server(|_method, target, _headers, _body| match target {
                "/article" => {
                    let html = r#"<!doctype html>
<html>
<head>
  <title>LiliaCode &amp; Rust Guide</title>
  <style>.hidden { display: none; }</style>
  <script>window.secret = "SHOULD_NOT_APPEAR";</script>
</head>
<body>
  <header><nav><a href="/home">Nav Home</a></nav></header>
  <main>
    <h1>Welcome to LiliaCode</h1>
    <p>Build <strong>native</strong> apps in <em>Rust</em> with <code>cargo run</code>.</p>
    <ul>
      <li>Fast WGPU UI</li>
      <li>Read <a href="/docs/arch">Architecture Docs</a></li>
    </ul>
    <pre>fn main() { println!("hi"); }</pre>
  </main>
  <footer>Copyright Boilerplate</footer>
</body>
</html>"#;
                    (200, "text/html; charset=utf-8".into(), html.into(), vec![])
                }
                "/large" => {
                    let payload = "A".repeat(4096);
                    (200, "text/plain".into(), payload, vec![])
                }
                "/redirect-to-private" => (
                    302,
                    "text/plain".into(),
                    String::new(),
                    vec![("Location".into(), "http://169.254.169.254/latest".into())],
                ),
                _ => (404, "text/plain".into(), "not found".into(), vec![]),
            });

        // Strict config blocks loopback outright
        let strict_cfg = WebPluginConfig::new();
        let strict_req = AgentToolExecuteRequest {
            call_id: Some("call-ssrf".into()),
            name: WEB_FETCH_TOOL_NAME.into(),
            input: json!({ "url": format!("{base_url}/article") }),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let err = execute_tool_request(&strict_cfg, &strict_req).unwrap_err();
        assert_eq!(err.code, "web.ssrf_blocked");

        // Test-only loopback config runs real fetch via Mutsuki Runner
        let test_cfg = WebPluginConfig::new()
            .with_max_fetch_bytes(16 * 1024)
            .with_loopback_allowed_for_tests();
        let mut loaded = tools_plugin(test_cfg).build();
        assert_eq!(loaded.manifest.plugin_id.as_str(), PLUGIN_ID);
        let mut runner = loaded.runners.pop().expect("web runner");

        let fetch_req = AgentToolExecuteRequest {
            call_id: Some("call-fetch-1".into()),
            name: WEB_FETCH_TOOL_NAME.into(),
            input: json!({ "url": format!("{base_url}/article") }),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let res = run_single_task(
            &mut runner,
            Task::new(
                "t-fetch",
                WEB_TOOL_PROTOCOL,
                serde_json::to_value(fetch_req).unwrap(),
            ),
        )
        .expect("fetch succeeds");
        let out = res.output.expect("fetch output");
        assert_eq!(out["status_code"], 200);
        assert_eq!(out["title"], "LiliaCode & Rust Guide");
        assert_eq!(out["truncated"], false);
        let md = out["content"].as_str().expect("markdown");
        assert!(md.contains("# Welcome to LiliaCode"), "md={md}");
        assert!(md.contains("**native**"), "md={md}");
        assert!(md.contains("*Rust*"), "md={md}");
        assert!(md.contains("`cargo run`"), "md={md}");
        assert!(
            md.contains(&format!("[Architecture Docs]({base_url}/docs/arch)")),
            "md={md}"
        );
        assert!(md.contains("```"), "md={md}");
        assert!(!md.contains("SHOULD_NOT_APPEAR"), "script leaked: {md}");
        assert!(!md.contains("Nav Home"), "nav leaked: {md}");
        assert!(!md.contains("Copyright Boilerplate"), "footer leaked: {md}");

        // Truncation check
        let trunc_req = AgentToolExecuteRequest {
            call_id: Some("call-trunc".into()),
            name: WEB_FETCH_TOOL_NAME.into(),
            input: json!({ "url": format!("{base_url}/large"), "max_bytes": 128 }),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let trunc_res = run_single_task(
            &mut runner,
            Task::new(
                "t-trunc",
                WEB_TOOL_PROTOCOL,
                serde_json::to_value(trunc_req).unwrap(),
            ),
        )
        .expect("trunc fetch succeeds");
        let trunc_out = trunc_res.output.expect("trunc output");
        assert_eq!(trunc_out["truncated"], true);
        assert_eq!(trunc_out["bytes_read"], 128);
        assert_eq!(trunc_out["content"].as_str().unwrap().len(), 128);

        // Redirect to private cloud metadata IP is blocked even when loopback is allowed for tests
        let redir_req = AgentToolExecuteRequest {
            call_id: Some("call-redir".into()),
            name: WEB_FETCH_TOOL_NAME.into(),
            input: json!({ "url": format!("{base_url}/redirect-to-private") }),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let redir_err = run_single_task(
            &mut runner,
            Task::new(
                "t-redir",
                WEB_TOOL_PROTOCOL,
                serde_json::to_value(redir_req).unwrap(),
            ),
        )
        .unwrap_err();
        assert_eq!(redir_err.error().code, "web.ssrf_blocked");

        stop.store(true, Ordering::Release);
        let _ = handle.join();
    }

    #[test]
    fn loopback_web_search_providers_and_keyless_fallback_work_end_to_end() {
        let (base_url, stop, handle) = start_test_http_server(|method, target, headers, body| {
            if target.starts_with("/tavily") && method == "POST" {
                let parsed: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
                if parsed["api_key"] != "tavily-secret" {
                    return (
                        401,
                        "application/json".into(),
                        r#"{"error":"bad key"}"#.into(),
                        vec![],
                    );
                }
                let resp = json!({
                    "results": [{
                        "title": "Tavily Rust Hit",
                        "url": "https://example.org/tavily",
                        "content": "Fast Rust search result",
                        "score": 0.98
                    }]
                })
                .to_string();
                (200, "application/json".into(), resp, vec![])
            } else if target.starts_with("/brave") && method == "GET" {
                if headers.get("x-subscription-token").map(String::as_str) != Some("brave-secret") {
                    return (
                        401,
                        "application/json".into(),
                        r#"{"error":"bad key"}"#.into(),
                        vec![],
                    );
                }
                let resp = json!({
                    "web": {
                        "results": [{
                            "title": "Brave Hit",
                            "url": "https://example.org/brave",
                            "description": "<b>Brave</b> snippet",
                            "age": "2 days ago"
                        }]
                    }
                })
                .to_string();
                (200, "application/json".into(), resp, vec![])
            } else if target.starts_with("/exa") && method == "POST" {
                if headers.get("x-api-key").map(String::as_str) != Some("exa-secret") {
                    return (
                        401,
                        "application/json".into(),
                        r#"{"error":"bad key"}"#.into(),
                        vec![],
                    );
                }
                let resp = json!({
                    "results": [{
                        "title": "Exa Neural Hit",
                        "url": "https://example.org/exa",
                        "text": "Semantic match content",
                        "publishedDate": "2026-01-01",
                        "score": 0.91
                    }]
                })
                .to_string();
                (200, "application/json".into(), resp, vec![])
            } else if target.starts_with("/searxng/search") && method == "GET" {
                let resp = json!({
                    "results": [{
                        "title": "SearXNG Hit",
                        "url": "https://example.org/searxng",
                        "content": "Self-hosted search snippet"
                    }]
                })
                .to_string();
                (200, "application/json".into(), resp, vec![])
            } else if target.starts_with("/ddg-html") {
                let html = r#"
                <div class="result">
                  <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Frust-lang.org%2F&amp;rut=1">Rust Programming Language</a>
                  <a class="result__snippet">A language empowering everyone to build <b>reliable</b> software.</a>
                </div>"#;
                (200, "text/html".into(), html.into(), vec![])
            } else if target.starts_with("/ddg-empty") {
                (
                    200,
                    "text/html".into(),
                    "<html><body>No results</body></html>".into(),
                    vec![],
                )
            } else if target.starts_with("/wiki") {
                let resp = json!({
                    "query": {
                        "search": [{
                            "title": "Rust (programming language)",
                            "snippet": "<span class=\"searchmatch\">Rust</span> is a systems language",
                            "timestamp": "2026-02-01T00:00:00Z"
                        }]
                    }
                })
                .to_string();
                (200, "application/json".into(), resp, vec![])
            } else {
                (404, "text/plain".into(), "not found".into(), vec![])
            }
        });

        let creds = Arc::new(
            InMemoryWebCredentialResolver::new()
                .with_secret("web.search.tavily", "tavily-secret")
                .with_secret("web.search.brave", "brave-secret")
                .with_secret("web.search.exa", "exa-secret"),
        );

        // 1. Tavily
        let tavily_cfg = WebPluginConfig::new()
            .with_credentials(creds.clone())
            .with_search_config(WebSearchConfig {
                provider: WebSearchProviderKind::Tavily,
                endpoint_override: Some(format!("{base_url}/tavily")),
                ..WebSearchConfig::default()
            })
            .with_loopback_allowed_for_tests();
        let out = execute_tool_request(
            &tavily_cfg,
            &AgentToolExecuteRequest {
                call_id: None,
                name: WEB_SEARCH_TOOL_NAME.into(),
                input: json!({ "query": "rust" }),
                session_id: None,
                approval: None,
                context: None,
                permission_mode: AgentPermissionMode::Ask,
            },
        )
        .expect("tavily succeeds");
        assert_eq!(out["provider"], "tavily");
        assert_eq!(out["results"][0]["title"], "Tavily Rust Hit");

        // 2. Brave
        let brave_cfg = WebPluginConfig::new()
            .with_credentials(creds.clone())
            .with_search_config(WebSearchConfig {
                provider: WebSearchProviderKind::Brave,
                endpoint_override: Some(format!("{base_url}/brave")),
                ..WebSearchConfig::default()
            })
            .with_loopback_allowed_for_tests();
        let out = execute_tool_request(
            &brave_cfg,
            &AgentToolExecuteRequest {
                call_id: None,
                name: WEB_SEARCH_TOOL_NAME.into(),
                input: json!({ "query": "rust" }),
                session_id: None,
                approval: None,
                context: None,
                permission_mode: AgentPermissionMode::Ask,
            },
        )
        .expect("brave succeeds");
        assert_eq!(out["provider"], "brave");
        assert_eq!(out["results"][0]["snippet"], "Brave snippet");

        // 3. Exa
        let exa_cfg = WebPluginConfig::new()
            .with_credentials(creds.clone())
            .with_search_config(WebSearchConfig {
                provider: WebSearchProviderKind::Exa,
                endpoint_override: Some(format!("{base_url}/exa")),
                ..WebSearchConfig::default()
            })
            .with_loopback_allowed_for_tests();
        let out = execute_tool_request(
            &exa_cfg,
            &AgentToolExecuteRequest {
                call_id: None,
                name: WEB_SEARCH_TOOL_NAME.into(),
                input: json!({ "query": "rust" }),
                session_id: None,
                approval: None,
                context: None,
                permission_mode: AgentPermissionMode::Ask,
            },
        )
        .expect("exa succeeds");
        assert_eq!(out["provider"], "exa");
        assert_eq!(out["results"][0]["title"], "Exa Neural Hit");

        // 4. SearXNG
        let searx_cfg = WebPluginConfig::new()
            .with_credentials(Arc::new(InMemoryWebCredentialResolver::new()))
            .with_search_config(WebSearchConfig {
                provider: WebSearchProviderKind::Searxng,
                endpoint_override: Some(format!("{base_url}/searxng")),
                ..WebSearchConfig::default()
            })
            .with_loopback_allowed_for_tests();
        let out = execute_tool_request(
            &searx_cfg,
            &AgentToolExecuteRequest {
                call_id: None,
                name: WEB_SEARCH_TOOL_NAME.into(),
                input: json!({ "query": "rust" }),
                session_id: None,
                approval: None,
                context: None,
                permission_mode: AgentPermissionMode::Ask,
            },
        )
        .expect("searxng succeeds");
        assert_eq!(out["provider"], "searxng");
        assert_eq!(out["results"][0]["title"], "SearXNG Hit");

        // 5. Keyless Auto fallback -> DuckDuckGo HTML
        let auto_ddg_cfg = WebPluginConfig::new()
            .with_credentials(Arc::new(InMemoryWebCredentialResolver::new()))
            .with_search_config(WebSearchConfig {
                provider: WebSearchProviderKind::Auto,
                test_fallback_ddg_endpoint: Some(format!("{base_url}/ddg-html")),
                test_fallback_wiki_endpoint: Some(format!("{base_url}/wiki")),
                ..WebSearchConfig::default()
            })
            .with_loopback_allowed_for_tests();
        let out = execute_tool_request(
            &auto_ddg_cfg,
            &AgentToolExecuteRequest {
                call_id: None,
                name: WEB_SEARCH_TOOL_NAME.into(),
                input: json!({ "query": "rust language" }),
                session_id: None,
                approval: None,
                context: None,
                permission_mode: AgentPermissionMode::Ask,
            },
        )
        .expect("auto ddg fallback succeeds");
        assert_eq!(out["provider"], "duckduckgo");
        assert_eq!(out["results"][0]["url"], "https://rust-lang.org/");
        assert_eq!(out["results"][0]["title"], "Rust Programming Language");
        assert!(
            out["results"][0]["snippet"]
                .as_str()
                .unwrap()
                .contains("reliable software")
        );

        // 6. Keyless Auto fallback -> Wikipedia when DDG returns empty
        let auto_wiki_cfg = WebPluginConfig::new()
            .with_credentials(Arc::new(InMemoryWebCredentialResolver::new()))
            .with_search_config(WebSearchConfig {
                provider: WebSearchProviderKind::Auto,
                test_fallback_ddg_endpoint: Some(format!("{base_url}/ddg-empty")),
                test_fallback_wiki_endpoint: Some(format!("{base_url}/wiki")),
                ..WebSearchConfig::default()
            })
            .with_loopback_allowed_for_tests();
        let out = execute_tool_request(
            &auto_wiki_cfg,
            &AgentToolExecuteRequest {
                call_id: None,
                name: WEB_SEARCH_TOOL_NAME.into(),
                input: json!({ "query": "rust" }),
                session_id: None,
                approval: None,
                context: None,
                permission_mode: AgentPermissionMode::Ask,
            },
        )
        .expect("auto wikipedia fallback succeeds");
        assert_eq!(out["provider"], "wikipedia");
        assert_eq!(
            out["results"][0]["url"],
            "https://en.wikipedia.org/wiki/Rust_(programming_language)"
        );
        assert_eq!(out["results"][0]["snippet"], "Rust is a systems language");

        // 7. Persistence rejects raw secret in credential_key
        let home = tempdir().expect("home");
        let paths = LiliaDataPaths::from_home(home.path());
        let saved = save_web_search_config(
            &paths,
            WebSearchConfig {
                provider: WebSearchProviderKind::Tavily,
                credential_key: Some("web.search.tavily".into()),
                ..WebSearchConfig::default()
            },
        )
        .expect("save valid web config");
        assert_eq!(load_web_search_config(&paths).unwrap(), saved);

        let bad_err = save_web_search_config(
            &paths,
            WebSearchConfig {
                provider: WebSearchProviderKind::Tavily,
                credential_key: Some("tvly-raw-secret".into()),
                ..WebSearchConfig::default()
            },
        )
        .unwrap_err();
        assert_eq!(bad_err.code(), "web.credential_error");

        stop.store(true, Ordering::Release);
        let _ = handle.join();
    }

    #[test]
    fn web_tool_runner_hot_reloads_search_config_without_restart() {
        let (base_url, stop, handle) = start_test_http_server(|method, target, _headers, body| {
            if target.starts_with("/searxng/search") && method == "GET" {
                let resp = json!({
                    "results": [{
                        "title": "Before Hot Reload (SearXNG)",
                        "url": "https://example.org/before",
                        "content": "initial backend"
                    }]
                })
                .to_string();
                (200, "application/json".into(), resp, vec![])
            } else if target.starts_with("/tavily") && method == "POST" {
                let parsed: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
                if parsed["api_key"] != "tavily-hot-key" {
                    return (
                        401,
                        "application/json".into(),
                        r#"{"error":"bad key"}"#.into(),
                        vec![],
                    );
                }
                let resp = json!({
                    "results": [{
                        "title": "After Hot Reload (Tavily)",
                        "url": "https://example.org/after",
                        "content": "hot-swapped backend"
                    }]
                })
                .to_string();
                (200, "application/json".into(), resp, vec![])
            } else {
                (404, "text/plain".into(), "not found".into(), vec![])
            }
        });

        let creds = Arc::new(
            InMemoryWebCredentialResolver::new().with_secret("web.search.tavily", "tavily-hot-key"),
        );
        let cfg = WebPluginConfig::new()
            .with_credentials(creds)
            .with_search_config(WebSearchConfig {
                provider: WebSearchProviderKind::Searxng,
                endpoint_override: Some(format!("{base_url}/searxng")),
                ..WebSearchConfig::default()
            })
            .with_loopback_allowed_for_tests();
        let shared = cfg.shared_search_config();

        let mut loaded = tools_plugin(cfg).build();
        let mut runner = loaded.runners.pop().expect("web runner");

        let req = AgentToolExecuteRequest {
            call_id: Some("call-hot-1".into()),
            name: WEB_SEARCH_TOOL_NAME.into(),
            input: json!({ "query": "rust hot reload" }),
            session_id: Some("sess-hot".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let res1 = run_single_task(
            &mut runner,
            Task::new(
                "t-hot-1",
                WEB_TOOL_PROTOCOL,
                serde_json::to_value(&req).unwrap(),
            ),
        )
        .expect("initial search succeeds");
        let out1 = res1.output.expect("out1");
        assert_eq!(out1["provider"], "searxng");
        assert_eq!(out1["results"][0]["title"], "Before Hot Reload (SearXNG)");

        // Hot-swap config through the shared handle WITHOUT recreating WebToolRunner!
        {
            let mut guard = shared.write().expect("write lock");
            *guard = WebSearchConfig {
                provider: WebSearchProviderKind::Tavily,
                credential_key: Some("web.search.tavily".into()),
                endpoint_override: Some(format!("{base_url}/tavily")),
                ..WebSearchConfig::default()
            };
        }

        let res2 = run_single_task(
            &mut runner,
            Task::new(
                "t-hot-2",
                WEB_TOOL_PROTOCOL,
                serde_json::to_value(&req).unwrap(),
            ),
        )
        .expect("hot-reloaded search succeeds");
        let out2 = res2.output.expect("out2");
        assert_eq!(out2["provider"], "tavily");
        assert_eq!(out2["results"][0]["title"], "After Hot Reload (Tavily)");
        assert_eq!(out2["citations"][0]["title"], "After Hot Reload (Tavily)");
        assert_eq!(out2["citations"][0]["url"], "https://example.org/after");

        stop.store(true, Ordering::Release);
        let _ = handle.join();
    }

    #[test]
    fn auto_mode_honors_endpoint_override_falls_through_on_429_tries_ddg_lite_and_emits_citations() {
        let (base_url, stop, handle) = start_test_http_server(|method, target, _headers, _body| {
            if target.starts_with("/rate-limited") && method == "POST" {
                (429, "application/json".into(), r#"{"error":"rate limited"}"#.into(), vec![])
            } else if target.starts_with("/rate-limited") && method == "GET" {
                // Brave endpoint also returns 429 -> should fall through to Exa or keyless
                (429, "application/json".into(), r#"{"error":"brave 429"}"#.into(), vec![])
            } else if target.starts_with("/tavily-override") && method == "POST" {
                let resp = json!({
                    "results": [{
                        "title": "Tavily Override Hit",
                        "url": "https://example.org/tavily-override",
                        "content": "Custom proxy snippet"
                    }]
                })
                .to_string();
                (200, "application/json".into(), resp, vec![])
            } else if target.starts_with("/ddg-err") {
                (503, "text/plain".into(), "ddg html down".into(), vec![])
            } else if target.starts_with("/ddg-lite") {
                let html = r#"
                    <table>
                      <tr><td><a class="result-link" href="https://lite.example.org/rust">Lite Rust Guide</a></td></tr>
                      <tr><td class="result-snippet">Served by DuckDuckGo Lite fallback</td></tr>
                    </table>
                "#;
                (200, "text/html".into(), html.into(), vec![])
            } else if target.starts_with("/wiki") {
                let resp = json!({
                    "query": {
                        "search": [{
                            "title": "Fallback Wiki",
                            "snippet": "Should not reach wiki when DDG Lite succeeds"
                        }]
                    }
                })
                .to_string();
                (200, "application/json".into(), resp, vec![])
            } else if target.starts_with("/article") {
                let html = "<html><head><title>Fetched Article</title></head><body><p>Structured citation content.</p></body></html>";
                (200, "text/html".into(), html.into(), vec![])
            } else {
                (404, "text/plain".into(), "not found".into(), vec![])
            }
        });

        // 1. Auto mode uses SearXNG endpoint_override without leaking paid API keys to SearXNG
        let leaked_headers = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
        let leaked_srv = Arc::clone(&leaked_headers);
        let (searx_base, searx_stop, searx_handle) =
            start_test_http_server(move |method, target, headers, body| {
                leaked_srv
                    .lock()
                    .unwrap()
                    .push((format!("{method} {target}"), body.to_owned()));
                assert!(
                    !headers.contains_key("x-subscription-token")
                        && !headers.contains_key("x-api-key")
                        && !body.contains("t-key"),
                    "paid API keys must never be sent to SearXNG endpoint_override"
                );
                let resp = json!({
                    "results": [{
                        "title": "SearXNG Auto Hit",
                        "url": "https://example.org/searxng-auto",
                        "content": "Safe SearXNG result"
                    }]
                })
                .to_string();
                (200, "application/json".into(), resp, vec![])
            });
        let creds_paid = Arc::new(
            InMemoryWebCredentialResolver::new()
                .with_secret("web.search.tavily", "t-key")
                .with_secret("web.search.brave", "b-key")
                .with_secret("web.search.exa", "e-key"),
        );
        let cfg_auto_searx = WebPluginConfig::new()
            .with_credentials(creds_paid)
            .with_search_config(WebSearchConfig {
                provider: WebSearchProviderKind::Auto,
                endpoint_override: Some(format!("{searx_base}/searxng")),
                test_tavily_endpoint: Some(format!("{base_url}/rate-limited")),
                test_brave_endpoint: Some(format!("{base_url}/rate-limited")),
                ..WebSearchConfig::default()
            })
            .with_loopback_allowed_for_tests();
        let out_searx = execute_tool_request(
            &cfg_auto_searx,
            &AgentToolExecuteRequest {
                call_id: None,
                name: WEB_SEARCH_TOOL_NAME.into(),
                input: json!({ "query": "rust" }),
                session_id: None,
                approval: None,
                context: None,
                permission_mode: AgentPermissionMode::Ask,
            },
        )
        .expect("auto mode falls through to searxng safely");
        assert_eq!(out_searx["provider"], "searxng");
        assert_eq!(out_searx["results"][0]["title"], "SearXNG Auto Hit");
        searx_stop.store(true, Ordering::Release);
        let _ = searx_handle.join();

        // Explicit SearXNG respects caller's strict SsrfPolicy (rejects loopback)
        let strict_searx_err = search_web(
            &WebSearchRequest {
                query: "rust".into(),
                max_results: None,
                provider: Some(WebSearchProviderKind::Searxng),
            },
            &WebSearchConfig {
                provider: WebSearchProviderKind::Searxng,
                endpoint_override: Some(format!("{base_url}/searxng")),
                ..WebSearchConfig::default()
            },
            &InMemoryWebCredentialResolver::new(),
            SsrfPolicy::strict(),
        )
        .unwrap_err();
        assert_eq!(strict_searx_err.code(), "web.ssrf_blocked");

        // 2. Auto mode falls through on 429 -> DDG HTML error -> DDG Lite (before Wikipedia!)
        let creds_429 = Arc::new(
            InMemoryWebCredentialResolver::new()
                .with_secret("web.search.tavily", "t-key")
                .with_secret("web.search.brave", "b-key"),
        );
        let cfg_fallthrough = WebPluginConfig::new()
            .with_credentials(creds_429)
            .with_search_config(WebSearchConfig {
                provider: WebSearchProviderKind::Auto,
                test_tavily_endpoint: Some(format!("{base_url}/rate-limited")),
                test_brave_endpoint: Some(format!("{base_url}/rate-limited")),
                test_fallback_ddg_endpoint: Some(format!("{base_url}/ddg-err")),
                test_fallback_ddg_lite_endpoint: Some(format!("{base_url}/ddg-lite")),
                test_fallback_wiki_endpoint: Some(format!("{base_url}/wiki")),
                ..WebSearchConfig::default()
            })
            .with_loopback_allowed_for_tests();
        let out_lite = execute_tool_request(
            &cfg_fallthrough,
            &AgentToolExecuteRequest {
                call_id: None,
                name: WEB_SEARCH_TOOL_NAME.into(),
                input: json!({ "query": "rust" }),
                session_id: None,
                approval: None,
                context: None,
                permission_mode: AgentPermissionMode::Ask,
            },
        )
        .expect("auto falls through 429 -> ddg lite");
        assert_eq!(out_lite["provider"], "duckduckgo");
        assert_eq!(out_lite["results"][0]["title"], "Lite Rust Guide");
        assert_eq!(
            out_lite["citations"][0]["url"],
            "https://lite.example.org/rust"
        );

        // 3. web_fetch attaches structured citations
        let fetched = execute_tool_request(
            &cfg_fallthrough,
            &AgentToolExecuteRequest {
                call_id: None,
                name: WEB_FETCH_TOOL_NAME.into(),
                input: json!({ "url": format!("{base_url}/article") }),
                session_id: None,
                approval: None,
                context: None,
                permission_mode: AgentPermissionMode::Ask,
            },
        )
        .expect("web_fetch succeeds");
        assert_eq!(fetched["citations"][0]["title"], "Fetched Article");
        assert_eq!(
            fetched["citations"][0]["url"],
            format!("{base_url}/article")
        );
        assert!(
            fetched["citations"][0]["snippet"]
                .as_str()
                .unwrap()
                .contains("Structured citation content")
        );

        stop.store(true, Ordering::Release);
        let _ = handle.join();
    }

    #[test]
    fn ddg_parser_ignores_style_script_and_picks_earliest_closing_snippet_tag() {
        let html = r#"
        <html>
        <head>
          <style>.result__a { color: blue; } .result__snippet { font-size: 12px; }</style>
          <script>const x = "result__a";</script>
        </head>
        <body>
          <nav><a href="/home">Nav</a></nav>
          <article class="result__a">Fake non-anchor</article>
          <div class="result">
            <a class="result__a" href="https://example.com/one">First Result</a>
            <div class="result__snippet">Snippet inside div</div>
            <a class="other" href="https://example.com/other">Trailing link</a>
          </div>
          <div class="result">
            <a class="result__a" href="https://example.com/two">Second Result</a>
            <p class="result__snippet">Paragraph snippet</p>
            <span>Noise</span>
          </div>
        </body>
        </html>"#;
        let hits = parse_duckduckgo_html(html, 5);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "First Result");
        assert_eq!(hits[0].url, "https://example.com/one");
        assert_eq!(hits[0].snippet, "Snippet inside div");
        assert_eq!(hits[1].title, "Second Result");
        assert_eq!(hits[1].url, "https://example.com/two");
        assert_eq!(hits[1].snippet, "Paragraph snippet");
    }
}
