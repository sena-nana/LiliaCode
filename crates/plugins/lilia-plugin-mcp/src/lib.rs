pub mod client;
pub mod config;
pub mod error;
pub mod manager;
pub mod protocol;
pub mod tools;
pub mod transport;

pub use client::McpClient;
pub use config::{
    CREDENTIAL_SERVICE, DEFAULT_MCP_TIMEOUT_MS, InMemoryCredentialResolver,
    KeyringCredentialResolver, MCP_CONFIG_FILE_NAME, McpConfigScope, McpConfigStore,
    McpCredentialResolver, McpServerConfig, McpTransportConfig, WORKSPACE_MCP_CONFIG_FILE_NAME,
    delete_server_auth_token, expand_env_vars, read_server_auth_token, store_server_auth_token,
    validate_server_name,
};
pub use error::McpError;
pub use manager::{McpManager, McpServerStatus};
pub use protocol::{
    JSONRPC_VERSION, JsonRpcError, JsonRpcRequest, JsonRpcResponse, MCP_PROTOCOL_VERSION,
    McpContentBlock, McpImplementation, McpInitializeResult, McpPromptArgument,
    McpPromptDefinition, McpResourceDefinition, McpToolCallResult, McpToolDefinition,
};
pub use tools::{
    MCP_TOOL_PROTOCOL, McpToolProtocol, McpToolRunner, PLUGIN_ID, TOOL_GET_PROMPT,
    TOOL_LIST_PROMPTS, TOOL_LIST_RESOURCES, TOOL_READ_RESOURCE, TOOLS_RUNNER_ID,
    builtin_tool_descriptors, descriptor_for_mcp_tool, execute_tool_request, format_mcp_tool_name,
    parse_mcp_tool_name, tool_descriptors, tools_plugin,
};
pub use transport::{
    McpTransport, StdioTransport, StreamableHttpTransport, filtered_stdio_environment,
    parse_sse_jsonrpc_response,
};
