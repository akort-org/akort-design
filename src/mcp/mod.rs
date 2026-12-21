pub mod dispatch;
pub mod schemas;

#[cfg(not(target_arch = "wasm32"))]
pub use dispatch::run_stdio_server;
pub use dispatch::{
    JSONRPC_INTERNAL_ERROR, JSONRPC_INVALID_PARAMS, JSONRPC_INVALID_REQUEST,
    JSONRPC_METHOD_NOT_FOUND, JSONRPC_PARSE_ERROR, JsonRpcError, MCP_PROTOCOL_VERSION, McpServer,
    McpServerConfig, design_error_to_mcp_code, design_error_to_mcp_result, dispatch_grouped,
    dispatch_tool_call, serve_stdio,
};
pub use schemas::{
    GROUPED_TOKEN_BUDGET, GROUPED_TOOL_NAME, GetCodeConnectMapArgs, GetDesignContextArgs,
    GetMetadataArgs, GetScreenshotArgs, GetVariableDefsArgs, ParamSpec, ParamType, ParsedToolCall,
    STANDALONE_TOKEN_BUDGET, TOOL_REGISTRY, ToolArgError, ToolId, ToolSpec, VARIABLE_FORMATS,
    VERIFY_MODE_NAMES, VerifyDesignArgs, VerifyMode, estimate_tokens, find_tool, grouped_schema,
    parse_grouped_call, parse_theme_overlay, parse_tool_call, parse_viewport_size, tool_schema,
    tools_list_payload,
};
