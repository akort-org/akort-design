use serde_json::{Value, json};

use akort_design::ir::{GroupedToolSchema, McpToolsListPayload, ToolSchema};
use akort_design::mcp::{
    GROUPED_TOKEN_BUDGET, GROUPED_TOOL_NAME, STANDALONE_TOKEN_BUDGET, TOOL_REGISTRY,
    estimate_tokens, grouped_schema, tool_schema, tools_list_payload,
};

#[test]
fn token_budgets_enforced_on_real_serialized_schemas() {
    let tools_list: McpToolsListPayload = tools_list_payload();
    let standalone_tokens = estimate_tokens(&tools_list);
    assert!(
        standalone_tokens <= STANDALONE_TOKEN_BUDGET,
        "standalone tools/list exceeded budget: {standalone_tokens} > {STANDALONE_TOKEN_BUDGET}"
    );
    let tools_list_json = serde_json::to_string(&tools_list).expect("serialize tools_list");
    assert_eq!(standalone_tokens, tools_list_json.len().div_ceil(4));

    let names: Vec<&str> = tools_list.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "get_metadata",
            "get_design_context",
            "get_variable_defs",
            "get_screenshot",
            "get_code_connect_map",
            "verify_design",
            "get_authoring_docs",
        ]
    );
    assert_eq!(tools_list.tools.len(), TOOL_REGISTRY.len());

    let tools_list_val: Value =
        serde_json::from_str(&tools_list_json).expect("parse tools_list JSON");
    let tools = tools_list_val["tools"]
        .as_array()
        .expect("tools/list must contain tools array");

    for (typed_tool, spec) in tools_list.tools.iter().zip(TOOL_REGISTRY.iter()) {
        let single: ToolSchema = tool_schema(spec);
        assert_eq!(&single, typed_tool);
        assert_eq!(typed_tool.name, spec.name);
        let schema = &typed_tool.input_schema;
        assert_eq!(schema.schema_type, "object");
        assert!(!schema.additional_properties);
        assert_eq!(schema.properties.len(), spec.params.len());
        for param in spec.params {
            assert!(
                schema.properties.contains_key(param.name),
                "schema missing param `{}` for `{}`",
                param.name,
                spec.name
            );
            assert_eq!(
                schema.required.iter().any(|r| r == param.name),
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
                schema.all_of.is_empty(),
                "unexpected allOf constraint on `{}`",
                spec.name
            );
        } else {
            assert_eq!(schema.all_of.len(), expected_modes.len());
            for (rule, mode_spec) in schema.all_of.iter().zip(expected_modes.iter()) {
                assert_eq!(
                    rule.if_clause
                        .properties
                        .get("mode")
                        .and_then(|p| p.const_value.as_deref()),
                    Some(mode_spec.mode)
                );
                assert_eq!(rule.if_clause.required, vec!["mode".to_owned()]);
                let expected_required: Vec<String> = mode_spec
                    .required_params
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect();
                assert_eq!(
                    rule.then_clause.required, expected_required,
                    "required params mismatch for mode `{}`",
                    mode_spec.mode
                );
                let expected_disallowed: Vec<&str> = spec
                    .params
                    .iter()
                    .filter(|p| !p.required && !mode_spec.allowed_params.contains(&p.name))
                    .map(|p| p.name)
                    .collect();
                assert_eq!(rule.then_clause.properties.len(), expected_disallowed.len());
                for name in &expected_disallowed {
                    assert_eq!(
                        rule.then_clause.properties.get(*name),
                        Some(&false),
                        "param `{name}` must be disallowed for mode `{}`",
                        mode_spec.mode
                    );
                }
                for name in mode_spec.allowed_params {
                    assert!(
                        !rule.then_clause.properties.contains_key(*name),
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

    let grouped: GroupedToolSchema = grouped_schema();
    let grouped_tokens = estimate_tokens(&grouped);
    assert!(
        grouped_tokens <= GROUPED_TOKEN_BUDGET,
        "grouped akort.design schema exceeded budget: {grouped_tokens} > {GROUPED_TOKEN_BUDGET}"
    );
    let grouped_json = serde_json::to_string(&grouped).expect("serialize grouped schema");
    assert_eq!(grouped_tokens, grouped_json.len().div_ceil(4));
    assert_eq!(grouped.name, GROUPED_TOOL_NAME);
    let grouped_actions_typed = grouped
        .input_schema
        .properties
        .get("action")
        .and_then(|p| p.enum_values.as_deref())
        .expect("grouped action enum");
    assert_eq!(
        grouped_actions_typed
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        names
    );
    let grouped_val: Value = serde_json::from_str(&grouped_json).expect("parse grouped JSON");
    assert_eq!(grouped_val["name"], json!(GROUPED_TOOL_NAME));
    let grouped_actions: Vec<&str> = grouped_val["inputSchema"]["properties"]["action"]["enum"]
        .as_array()
        .expect("grouped action enum")
        .iter()
        .map(|v| v.as_str().expect("action name"))
        .collect();
    assert_eq!(grouped_actions, names);
}
