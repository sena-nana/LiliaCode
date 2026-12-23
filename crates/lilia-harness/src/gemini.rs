//! Native Gemini protocol (`google.generative-language`, `generateContent`).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mutsuki_agent_adapter_api::{
    CredentialBroker, MAX_INLINE_MEDIA_BYTES, MAX_INLINE_TEXT_DOCUMENT_BYTES, ModelAdapterFuture,
    ModelProtocolAdapter, ModelStreamFuture, ModelStreamSink, decode_utf8_document_text,
    encode_base64, is_text_document_mime, read_resource_bytes,
};
use mutsuki_agent_contracts::{
    AgentContentPart, AgentMessage, AgentModelGenerateResult, AgentModelStopReason, AgentRole,
    AgentToolCall, AgentUsage, ModelCapability, ModelGenerateRequest,
    ModelProtocolAdapterDescriptor, ModelStreamEvent, ProtocolError, ProtocolErrorClass,
    ProviderInstanceDescriptor, is_trailing_context_message,
};
use reqwest::{Client, Response, StatusCode, Url};
use serde_json::{Map, Value, json};

pub const GEMINI_ADAPTER_ID: &str = "lilia-gemini";
pub const GEMINI_PROTOCOL: &str = "google.generative-language";
const RUNNER_ID: &str = "lilia.adapter.gemini.runner";
const DEFAULT_IDLE_TIMEOUT_MS: u64 = 180_000;
const DEFAULT_MAX_RETRIES: u64 = 2;
const RETRY_BASE_DELAY_MS: u64 = 500;
const MAX_ERROR_BODY_CHARS: usize = 600;
const MAX_SSE_BUFFER_BYTES: usize = 16 * 1024 * 1024;
const MAX_TRACKED_SIGNATURES: usize = 4_096;
/// Documented placeholder accepted for tool calls whose original signature is unavailable.
const SIGNATURE_PLACEHOLDER: &str = "skip_thought_signature_validator";

/// Thought signatures keyed by tool call id; Gemini requires them back on later requests.
#[derive(Default)]
struct SignatureCache {
    by_call: HashMap<String, String>,
    order: VecDeque<String>,
}

impl SignatureCache {
    fn insert(&mut self, call_id: String, signature: String) {
        if self.by_call.insert(call_id.clone(), signature).is_none() {
            self.order.push_back(call_id);
        }
        while self.order.len() > MAX_TRACKED_SIGNATURES {
            if let Some(oldest) = self.order.pop_front() {
                self.by_call.remove(&oldest);
            }
        }
    }
}

#[derive(Clone)]
pub struct GeminiAdapter {
    descriptor: ModelProtocolAdapterDescriptor,
    credentials: Arc<dyn CredentialBroker>,
    client: Client,
    signatures: Arc<Mutex<SignatureCache>>,
}

impl GeminiAdapter {
    pub fn new(credentials: Arc<dyn CredentialBroker>) -> Result<Self, ProtocolError> {
        mutsuki_agent_sdk::ensure_http_crypto_provider();
        Ok(Self {
            descriptor: Self::default_descriptor(),
            credentials,
            client: Client::builder()
                .build()
                .map_err(|err| transport_error(&err))?,
            signatures: Arc::default(),
        })
    }

    pub fn default_descriptor() -> ModelProtocolAdapterDescriptor {
        ModelProtocolAdapterDescriptor {
            adapter_id: GEMINI_ADAPTER_ID.into(),
            protocol: GEMINI_PROTOCOL.into(),
            version: "1".into(),
            runner_id: RUNNER_ID.into(),
            capability: ModelCapability {
                context_window: 1_000_000,
                images: true,
                tools: true,
                structured_output: true,
                reasoning: true,
                ..ModelCapability::default()
            },
        }
    }

    async fn send(
        &self,
        provider: &ProviderInstanceDescriptor,
        request: ModelGenerateRequest,
        stream: bool,
    ) -> Result<Response, ProtocolError> {
        let url = request_url(provider, &request.request.model, stream)?;
        let credential = self
            .credentials
            .resolve(provider.credential.clone())
            .await?;
        let payload = self.payload(request)?;
        let idle = idle_timeout(provider);
        let retries = compat_u64(provider, "max_retries", DEFAULT_MAX_RETRIES).min(5);
        let mut attempt = 0;
        loop {
            let mut builder = self
                .client
                .post(url.clone())
                .header("x-goog-api-key", credential.expose_secret());
            for (key, value) in &provider.headers {
                builder = builder.header(key, value);
            }
            let failure = match tokio::time::timeout(idle, builder.json(&payload).send()).await {
                Err(_) => timeout_error(),
                Ok(Err(err)) => transport_error(&err),
                Ok(Ok(response)) if response.status().is_success() => return Ok(response),
                Ok(Ok(response)) => http_error(response).await,
            };
            let retryable = matches!(
                failure.class,
                ProtocolErrorClass::Retryable | ProtocolErrorClass::RateLimited
            );
            if !retryable || attempt >= retries {
                return Err(failure);
            }
            let delay = failure
                .retry_after_ms
                .unwrap_or(RETRY_BASE_DELAY_MS << attempt)
                .min(30_000);
            tokio::time::sleep(Duration::from_millis(delay)).await;
            attempt += 1;
        }
    }

    fn payload(&self, value: ModelGenerateRequest) -> Result<Value, ProtocolError> {
        let mut system = Vec::new();
        let mut contents: Vec<Value> = Vec::new();
        for message in &value.request.messages {
            match message.role {
                AgentRole::System if !is_trailing_context_message(message) => {
                    system.push(json!({ "text": message.content }));
                }
                AgentRole::System | AgentRole::User => {
                    push_parts(&mut contents, "user", user_parts(message)?);
                }
                AgentRole::Assistant => {
                    push_parts(&mut contents, "model", self.assistant_parts(message));
                }
                AgentRole::Tool => {
                    push_parts(&mut contents, "user", vec![tool_result_part(message)]);
                }
            }
        }

        let mut config = Map::new();
        if let Some(temperature) = value.request.temperature {
            config.insert("temperature".into(), json!(temperature));
        }
        if let Some(limit) = value.request.max_output_tokens {
            config.insert("maxOutputTokens".into(), json!(limit));
        }
        let budget = value
            .request
            .metadata
            .as_ref()
            .and_then(|meta| meta.get("thinking_budget_tokens"))
            .and_then(Value::as_u64);
        if let Some(thinking) =
            thinking_config(&value.request.model, value.reasoning.as_ref(), budget)
        {
            config.insert("thinkingConfig".into(), thinking);
        }

        let mut payload = Map::from_iter([("contents".to_owned(), Value::Array(contents))]);
        if !system.is_empty() {
            payload.insert("systemInstruction".into(), json!({ "parts": system }));
        }
        if !value.tools.is_empty() {
            let declarations: Vec<Value> = value
                .tools
                .iter()
                .map(|tool| {
                    let mut declaration = json!({
                        "name": tool.name,
                        "description": tool.description,
                    });
                    if tool
                        .input_schema
                        .get("properties")
                        .and_then(Value::as_object)
                        .is_some_and(|props| !props.is_empty())
                    {
                        declaration["parametersJsonSchema"] = tool.input_schema.clone();
                    }
                    declaration
                })
                .collect();
            payload.insert(
                "tools".into(),
                json!([{ "functionDeclarations": declarations }]),
            );
        }
        if !config.is_empty() {
            payload.insert("generationConfig".into(), Value::Object(config));
        }
        Ok(Value::Object(payload))
    }

    fn assistant_parts(&self, message: &AgentMessage) -> Vec<Value> {
        let mut parts = Vec::new();
        if !message.content.is_empty() {
            parts.push(json!({ "text": message.content }));
        }
        let calls = message
            .metadata
            .as_ref()
            .and_then(|meta| meta.get("tool_calls"))
            .and_then(|calls| serde_json::from_value::<Vec<AgentToolCall>>(calls.clone()).ok())
            .unwrap_or_default();
        let signatures = self.signatures.lock().ok();
        for (index, call) in calls.into_iter().enumerate() {
            let mut part = json!({
                "functionCall": { "name": call.name, "args": object_or_empty(call.input) }
            });
            let known = signatures
                .as_ref()
                .and_then(|cache| cache.by_call.get(&call.call_id).cloned());
            // Only the first call of a parallel batch carries a signature.
            if let Some(signature) =
                known.or_else(|| (index == 0).then(|| SIGNATURE_PLACEHOLDER.to_owned()))
            {
                part["thoughtSignature"] = Value::String(signature);
            }
            parts.push(part);
        }
        parts
    }

    fn remember_signatures(&self, accumulator: &mut ResponseAccumulator) {
        if let Ok(mut cache) = self.signatures.lock() {
            for (call_id, signature) in accumulator.signatures.drain(..) {
                cache.insert(call_id, signature);
            }
        }
    }

    async fn stream_request(
        &self,
        provider: ProviderInstanceDescriptor,
        request: ModelGenerateRequest,
        sink: ModelStreamSink,
    ) -> Result<AgentModelGenerateResult, ProtocolError> {
        let idle = idle_timeout(&provider);
        let mut response = self.send(&provider, request, true).await?;
        let mut accumulator = ResponseAccumulator::default();
        let mut buffer = Vec::<u8>::new();
        loop {
            let chunk = tokio::time::timeout(idle, response.chunk())
                .await
                .map_err(|_| timeout_error())?
                .map_err(|err| transport_error(&err))?;
            let Some(chunk) = chunk else { break };
            buffer.extend_from_slice(&chunk);
            while let Some(end) = buffer.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = buffer.drain(..=end).collect();
                accumulator.push_sse_line(&line, Some(&sink))?;
            }
            if buffer.len() > MAX_SSE_BUFFER_BYTES {
                return Err(protocol_error("streamed event exceeds the size limit"));
            }
        }
        accumulator.push_sse_line(&buffer, Some(&sink))?;
        self.remember_signatures(&mut accumulator);
        let result = accumulator.finish()?;
        sink(ModelStreamEvent::Usage {
            sequence: accumulator.sequence + 1,
            value: result.usage.clone(),
        });
        Ok(result)
    }
}

impl ModelProtocolAdapter for GeminiAdapter {
    fn descriptor(&self) -> &ModelProtocolAdapterDescriptor {
        &self.descriptor
    }

    fn generate(
        &self,
        provider: ProviderInstanceDescriptor,
        request: ModelGenerateRequest,
    ) -> ModelAdapterFuture {
        let adapter = self.clone();
        Box::pin(async move {
            let idle = idle_timeout(&provider);
            let response = adapter.send(&provider, request, false).await?;
            let body: Value = tokio::time::timeout(idle, response.json())
                .await
                .map_err(|_| timeout_error())?
                .map_err(|err| transport_error(&err))?;
            let mut accumulator = ResponseAccumulator::default();
            accumulator.push(&body, None)?;
            adapter.remember_signatures(&mut accumulator);
            accumulator.finish()
        })
    }

    fn stream(
        &self,
        provider: ProviderInstanceDescriptor,
        request: ModelGenerateRequest,
    ) -> ModelStreamFuture {
        let adapter = self.clone();
        Box::pin(async move {
            let events = Arc::new(Mutex::new(Vec::new()));
            let collector = Arc::clone(&events);
            let sink: ModelStreamSink = Arc::new(move |event| {
                if let Ok(mut guard) = collector.lock() {
                    guard.push(event);
                }
            });
            adapter.stream_request(provider, request, sink).await?;
            Ok(events.lock().map(|guard| guard.clone()).unwrap_or_default())
        })
    }

    fn stream_with_sink(
        &self,
        provider: ProviderInstanceDescriptor,
        request: ModelGenerateRequest,
        sink: ModelStreamSink,
    ) -> ModelAdapterFuture {
        let adapter = self.clone();
        Box::pin(async move { adapter.stream_request(provider, request, sink).await })
    }
}

#[derive(Default)]
struct ResponseAccumulator {
    sequence: u64,
    text: String,
    reasoning: String,
    tool_calls: Vec<AgentToolCall>,
    signatures: Vec<(String, String)>,
    finish_reason: Option<String>,
    block_reason: Option<String>,
    usage: AgentUsage,
}

impl ResponseAccumulator {
    fn push_sse_line(
        &mut self,
        line: &[u8],
        sink: Option<&ModelStreamSink>,
    ) -> Result<(), ProtocolError> {
        let line = String::from_utf8_lossy(line);
        let Some(data) = line.trim().strip_prefix("data:").map(str::trim) else {
            return Ok(());
        };
        if data.is_empty() || data == "[DONE]" {
            return Ok(());
        }
        let event: Value = serde_json::from_str(data)
            .map_err(|_| protocol_error("streamed event is not valid JSON"))?;
        self.push(&event, sink)
    }

    fn push(&mut self, body: &Value, sink: Option<&ModelStreamSink>) -> Result<(), ProtocolError> {
        if let Some(err) = body.get("error") {
            return Err(error_from_body(None, err, None));
        }
        if let Some(reason) = body
            .pointer("/promptFeedback/blockReason")
            .and_then(Value::as_str)
        {
            self.block_reason = Some(reason.to_owned());
        }
        if let Some(usage) = body.get("usageMetadata") {
            self.usage = parse_usage(usage);
        }
        let Some(candidate) = body.pointer("/candidates/0") else {
            return Ok(());
        };
        if let Some(reason) = candidate.get("finishReason").and_then(Value::as_str) {
            self.finish_reason = Some(reason.to_owned());
        }
        let parts = candidate
            .pointer("/content/parts")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        for part in parts {
            if let Some(call) = part.get("functionCall") {
                let name = call.get("name").and_then(Value::as_str).unwrap_or_default();
                if name.is_empty() {
                    return Err(protocol_error("function call is missing a name"));
                }
                let call_id = format!("call_{}", uuid::Uuid::new_v4().simple());
                if let Some(signature) = part.get("thoughtSignature").and_then(Value::as_str) {
                    self.signatures
                        .push((call_id.clone(), signature.to_owned()));
                }
                self.tool_calls.push(AgentToolCall {
                    call_id,
                    name: name.to_owned(),
                    input: object_or_empty(call.get("args").cloned().unwrap_or_default()),
                });
                continue;
            }
            let Some(text) = part
                .get("text")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
            else {
                continue;
            };
            self.sequence += 1;
            let is_thought = part.get("thought").and_then(Value::as_bool) == Some(true);
            let event = if is_thought {
                self.reasoning.push_str(text);
                ModelStreamEvent::ReasoningDelta {
                    sequence: self.sequence,
                    text: text.to_owned(),
                }
            } else {
                self.text.push_str(text);
                ModelStreamEvent::MessageDelta {
                    sequence: self.sequence,
                    text: text.to_owned(),
                }
            };
            if let Some(sink) = sink {
                sink(event);
            }
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<AgentModelGenerateResult, ProtocolError> {
        if self.text.is_empty() && self.tool_calls.is_empty() && self.reasoning.is_empty() {
            return Err(match (&self.block_reason, &self.finish_reason) {
                (Some(reason), _) => ProtocolError {
                    code: "agent.adapter.content_filtered".into(),
                    class: ProtocolErrorClass::NonRetryable,
                    message: format!("Gemini blocked the request: {reason}"),
                    retry_after_ms: None,
                },
                (None, reason) => ProtocolError {
                    code: "agent.adapter.empty_response".into(),
                    class: ProtocolErrorClass::Retryable,
                    message: format!(
                        "Gemini returned no content ({})",
                        reason.as_deref().unwrap_or("no finish reason")
                    ),
                    retry_after_ms: None,
                },
            });
        }
        let stop_reason = if self.tool_calls.is_empty() {
            match self.finish_reason.as_deref() {
                Some("STOP") | None => AgentModelStopReason::Stop,
                Some("MAX_TOKENS") => AgentModelStopReason::Length,
                Some(
                    "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII"
                    | "IMAGE_SAFETY",
                ) => AgentModelStopReason::ContentFilter,
                Some(_) => AgentModelStopReason::Other,
            }
        } else {
            AgentModelStopReason::ToolCalls
        };
        Ok(AgentModelGenerateResult {
            message: AgentMessage::assistant(std::mem::take(&mut self.text)),
            reasoning: Some(std::mem::take(&mut self.reasoning)).filter(|text| !text.is_empty()),
            stop_reason,
            tool_calls: std::mem::take(&mut self.tool_calls),
            usage: self.usage.clone(),
            cost_microunits: 0,
            raw: None,
            output_resource: None,
        })
    }
}

fn push_parts(contents: &mut Vec<Value>, role: &str, parts: Vec<Value>) {
    if parts.is_empty() {
        return;
    }
    if let Some(last) = contents.last_mut()
        && last.get("role").and_then(Value::as_str) == Some(role)
        && let Some(existing) = last.get_mut("parts").and_then(Value::as_array_mut)
    {
        existing.extend(parts);
        return;
    }
    contents.push(json!({ "role": role, "parts": parts }));
}

fn user_parts(message: &AgentMessage) -> Result<Vec<Value>, ProtocolError> {
    let mut parts = Vec::new();
    if !message.content.is_empty() {
        parts.push(json!({ "text": message.content }));
    }
    for part in &message.parts {
        let (resource, mime_type) = match part {
            AgentContentPart::Text { text } => {
                parts.push(json!({ "text": text }));
                continue;
            }
            AgentContentPart::RemoteUrl { url, mime_type } => {
                parts.push(json!({ "fileData": { "fileUri": url, "mimeType": mime_type } }));
                continue;
            }
            AgentContentPart::Document {
                resource,
                mime_type,
                filename,
                ..
            } if is_text_document_mime(mime_type) => {
                if let Some(text) =
                    decode_utf8_document_text(resource, MAX_INLINE_TEXT_DOCUMENT_BYTES)?
                {
                    let name = filename.as_deref().unwrap_or("document");
                    parts.push(json!({
                        "text": format!("<document name=\"{name}\">\n{text}\n</document>")
                    }));
                }
                continue;
            }
            AgentContentPart::Image {
                resource,
                mime_type,
                ..
            }
            | AgentContentPart::Audio {
                resource,
                mime_type,
                ..
            }
            | AgentContentPart::Document {
                resource,
                mime_type,
                ..
            } => (resource, mime_type),
        };
        if let Some(bytes) = read_resource_bytes(resource, MAX_INLINE_MEDIA_BYTES)? {
            parts.push(json!({
                "inlineData": { "mimeType": mime_type, "data": encode_base64(&bytes) }
            }));
        }
    }
    Ok(parts)
}

fn tool_result_part(message: &AgentMessage) -> Value {
    let is_error = message
        .metadata
        .as_ref()
        .and_then(|meta| meta.get("is_error"))
        .and_then(Value::as_bool)
        == Some(true);
    let output = serde_json::from_str::<Value>(&message.content)
        .unwrap_or_else(|_| Value::String(message.content.clone()));
    let key = if is_error { "error" } else { "output" };
    json!({
        "functionResponse": {
            "name": message.name.as_deref().unwrap_or("tool"),
            "response": { key: output },
        }
    })
}

/// Gemini 3 takes a thinking level; earlier families take a token budget.
fn thinking_config(model: &str, reasoning: Option<&Value>, budget: Option<u64>) -> Option<Value> {
    let model = model.to_ascii_lowercase();
    let effort = reasoning
        .and_then(|value| {
            value
                .as_str()
                .or_else(|| value.get("effort").and_then(Value::as_str))
        })
        .map(str::to_ascii_lowercase);
    if model.contains("gemini-3") {
        let level = effort.as_deref().map(|effort| match effort {
            "low" | "minimal" => "low",
            _ => "high",
        });
        let mut config = json!({ "includeThoughts": true });
        if let Some(level) = level {
            config["thinkingLevel"] = json!(level);
        }
        return Some(config);
    }
    if !model.contains("gemini-2.5") {
        return None;
    }
    let budget = budget.or(match effort.as_deref() {
        Some("low" | "minimal") => Some(1_024),
        Some("medium") => Some(8_192),
        Some(_) => Some(24_576),
        None => None,
    });
    let mut config = json!({ "includeThoughts": true });
    if let Some(budget) = budget {
        config["thinkingBudget"] = json!(budget);
    }
    Some(config)
}

fn parse_usage(usage: &Value) -> AgentUsage {
    let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or_default();
    let input = count("promptTokenCount").saturating_add(count("toolUsePromptTokenCount"));
    let output = count("candidatesTokenCount").saturating_add(count("thoughtsTokenCount"));
    AgentUsage {
        input_tokens: input,
        output_tokens: output,
        total_tokens: input.saturating_add(output),
        cache_read_tokens: count("cachedContentTokenCount"),
        cache_creation_tokens: 0,
    }
}

fn object_or_empty(value: Value) -> Value {
    if value.is_object() { value } else { json!({}) }
}

fn compat_u64(provider: &ProviderInstanceDescriptor, key: &str, fallback: u64) -> u64 {
    provider
        .compatibility
        .get(key)
        .and_then(Value::as_u64)
        .unwrap_or(fallback)
}

fn idle_timeout(provider: &ProviderInstanceDescriptor) -> Duration {
    Duration::from_millis(compat_u64(provider, "timeout_ms", DEFAULT_IDLE_TIMEOUT_MS).max(1))
}

fn request_url(
    provider: &ProviderInstanceDescriptor,
    model: &str,
    stream: bool,
) -> Result<Url, ProtocolError> {
    let invalid = |message: &str| ProtocolError {
        code: "agent.adapter.invalid_endpoint".into(),
        class: ProtocolErrorClass::NonRetryable,
        message: message.to_owned(),
        retry_after_ms: None,
    };
    let mut url =
        Url::parse(&provider.endpoint).map_err(|_| invalid("provider endpoint is invalid"))?;
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if url.scheme() != "https" && !loopback {
        return Err(invalid("provider endpoint must use https"));
    }
    let model = model.trim().trim_start_matches("models/");
    if model.is_empty() {
        return Err(invalid("model is required"));
    }
    let method = if stream {
        "streamGenerateContent"
    } else {
        "generateContent"
    };
    url.path_segments_mut()
        .map_err(|()| invalid("provider endpoint is invalid"))?
        .pop_if_empty()
        .push("models")
        .push(&format!("{model}:{method}"));
    if stream {
        url.query_pairs_mut().append_pair("alt", "sse");
    }
    Ok(url)
}

async fn http_error(response: Response) -> ProtocolError {
    let status = response.status();
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(|seconds| seconds.saturating_mul(1_000));
    let body: Value = response.json().await.unwrap_or_default();
    let error = body
        .get("error")
        .or_else(|| body.pointer("/0/error"))
        .cloned()
        .unwrap_or_default();
    error_from_body(Some(status), &error, retry_after)
}

fn error_from_body(
    status: Option<StatusCode>,
    error: &Value,
    retry_after_ms: Option<u64>,
) -> ProtocolError {
    let code = status
        .map(|status| status.as_u16())
        .or_else(|| {
            error
                .get("code")
                .and_then(Value::as_u64)
                .and_then(|code| u16::try_from(code).ok())
        })
        .unwrap_or(500);
    let (name, class) = match code {
        401 | 403 => (
            "agent.adapter.authentication",
            ProtocolErrorClass::Authentication,
        ),
        408 | 504 => ("agent.adapter.timeout", ProtocolErrorClass::Timeout),
        429 => (
            "agent.adapter.rate_limited",
            ProtocolErrorClass::RateLimited,
        ),
        500..=599 => ("agent.adapter.http_error", ProtocolErrorClass::Retryable),
        _ => ("agent.adapter.http_error", ProtocolErrorClass::NonRetryable),
    };
    let detail: String = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("request failed")
        .chars()
        .take(MAX_ERROR_BODY_CHARS)
        .collect();
    ProtocolError {
        code: name.into(),
        class,
        message: format!("Gemini returned HTTP {code}: {detail}"),
        retry_after_ms,
    }
}

fn protocol_error(message: &str) -> ProtocolError {
    ProtocolError {
        code: "agent.adapter.invalid_response".into(),
        class: ProtocolErrorClass::Protocol,
        message: message.to_owned(),
        retry_after_ms: None,
    }
}

fn timeout_error() -> ProtocolError {
    ProtocolError {
        code: "agent.adapter.timeout".into(),
        class: ProtocolErrorClass::Timeout,
        message: "Gemini did not respond in time".into(),
        retry_after_ms: None,
    }
}

fn transport_error(err: &reqwest::Error) -> ProtocolError {
    if err.is_timeout() {
        return timeout_error();
    }
    ProtocolError {
        code: "agent.adapter.transport".into(),
        class: ProtocolErrorClass::Retryable,
        message: format!(
            "Gemini transport failed: {}",
            err.to_string()
                .split(" for url")
                .next()
                .unwrap_or("connection error")
        ),
        retry_after_ms: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mutsuki_agent_adapter_api::{CredentialFuture, CredentialValue};
    use mutsuki_agent_contracts::{AgentModelGenerateRequest, AgentToolDescriptor, CredentialRef};
    use std::collections::BTreeMap;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    struct StaticBroker;

    impl CredentialBroker for StaticBroker {
        fn resolve(&self, _credential: CredentialRef) -> CredentialFuture {
            Box::pin(async { CredentialValue::new("test-key") })
        }
    }

    fn provider(endpoint: String) -> ProviderInstanceDescriptor {
        ProviderInstanceDescriptor {
            provider_id: "gemini".into(),
            adapter_id: GEMINI_ADAPTER_ID.into(),
            endpoint,
            credential: CredentialRef {
                credential_id: "gemini".into(),
                revision: 1,
            },
            models: BTreeMap::new(),
            headers: BTreeMap::new(),
            compatibility: BTreeMap::from([("max_retries".into(), json!(1))]),
            remote_execution_allowed: false,
        }
    }

    fn request(messages: Vec<AgentMessage>) -> ModelGenerateRequest {
        let mut tool = AgentToolDescriptor::new("terminal.exec", "test@1", "run");
        tool.input_schema =
            json!({"type": "object", "properties": {"program": {"type": "string"}}});
        ModelGenerateRequest {
            request: AgentModelGenerateRequest::new("gemini-2.5-flash", messages),
            tools: vec![tool],
            structured_output: None,
            reasoning: Some(json!("low")),
        }
    }

    /// Serves canned HTTP responses in order and returns the captured requests.
    fn serve(responses: Vec<String>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let endpoint = format!("http://{}/v1beta", listener.local_addr().expect("addr"));
        let handle = std::thread::spawn(move || {
            responses
                .into_iter()
                .map(|response| {
                    let (mut socket, _) = listener.accept().expect("accept");
                    let mut raw = Vec::new();
                    let mut chunk = [0u8; 4096];
                    loop {
                        let read = socket.read(&mut chunk).expect("read");
                        raw.extend_from_slice(&chunk[..read]);
                        let text = String::from_utf8_lossy(&raw).into_owned();
                        if let Some((head, body)) = text.split_once("\r\n\r\n") {
                            let length = head
                                .lines()
                                .find_map(|line| {
                                    line.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|value| value.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if body.len() >= length {
                                break;
                            }
                        }
                        if read == 0 {
                            break;
                        }
                    }
                    socket.write_all(response.as_bytes()).expect("write");
                    String::from_utf8_lossy(&raw).into_owned()
                })
                .collect()
        });
        (endpoint, handle)
    }

    fn http(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn streams_text_and_returns_thought_signatures_on_the_next_request() {
        let sse = concat!(
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"plan\",\"thought\":true},{\"text\":\"Hi\"}]}}]}\n\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"terminal.exec\",\"args\":{\"program\":\"ls\"}},\"thoughtSignature\":\"sig-1\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":10,\"candidatesTokenCount\":4,\"thoughtsTokenCount\":3,\"cachedContentTokenCount\":6}}\n\n"
        );
        let done =
            r#"{"candidates":[{"content":{"parts":[{"text":"done"}]},"finishReason":"STOP"}]}"#;
        let (endpoint, server) = serve(vec![
            http(
                "503 Unavailable",
                r#"{"error":{"code":503,"message":"busy"}}"#,
            ),
            http("200 OK", sse),
            http("200 OK", done),
        ]);
        let adapter = GeminiAdapter::new(Arc::new(StaticBroker)).expect("adapter");
        let events = Arc::new(Mutex::new(Vec::new()));
        let collector = Arc::clone(&events);
        let first = adapter
            .stream_with_sink(
                provider(endpoint.clone()),
                request(vec![
                    AgentMessage::system("be brief"),
                    AgentMessage::user("list files"),
                ]),
                Arc::new(move |event| collector.lock().expect("lock").push(event)),
            )
            .await
            .expect("stream");
        assert_eq!(first.message.content, "Hi");
        assert_eq!(first.reasoning.as_deref(), Some("plan"));
        assert_eq!(first.stop_reason, AgentModelStopReason::ToolCalls);
        assert_eq!(first.usage.output_tokens, 7);
        assert_eq!(first.usage.cache_read_tokens, 6);
        assert!(events.lock().expect("lock").iter().any(
            |event| matches!(event, ModelStreamEvent::MessageDelta { text, .. } if text == "Hi")
        ));

        let mut assistant = AgentMessage::assistant("Hi");
        assistant.metadata = Some(json!({ "tool_calls": first.tool_calls }));
        let mut result = AgentMessage::user(r#"{"stdout":"a.txt"}"#);
        result.role = AgentRole::Tool;
        result.name = Some("terminal.exec".into());
        let second = adapter
            .generate(
                provider(endpoint),
                request(vec![AgentMessage::user("list files"), assistant, result]),
            )
            .await
            .expect("generate");
        assert_eq!(second.message.content, "done");

        let requests = server.join().expect("server");
        assert!(requests[1].contains("models/gemini-2.5-flash:streamGenerateContent?alt=sse"));
        assert!(
            requests[1]
                .to_ascii_lowercase()
                .contains("x-goog-api-key: test-key")
        );
        let body: Value = serde_json::from_str(requests[2].split_once("\r\n\r\n").expect("body").1)
            .expect("json");
        assert_eq!(body["contents"][1]["parts"][1]["thoughtSignature"], "sig-1");
        assert_eq!(
            body["contents"][2]["parts"][0]["functionResponse"]["response"]["output"]["stdout"],
            "a.txt"
        );
        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            1_024
        );
    }

    #[tokio::test]
    async fn authentication_failure_is_not_retried() {
        let (endpoint, server) = serve(vec![http(
            "403 Forbidden",
            r#"{"error":{"code":403,"message":"bad key"}}"#,
        )]);
        let adapter = GeminiAdapter::new(Arc::new(StaticBroker)).expect("adapter");
        let err = adapter
            .generate(provider(endpoint), request(vec![AgentMessage::user("hi")]))
            .await
            .expect_err("must fail");
        assert_eq!(err.class, ProtocolErrorClass::Authentication);
        assert_eq!(server.join().expect("server").len(), 1);
    }
}
