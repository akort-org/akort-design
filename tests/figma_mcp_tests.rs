#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::Mutex;

use base64::Engine as _;
use serde_json::{Value, json};

use akort_design::error::{DesignError, DesignResult, ParseDiagnostic};
use akort_design::ir::{
    CodeConnectEntry, CodeConnectLabel, CompiledFigArtifact, McpContentBlock, McpToolResult,
    ThemeOverlay, ViewportSpec,
};
use akort_design::limits::{MAX_MCP_REQUEST_BYTES, MAX_MCP_RESPONSE_BYTES};
use akort_design::mcp::{
    GROUPED_TOKEN_BUDGET, GROUPED_TOOL_NAME, JSONRPC_INVALID_PARAMS, JSONRPC_INVALID_REQUEST,
    JSONRPC_METHOD_NOT_FOUND, JSONRPC_PARSE_ERROR, MCP_PROTOCOL_VERSION, McpServer,
    McpServerConfig, STANDALONE_TOKEN_BUDGET, TOOL_REGISTRY, dispatch_grouped, estimate_tokens,
    grouped_schema, serve_stdio, tools_list_payload,
};
use akort_design::traits::DesignService;

#[derive(Debug, Clone, PartialEq)]
enum RecordedCall {
    GetMetadata {
        file: String,
        node_id: Option<String>,
        max_depth: Option<u32>,
    },
    GetDesignContext {
        file: String,
        node_id: String,
        client_frameworks: Option<String>,
        client_languages: Option<String>,
        overlay: Option<ThemeOverlay>,
        viewport: Option<ViewportSpec>,
    },
    GetVariableDefs {
        file: String,
        node_id: Option<String>,
        overlay: Option<ThemeOverlay>,
        format: Option<String>,
    },
    GetScreenshot {
        file: String,
        node_id: Option<String>,
        scale: Option<f32>,
        max_edge: Option<u32>,
        overlay: Option<ThemeOverlay>,
        viewport: Option<ViewportSpec>,
    },
    GetCodeConnectMap {
        file: String,
        node_ids: Option<Vec<String>>,
    },
    VerifyDesign {
        file: String,
        mode: String,
        params: Value,
    },
}

#[derive(Debug, Clone, Copy)]
enum ForcedErrorKind {
    InvalidParams,
    PathOutsideRoot,
    Parse,
    NotFound,
    LimitExceeded,
    ResponseTooLarge,
    UnsupportedFeature,
    UnsupportedPlatformJail,
    ReadOnlyViolation,
    InterruptedTransactionPending,
}

impl ForcedErrorKind {
    fn into_error(self) -> DesignError {
        match self {
            Self::InvalidParams => DesignError::InvalidParams("bad argument value".into()),
            Self::PathOutsideRoot => DesignError::PathOutsideRoot {
                path: "../secret.akdesign".into(),
                reason: "path escapes workspace root".into(),
            },
            Self::Parse => DesignError::Parse(Box::new(ParseDiagnostic {
                file: Some("screens/home.akdesign".into()),
                line: 12,
                col: 5,
                span: (120, 128),
                message: "unexpected token".into(),
                hint: Some("expected `}`".into()),
            })),
            Self::NotFound => DesignError::NotFound("node `missing.id`".into()),
            Self::LimitExceeded => DesignError::LimitExceeded {
                limit: "MAX_RENDER_PIXELS",
                actual: 8_000_000,
                max: 4_194_304,
            },
            Self::ResponseTooLarge => DesignError::ResponseTooLarge {
                actual: 5_000_000,
                max: MAX_MCP_RESPONSE_BYTES,
                hint: "retry with lower scale or maxEdge".into(),
            },
            Self::UnsupportedFeature => {
                DesignError::UnsupportedFeature("video fills are read-only".into())
            }
            Self::UnsupportedPlatformJail => DesignError::UnsupportedPlatformJail,
            Self::ReadOnlyViolation => {
                DesignError::ReadOnlyViolation("MCP surface cannot mutate files".into())
            }
            Self::InterruptedTransactionPending => DesignError::InterruptedTransactionPending {
                tx_id: "tx-2026-0001".into(),
            },
        }
    }
}

struct MockDesignService {
    calls: Mutex<Vec<RecordedCall>>,
    forced_error: Option<ForcedErrorKind>,
    screenshot_raw_png_bytes: Option<usize>,
}

impl MockDesignService {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            forced_error: None,
            screenshot_raw_png_bytes: None,
        }
    }

    fn with_error(kind: ForcedErrorKind) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            forced_error: Some(kind),
            screenshot_raw_png_bytes: None,
        }
    }

    fn with_screenshot_bytes(raw_bytes: usize) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            forced_error: None,
            screenshot_raw_png_bytes: Some(raw_bytes),
        }
    }

    fn take_calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().expect("lock calls").clone()
    }

    fn check_forced_error(&self) -> DesignResult<()> {
        if let Some(kind) = self.forced_error {
            return Err(kind.into_error());
        }
        Ok(())
    }
}

fn synthetic_png_bytes(len: usize) -> Vec<u8> {
    let mut bytes = vec![0xABu8; len];
    let sig = [0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let copy_len = sig.len().min(bytes.len());
    bytes[..copy_len].copy_from_slice(&sig[..copy_len]);
    bytes
}

impl DesignService for MockDesignService {
    fn compile_to_fig(
        &self,
        _file: &str,
        _overlay: Option<&ThemeOverlay>,
        _viewport: Option<&ViewportSpec>,
    ) -> DesignResult<CompiledFigArtifact> {
        self.check_forced_error()?;
        Ok(CompiledFigArtifact {
            path: ".akort/design-cache/abc123.fig".into(),
            sha256: "abc123".into(),
            bytes_len: 1024,
            cache_hit: true,
        })
    }

    fn get_metadata(
        &self,
        file: &str,
        node_id: Option<&str>,
        max_depth: Option<u32>,
    ) -> DesignResult<McpToolResult> {
        self.calls
            .lock()
            .expect("lock calls")
            .push(RecordedCall::GetMetadata {
                file: file.to_owned(),
                node_id: node_id.map(str::to_owned),
                max_depth,
            });
        self.check_forced_error()?;
        let xml =
            r#"<frame id="dashboard" name="Dashboard" x="0" y="0" width="1440" height="900"/>"#;
        Ok(McpToolResult::ok(
            xml,
            json!({
                "file": file,
                "xml": xml,
            }),
        ))
    }

    fn get_design_context(
        &self,
        file: &str,
        node_id: &str,
        client_frameworks: Option<&str>,
        client_languages: Option<&str>,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<McpToolResult> {
        self.calls
            .lock()
            .expect("lock calls")
            .push(RecordedCall::GetDesignContext {
                file: file.to_owned(),
                node_id: node_id.to_owned(),
                client_frameworks: client_frameworks.map(str::to_owned),
                client_languages: client_languages.map(str::to_owned),
                overlay: overlay.cloned(),
                viewport: viewport.cloned(),
            });
        self.check_forced_error()?;
        Ok(McpToolResult::ok(
            format!("Context for {node_id}"),
            json!({
                "nodeId": node_id,
                "framework": client_frameworks.unwrap_or("gpui"),
                "code": "div().flex()",
            }),
        ))
    }

    fn get_variable_defs(
        &self,
        file: &str,
        node_id: Option<&str>,
        overlay: Option<&ThemeOverlay>,
        format: Option<&str>,
    ) -> DesignResult<McpToolResult> {
        self.calls
            .lock()
            .expect("lock calls")
            .push(RecordedCall::GetVariableDefs {
                file: file.to_owned(),
                node_id: node_id.map(str::to_owned),
                overlay: overlay.cloned(),
                format: format.map(str::to_owned),
            });
        self.check_forced_error()?;
        Ok(McpToolResult::ok(
            "Resolved 4 tokens",
            json!({
                "format": format.unwrap_or("json"),
                "values": { "Theme.bg.surface": "#0f1115" },
            }),
        ))
    }

    fn get_screenshot(
        &self,
        file: &str,
        node_id: Option<&str>,
        scale: Option<f32>,
        max_edge: Option<u32>,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<McpToolResult> {
        self.calls
            .lock()
            .expect("lock calls")
            .push(RecordedCall::GetScreenshot {
                file: file.to_owned(),
                node_id: node_id.map(str::to_owned),
                scale,
                max_edge,
                overlay: overlay.cloned(),
                viewport: viewport.cloned(),
            });
        self.check_forced_error()?;
        let raw = synthetic_png_bytes(self.screenshot_raw_png_bytes.unwrap_or(64));
        let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
        Ok(McpToolResult::ok_with_blocks(
            format!("Rendered screenshot ({} bytes PNG)", raw.len()),
            vec![McpContentBlock::Image {
                data: b64,
                mime_type: "image/png".into(),
            }],
            json!({
                "figPath": ".akort/design-cache/abc123.fig",
                "sha256": "abc123",
                "width": 1440,
                "height": 900,
                "pngBytes": raw.len(),
            }),
        ))
    }

    fn get_code_connect_map(
        &self,
        file: &str,
        node_ids: Option<&[String]>,
    ) -> DesignResult<BTreeMap<String, CodeConnectEntry>> {
        self.calls
            .lock()
            .expect("lock calls")
            .push(RecordedCall::GetCodeConnectMap {
                file: file.to_owned(),
                node_ids: node_ids.map(<[String]>::to_vec),
            });
        self.check_forced_error()?;
        let mut map = BTreeMap::new();
        map.insert(
            "header".into(),
            CodeConnectEntry {
                node_id: "header".into(),
                source: "crates/akort-gpui/src/views/dashboard.rs".into(),
                component_name: "DashboardHeader".into(),
                label: CodeConnectLabel::Gpui,
                prop_map: BTreeMap::new(),
            },
        );
        if let Some(ids) = node_ids {
            map.retain(|k, _| ids.iter().any(|wanted| wanted == k));
        }
        Ok(map)
    }

    fn verify_design(&self, file: &str, mode: &str, params: &Value) -> DesignResult<McpToolResult> {
        self.calls
            .lock()
            .expect("lock calls")
            .push(RecordedCall::VerifyDesign {
                file: file.to_owned(),
                mode: mode.to_owned(),
                params: params.clone(),
            });
        self.check_forced_error()?;
        Ok(McpToolResult::ok(
            format!("verify_design({mode}) passed"),
            json!({
                "mode": mode,
                "passed": true,
                "params": params,
            }),
        ))
    }
}

fn run_stdio_raw(service: &dyn DesignService, requests: &[String]) -> Vec<String> {
    let mut input = String::new();
    for line in requests {
        input.push_str(line);
        input.push('\n');
    }
    let reader = Cursor::new(input.into_bytes());
    let mut output = Vec::new();
    serve_stdio(service, reader, &mut output).expect("serve_stdio should succeed");
    let text = String::from_utf8(output).expect("valid utf-8 stdio output");
    text.lines().map(str::to_owned).collect()
}

fn run_stdio_json(service: &dyn DesignService, requests: &[Value]) -> Vec<Value> {
    let lines: Vec<String> = requests
        .iter()
        .map(|req| serde_json::to_string(req).expect("serialize request"))
        .collect();
    run_stdio_raw(service, &lines)
        .into_iter()
        .map(|line| serde_json::from_str(&line).expect("parse JSON-RPC response"))
        .collect()
}

fn assert_mcp_error_shape(result: &Value, expected_code: &str) {
    assert_eq!(result["isError"], json!(true), "expected isError: true");
    let content = result["content"]
        .as_array()
        .expect("error CallToolResult must include content array");
    assert!(!content.is_empty(), "error content must be non-empty");
    assert_eq!(content[0]["type"], json!("text"));
    let text = content[0]["text"]
        .as_str()
        .expect("content[0].text must be string");
    assert!(!text.is_empty(), "content[0].text must be non-empty");

    let error_obj = &result["structuredContent"]["error"];
    assert_eq!(
        error_obj["code"],
        json!(expected_code),
        "unexpected structuredContent.error.code in {result}"
    );
    let msg = error_obj["message"]
        .as_str()
        .expect("structuredContent.error.message must be string");
    assert!(
        !msg.is_empty(),
        "structuredContent.error.message must be non-empty"
    );
}

#[test]
fn token_budgets_enforced_on_real_serialized_schemas() {
    let tools_list = tools_list_payload();
    let standalone_tokens = estimate_tokens(&tools_list);
    assert!(
        standalone_tokens <= STANDALONE_TOKEN_BUDGET,
        "standalone tools/list exceeded budget: {standalone_tokens} > {STANDALONE_TOKEN_BUDGET}"
    );
    assert_eq!(
        standalone_tokens,
        serde_json::to_string(&tools_list)
            .expect("serialize tools_list")
            .len()
            .div_ceil(4)
    );

    let tools = tools_list["tools"]
        .as_array()
        .expect("tools/list must contain tools array");
    let names: Vec<&str> = tools
        .iter()
        .map(|t| t["name"].as_str().expect("tool name"))
        .collect();
    assert_eq!(
        names,
        [
            "get_metadata",
            "get_design_context",
            "get_variable_defs",
            "get_screenshot",
            "get_code_connect_map",
            "verify_design",
        ]
    );
    assert_eq!(tools.len(), TOOL_REGISTRY.len());

    for (tool_val, spec) in tools.iter().zip(TOOL_REGISTRY.iter()) {
        assert_eq!(tool_val["name"], json!(spec.name));
        let schema = &tool_val["inputSchema"];
        assert_eq!(schema["type"], json!("object"));
        assert_eq!(schema["additionalProperties"], json!(false));
        let props = schema["properties"].as_object().expect("properties object");
        assert_eq!(props.len(), spec.params.len());
        let required: Vec<&str> = schema["required"]
            .as_array()
            .expect("required array")
            .iter()
            .map(|v| v.as_str().expect("required str"))
            .collect();
        for param in spec.params {
            assert!(
                props.contains_key(param.name),
                "schema missing param `{}` for `{}`",
                param.name,
                spec.name
            );
            assert_eq!(
                required.contains(&param.name),
                param.required,
                "required mismatch for `{}` on `{}`",
                param.name,
                spec.name
            );
        }

        let expected_modes: Vec<_> = spec
            .verify_modes
            .iter()
            .filter(|m| {
                !m.required_params.is_empty()
                    || spec
                        .params
                        .iter()
                        .any(|p| !p.required && !m.allowed_params.contains(&p.name))
            })
            .collect();
        if expected_modes.is_empty() {
            assert!(
                schema.get("allOf").is_none(),
                "unexpected allOf constraint on `{}`",
                spec.name
            );
        } else {
            let all_of = schema["allOf"]
                .as_array()
                .expect("verify_design schema must include allOf mode constraints");
            assert_eq!(all_of.len(), expected_modes.len());
            for (rule, mode_spec) in all_of.iter().zip(expected_modes.iter()) {
                assert_eq!(
                    rule["if"]["properties"]["mode"]["const"],
                    json!(mode_spec.mode)
                );
                assert_eq!(rule["if"]["required"], json!(["mode"]));
                let then_obj = rule["then"].as_object().expect("then object");
                if mode_spec.required_params.is_empty() {
                    assert!(
                        then_obj.get("required").is_none(),
                        "unexpected required params for mode `{}`",
                        mode_spec.mode
                    );
                } else {
                    assert_eq!(
                        then_obj.get("required"),
                        Some(&json!(mode_spec.required_params))
                    );
                }
                let expected_disallowed: Vec<&str> = spec
                    .params
                    .iter()
                    .filter(|p| !p.required && !mode_spec.allowed_params.contains(&p.name))
                    .map(|p| p.name)
                    .collect();
                let disallowed_props = then_obj["properties"]
                    .as_object()
                    .expect("then.properties object");
                assert_eq!(disallowed_props.len(), expected_disallowed.len());
                for name in &expected_disallowed {
                    assert_eq!(
                        disallowed_props.get(*name),
                        Some(&json!(false)),
                        "param `{name}` must be disallowed for mode `{}`",
                        mode_spec.mode
                    );
                }
                for name in mode_spec.allowed_params {
                    assert!(
                        !disallowed_props.contains_key(*name),
                        "allowed param `{name}` must not be disallowed for mode `{}`",
                        mode_spec.mode
                    );
                }
            }
        }
    }

    let verify_schema = tools
        .iter()
        .find(|t| t["name"] == json!("verify_design"))
        .expect("verify_design tool")["inputSchema"]["allOf"]
        .as_array()
        .expect("verify_design allOf array");
    assert_eq!(
        verify_schema,
        &[
            json!({
                "if": {
                    "properties": { "mode": { "const": "lint" } },
                    "required": ["mode"]
                },
                "then": {
                    "properties": {
                        "size": false,
                        "target": false,
                        "scale": false,
                        "threshold": false,
                        "ignoreAa": false,
                        "base": false,
                        "visual": false
                    }
                }
            }),
            json!({
                "if": {
                    "properties": { "mode": { "const": "overlaps" } },
                    "required": ["mode"]
                },
                "then": {
                    "properties": {
                        "preset": false,
                        "themeMode": false,
                        "allModes": false,
                        "target": false,
                        "scale": false,
                        "threshold": false,
                        "ignoreAa": false,
                        "base": false,
                        "visual": false
                    }
                }
            }),
            json!({
                "if": {
                    "properties": { "mode": { "const": "diff_pixels" } },
                    "required": ["mode"]
                },
                "then": {
                    "required": ["target"],
                    "properties": {
                        "preset": false,
                        "themeMode": false,
                        "allModes": false,
                        "allViewports": false,
                        "size": false,
                        "base": false,
                        "visual": false
                    }
                }
            }),
            json!({
                "if": {
                    "properties": { "mode": { "const": "diff_design" } },
                    "required": ["mode"]
                },
                "then": {
                    "required": ["base"],
                    "properties": {
                        "preset": false,
                        "themeMode": false,
                        "allModes": false,
                        "allViewports": false,
                        "size": false,
                        "target": false,
                        "scale": false,
                        "threshold": false,
                        "ignoreAa": false
                    }
                }
            }),
        ]
    );

    let grouped = grouped_schema();
    let grouped_tokens = estimate_tokens(&grouped);
    assert!(
        grouped_tokens <= GROUPED_TOKEN_BUDGET,
        "grouped akort.design schema exceeded budget: {grouped_tokens} > {GROUPED_TOKEN_BUDGET}"
    );
    assert_eq!(grouped["name"], json!(GROUPED_TOOL_NAME));
    let grouped_actions: Vec<&str> = grouped["inputSchema"]["properties"]["action"]["enum"]
        .as_array()
        .expect("grouped action enum")
        .iter()
        .map(|v| v.as_str().expect("action name"))
        .collect();
    assert_eq!(grouped_actions, names);
}

#[test]
fn stdio_lifecycle_and_all_six_tools_success() {
    let service = MockDesignService::new();
    let requests = [
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "test-peer", "version": "1.0" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "ping"
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/list"
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "get_metadata",
                "arguments": {
                    "file": "screens/home.akdesign",
                    "nodeId": "dashboard",
                    "maxDepth": 3
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "get_design_context",
                "arguments": {
                    "file": "screens/home.akdesign",
                    "nodeId": "header",
                    "clientFrameworks": "gpui",
                    "clientLanguages": "rust",
                    "mode": "Theme=light",
                    "theme": "themes/midnight.akdesign",
                    "size": "1280x720"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "get_variable_defs",
                "arguments": {
                    "file": "screens/home.akdesign",
                    "nodeId": "header",
                    "mode": "Theme=dark",
                    "theme": "themes/midnight.akdesign",
                    "format": "gpui"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "get_screenshot",
                "arguments": {
                    "file": "screens/home.akdesign",
                    "nodeId": "dashboard",
                    "scale": 1.5,
                    "maxEdge": 1024,
                    "mode": "Theme=light",
                    "size": "1440x900"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": {
                "name": "get_code_connect_map",
                "arguments": {
                    "file": "screens/home.akdesign",
                    "nodeIds": ["header"]
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "verify_design",
                "arguments": {
                    "file": "screens/home.akdesign",
                    "mode": "lint",
                    "preset": "strict",
                    "allModes": true,
                    "allViewports": false
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "verify_design",
                "arguments": {
                    "file": "screens/home.akdesign",
                    "mode": "overlaps",
                    "nodeId": "dashboard",
                    "size": "390x844"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "verify_design",
                "arguments": {
                    "file": "screens/home.akdesign",
                    "mode": "diff_pixels",
                    "target": "captures/home.png",
                    "scale": 2.0,
                    "threshold": 0.1,
                    "ignoreAa": true
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "verify_design",
                "arguments": {
                    "file": "screens/home.akdesign",
                    "mode": "diff_design",
                    "base": "screens/home.base.akdesign",
                    "visual": true
                }
            }
        }),
    ];

    let responses = run_stdio_json(&service, &requests);
    assert_eq!(responses.len(), 12, "notification must emit zero responses");

    assert_eq!(responses[0]["id"], json!(1));
    assert_eq!(
        responses[0]["result"]["protocolVersion"],
        json!(MCP_PROTOCOL_VERSION)
    );
    assert_eq!(
        responses[0]["result"]["serverInfo"]["name"],
        json!("akort-design")
    );

    assert_eq!(responses[1]["id"], json!(2));
    assert_eq!(responses[1]["result"], json!({}));

    assert_eq!(responses[2]["id"], json!(3));
    assert!(estimate_tokens(&responses[2]["result"]) <= STANDALONE_TOKEN_BUDGET);

    let meta = &responses[3]["result"];
    assert_eq!(meta["isError"], json!(false));
    assert_eq!(meta["content"][0]["type"], json!("text"));
    assert!(meta["structuredContent"]["xml"].is_string());

    let ctx = &responses[4]["result"];
    assert_eq!(ctx["isError"], json!(false));
    assert_eq!(ctx["content"][0]["type"], json!("text"));
    assert_eq!(ctx["structuredContent"]["nodeId"], json!("header"));

    let vars = &responses[5]["result"];
    assert_eq!(vars["isError"], json!(false));
    assert_eq!(vars["structuredContent"]["format"], json!("gpui"));

    let shot = &responses[6]["result"];
    assert_eq!(shot["isError"], json!(false));
    assert_eq!(shot["content"][0]["type"], json!("text"));
    assert_eq!(shot["content"][1]["type"], json!("image"));
    assert_eq!(shot["content"][1]["mimeType"], json!("image/png"));
    assert!(!shot["content"][1]["data"].as_str().expect("b64").is_empty());
    assert_eq!(shot["structuredContent"]["width"], json!(1440));

    let cc = &responses[7]["result"];
    assert_eq!(cc["isError"], json!(false));
    assert_eq!(cc["content"][0]["type"], json!("text"));
    assert_eq!(
        cc["structuredContent"]["header"],
        json!({
            "source": "crates/akort-gpui/src/views/dashboard.rs",
            "componentName": "DashboardHeader",
            "label": "gpui",
        })
    );

    for (idx, expected_mode) in [
        (8, "lint"),
        (9, "overlaps"),
        (10, "diff_pixels"),
        (11, "diff_design"),
    ] {
        let verify = &responses[idx]["result"];
        assert_eq!(verify["isError"], json!(false));
        assert_eq!(verify["content"][0]["type"], json!("text"));
        assert_eq!(verify["structuredContent"]["mode"], json!(expected_mode));
    }

    let calls = service.take_calls();
    assert_eq!(calls.len(), 9);
    assert_eq!(
        calls[0],
        RecordedCall::GetMetadata {
            file: "screens/home.akdesign".into(),
            node_id: Some("dashboard".into()),
            max_depth: Some(3),
        }
    );
    assert_eq!(
        calls[1],
        RecordedCall::GetDesignContext {
            file: "screens/home.akdesign".into(),
            node_id: "header".into(),
            client_frameworks: Some("gpui".into()),
            client_languages: Some("rust".into()),
            overlay: Some(ThemeOverlay {
                active_modes: BTreeMap::from([("Theme".into(), "light".into())]),
                token_overrides: BTreeMap::new(),
                theme_file: Some("themes/midnight.akdesign".into()),
            }),
            viewport: Some(ViewportSpec {
                name: None,
                width: 1280,
                height: 720,
                scale: 1.0,
            }),
        }
    );
    assert_eq!(
        calls[2],
        RecordedCall::GetVariableDefs {
            file: "screens/home.akdesign".into(),
            node_id: Some("header".into()),
            overlay: Some(ThemeOverlay {
                active_modes: BTreeMap::from([("Theme".into(), "dark".into())]),
                token_overrides: BTreeMap::new(),
                theme_file: Some("themes/midnight.akdesign".into()),
            }),
            format: Some("gpui".into()),
        }
    );
    assert_eq!(
        calls[3],
        RecordedCall::GetScreenshot {
            file: "screens/home.akdesign".into(),
            node_id: Some("dashboard".into()),
            scale: Some(1.5),
            max_edge: Some(1024),
            overlay: Some(ThemeOverlay {
                active_modes: BTreeMap::from([("Theme".into(), "light".into())]),
                token_overrides: BTreeMap::new(),
                theme_file: None,
            }),
            viewport: Some(ViewportSpec {
                name: None,
                width: 1440,
                height: 900,
                scale: 1.0,
            }),
        }
    );
    assert_eq!(
        calls[4],
        RecordedCall::GetCodeConnectMap {
            file: "screens/home.akdesign".into(),
            node_ids: Some(vec!["header".into()]),
        }
    );
    assert_eq!(
        calls[5],
        RecordedCall::VerifyDesign {
            file: "screens/home.akdesign".into(),
            mode: "lint".into(),
            params: json!({
                "preset": "strict",
                "allModes": true,
                "allViewports": false,
            }),
        }
    );
    assert_eq!(
        calls[6],
        RecordedCall::VerifyDesign {
            file: "screens/home.akdesign".into(),
            mode: "overlaps".into(),
            params: json!({
                "nodeId": "dashboard",
                "size": "390x844",
            }),
        }
    );
    assert_eq!(
        calls[7],
        RecordedCall::VerifyDesign {
            file: "screens/home.akdesign".into(),
            mode: "diff_pixels".into(),
            params: json!({
                "target": "captures/home.png",
                "scale": 2.0,
                "threshold": 0.1,
                "ignoreAa": true,
            }),
        }
    );
    assert_eq!(
        calls[8],
        RecordedCall::VerifyDesign {
            file: "screens/home.akdesign".into(),
            mode: "diff_design".into(),
            params: json!({
                "base": "screens/home.base.akdesign",
                "visual": true,
            }),
        }
    );
}

#[test]
fn unknown_tool_and_unknown_argument_key_jsonrpc_errors() {
    let service = MockDesignService::new();
    let raw_requests = [
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "write_file",
                "arguments": { "file": "screens/home.akdesign" }
            }
        }))
        .expect("serialize"),
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "get_metadata",
                "arguments": {
                    "file": "screens/home.akdesign",
                    "unexpectedKey": 42
                }
            }
        }))
        .expect("serialize"),
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "verify_design",
                "arguments": {
                    "file": "screens/home.akdesign",
                    "mode": "lint",
                    "bogusFlag": true
                }
            }
        }))
        .expect("serialize"),
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "get_metadata",
                "arguments": ["not-an-object"]
            }
        }))
        .expect("serialize"),
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "resources/write"
        }))
        .expect("serialize"),
        "{not valid json".to_owned(),
        serde_json::to_string(&json!({
            "jsonrpc": "1.0",
            "id": 6,
            "method": "ping"
        }))
        .expect("serialize"),
    ];

    let responses: Vec<Value> = run_stdio_raw(&service, &raw_requests)
        .into_iter()
        .map(|line| serde_json::from_str(&line).expect("parse response"))
        .collect();

    assert_eq!(responses.len(), 7);
    assert_eq!(
        responses[0]["error"]["code"],
        json!(JSONRPC_METHOD_NOT_FOUND)
    );
    assert_eq!(responses[1]["error"]["code"], json!(JSONRPC_INVALID_PARAMS));
    assert_eq!(responses[2]["error"]["code"], json!(JSONRPC_INVALID_PARAMS));
    assert_eq!(responses[3]["error"]["code"], json!(JSONRPC_INVALID_PARAMS));
    assert_eq!(
        responses[4]["error"]["code"],
        json!(JSONRPC_METHOD_NOT_FOUND)
    );
    assert_eq!(responses[5]["id"], Value::Null);
    assert_eq!(responses[5]["error"]["code"], json!(JSONRPC_PARSE_ERROR));
    assert_eq!(
        responses[6]["error"]["code"],
        json!(JSONRPC_INVALID_REQUEST)
    );
    assert!(
        service.take_calls().is_empty(),
        "rejected protocol requests must never invoke DesignService"
    );
}

#[test]
fn verify_design_per_mode_validation_and_missing_required_args() {
    let service = MockDesignService::new();
    let requests = [
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "verify_design",
                "arguments": {
                    "file": "screens/home.akdesign",
                    "mode": "diff_pixels"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "verify_design",
                "arguments": {
                    "file": "screens/home.akdesign",
                    "mode": "diff_design"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "verify_design",
                "arguments": {
                    "file": "screens/home.akdesign",
                    "mode": "lint",
                    "target": "captures/home.png"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "verify_design",
                "arguments": {
                    "file": "screens/home.akdesign",
                    "mode": "diff_pixels",
                    "target": "captures/home.png",
                    "base": "screens/other.akdesign"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "verify_design",
                "arguments": {
                    "file": "screens/home.akdesign",
                    "mode": "mutate"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "get_design_context",
                "arguments": {
                    "file": "screens/home.akdesign"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "get_screenshot",
                "arguments": {
                    "file": "screens/home.akdesign",
                    "size": "not-a-size"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": {
                "name": "get_screenshot",
                "arguments": {
                    "file": "screens/home.akdesign",
                    "scale": 0.0
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "get_variable_defs",
                "arguments": {
                    "file": "screens/home.akdesign",
                    "format": "xml"
                }
            }
        }),
    ];

    let responses = run_stdio_json(&service, &requests);
    assert_eq!(responses.len(), requests.len());
    for resp in &responses {
        assert!(resp.get("error").is_none(), "expected CallToolResult error");
        assert_mcp_error_shape(&resp["result"], "INVALID_PARAMS");
    }
    assert!(
        responses[0]["result"]["content"][0]["text"]
            .as_str()
            .expect("text")
            .contains("target")
    );
    assert!(
        responses[1]["result"]["content"][0]["text"]
            .as_str()
            .expect("text")
            .contains("base")
    );
    assert!(
        service.take_calls().is_empty(),
        "validation failures must not invoke DesignService"
    );
}

#[test]
fn every_design_error_maps_to_mcp_compliant_error_result() {
    let cases = [
        (ForcedErrorKind::InvalidParams, "INVALID_PARAMS"),
        (ForcedErrorKind::PathOutsideRoot, "PATH_OUTSIDE_ROOT"),
        (ForcedErrorKind::Parse, "PARSE_ERROR"),
        (ForcedErrorKind::NotFound, "NOT_FOUND"),
        (ForcedErrorKind::LimitExceeded, "LIMIT_EXCEEDED"),
        (ForcedErrorKind::ResponseTooLarge, "LIMIT_EXCEEDED"),
        (ForcedErrorKind::UnsupportedFeature, "UNSUPPORTED_FEATURE"),
        (
            ForcedErrorKind::UnsupportedPlatformJail,
            "UNSUPPORTED_FEATURE",
        ),
        (ForcedErrorKind::ReadOnlyViolation, "READ_ONLY_VIOLATION"),
        (
            ForcedErrorKind::InterruptedTransactionPending,
            "INTERRUPTED_TRANSACTION_PENDING",
        ),
    ];

    for (idx, (kind, expected_code)) in cases.iter().enumerate() {
        let service = MockDesignService::with_error(*kind);
        let req = json!({
            "jsonrpc": "2.0",
            "id": idx + 1,
            "method": "tools/call",
            "params": {
                "name": "get_metadata",
                "arguments": { "file": "screens/home.akdesign" }
            }
        });
        let responses = run_stdio_json(&service, &[req]);
        assert_eq!(responses.len(), 1);
        assert!(responses[0].get("error").is_none());
        assert_mcp_error_shape(&responses[0]["result"], expected_code);
    }
}

#[test]
fn oversized_request_over_256_kib_rejected_before_json_parse() {
    let service = MockDesignService::new();
    let padding = "a".repeat(MAX_MCP_REQUEST_BYTES + 1024);
    let oversized_line = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"get_metadata","arguments":{{"file":"{padding}"}}}}}}"#
    );
    assert!(oversized_line.len() > MAX_MCP_REQUEST_BYTES);

    let follow_up = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "ping"
    }))
    .expect("serialize ping");

    let responses: Vec<Value> = run_stdio_raw(&service, &[oversized_line, follow_up])
        .into_iter()
        .map(|line| serde_json::from_str(&line).expect("parse response"))
        .collect();

    assert_eq!(responses.len(), 2);
    assert_eq!(responses[0]["id"], Value::Null);
    assert_eq!(
        responses[0]["error"]["code"],
        json!(JSONRPC_INVALID_REQUEST)
    );
    assert_eq!(
        responses[0]["error"]["data"]["code"],
        json!("LIMIT_EXCEEDED")
    );
    assert_eq!(responses[1]["id"], json!(2));
    assert_eq!(responses[1]["result"], json!({}));
    assert!(
        service.take_calls().is_empty(),
        "oversized request must be rejected before JSON parse and dispatch"
    );
}

#[test]
fn oversized_screenshot_raw_over_4_mib_rejected_before_emit() {
    let raw_len = MAX_MCP_RESPONSE_BYTES + 128 * 1024;
    assert!(raw_len > MAX_MCP_RESPONSE_BYTES);
    let service = MockDesignService::with_screenshot_bytes(raw_len);
    let req = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "get_screenshot",
            "arguments": {
                "file": "screens/home.akdesign",
                "scale": 4.0
            }
        }
    }))
    .expect("serialize");

    let raw_lines = run_stdio_raw(&service, &[req]);
    assert_eq!(raw_lines.len(), 1);
    assert!(
        raw_lines[0].len() <= MAX_MCP_RESPONSE_BYTES,
        "emitted response exceeded MAX_MCP_RESPONSE_BYTES: {}",
        raw_lines[0].len()
    );
    let resp: Value = serde_json::from_str(&raw_lines[0]).expect("parse response");
    assert_mcp_error_shape(&resp["result"], "LIMIT_EXCEEDED");
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .expect("error text");
    assert!(text.contains("scale") && text.contains("maxEdge"));
}

#[test]
fn oversized_screenshot_3_2_mib_raw_exceeding_4_mib_after_base64_and_jsonrpc_rejected() {
    // 3.2 MiB raw PNG is strictly < 4 MiB raw, but base64 + JSON-RPC envelope exceeds 4 MiB.
    let raw_3_2_mib = 3_355_443usize;
    assert!(raw_3_2_mib < MAX_MCP_RESPONSE_BYTES);

    // Boundary PNG where BOTH raw and base64 alone are < 4 MiB, but JSON-RPC envelope tips over.
    let raw_envelope_edge = 3_145_650usize;
    assert!(raw_envelope_edge < MAX_MCP_RESPONSE_BYTES);
    let b64_edge_len = raw_envelope_edge.div_ceil(3) * 4;
    assert!(b64_edge_len < MAX_MCP_RESPONSE_BYTES);

    for raw_len in [raw_3_2_mib, raw_envelope_edge] {
        let service = MockDesignService::with_screenshot_bytes(raw_len);
        let req = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "get_screenshot",
                "arguments": {
                    "file": "screens/home.akdesign",
                    "scale": 2.0
                }
            }
        }))
        .expect("serialize");

        let raw_lines = run_stdio_raw(&service, &[req]);
        assert_eq!(raw_lines.len(), 1);
        assert!(
            raw_lines[0].len() <= MAX_MCP_RESPONSE_BYTES,
            "emitted wire bytes ({}) exceeded MAX_MCP_RESPONSE_BYTES for raw {raw_len}",
            raw_lines[0].len()
        );
        assert!(
            raw_lines[0].len() < 2048,
            "rejected oversized response should be compact error payload"
        );
        let resp: Value = serde_json::from_str(&raw_lines[0]).expect("parse response");
        assert_eq!(resp["id"], json!(10));
        assert_mcp_error_shape(&resp["result"], "LIMIT_EXCEEDED");
        let text = resp["result"]["content"][0]["text"]
            .as_str()
            .expect("error text");
        assert!(
            text.contains("scale") && text.contains("maxEdge"),
            "error text should direct caller to lower scale/maxEdge: {text}"
        );
    }

    let small_service = MockDesignService::with_screenshot_bytes(16 * 1024);
    let ok_req = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 11,
        "method": "tools/call",
        "params": {
            "name": "get_screenshot",
            "arguments": { "file": "screens/home.akdesign" }
        }
    }))
    .expect("serialize");
    let ok_lines = run_stdio_raw(&small_service, &[ok_req]);
    assert_eq!(ok_lines.len(), 1);
    assert!(ok_lines[0].len() <= MAX_MCP_RESPONSE_BYTES);
    let ok_resp: Value = serde_json::from_str(&ok_lines[0]).expect("parse ok response");
    assert_eq!(ok_resp["result"]["isError"], json!(false));
    assert_eq!(ok_resp["result"]["content"][1]["type"], json!("image"));
}

#[test]
fn grouped_akort_design_dispatch_and_validation() {
    let service = MockDesignService::new();

    let meta = dispatch_grouped(
        &service,
        Some(&json!({
            "action": "get_metadata",
            "file": "screens/home.akdesign",
            "args": { "maxDepth": 2 }
        })),
    )
    .expect("grouped get_metadata should succeed");
    assert!(!meta.is_error());
    assert!(meta.has_text_content());

    let verify_ok = dispatch_grouped(
        &service,
        Some(&json!({
            "action": "verify_design",
            "file": "screens/home.akdesign",
            "args": {
                "mode": "diff_design",
                "base": "screens/base.akdesign"
            }
        })),
    )
    .expect("grouped verify_design should succeed");
    assert!(!verify_ok.is_error());

    let missing_target = dispatch_grouped(
        &service,
        Some(&json!({
            "action": "verify_design",
            "file": "screens/home.akdesign",
            "args": { "mode": "diff_pixels" }
        })),
    )
    .expect("validation error returns CallToolResult");
    let missing_val = serde_json::to_value(&missing_target).expect("serialize");
    assert_mcp_error_shape(&missing_val, "INVALID_PARAMS");

    let unknown_action = dispatch_grouped(
        &service,
        Some(&json!({
            "action": "delete_artboard",
            "file": "screens/home.akdesign"
        })),
    )
    .expect_err("unknown grouped action must return -32601");
    assert_eq!(unknown_action.code, JSONRPC_METHOD_NOT_FOUND);

    let unknown_top = dispatch_grouped(
        &service,
        Some(&json!({
            "action": "get_metadata",
            "file": "screens/home.akdesign",
            "extra": 1
        })),
    )
    .expect_err("unknown top-level key must return -32602");
    assert_eq!(unknown_top.code, JSONRPC_INVALID_PARAMS);

    let unknown_nested = dispatch_grouped(
        &service,
        Some(&json!({
            "action": "get_metadata",
            "file": "screens/home.akdesign",
            "args": { "bogus": true }
        })),
    )
    .expect_err("unknown nested arg key must return -32602");
    assert_eq!(unknown_nested.code, JSONRPC_INVALID_PARAMS);

    let oversized_service = MockDesignService::with_screenshot_bytes(3_355_443);
    let oversized = dispatch_grouped(
        &oversized_service,
        Some(&json!({
            "action": "get_screenshot",
            "file": "screens/home.akdesign"
        })),
    )
    .expect("oversized grouped screenshot returns CallToolResult");
    let oversized_val = serde_json::to_value(&oversized).expect("serialize");
    assert_mcp_error_shape(&oversized_val, "LIMIT_EXCEEDED");

    let custom_server = McpServer::with_config(
        &service,
        McpServerConfig {
            max_request_bytes: 512,
            max_response_bytes: MAX_MCP_RESPONSE_BYTES,
        },
    );
    assert_eq!(custom_server.config().max_request_bytes, 512);
    let too_big_reply = custom_server
        .handle_line(&[b'x'; 600])
        .expect("oversized line returns error");
    let too_big_val: Value = serde_json::from_str(&too_big_reply).expect("parse error");
    assert_eq!(too_big_val["error"]["code"], json!(JSONRPC_INVALID_REQUEST));
}
