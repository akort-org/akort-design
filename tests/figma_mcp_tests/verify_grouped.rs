use serde_json::{Value, json};

use akort_design::ir::PropertyValue;
use akort_design::limits::{MAX_MCP_REQUEST_BYTES, MAX_MCP_RESPONSE_BYTES};
use akort_design::mcp::{
    JSONRPC_INVALID_PARAMS, JSONRPC_INVALID_REQUEST, JSONRPC_METHOD_NOT_FOUND, McpServer,
    McpServerConfig, dispatch_grouped,
};

use crate::common::{
    ForcedErrorKind, MockDesignService, assert_mcp_error_shape, run_stdio_json, run_stdio_raw,
};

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

fn prop(value: Value) -> PropertyValue {
    serde_json::from_str(&value.to_string()).expect("parse PropertyValue")
}

#[test]
fn grouped_akort_design_dispatch_and_validation() {
    let service = MockDesignService::new();

    let meta = dispatch_grouped(
        &service,
        Some(&prop(json!({
            "action": "get_metadata",
            "file": "screens/home.akdesign",
            "args": { "maxDepth": 2 }
        }))),
    )
    .expect("grouped get_metadata should succeed");
    assert!(!meta.is_error());
    assert!(meta.has_text_content());

    let verify_ok = dispatch_grouped(
        &service,
        Some(&prop(json!({
            "action": "verify_design",
            "file": "screens/home.akdesign",
            "args": {
                "mode": "diff_design",
                "base": "screens/base.akdesign"
            }
        }))),
    )
    .expect("grouped verify_design should succeed");
    assert!(!verify_ok.is_error());

    let missing_target = dispatch_grouped(
        &service,
        Some(&prop(json!({
            "action": "verify_design",
            "file": "screens/home.akdesign",
            "args": { "mode": "diff_pixels" }
        }))),
    )
    .expect("validation error returns CallToolResult");
    let missing_val = serde_json::to_value(&missing_target).expect("serialize");
    assert_mcp_error_shape(&missing_val, "INVALID_PARAMS");

    let unknown_action = dispatch_grouped(
        &service,
        Some(&prop(json!({
            "action": "delete_artboard",
            "file": "screens/home.akdesign"
        }))),
    )
    .expect_err("unknown grouped action must return -32601");
    assert_eq!(unknown_action.code, JSONRPC_METHOD_NOT_FOUND);

    let unknown_top = dispatch_grouped(
        &service,
        Some(&prop(json!({
            "action": "get_metadata",
            "file": "screens/home.akdesign",
            "extra": 1
        }))),
    )
    .expect_err("unknown top-level key must return -32602");
    assert_eq!(unknown_top.code, JSONRPC_INVALID_PARAMS);

    let unknown_nested = dispatch_grouped(
        &service,
        Some(&prop(json!({
            "action": "get_metadata",
            "file": "screens/home.akdesign",
            "args": { "bogus": true }
        }))),
    )
    .expect_err("unknown nested arg key must return -32602");
    assert_eq!(unknown_nested.code, JSONRPC_INVALID_PARAMS);

    let oversized_service = MockDesignService::with_screenshot_bytes(3_355_443);
    let oversized = dispatch_grouped(
        &oversized_service,
        Some(&prop(json!({
            "action": "get_screenshot",
            "file": "screens/home.akdesign"
        }))),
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
