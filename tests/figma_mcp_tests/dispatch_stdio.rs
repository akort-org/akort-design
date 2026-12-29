use std::collections::BTreeMap;

use serde_json::{Value, json};

use akort_design::ir::{BlurKernel, BlurLook, ThemeOverlay, VerifyDesignParams, ViewportSpec};
use akort_design::mcp::{
    JSONRPC_INVALID_PARAMS, JSONRPC_INVALID_REQUEST, JSONRPC_METHOD_NOT_FOUND, JSONRPC_PARSE_ERROR,
    MCP_PROTOCOL_VERSION, McpServer, STANDALONE_TOKEN_BUDGET, estimate_tokens,
};

use crate::common::{MockDesignService, RecordedCall, run_stdio_json, run_stdio_raw};

#[test]
fn stdio_lifecycle_and_all_six_file_tools_success() {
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
                    "size": "1440x900",
                    "blurKernel": "gaussian",
                    "dither": false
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
            look: BlurLook {
                kernel: BlurKernel::Gaussian,
                dither: false,
            },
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
            params: VerifyDesignParams::Lint {
                node_id: None,
                preset: Some("strict".into()),
                theme_mode: None,
                all_modes: true,
                all_viewports: false,
                max_matrix: None,
            },
        }
    );
    assert_eq!(
        calls[6],
        RecordedCall::VerifyDesign {
            file: "screens/home.akdesign".into(),
            params: VerifyDesignParams::Overlaps {
                node_id: Some("dashboard".into()),
                size: Some("390x844".into()),
                all_viewports: false,
                max_matrix: None,
            },
        }
    );
    assert_eq!(
        calls[7],
        RecordedCall::VerifyDesign {
            file: "screens/home.akdesign".into(),
            params: VerifyDesignParams::DiffPixels {
                target: "captures/home.png".into(),
                node_id: None,
                scale: Some(2.0),
                threshold: Some(0.1),
                ignore_aa: true,
                include_diff_image: false,
            },
        }
    );
    assert_eq!(
        calls[8],
        RecordedCall::VerifyDesign {
            file: "screens/home.akdesign".into(),
            params: VerifyDesignParams::DiffDesign {
                base: "screens/home.base.akdesign".into(),
                node_id: None,
                visual: true,
                threshold: None,
                ignore_aa: true,
            },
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
fn stdio_protocol_errors_id_semantics_and_arbitrary_key_order() {
    let service = MockDesignService::new();
    let server = McpServer::new(&service);

    for malformed in [
        b"{not valid json".as_slice(),
        br#"{"jsonrpc":"2.0","id":1,"method":"ping""#.as_slice(),
        &[0xFF, 0xFE],
    ] {
        let reply = server
            .handle_line(malformed)
            .expect("parse error must emit response");
        let resp: Value = serde_json::from_str(&reply).expect("parse response JSON");
        assert_eq!(resp["id"], Value::Null);
        assert_eq!(resp["error"]["code"], json!(JSONRPC_PARSE_ERROR));
    }

    let invalid_cases = [
        ("[]", Value::Null),
        ("\"hello\"", Value::Null),
        ("42", Value::Null),
        ("null", Value::Null),
        ("true", Value::Null),
        (r#"{"jsonrpc":"1.0","id":6,"method":"ping"}"#, json!(6)),
        (r#"{"id":7,"method":"ping"}"#, json!(7)),
        (r#"{"jsonrpc":"2.0","id":8,"method":""}"#, json!(8)),
        (r#"{"jsonrpc":"2.0","id":9,"method":"   "}"#, json!(9)),
        (r#"{"jsonrpc":"2.0","id":10}"#, json!(10)),
        (r#"{"jsonrpc":"2.0","id":1.5,"method":"ping"}"#, Value::Null),
        (
            r#"{"jsonrpc":"2.0","id":-0.0,"method":"ping"}"#,
            Value::Null,
        ),
        (
            r#"{"jsonrpc":"2.0","id":-0e0,"method":"ping"}"#,
            Value::Null,
        ),
        (
            r#"{"jsonrpc":"2.0","id":true,"method":"ping"}"#,
            Value::Null,
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"id":2,"method":"ping"}"#,
            Value::Null,
        ),
    ];
    for (raw, expected_id) in invalid_cases {
        let reply = server
            .handle_line(raw.as_bytes())
            .unwrap_or_else(|| panic!("invalid request `{raw}` must emit response"));
        let resp: Value = serde_json::from_str(&reply).expect("parse response JSON");
        assert_eq!(resp["id"], expected_id, "unexpected id for `{raw}`");
        assert_eq!(
            resp["error"]["code"],
            json!(JSONRPC_INVALID_REQUEST),
            "expected -32600 for `{raw}`, got {resp}"
        );
    }

    assert!(
        server
            .handle_line(br#"{"jsonrpc":"2.0","method":"ping"}"#)
            .is_none()
    );
    assert!(
        server
            .handle_line(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .is_none()
    );
    assert!(
        server
            .handle_line(br#"{"jsonrpc":"2.0","method":"unknown/notify"}"#)
            .is_none()
    );
    assert!(
        service.take_calls().is_empty(),
        "rejected requests and notifications must not invoke DesignService"
    );

    let batch = [
        r#"{"jsonrpc":"2.0","method":"ping"}"#.to_owned(),
        r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#.to_owned(),
        r#"{"jsonrpc":"2.0","id":42,"method":"ping"}"#.to_owned(),
        r#"{"jsonrpc":"2.0","id":-0,"method":"ping"}"#.to_owned(),
        r#"{"jsonrpc":"2.0","id":"req-alpha","method":"ping"}"#.to_owned(),
        r#"{"params":{"protocolVersion":"2025-03-26"},"method":"initialize","id":"reordered-init","jsonrpc":"2.0"}"#.to_owned(),
        r#"{"params":{"arguments":{"maxDepth":2,"file":"screens/home.akdesign"},"name":"get_metadata"},"method":"tools/call","jsonrpc":"2.0","id":"reordered-call"}"#.to_owned(),
        r#"{"params":{"arguments":{"file":"screens/home.akdesign"},"name":"get_metadata"},"method":"tools/call","jsonrpc":"2.0","id":-0}"#.to_owned(),
    ];
    let responses: Vec<Value> = run_stdio_raw(&service, &batch)
        .into_iter()
        .map(|line| serde_json::from_str(&line).expect("parse stdio response"))
        .collect();
    assert_eq!(responses.len(), 7, "absent-id notification emits no line");

    assert_eq!(responses[0]["id"], Value::Null);
    assert!(responses[0].get("id").is_some());
    assert_eq!(responses[0]["result"], json!({}));

    assert_eq!(responses[1]["id"], json!(42));
    assert_eq!(responses[1]["result"], json!({}));

    assert_eq!(responses[2]["id"], json!(0));
    assert!(responses[2]["id"].is_u64() || responses[2]["id"].is_i64());
    assert_eq!(responses[2]["result"], json!({}));

    assert_eq!(responses[3]["id"], json!("req-alpha"));
    assert_eq!(responses[3]["result"], json!({}));

    assert_eq!(responses[4]["id"], json!("reordered-init"));
    assert_eq!(
        responses[4]["result"]["protocolVersion"],
        json!("2025-03-26")
    );

    assert_eq!(responses[5]["id"], json!("reordered-call"));
    assert_eq!(responses[5]["result"]["isError"], json!(false));

    assert_eq!(responses[6]["id"], json!(0));
    assert!(responses[6]["id"].is_u64() || responses[6]["id"].is_i64());
    assert_eq!(responses[6]["result"]["isError"], json!(false));

    assert_eq!(
        service.take_calls(),
        vec![
            RecordedCall::GetMetadata {
                file: "screens/home.akdesign".into(),
                node_id: None,
                max_depth: Some(2),
            },
            RecordedCall::GetMetadata {
                file: "screens/home.akdesign".into(),
                node_id: None,
                max_depth: None,
            },
        ]
    );
}
