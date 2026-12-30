use akort_design::DesignEngine;
use akort_design::docs_embed::lookup;
use akort_design::ir::{McpToolResult, PropertyValue};
use akort_design::mcp::{
    JSONRPC_INVALID_PARAMS, JsonRpcError, McpServer, McpServerConfig, dispatch_grouped,
    dispatch_tool_call,
};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::names;

const TOOL: &str = "get_authoring_docs";

fn prop(value: &Value) -> PropertyValue {
    serde_json::from_str(&value.to_string()).expect("PropertyValue")
}

fn with_engine<T>(run: impl FnOnce(&DesignEngine) -> T) -> T {
    let dir = TempDir::new().expect("tempdir");
    run(&DesignEngine::new(dir.path()).expect("engine"))
}

fn call(args: &Value) -> Result<McpToolResult, JsonRpcError> {
    with_engine(|engine| dispatch_tool_call(engine, TOOL, Some(&prop(args))))
}

fn grouped(args: &Value) -> Result<McpToolResult, JsonRpcError> {
    with_engine(|engine| dispatch_grouped(engine, Some(&prop(args))))
}

fn expected(topics: &[&str], query: Option<&str>) -> String {
    lookup(&names(topics), query).expect("docs").to_text()
}

fn assert_markdown(result: &McpToolResult, expected: &str) {
    let wire = serde_json::to_value(result).expect("result");
    assert_eq!(wire["isError"], json!(false));
    assert_eq!(
        wire["content"],
        json!([{ "type": "text", "text": expected }])
    );
    assert_eq!(wire["structuredContent"], json!({ "markdown": expected }));
}

fn assert_error(result: &McpToolResult, code: &str, word: &str) {
    let wire = serde_json::to_value(result).expect("result");
    let error = &wire["structuredContent"]["error"];
    assert_eq!(error["code"], json!(code), "{wire}");
    let message = error["message"].as_str().expect("message");
    assert!(message.contains(word), "{message}");
}

#[test]
fn the_tool_gives_what_the_command_line_gives() {
    let index = expected(&[], None);
    for args in [
        json!({}),
        json!({ "topics": [] }),
        json!({ "topics": null }),
    ] {
        assert_markdown(&call(&args).expect("index"), &index);
    }
    let bare = with_engine(|engine| dispatch_tool_call(engine, TOOL, None));
    assert_markdown(&bare.expect("index"), &index);

    let topics = json!({ "topics": ["layout", "Effects", "shadow"] });
    let text = expected(&["layout", "effects"], None);
    assert_markdown(&call(&topics).expect("topics"), &text);

    let query = json!({ "query": "fill" });
    assert_markdown(&call(&query).expect("query"), &expected(&[], Some("fill")));
    let within = json!({ "topics": ["paints"], "query": "blend" });
    let text = expected(&["paints"], Some("blend"));
    assert_markdown(&call(&within).expect("query within"), &text);
}

#[test]
fn the_tool_refuses_what_it_does_not_know() {
    let unknown = call(&json!({ "topics": ["layout", "nonsense"] })).expect("tool error");
    assert_error(&unknown, "NOT_FOUND", "`nonsense`");
    let empty = call(&json!({ "query": " " })).expect("tool error");
    assert_error(&empty, "INVALID_PARAMS", "`query`");
    for args in [json!({ "file": "a.akd" }), json!({ "topic": "layout" })] {
        let err = call(&args).expect_err("unknown argument");
        assert_eq!(err.code, JSONRPC_INVALID_PARAMS);
    }
}

#[test]
fn the_grouped_form_needs_a_file_only_for_designs() {
    let index = grouped(&json!({ "action": TOOL })).expect("index");
    assert_markdown(&index, &expected(&[], None));
    let args = json!({ "action": TOOL, "args": { "topics": ["tokens"] } });
    let tokens = grouped(&args).expect("topic");
    assert_markdown(&tokens, &expected(&["tokens"], None));
    let args = json!({ "action": TOOL, "args": { "topics": ["nonsense"] } });
    assert_error(
        &grouped(&args).expect("tool error"),
        "NOT_FOUND",
        "nonsense",
    );

    let with_file = grouped(&json!({ "action": TOOL, "file": "a.akd" }));
    assert_eq!(with_file.expect_err("no file").code, JSONRPC_INVALID_PARAMS);
    let without = grouped(&json!({ "action": "get_metadata" })).expect("tool error");
    assert_error(&without, "INVALID_PARAMS", "`file`");
}

#[test]
fn too_large_an_answer_is_an_error_and_not_cut() {
    with_engine(|engine| {
        let config = McpServerConfig {
            max_response_bytes: 600,
            ..McpServerConfig::default()
        };
        let server = McpServer::with_config(engine, config);
        let request = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": TOOL, "arguments": { "topics": ["all"] } }
        });
        let reply = server.handle_line(request.to_string().as_bytes());
        let reply: Value = serde_json::from_str(&reply.expect("reply")).expect("JSON");
        let error = &reply["result"]["structuredContent"]["error"];
        assert_eq!(error["code"], json!("LIMIT_EXCEEDED"), "{reply}");
        let message = error["message"].as_str().expect("message");
        assert!(message.contains("fewer topics"), "{message}");
    });
}
