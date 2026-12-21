use serde_json::json;

use akort_design::mcp::{
    GROUPED_TOKEN_BUDGET, GROUPED_TOOL_NAME, STANDALONE_TOKEN_BUDGET, TOOL_REGISTRY,
    estimate_tokens, grouped_schema, tools_list_payload,
};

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
