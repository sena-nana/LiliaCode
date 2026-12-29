mod address;
mod callers;
pub mod client;
pub mod config;
pub mod error;
pub mod manager;
pub mod protocol;
pub mod tools;
pub mod transport;

pub use client::McpClient;
pub use config::{
    CREDENTIAL_SERVICE, ClaudeImportOptions, ClaudeImportReport, DEFAULT_MCP_TIMEOUT_MS,
    InMemoryCredentialResolver, KeyringCredentialResolver, MCP_CONFIG_FILE_NAME, McpConfigScope,
    McpConfigStore, McpCredentialResolver, McpCredentialSpace, McpOAuthConfig, McpOAuthDiscovery,
    McpOAuthTokenSet, McpServerConfig, McpTransportConfig, WORKSPACE_MCP_CONFIG_FILE_NAME,
    build_oauth_authorize_url, check_server_address, delete_oauth_tokens, delete_server_auth_token,
    discover_oauth_metadata, exchange_oauth_authorization_code, expand_env_vars,
    generate_pkce_challenge, has_server_auth_token, import_claude_desktop_config,
    new_credential_label, parse_claude_desktop_config_with_report, persist_oauth_tokens,
    read_oauth_tokens, read_server_auth_token, refresh_oauth_token_if_needed,
    resolve_oauth_access_token, resolve_oauth_token_set, run_oauth_pkce_login,
    scoped_oauth_credential_key, sends_sign_in_unencrypted, sign_in, store_oauth_tokens,
    store_server_auth_token, validate_server_name,
};
pub use error::McpError;
pub use manager::{McpManager, McpServerStatus, McpStartHistory};
pub use protocol::{
    JSONRPC_VERSION, JsonRpcError, JsonRpcRequest, JsonRpcResponse, MCP_PROTOCOL_VERSION,
    McpContentBlock, McpElicitationRequest, McpImplementation, McpInitializeResult,
    McpPromptArgument, McpPromptDefinition, McpResourceDefinition, McpToolCallResult,
    McpToolDefinition,
};
pub use tools::{
    MCP_TOOL_PROTOCOL, McpManagerLookup, McpToolProtocol, McpToolRunner, PLUGIN_ID,
    TOOL_GET_PROMPT, TOOL_LIST_PROMPTS, TOOL_LIST_RESOURCES, TOOL_READ_RESOURCE, TOOLS_RUNNER_ID,
    builtin_tool_descriptors, descriptor_for_mcp_tool, execute_tool_request, format_mcp_tool_name,
    parse_mcp_tool_name, tool_descriptors, tools_plugin,
};
pub use transport::{
    ElicitationCallback, McpTransport, StdioTransport, StreamableHttpTransport,
    ToolsChangedCallback, filtered_stdio_environment, parse_sse_jsonrpc_response,
};
