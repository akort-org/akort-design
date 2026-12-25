use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::Mutex;

use base64::Engine as _;
use serde_json::{Value, json};

use akort_design::error::{DesignError, DesignResult, ParseDiagnostic};
use akort_design::ir::{
    BlurLook, CodeConnectEntry, CodeConnectLabel, CompiledFigArtifact, McpContentBlock,
    McpMetadataContent, McpScreenshotContent, McpStructuredContent, McpToolResult, PropertyValue,
    ThemeOverlay, VerifyDesignParams, ViewportSpec,
};
use akort_design::limits::MAX_MCP_RESPONSE_BYTES;
use akort_design::mcp::serve_stdio;
use akort_design::traits::DesignService;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RecordedCall {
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
        look: BlurLook,
    },
    GetCodeConnectMap {
        file: String,
        node_ids: Option<Vec<String>>,
    },
    VerifyDesign {
        file: String,
        params: VerifyDesignParams,
    },
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ForcedErrorKind {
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
                actual: 40_000_000,
                max: 33_554_432,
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

pub(crate) struct MockDesignService {
    calls: Mutex<Vec<RecordedCall>>,
    forced_error: Option<ForcedErrorKind>,
    screenshot_raw_png_bytes: Option<usize>,
}

impl MockDesignService {
    pub(crate) fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            forced_error: None,
            screenshot_raw_png_bytes: None,
        }
    }

    pub(crate) fn with_error(kind: ForcedErrorKind) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            forced_error: Some(kind),
            screenshot_raw_png_bytes: None,
        }
    }

    pub(crate) fn with_screenshot_bytes(raw_bytes: usize) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            forced_error: None,
            screenshot_raw_png_bytes: Some(raw_bytes),
        }
    }

    pub(crate) fn take_calls(&self) -> Vec<RecordedCall> {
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
            McpStructuredContent::Metadata(McpMetadataContent {
                xml: xml.to_owned(),
                file: file.to_owned(),
                node_id: node_id.map(str::to_owned),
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
            McpStructuredContent::Custom(BTreeMap::from([
                (
                    "nodeId".to_owned(),
                    PropertyValue::String(node_id.to_owned()),
                ),
                (
                    "framework".to_owned(),
                    PropertyValue::String(client_frameworks.unwrap_or("gpui").to_owned()),
                ),
                (
                    "code".to_owned(),
                    PropertyValue::String("div().flex()".to_owned()),
                ),
            ])),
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
            McpStructuredContent::Custom(BTreeMap::from([
                (
                    "format".to_owned(),
                    PropertyValue::String(format.unwrap_or("json").to_owned()),
                ),
                (
                    "values".to_owned(),
                    PropertyValue::Object(BTreeMap::from([(
                        "Theme.bg.surface".to_owned(),
                        PropertyValue::String("#0f1115".to_owned()),
                    )])),
                ),
            ])),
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
        look: BlurLook,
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
                look,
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
            McpStructuredContent::Screenshot(McpScreenshotContent {
                file: file.to_owned(),
                node_id: node_id.map(str::to_owned),
                compiled_fig_path: Some(".akort/design-cache/abc123.fig".into()),
                compiled_fig_in_memory: false,
                compiled_fig_sha256: "abc123".into(),
                png_sha256: "png123".into(),
                width: 1440,
                height: 900,
                scale_applied: scale.unwrap_or(1.0),
                cache_hit: true,
                blur_kernel: None,
                dither: None,
                diagnostics: Vec::new(),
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

    fn verify_design(
        &self,
        file: &str,
        params: &VerifyDesignParams,
    ) -> DesignResult<McpToolResult> {
        let mode = params.mode_str();
        self.calls
            .lock()
            .expect("lock calls")
            .push(RecordedCall::VerifyDesign {
                file: file.to_owned(),
                params: params.clone(),
            });
        self.check_forced_error()?;
        let params_prop: PropertyValue =
            serde_json::from_str(&serde_json::to_string(params).expect("serialize verify params"))
                .expect("convert verify params to PropertyValue");
        Ok(McpToolResult::ok(
            format!("verify_design({mode}) passed"),
            McpStructuredContent::Custom(BTreeMap::from([
                ("mode".to_owned(), PropertyValue::String(mode.to_owned())),
                ("passed".to_owned(), PropertyValue::Bool(true)),
                ("params".to_owned(), params_prop),
            ])),
        ))
    }
}

pub(crate) fn run_stdio_raw(service: &dyn DesignService, requests: &[String]) -> Vec<String> {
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

pub(crate) fn run_stdio_json(service: &dyn DesignService, requests: &[Value]) -> Vec<Value> {
    let lines: Vec<String> = requests
        .iter()
        .map(|req| serde_json::to_string(req).expect("serialize request"))
        .collect();
    run_stdio_raw(service, &lines)
        .into_iter()
        .map(|line| serde_json::from_str(&line).expect("parse JSON-RPC response"))
        .collect()
}

pub(crate) fn assert_mcp_error_shape(result: &Value, expected_code: &str) {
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
