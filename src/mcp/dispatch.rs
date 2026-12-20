use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};

use serde::Serialize;
use serde_json::{Value, json};

use crate::error::{DesignError, ErrorCode};
use crate::ir::{CodeConnectEntry, CodeConnectLabel, McpRequest, McpResponse, McpToolResult};
use crate::limits::{MAX_MCP_REQUEST_BYTES, MAX_MCP_RESPONSE_BYTES};
use crate::mcp::schemas::{
    ParsedToolCall, ToolArgError, ToolSpec, find_tool, parse_grouped_call, parse_tool_call,
    tools_list_payload,
};
use crate::traits::DesignService;

pub const JSONRPC_PARSE_ERROR: i64 = -32700;
pub const JSONRPC_INVALID_REQUEST: i64 = -32600;
pub const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
pub const JSONRPC_INVALID_PARAMS: i64 = -32602;
pub const JSONRPC_INTERNAL_ERROR: i64 = -32603;

pub const MCP_PROTOCOL_VERSION: &str = "2025-03-26";

#[derive(Debug, Clone, PartialEq)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl JsonRpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(code: i64, message: impl Into<String>, data: Value) -> Self {
        Self {
            code,
            message: message.into(),
            data: Some(data),
        }
    }

    pub fn parse_error(message: impl Into<String>) -> Self {
        Self::new(JSONRPC_PARSE_ERROR, message)
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(JSONRPC_INVALID_REQUEST, message)
    }

    pub fn method_not_found(message: impl Into<String>) -> Self {
        Self::new(JSONRPC_METHOD_NOT_FOUND, message)
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(JSONRPC_INVALID_PARAMS, message)
    }

    pub fn internal_error(message: impl Into<String>) -> Self {
        Self::new(JSONRPC_INTERNAL_ERROR, message)
    }

    pub fn to_value(&self) -> Value {
        match &self.data {
            Some(data) => json!({
                "code": self.code,
                "message": self.message,
                "data": data,
            }),
            None => json!({
                "code": self.code,
                "message": self.message,
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpServerConfig {
    pub max_request_bytes: usize,
    pub max_response_bytes: usize,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            max_request_bytes: MAX_MCP_REQUEST_BYTES,
            max_response_bytes: MAX_MCP_RESPONSE_BYTES,
        }
    }
}

pub fn design_error_to_mcp_code(err: &DesignError) -> ErrorCode {
    match err {
        DesignError::InvalidParams(_) => ErrorCode::InvalidParams,
        DesignError::PathOutsideRoot { .. } => ErrorCode::PathOutsideRoot,
        DesignError::Parse(_) => ErrorCode::ParseError,
        DesignError::NotFound(_) => ErrorCode::NotFound,
        DesignError::LimitExceeded { .. } | DesignError::ResponseTooLarge { .. } => {
            ErrorCode::LimitExceeded
        }
        DesignError::UnsupportedFeature(_) | DesignError::UnsupportedPlatformJail => {
            ErrorCode::UnsupportedFeature
        }
        DesignError::UnsupportedFilesystemAtomics(_) => ErrorCode::UnsupportedFilesystemAtomics,
        DesignError::ReadOnlyViolation(_) => ErrorCode::ReadOnlyViolation,
        DesignError::InterruptedTransactionPending { .. } => {
            ErrorCode::InterruptedTransactionPending
        }
        _ => err.code(),
    }
}

pub fn design_error_to_mcp_result(tool_name: &str, err: &DesignError) -> McpToolResult {
    let code = design_error_to_mcp_code(err);
    let mut message = err.to_string();
    if tool_name == "get_screenshot"
        && code == ErrorCode::LimitExceeded
        && !message.contains("scale")
        && !message.contains("maxEdge")
    {
        message.push_str(" Retry with a lower scale or smaller maxEdge.");
    }
    McpToolResult::err(code, message)
}

fn format_code_connect_label(label: &CodeConnectLabel) -> &str {
    match label {
        CodeConnectLabel::Gpui => "gpui",
        CodeConnectLabel::React => "react",
        CodeConnectLabel::SwiftUi => "swiftui",
        CodeConnectLabel::KotlinCompose => "kotlin-compose",
        CodeConnectLabel::Custom(value) => value.as_str(),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CodeConnectWireEntry<'a> {
    source: &'a str,
    component_name: &'a str,
    label: &'a str,
}

fn code_connect_map_to_mcp_result(
    map: &BTreeMap<String, CodeConnectEntry>,
) -> Result<McpToolResult, DesignError> {
    let summary = if map.is_empty() {
        "No Code Connect mappings found.".to_owned()
    } else {
        let mut lines = Vec::with_capacity(map.len() + 1);
        lines.push(format!("Found {} Code Connect mapping(s):", map.len()));
        for (node_id, entry) in map {
            lines.push(format!(
                "- {node_id}: {} ({}) [{}]",
                entry.component_name,
                entry.source,
                format_code_connect_label(&entry.label)
            ));
        }
        lines.join("\n")
    };

    let wire: BTreeMap<&str, CodeConnectWireEntry<'_>> = map
        .iter()
        .map(|(node_id, entry)| {
            (
                node_id.as_str(),
                CodeConnectWireEntry {
                    source: entry.source.as_str(),
                    component_name: entry.component_name.as_str(),
                    label: format_code_connect_label(&entry.label),
                },
            )
        })
        .collect();

    let structured =
        serde_json::to_value(&wire).map_err(|err| DesignError::Internal(err.to_string()))?;
    Ok(McpToolResult::ok(summary, structured))
}

fn oversized_tool_result(tool_name: &str, actual_bytes: usize, max_bytes: usize) -> McpToolResult {
    let message = if tool_name == "get_screenshot" {
        format!(
            "Serialized response ({actual_bytes} bytes) exceeds MAX_MCP_RESPONSE_BYTES ({max_bytes} bytes). Retry with a lower scale or smaller maxEdge, or target a narrower nodeId."
        )
    } else {
        format!(
            "Serialized response ({actual_bytes} bytes) exceeds MAX_MCP_RESPONSE_BYTES ({max_bytes} bytes). Narrow the query with nodeId, maxDepth, or lower scale/maxEdge."
        )
    };
    McpToolResult::err(ErrorCode::LimitExceeded, message)
}

fn tool_arg_error_to_outcome(err: ToolArgError) -> Result<McpToolResult, JsonRpcError> {
    match err {
        ToolArgError::UnknownTool(name) => Err(JsonRpcError::method_not_found(format!(
            "unknown tool `{name}`"
        ))),
        ToolArgError::UnknownArgument { tool, key } => Err(JsonRpcError::invalid_params(format!(
            "unknown argument `{key}` for tool `{tool}`"
        ))),
        ToolArgError::InvalidContainer(msg) => Err(JsonRpcError::invalid_params(msg)),
        ToolArgError::InvalidParams(msg) => Ok(McpToolResult::err(ErrorCode::InvalidParams, msg)),
    }
}

fn dispatch_parsed_call(
    service: &dyn DesignService,
    spec: &ToolSpec,
    call: ParsedToolCall,
) -> McpToolResult {
    let outcome = match call {
        ParsedToolCall::GetMetadata(args) => {
            service.get_metadata(&args.file, args.node_id.as_deref(), args.max_depth)
        }
        ParsedToolCall::GetDesignContext(args) => service.get_design_context(
            &args.file,
            &args.node_id,
            args.client_frameworks.as_deref(),
            args.client_languages.as_deref(),
            args.overlay.as_ref(),
            args.viewport.as_ref(),
        ),
        ParsedToolCall::GetVariableDefs(args) => service.get_variable_defs(
            &args.file,
            args.node_id.as_deref(),
            args.overlay.as_ref(),
            args.format.as_deref(),
        ),
        ParsedToolCall::GetScreenshot(args) => service.get_screenshot(
            &args.file,
            args.node_id.as_deref(),
            args.scale,
            args.max_edge,
            args.overlay.as_ref(),
            args.viewport.as_ref(),
        ),
        ParsedToolCall::GetCodeConnectMap(args) => service
            .get_code_connect_map(&args.file, args.node_ids.as_deref())
            .and_then(|map| code_connect_map_to_mcp_result(&map)),
        ParsedToolCall::VerifyDesign(args) => {
            service.verify_design(&args.file, args.mode.as_str(), &args.params)
        }
    };

    match outcome {
        Ok(res) => res,
        Err(err) => design_error_to_mcp_result(spec.name, &err),
    }
}

pub fn dispatch_tool_call(
    service: &dyn DesignService,
    tool_name: &str,
    raw_args: Option<&Value>,
) -> Result<McpToolResult, JsonRpcError> {
    let Some(spec) = find_tool(tool_name) else {
        return Err(JsonRpcError::method_not_found(format!(
            "unknown tool `{tool_name}`"
        )));
    };
    match parse_tool_call(spec, raw_args) {
        Ok(parsed) => Ok(dispatch_parsed_call(service, spec, parsed)),
        Err(err) => tool_arg_error_to_outcome(err),
    }
}

pub fn dispatch_grouped(
    service: &dyn DesignService,
    raw_args: Option<&Value>,
) -> Result<McpToolResult, JsonRpcError> {
    match parse_grouped_call(raw_args) {
        Ok((spec, parsed)) => {
            let result = dispatch_parsed_call(service, spec, parsed);
            let encoded_len = serde_json::to_string(&result).map_or(usize::MAX, |s| s.len());
            if encoded_len > MAX_MCP_RESPONSE_BYTES {
                return Ok(oversized_tool_result(
                    spec.name,
                    encoded_len,
                    MAX_MCP_RESPONSE_BYTES,
                ));
            }
            Ok(result)
        }
        Err(err) => tool_arg_error_to_outcome(err),
    }
}

fn ok_response(id: Option<Value>, result: Value) -> McpResponse {
    McpResponse {
        jsonrpc: "2.0".to_owned(),
        id,
        result: Some(result),
        error: None,
    }
}

fn error_response(id: Option<Value>, err: JsonRpcError) -> McpResponse {
    McpResponse {
        jsonrpc: "2.0".to_owned(),
        id: Some(id.unwrap_or(Value::Null)),
        result: None,
        error: Some(err.to_value()),
    }
}

fn negotiate_protocol_version(params: Option<&Value>) -> String {
    const SUPPORTED: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
    if let Some(requested) = params
        .and_then(|p| p.get("protocolVersion"))
        .and_then(Value::as_str)
        && SUPPORTED.contains(&requested)
    {
        return requested.to_owned();
    }
    MCP_PROTOCOL_VERSION.to_owned()
}

fn initialize_result(params: Option<&Value>) -> Value {
    json!({
        "protocolVersion": negotiate_protocol_version(params),
        "capabilities": {
            "tools": {
                "listChanged": false
            }
        },
        "serverInfo": {
            "name": "akort-design",
            "version": env!("CARGO_PKG_VERSION")
        }
    })
}

fn enforce_response_budget(
    response: McpResponse,
    tool_name: Option<&str>,
    max_response_bytes: usize,
) -> (McpResponse, String) {
    let serialized = match serde_json::to_string(&response) {
        Ok(s) => s,
        Err(err) => {
            let fallback = error_response(
                response.id,
                JsonRpcError::internal_error(format!("failed to serialize response: {err}")),
            );
            let encoded = serde_json::to_string(&fallback).unwrap_or_else(|_| {
                r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"internal serialization error"}}"#.to_owned()
            });
            return (fallback, encoded);
        }
    };

    if serialized.len() <= max_response_bytes {
        return (response, serialized);
    }

    let actual_bytes = serialized.len();
    let fallback = match tool_name {
        Some(tool) => {
            let err_result = oversized_tool_result(tool, actual_bytes, max_response_bytes);
            let result_val = serde_json::to_value(&err_result).unwrap_or_else(|_| {
                json!({
                    "isError": true,
                    "content": [{
                        "type": "text",
                        "text": "Response exceeds MAX_MCP_RESPONSE_BYTES; retry with lower scale or maxEdge."
                    }],
                    "structuredContent": {
                        "error": {
                            "code": ErrorCode::LimitExceeded,
                            "message": "Response exceeds MAX_MCP_RESPONSE_BYTES; retry with lower scale or maxEdge."
                        }
                    }
                })
            });
            ok_response(response.id, result_val)
        }
        None => error_response(
            response.id,
            JsonRpcError::with_data(
                JSONRPC_INTERNAL_ERROR,
                format!(
                    "LIMIT_EXCEEDED: serialized response ({actual_bytes} bytes) exceeds MAX_MCP_RESPONSE_BYTES ({max_response_bytes} bytes)"
                ),
                json!({
                    "code": ErrorCode::LimitExceeded,
                    "actualBytes": actual_bytes,
                    "maxBytes": max_response_bytes,
                }),
            ),
        ),
    };
    let encoded = serde_json::to_string(&fallback).unwrap_or_else(|_| {
        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"LIMIT_EXCEEDED"}}"#
            .to_owned()
    });
    (fallback, encoded)
}

fn oversized_request_error_json(actual_bytes: usize, max_bytes: usize) -> String {
    let resp = error_response(
        Some(Value::Null),
        JsonRpcError::with_data(
            JSONRPC_INVALID_REQUEST,
            format!(
                "LIMIT_EXCEEDED: request ({actual_bytes} bytes) exceeds MAX_MCP_REQUEST_BYTES ({max_bytes} bytes)"
            ),
            json!({
                "code": ErrorCode::LimitExceeded,
                "actualBytes": actual_bytes,
                "maxBytes": max_bytes,
            }),
        ),
    );
    serde_json::to_string(&resp).unwrap_or_else(|_| {
        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"LIMIT_EXCEEDED"}}"#
            .to_owned()
    })
}

enum ReadLineOutcome {
    Eof,
    Line(Vec<u8>),
    TooLarge { bytes_read: usize },
}

fn read_bounded_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<ReadLineOutcome> {
    let mut buf = Vec::new();
    let mut oversized = false;
    let mut total_bytes: usize = 0;

    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if total_bytes == 0 && !oversized {
                return Ok(ReadLineOutcome::Eof);
            }
            if oversized || buf.len() > max_bytes {
                return Ok(ReadLineOutcome::TooLarge {
                    bytes_read: total_bytes,
                });
            }
            return Ok(ReadLineOutcome::Line(buf));
        }

        let newline_pos = available.iter().position(|&b| b == b'\n');
        let consume_len = match newline_pos {
            Some(pos) => pos + 1,
            None => available.len(),
        };
        let payload = match newline_pos {
            Some(pos) => &available[..pos],
            None => available,
        };

        total_bytes = total_bytes.saturating_add(payload.len());

        if !oversized {
            // Allow one extra byte until '\n' arrives so a chunk-split "\r\n" can strip '\r'.
            if buf.len().saturating_add(payload.len()) > max_bytes.saturating_add(1) {
                oversized = true;
                buf.clear();
            } else {
                buf.extend_from_slice(payload);
            }
        }

        reader.consume(consume_len);

        if newline_pos.is_some() {
            if !oversized && buf.ends_with(b"\r") {
                buf.pop();
                total_bytes = total_bytes.saturating_sub(1);
            }
            if oversized || buf.len() > max_bytes {
                return Ok(ReadLineOutcome::TooLarge {
                    bytes_read: total_bytes,
                });
            }
            return Ok(ReadLineOutcome::Line(buf));
        }
    }
}

pub struct McpServer<'a> {
    service: &'a dyn DesignService,
    config: McpServerConfig,
}

impl<'a> McpServer<'a> {
    pub fn new(service: &'a dyn DesignService) -> Self {
        Self {
            service,
            config: McpServerConfig::default(),
        }
    }

    pub fn with_config(service: &'a dyn DesignService, config: McpServerConfig) -> Self {
        Self { service, config }
    }

    pub fn config(&self) -> McpServerConfig {
        self.config
    }

    pub fn handle_request(&self, request: &McpRequest) -> Option<McpResponse> {
        let (resp, tool_name) = self.dispatch_request(request)?;
        let (bounded, _) =
            enforce_response_budget(resp, tool_name.as_deref(), self.config.max_response_bytes);
        Some(bounded)
    }

    pub fn handle_line(&self, line: &[u8]) -> Option<String> {
        if line.len() > self.config.max_request_bytes {
            return Some(oversized_request_error_json(
                line.len(),
                self.config.max_request_bytes,
            ));
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            return None;
        }

        let raw_val: Value = match serde_json::from_slice(line) {
            Ok(val) => val,
            Err(err) => {
                let resp = error_response(
                    Some(Value::Null),
                    JsonRpcError::parse_error(format!("invalid JSON: {err}")),
                );
                let (_, encoded) =
                    enforce_response_budget(resp, None, self.config.max_response_bytes);
                return Some(encoded);
            }
        };

        let Some(obj) = raw_val.as_object() else {
            let resp = error_response(
                Some(Value::Null),
                JsonRpcError::invalid_request("JSON-RPC request must be an object"),
            );
            let (_, encoded) = enforce_response_budget(resp, None, self.config.max_response_bytes);
            return Some(encoded);
        };

        let explicit_id = obj.get("id").cloned();

        let mut request: McpRequest = match serde_json::from_value(raw_val) {
            Ok(req) => req,
            Err(err) => {
                let resp = error_response(
                    explicit_id,
                    JsonRpcError::invalid_request(format!("malformed JSON-RPC request: {err}")),
                );
                let (_, encoded) =
                    enforce_response_budget(resp, None, self.config.max_response_bytes);
                return Some(encoded);
            }
        };
        // Preserve explicit `"id": null` which serde deserializes into `Option::None`.
        request.id = explicit_id;

        let (resp, tool_name) = self.dispatch_request(&request)?;
        let (_, encoded) =
            enforce_response_budget(resp, tool_name.as_deref(), self.config.max_response_bytes);
        Some(encoded)
    }

    pub fn serve_stdio<R: BufRead, W: Write>(
        &self,
        mut reader: R,
        mut writer: W,
    ) -> io::Result<()> {
        loop {
            match read_bounded_line(&mut reader, self.config.max_request_bytes)? {
                ReadLineOutcome::Eof => break,
                ReadLineOutcome::TooLarge { bytes_read } => {
                    let line =
                        oversized_request_error_json(bytes_read, self.config.max_request_bytes);
                    writer.write_all(line.as_bytes())?;
                    writer.write_all(b"\n")?;
                    writer.flush()?;
                }
                ReadLineOutcome::Line(bytes) => {
                    if let Some(reply) = self.handle_line(&bytes) {
                        writer.write_all(reply.as_bytes())?;
                        writer.write_all(b"\n")?;
                        writer.flush()?;
                    }
                }
            }
        }
        Ok(())
    }

    fn dispatch_request(&self, request: &McpRequest) -> Option<(McpResponse, Option<String>)> {
        if request.jsonrpc != "2.0" || request.method.trim().is_empty() {
            return Some((
                error_response(
                    request.id.clone(),
                    JsonRpcError::invalid_request(
                        "expected JSON-RPC 2.0 request with non-empty method",
                    ),
                ),
                None,
            ));
        }

        let is_notification = request.id.is_none();
        match request.method.as_str() {
            "initialize" => {
                if is_notification {
                    return None;
                }
                Some((
                    ok_response(
                        request.id.clone(),
                        initialize_result(request.params.as_ref()),
                    ),
                    None,
                ))
            }
            "notifications/initialized" | "ping" => {
                if is_notification {
                    return None;
                }
                Some((ok_response(request.id.clone(), json!({})), None))
            }
            "tools/list" => {
                if is_notification {
                    return None;
                }
                Some((ok_response(request.id.clone(), tools_list_payload()), None))
            }
            "tools/call" => {
                if is_notification {
                    return None;
                }
                Some(self.handle_tools_call(request.id.clone(), request.params.as_ref()))
            }
            other => {
                if is_notification {
                    return None;
                }
                Some((
                    error_response(
                        request.id.clone(),
                        JsonRpcError::method_not_found(format!("unknown method `{other}`")),
                    ),
                    None,
                ))
            }
        }
    }

    fn handle_tools_call(
        &self,
        id: Option<Value>,
        params: Option<&Value>,
    ) -> (McpResponse, Option<String>) {
        let Some(obj) = params.and_then(Value::as_object) else {
            return (
                error_response(
                    id,
                    JsonRpcError::invalid_params("`tools/call` params must be a JSON object"),
                ),
                None,
            );
        };

        for key in obj.keys() {
            if !matches!(key.as_str(), "name" | "arguments" | "_meta") {
                return (
                    error_response(
                        id,
                        JsonRpcError::invalid_params(format!(
                            "unknown `tools/call` parameter `{key}`"
                        )),
                    ),
                    None,
                );
            }
        }

        let Some(name) = obj.get("name").and_then(Value::as_str) else {
            return (
                error_response(
                    id,
                    JsonRpcError::invalid_params("`tools/call` requires string parameter `name`"),
                ),
                None,
            );
        };

        let arguments = obj.get("arguments");
        match dispatch_tool_call(self.service, name, arguments) {
            Ok(tool_result) => match serde_json::to_value(&tool_result) {
                Ok(val) => (ok_response(id, val), Some(name.to_owned())),
                Err(err) => (
                    error_response(
                        id,
                        JsonRpcError::internal_error(format!(
                            "failed to serialize tool result: {err}"
                        )),
                    ),
                    None,
                ),
            },
            Err(rpc_err) => (error_response(id, rpc_err), None),
        }
    }
}

pub fn serve_stdio<R: BufRead, W: Write>(
    service: &dyn DesignService,
    reader: R,
    writer: W,
) -> io::Result<()> {
    McpServer::new(service).serve_stdio(reader, writer)
}

pub fn run_stdio_server(service: &dyn DesignService) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    serve_stdio(service, stdin.lock(), stdout.lock())
}
