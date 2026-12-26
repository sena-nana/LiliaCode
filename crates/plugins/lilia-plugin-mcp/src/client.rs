use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::config::{McpCredentialResolver, McpServerConfig, McpTransportConfig};
use crate::error::McpError;
use crate::protocol::{
    MCP_PROTOCOL_VERSION, McpElicitationRequest, McpImplementation, McpInitializeResult,
    McpPromptDefinition, McpPromptListPage, McpResourceDefinition, McpResourceListPage,
    McpToolCallResult, McpToolDefinition, McpToolListPage,
};
use crate::transport::{
    ElicitationCallback, McpTransport, StdioTransport, StreamableHttpTransport,
    ToolsChangedCallback,
};

const MAX_PAGINATION_PAGES: usize = 64;

/// High-level MCP JSON-RPC 2.0 client supporting stdio and Streamable HTTP/SSE transports.
pub struct McpClient {
    server_name: String,
    transport: Box<dyn McpTransport>,
    default_timeout: Duration,
    initialize_result: Mutex<Option<McpInitializeResult>>,
}

impl McpClient {
    /// Connects to a configured MCP server, performs the `initialize` handshake, and sends
    /// `notifications/initialized`.
    pub fn connect(
        config: &McpServerConfig,
        credentials: Arc<dyn McpCredentialResolver>,
    ) -> Result<Self, McpError> {
        let client = Self::create_uninitialized(config, credentials)?;
        client.initialize()?;
        Ok(client)
    }

    /// Creates a transport-backed MCP client without sending `initialize` yet, allowing callers
    /// to register notification/elicitation callbacks before the handshake begins.
    pub fn create_uninitialized(
        config: &McpServerConfig,
        credentials: Arc<dyn McpCredentialResolver>,
    ) -> Result<Self, McpError> {
        if !config.enabled {
            return Err(McpError::ServerDisabled(config.name.clone()));
        }
        let timeout = Duration::from_millis(config.timeout_ms);
        let transport: Box<dyn McpTransport> = match &config.transport {
            McpTransportConfig::Stdio {
                command,
                args,
                env,
                cwd,
            } => Box::new(StdioTransport::spawn_named_with_credentials(
                Some(config.name.clone()),
                command,
                args,
                env,
                cwd.as_deref(),
                credentials.as_ref(),
            )?),
            McpTransportConfig::Http {
                url,
                headers,
                auth_credential_key,
                auth_header,
                auth_scheme,
            } => Box::new(
                StreamableHttpTransport::new(
                    url.clone(),
                    headers.clone(),
                    auth_credential_key.clone(),
                    auth_header.clone(),
                    auth_scheme.clone(),
                    credentials,
                )
                .with_server_name(config.name.clone())
                .with_oauth(config.oauth.clone())
                .with_legacy_sse(config.legacy_sse),
            ),
        };

        Ok(Self::from_transport(config.name.clone(), transport, timeout))
    }

    pub fn from_transport(
        server_name: impl Into<String>,
        transport: Box<dyn McpTransport>,
        default_timeout: Duration,
    ) -> Self {
        Self {
            server_name: server_name.into(),
            transport,
            default_timeout,
            initialize_result: Mutex::new(None),
        }
    }

    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    pub fn initialize_info(&self) -> Option<McpInitializeResult> {
        self.initialize_result
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
    }

    /// Runs the MCP `initialize` handshake followed by `notifications/initialized`.
    pub fn initialize(&self) -> Result<McpInitializeResult, McpError> {
        let params = json!({
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {
                "roots": { "listChanged": false },
                "elicitation": {},
            },
            "clientInfo": McpImplementation {
                name: "LiliaCode".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
            }
        });
        let value =
            self.transport
                .send_request("initialize", Some(params), self.default_timeout)?;
        let parsed: McpInitializeResult = serde_json::from_value(value).map_err(|err| {
            McpError::Protocol(format!("invalid MCP `initialize` response: {err}"))
        })?;
        self.transport
            .send_notification("notifications/initialized", Some(json!({})))?;
        if let Ok(mut guard) = self.initialize_result.lock() {
            *guard = Some(parsed.clone());
        }
        Ok(parsed)
    }

    fn send_request_with_reinit(
        &self,
        method: &str,
        params: Option<Value>,
    ) -> Result<Value, McpError> {
        match self
            .transport
            .send_request(method, params.clone(), self.default_timeout)
        {
            Ok(val) => Ok(val),
            Err(McpError::SessionExpired { .. }) => {
                self.initialize()?;
                self.transport
                    .send_request(method, params, self.default_timeout)
            }
            Err(err) => Err(err),
        }
    }

    /// Calls `tools/list` (following `nextCursor` pagination when present).
    pub fn list_tools(&self) -> Result<Vec<McpToolDefinition>, McpError> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGINATION_PAGES {
            let params = cursor.as_ref().map(|c| json!({ "cursor": c }));
            let value = self.send_request_with_reinit("tools/list", params)?;
            let page: McpToolListPage = serde_json::from_value(value).map_err(|err| {
                McpError::Protocol(format!("invalid MCP `tools/list` response: {err}"))
            })?;
            all.extend(page.tools);
            match page.next_cursor {
                Some(next) if !next.is_empty() => cursor = Some(next),
                _ => break,
            }
        }
        Ok(all)
    }

    /// Calls `tools/call` on the MCP server with the given tool name and JSON arguments.
    pub fn call_tool(&self, name: &str, arguments: Value) -> Result<McpToolCallResult, McpError> {
        let params = json!({
            "name": name,
            "arguments": arguments,
        });
        let value = self.send_request_with_reinit("tools/call", Some(params))?;
        serde_json::from_value(value)
            .map_err(|err| McpError::Protocol(format!("invalid MCP `tools/call` response: {err}")))
    }

    /// Calls `resources/list` (following `nextCursor` pagination when present).
    pub fn list_resources(&self) -> Result<Vec<McpResourceDefinition>, McpError> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGINATION_PAGES {
            let params = cursor.as_ref().map(|c| json!({ "cursor": c }));
            let value = self.send_request_with_reinit("resources/list", params)?;
            let page: McpResourceListPage = serde_json::from_value(value).map_err(|err| {
                McpError::Protocol(format!("invalid MCP `resources/list` response: {err}"))
            })?;
            all.extend(page.resources);
            match page.next_cursor {
                Some(next) if !next.is_empty() => cursor = Some(next),
                _ => break,
            }
        }
        Ok(all)
    }

    /// Calls `prompts/list` (following `nextCursor` pagination when present).
    pub fn list_prompts(&self) -> Result<Vec<McpPromptDefinition>, McpError> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGINATION_PAGES {
            let params = cursor.as_ref().map(|c| json!({ "cursor": c }));
            let value = self.send_request_with_reinit("prompts/list", params)?;
            let page: McpPromptListPage = serde_json::from_value(value).map_err(|err| {
                McpError::Protocol(format!("invalid MCP `prompts/list` response: {err}"))
            })?;
            all.extend(page.prompts);
            match page.next_cursor {
                Some(next) if !next.is_empty() => cursor = Some(next),
                _ => break,
            }
        }
        Ok(all)
    }

    /// Calls `resources/read` on the MCP server for `uri`.
    pub fn read_resource(&self, uri: &str) -> Result<Value, McpError> {
        let trimmed = uri.trim();
        if trimmed.is_empty() {
            return Err(McpError::Protocol(
                "MCP `resources/read` uri must not be empty".to_owned(),
            ));
        }
        self.send_request_with_reinit("resources/read", Some(json!({ "uri": trimmed })))
    }

    /// Calls `prompts/get` on the MCP server for `name` and optional JSON object `arguments`.
    pub fn get_prompt(&self, name: &str, arguments: Option<Value>) -> Result<Value, McpError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(McpError::Protocol(
                "MCP `prompts/get` name must not be empty".to_owned(),
            ));
        }
        let mut params = serde_json::Map::new();
        params.insert("name".to_owned(), Value::String(trimmed.to_owned()));
        if let Some(args) = arguments
            && !args.is_null()
        {
            if !args.is_object() {
                return Err(McpError::Protocol(
                    "MCP `prompts/get` arguments must be a JSON object".to_owned(),
                ));
            }
            params.insert("arguments".to_owned(), args);
        }
        self.send_request_with_reinit("prompts/get", Some(Value::Object(params)))
    }

    /// Returns up to `max_lines` recent stderr lines captured from the transport (stdio).
    pub fn stderr_tail(&self, max_lines: usize) -> Vec<String> {
        self.transport.stderr_tail(max_lines)
    }

    pub fn take_tools_list_changed(&self) -> bool {
        self.transport.take_tools_list_changed()
    }

    pub fn set_tools_changed_callback(&self, cb: ToolsChangedCallback) {
        self.transport.set_tools_changed_callback(cb);
    }

    pub fn drain_elicitations(&self) -> Vec<McpElicitationRequest> {
        self.transport.drain_elicitations()
    }

    pub fn pending_elicitations(&self) -> Vec<McpElicitationRequest> {
        self.transport.pending_elicitations()
    }

    pub fn set_elicitation_callback(&self, cb: ElicitationCallback) {
        self.transport.set_elicitation_callback(cb);
    }

    /// Sends a JSON-RPC response for a server-initiated `elicitation/create` request.
    pub fn respond_elicitation(
        &self,
        request_id: Value,
        action: &str,
        content: Option<Value>,
    ) -> Result<(), McpError> {
        let mut result = serde_json::Map::new();
        result.insert("action".to_owned(), Value::String(action.to_owned()));
        if let Some(body) = content {
            result.insert("content".to_owned(), body);
        }
        let request = self
            .transport
            .take_elicitation(&request_id)
            .ok_or(McpError::AlreadyAnswered)?;
        self.transport
            .send_response(request_id, Value::Object(result))
            .inspect_err(|_| self.transport.return_elicitation(request))
    }

    /// Returns `true` when the underlying transport (e.g. stdio child process) has closed/exited.
    pub fn is_closed(&self) -> bool {
        self.transport.is_closed()
    }

    /// Gracefully shuts down the underlying MCP transport.
    pub fn shutdown(&self) -> Result<(), McpError> {
        self.transport.shutdown()
    }
}
