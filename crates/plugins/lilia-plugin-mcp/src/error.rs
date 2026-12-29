use serde_json::Value;
use thiserror::Error;

/// Errors produced by MCP configuration, transport, protocol, or tool bridging.
#[derive(Debug, Error)]
pub enum McpError {
    #[error("invalid MCP configuration: {0}")]
    InvalidConfig(String),
    #[error("MCP server `{0}` not found")]
    ServerNotFound(String),
    #[error("MCP server `{0}` is disabled")]
    ServerDisabled(String),
    #[error("还没有允许运行 MCP 服务 `{0}` 的启动命令，点击“连接”后才会启动")]
    ServerNotAccepted(String),
    #[error("MCP 服务 `{0}` 的配置刚刚有改动，请核对后再试")]
    ServerChanged(String),
    #[error("没有找到 MCP 服务 `{0}` 的登录信息，请在设置中重新登录或填写")]
    SignInMissing(String),
    #[error("登录信息已失效，请在设置中重新登录")]
    SignInExpired,
    #[error("登录服务暂时不可用，请稍后再试")]
    SignInUnavailable,
    #[error("{what}现在位于 {address}，请在设置中改用这个地址")]
    Moved { what: &'static str, address: String },
    #[error("服务要求把消息发送到另一个地址 {0}，已停止连接")]
    EndpointElsewhere(String),
    #[error("不能连接 {0}，这类地址只供设备和云主机内部使用")]
    AddressRefused(String),
    #[error(
        "服务给出的登录地址 {0} 没有加密，因此没有自动使用。如果信任这个地址，可以在该服务的设置中填写 OAuth 授权地址和令牌地址"
    )]
    NotEncrypted(String),
    #[error("这个请求已经处理过了")]
    AlreadyAnswered,
    #[error("MCP server `{0}` is not connected")]
    ServerNotConnected(String),
    #[error("MCP HTTP session expired (status {status}): {message}")]
    SessionExpired { status: u16, message: String },
    #[error("MCP transport error: {0}")]
    Transport(String),
    #[error("MCP operation `{operation}` timed out after {timeout_ms}ms")]
    Timeout { operation: String, timeout_ms: u64 },
    #[error("MCP JSON-RPC error {code}: {message}")]
    JsonRpc {
        code: i64,
        message: String,
        data: Option<Value>,
    },
    #[error("MCP protocol error: {0}")]
    Protocol(String),
    #[error("MCP credential error: {0}")]
    Credential(String),
    #[error("MCP child process exited unexpectedly (code={code:?}): {stderr}")]
    ProcessExited { code: Option<i32>, stderr: String },
    #[error("MCP I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("MCP JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

impl McpError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidConfig(_) => "mcp.invalid_config",
            Self::ServerNotFound(_) => "mcp.server_not_found",
            Self::ServerDisabled(_) => "mcp.server_disabled",
            Self::ServerNotAccepted(_) => "mcp.server_not_accepted",
            Self::ServerChanged(_) => "mcp.server_changed",
            Self::SignInMissing(_) => "mcp.sign_in_missing",
            Self::SignInExpired => "mcp.sign_in_expired",
            Self::SignInUnavailable => "mcp.sign_in_unavailable",
            Self::Moved { .. } => "mcp.moved",
            Self::EndpointElsewhere(_) => "mcp.endpoint_elsewhere",
            Self::AddressRefused(_) => "mcp.address_refused",
            Self::NotEncrypted(_) => "mcp.not_encrypted",
            Self::AlreadyAnswered => "mcp.already_answered",
            Self::ServerNotConnected(_) => "mcp.server_not_connected",
            Self::SessionExpired { .. } => "mcp.session_expired",
            Self::Transport(_) => "mcp.transport_error",
            Self::Timeout { .. } => "mcp.timeout",
            Self::JsonRpc { .. } => "mcp.jsonrpc_error",
            Self::Protocol(_) => "mcp.protocol_error",
            Self::Credential(_) => "mcp.credential_error",
            Self::ProcessExited { .. } => "mcp.process_exited",
            Self::Io(_) => "mcp.io_error",
            Self::Json(_) => "mcp.json_error",
        }
    }
}
