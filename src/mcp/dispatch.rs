use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};

use crate::docs_embed;
use crate::error::{DesignError, ErrorCode};
use crate::ir::{
    CodeConnectEntry, CodeConnectLabel, JsonRpcErrorObject, JsonRpcId, McpCodeConnectEntry,
    McpInitializeResult, McpRequest, McpRequestParams, McpRequestParseError, McpResponse,
    McpResponseResult, McpServerCapabilities, McpServerInfo, McpStructuredContent, McpToolResult,
    McpToolsCapability, PropertyValue,
};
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
    pub data: Option<PropertyValue>,
}

impl JsonRpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(code: i64, message: impl Into<String>, data: PropertyValue) -> Self {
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

    pub fn to_error_object(&self) -> JsonRpcErrorObject {
        JsonRpcErrorObject {
            code: self.code,
            message: self.message.clone(),
            data: self.data.clone(),
        }
    }
}

impl From<JsonRpcError> for JsonRpcErrorObject {
    fn from(err: JsonRpcError) -> Self {
        Self {
            code: err.code,
            message: err.message,
            data: err.data,
        }
    }
}

impl From<&JsonRpcError> for JsonRpcErrorObject {
    fn from(err: &JsonRpcError) -> Self {
        err.to_error_object()
    }
}

fn limit_exceeded_data(actual_bytes: usize, max_bytes: usize) -> PropertyValue {
    let mut data = BTreeMap::new();
    data.insert(
        "code".to_owned(),
        PropertyValue::String("LIMIT_EXCEEDED".to_owned()),
    );
    data.insert(
        "actualBytes".to_owned(),
        PropertyValue::Uint(actual_bytes as u64),
    );
    data.insert("maxBytes".to_owned(), PropertyValue::Uint(max_bytes as u64));
    PropertyValue::Object(data)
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

fn code_connect_map_to_mcp_result(map: &BTreeMap<String, CodeConnectEntry>) -> McpToolResult {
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

    let wire: BTreeMap<String, McpCodeConnectEntry> = map
        .iter()
        .map(|(node_id, entry)| {
            (
                node_id.clone(),
                McpCodeConnectEntry {
                    source: entry.source.clone(),
                    component_name: entry.component_name.clone(),
                    label: format_code_connect_label(&entry.label).to_owned(),
                },
            )
        })
        .collect();

    McpToolResult::ok(summary, McpStructuredContent::CodeConnectMap(wire))
}

/// Clients read either the text or the structured content, so both carry the Markdown.
fn docs_to_mcp_result(markdown: String) -> McpToolResult {
    let content = PropertyValue::String(markdown.clone());
    let wire = BTreeMap::from([("markdown".to_owned(), content)]);
    McpToolResult::ok(markdown, McpStructuredContent::Custom(wire))
}

fn oversized_tool_result(tool_name: &str, actual_bytes: usize, max_bytes: usize) -> McpToolResult {
    let message = if tool_name == "get_screenshot" {
        format!(
            "Serialized response ({actual_bytes} bytes) exceeds MAX_MCP_RESPONSE_BYTES ({max_bytes} bytes). Retry with a lower scale or smaller maxEdge, or target a narrower nodeId."
        )
    } else if tool_name == "get_authoring_docs" {
        format!(
            "Serialized response ({actual_bytes} bytes) exceeds MAX_MCP_RESPONSE_BYTES ({max_bytes} bytes). Ask for fewer topics, or use query."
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
            args.look,
        ),
        ParsedToolCall::GetCodeConnectMap(args) => service
            .get_code_connect_map_with_limit(&args.file, args.node_ids.as_deref())
            .map(|(map, limit)| {
                let res = code_connect_map_to_mcp_result(&map);
                match limit {
                    Some(max_bytes) => res.with_response_limit_bytes(max_bytes),
                    None => res,
                }
            }),
        ParsedToolCall::VerifyDesign(args) => service.verify_design(&args.file, &args.params),
        ParsedToolCall::GetAuthoringDocs(args) => {
            docs_embed::lookup(&args.topics, args.query.as_deref())
                .map(|found| docs_to_mcp_result(found.to_text()))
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
    raw_args: Option<&PropertyValue>,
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
    raw_args: Option<&PropertyValue>,
) -> Result<McpToolResult, JsonRpcError> {
    match parse_grouped_call(raw_args) {
        Ok((spec, parsed)) => {
            let result = dispatch_parsed_call(service, spec, parsed);
            let max_response_bytes = result
                .response_limit_bytes()
                .or_else(|| service.effective_mcp_response_limit_bytes())
                .unwrap_or(MAX_MCP_RESPONSE_BYTES);
            let encoded_len = serde_json::to_string(&result).map_or(usize::MAX, |s| s.len());
            if encoded_len > max_response_bytes {
                let detailed = oversized_tool_result(spec.name, encoded_len, max_response_bytes);
                if serde_json::to_string(&detailed).is_ok_and(|s| s.len() <= max_response_bytes) {
                    return Ok(detailed);
                }
                return Ok(McpToolResult::err(
                    ErrorCode::LimitExceeded,
                    "LIMIT_EXCEEDED",
                ));
            }
            Ok(result)
        }
        Err(err) => tool_arg_error_to_outcome(err),
    }
}

fn ok_response(id: Option<JsonRpcId>, result: McpResponseResult) -> McpResponse {
    McpResponse {
        jsonrpc: "2.0".to_owned(),
        id,
        result: Some(result),
        error: None,
    }
}

fn error_response(id: Option<JsonRpcId>, err: JsonRpcError) -> McpResponse {
    McpResponse {
        jsonrpc: "2.0".to_owned(),
        id: Some(id.unwrap_or(JsonRpcId::Null)),
        result: None,
        error: Some(err.into()),
    }
}

fn negotiate_protocol_version(params: Option<&McpRequestParams>) -> String {
    const SUPPORTED: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
    let requested = match params {
        Some(McpRequestParams::Initialize(init)) => init.protocol_version.as_deref(),
        Some(McpRequestParams::Raw(val)) => {
            val.get("protocolVersion").and_then(PropertyValue::as_str)
        }
        None | Some(McpRequestParams::Empty | McpRequestParams::ToolsCall(_)) => None,
    };
    if let Some(requested) = requested
        && SUPPORTED.contains(&requested)
    {
        return requested.to_owned();
    }
    MCP_PROTOCOL_VERSION.to_owned()
}

fn initialize_result(params: Option<&McpRequestParams>) -> McpResponseResult {
    McpResponseResult::Initialize(McpInitializeResult {
        protocol_version: negotiate_protocol_version(params),
        capabilities: McpServerCapabilities {
            tools: McpToolsCapability {
                list_changed: false,
            },
        },
        server_info: McpServerInfo {
            name: "akort-design".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        },
    })
}

fn enforce_response_budget(
    response: McpResponse,
    tool_name: Option<&str>,
    max_response_bytes: usize,
) -> (McpResponse, Option<String>) {
    let rpc_code = response
        .error
        .as_ref()
        .map_or(JSONRPC_INTERNAL_ERROR, |err| err.code);
    let resp_id = response.id.clone();

    if let Ok(serialized) = serde_json::to_string(&response)
        && serialized.len() <= max_response_bytes
    {
        return (response, Some(serialized));
    }

    let actual_bytes = serde_json::to_string(&response).map_or(usize::MAX, |s| s.len());
    let fallback = match tool_name {
        Some(tool) => {
            let err_result = oversized_tool_result(tool, actual_bytes, max_response_bytes);
            ok_response(
                resp_id.clone(),
                McpResponseResult::ToolCall(Box::new(err_result)),
            )
        }
        None => error_response(
            resp_id.clone(),
            JsonRpcError::with_data(
                rpc_code,
                format!(
                    "LIMIT_EXCEEDED: serialized response ({actual_bytes} bytes) exceeds MAX_MCP_RESPONSE_BYTES ({max_response_bytes} bytes)"
                ),
                limit_exceeded_data(actual_bytes, max_response_bytes),
            ),
        ),
    };
    if let Ok(encoded) = serde_json::to_string(&fallback)
        && encoded.len() <= max_response_bytes
    {
        return (fallback, Some(encoded));
    }

    if tool_name.is_some() {
        let compact_tool = ok_response(
            resp_id.clone(),
            McpResponseResult::ToolCall(Box::new(McpToolResult::err(
                ErrorCode::LimitExceeded,
                "LIMIT_EXCEEDED",
            ))),
        );
        if let Ok(encoded) = serde_json::to_string(&compact_tool)
            && encoded.len() <= max_response_bytes
        {
            return (compact_tool, Some(encoded));
        }
    }

    let compact_rpc = error_response(resp_id, JsonRpcError::new(rpc_code, "LIMIT_EXCEEDED"));
    if let Ok(encoded) = serde_json::to_string(&compact_rpc)
        && encoded.len() <= max_response_bytes
    {
        return (compact_rpc, Some(encoded));
    }

    let minimal_rpc = error_response(
        Some(JsonRpcId::Null),
        JsonRpcError::new(rpc_code, "LIMIT_EXCEEDED"),
    );
    if let Ok(encoded) = serde_json::to_string(&minimal_rpc)
        && encoded.len() <= max_response_bytes
    {
        return (minimal_rpc, Some(encoded));
    }

    // Shortest valid JSON-RPC 2.0 error frame (64 bytes for 5-digit standard codes).
    let ultra_minimal_rpc = error_response(Some(JsonRpcId::Null), JsonRpcError::new(rpc_code, ""));
    if let Ok(encoded) = serde_json::to_string(&ultra_minimal_rpc)
        && encoded.len() <= max_response_bytes
    {
        return (ultra_minimal_rpc, Some(encoded));
    }

    (ultra_minimal_rpc, None)
}

fn oversized_request_error_response(actual_bytes: usize, max_bytes: usize) -> McpResponse {
    error_response(
        Some(JsonRpcId::Null),
        JsonRpcError::with_data(
            JSONRPC_INVALID_REQUEST,
            format!(
                "LIMIT_EXCEEDED: request ({actual_bytes} bytes) exceeds MAX_MCP_REQUEST_BYTES ({max_bytes} bytes)"
            ),
            limit_exceeded_data(actual_bytes, max_bytes),
        ),
    )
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
    has_explicit_config: bool,
}

impl<'a> McpServer<'a> {
    pub fn new(service: &'a dyn DesignService) -> Self {
        Self {
            service,
            config: McpServerConfig::default(),
            has_explicit_config: false,
        }
    }

    pub fn with_config(service: &'a dyn DesignService, config: McpServerConfig) -> Self {
        Self {
            service,
            config,
            has_explicit_config: true,
        }
    }

    pub fn config(&self) -> McpServerConfig {
        self.config
    }

    fn effective_response_budget(&self, tool_limit: Option<usize>) -> usize {
        let workspace_limit =
            tool_limit.or_else(|| self.service.effective_mcp_response_limit_bytes());
        match workspace_limit {
            Some(limit) if self.has_explicit_config => self.config.max_response_bytes.min(limit),
            Some(limit) => limit,
            None => self.config.max_response_bytes,
        }
    }

    pub fn handle_request(&self, request: &McpRequest) -> Option<McpResponse> {
        let (resp, tool_name, tool_limit) = self.dispatch_request(request)?;
        let max_response_bytes = self.effective_response_budget(tool_limit);
        let (bounded, _) = enforce_response_budget(resp, tool_name.as_deref(), max_response_bytes);
        Some(bounded)
    }

    fn encode_budgeted_reply(
        &self,
        resp: McpResponse,
        tool_name: Option<&str>,
        tool_limit: Option<usize>,
    ) -> Result<String, usize> {
        let max_response_bytes = self.effective_response_budget(tool_limit);
        let (_, encoded) = enforce_response_budget(resp, tool_name, max_response_bytes);
        encoded.ok_or(max_response_bytes)
    }

    fn handle_line_outcome(&self, line: &[u8]) -> Result<Option<String>, usize> {
        if line.len() > self.config.max_request_bytes {
            let resp = oversized_request_error_response(line.len(), self.config.max_request_bytes);
            return self.encode_budgeted_reply(resp, None, None).map(Some);
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            return Ok(None);
        }

        let request = match McpRequest::parse_json_slice(line) {
            Ok(req) => req,
            Err(McpRequestParseError::ParseError(msg)) => {
                let resp = error_response(
                    Some(JsonRpcId::Null),
                    JsonRpcError::parse_error(format!("invalid JSON: {msg}")),
                );
                return self.encode_budgeted_reply(resp, None, None).map(Some);
            }
            Err(McpRequestParseError::InvalidRequest { id, message }) => {
                let resp = error_response(
                    Some(id.unwrap_or(JsonRpcId::Null)),
                    JsonRpcError::invalid_request(message),
                );
                return self.encode_budgeted_reply(resp, None, None).map(Some);
            }
        };

        let Some((resp, tool_name, tool_limit)) = self.dispatch_request(&request) else {
            return Ok(None);
        };
        self.encode_budgeted_reply(resp, tool_name.as_deref(), tool_limit)
            .map(Some)
    }

    pub fn handle_line(&self, line: &[u8]) -> Option<String> {
        self.handle_line_outcome(line).ok().flatten()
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
                    let resp =
                        oversized_request_error_response(bytes_read, self.config.max_request_bytes);
                    let line = self.encode_budgeted_reply(resp, None, None).map_err(|cap| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "MAX_MCP_RESPONSE_BYTES ({cap} bytes) is smaller than the minimum valid JSON-RPC error frame"
                            ),
                        )
                    })?;
                    writer.write_all(line.as_bytes())?;
                    writer.write_all(b"\n")?;
                    writer.flush()?;
                }
                ReadLineOutcome::Line(bytes) => {
                    let outcome = self.handle_line_outcome(&bytes).map_err(|cap| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "MAX_MCP_RESPONSE_BYTES ({cap} bytes) is smaller than the minimum valid JSON-RPC error frame"
                            ),
                        )
                    })?;
                    if let Some(reply) = outcome {
                        writer.write_all(reply.as_bytes())?;
                        writer.write_all(b"\n")?;
                        writer.flush()?;
                    }
                }
            }
        }
        Ok(())
    }

    fn dispatch_request(
        &self,
        request: &McpRequest,
    ) -> Option<(McpResponse, Option<String>, Option<usize>)> {
        if request.jsonrpc != "2.0" || request.method.trim().is_empty() {
            return Some((
                error_response(
                    request.id.clone(),
                    JsonRpcError::invalid_request(
                        "expected JSON-RPC 2.0 request with non-empty method",
                    ),
                ),
                None,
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
                    None,
                ))
            }
            "notifications/initialized" | "ping" => {
                if is_notification {
                    return None;
                }
                Some((
                    ok_response(request.id.clone(), McpResponseResult::empty()),
                    None,
                    None,
                ))
            }
            "tools/list" => {
                if is_notification {
                    return None;
                }
                Some((
                    ok_response(
                        request.id.clone(),
                        McpResponseResult::ToolsList(tools_list_payload()),
                    ),
                    None,
                    None,
                ))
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
                    None,
                ))
            }
        }
    }

    fn handle_tools_call(
        &self,
        id: Option<JsonRpcId>,
        params: Option<&McpRequestParams>,
    ) -> (McpResponse, Option<String>, Option<usize>) {
        let (name, arguments) = match params {
            Some(McpRequestParams::ToolsCall(call)) => {
                (call.name.as_str(), call.arguments.as_ref())
            }
            Some(McpRequestParams::Raw(PropertyValue::Object(map))) => {
                for key in map.keys() {
                    if !matches!(key.as_str(), "name" | "arguments" | "_meta") {
                        return (
                            error_response(
                                id,
                                JsonRpcError::invalid_params(format!(
                                    "unknown `tools/call` parameter `{key}`"
                                )),
                            ),
                            None,
                            None,
                        );
                    }
                }
                let Some(name) = map.get("name").and_then(PropertyValue::as_str) else {
                    return (
                        error_response(
                            id,
                            JsonRpcError::invalid_params(
                                "`tools/call` requires string parameter `name`",
                            ),
                        ),
                        None,
                        None,
                    );
                };
                (name, map.get("arguments"))
            }
            Some(McpRequestParams::Empty) => {
                return (
                    error_response(
                        id,
                        JsonRpcError::invalid_params(
                            "`tools/call` requires string parameter `name`",
                        ),
                    ),
                    None,
                    None,
                );
            }
            None | Some(McpRequestParams::Raw(_)) | Some(McpRequestParams::Initialize(_)) => {
                return (
                    error_response(
                        id,
                        JsonRpcError::invalid_params("`tools/call` params must be a JSON object"),
                    ),
                    None,
                    None,
                );
            }
        };

        match dispatch_tool_call(self.service, name, arguments) {
            Ok(tool_result) => {
                let tool_limit = tool_result.response_limit_bytes();
                (
                    ok_response(id, McpResponseResult::ToolCall(Box::new(tool_result))),
                    Some(name.to_owned()),
                    tool_limit,
                )
            }
            Err(rpc_err) => (error_response(id, rpc_err), None, None),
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

#[cfg(not(target_arch = "wasm32"))]
pub fn run_stdio_server(service: &dyn DesignService) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    serve_stdio(service, stdin.lock(), stdout.lock())
}
