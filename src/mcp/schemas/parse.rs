use serde_json::{Map, Value};

use super::{
    GROUPED_TOOL_NAME, GetCodeConnectMapArgs, GetDesignContextArgs, GetMetadataArgs,
    GetScreenshotArgs, GetVariableDefsArgs, ParamSpec, ParamType, ParsedToolCall, ToolArgError,
    ToolId, ToolSpec, VERIFY_MODE_NAMES, VerifyDesignArgs, VerifyMode, find_tool,
    parse_theme_overlay, parse_viewport_size,
};

pub fn parse_tool_call(
    spec: &ToolSpec,
    raw_args: Option<&Value>,
) -> Result<ParsedToolCall, ToolArgError> {
    let empty = Map::new();
    let map = match raw_args {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(obj)) => obj,
        Some(_) => {
            return Err(ToolArgError::InvalidContainer(format!(
                "arguments for `{}` must be a JSON object",
                spec.name
            )));
        }
    };

    validate_keys_and_types(spec, map)?;

    match spec.id {
        ToolId::GetMetadata => parse_get_metadata(map),
        ToolId::GetDesignContext => parse_get_design_context(map),
        ToolId::GetVariableDefs => parse_get_variable_defs(map),
        ToolId::GetScreenshot => parse_get_screenshot(map),
        ToolId::GetCodeConnectMap => parse_get_code_connect_map(map),
        ToolId::VerifyDesign => parse_verify_design(spec, map),
    }
}

pub fn parse_grouped_call(
    raw_args: Option<&Value>,
) -> Result<(&'static ToolSpec, ParsedToolCall), ToolArgError> {
    let map = match raw_args {
        Some(Value::Object(obj)) => obj,
        None | Some(Value::Null) => {
            return Err(ToolArgError::InvalidParams(format!(
                "missing required parameters `action` and `file` for `{GROUPED_TOOL_NAME}`"
            )));
        }
        Some(_) => {
            return Err(ToolArgError::InvalidContainer(format!(
                "arguments for `{GROUPED_TOOL_NAME}` must be a JSON object"
            )));
        }
    };

    for key in map.keys() {
        if !matches!(key.as_str(), "action" | "file" | "args") {
            return Err(ToolArgError::UnknownArgument {
                tool: GROUPED_TOOL_NAME.to_owned(),
                key: key.clone(),
            });
        }
    }

    let action = match map.get("action") {
        None | Some(Value::Null) => {
            return Err(ToolArgError::InvalidParams(format!(
                "missing required parameter `action` for `{GROUPED_TOOL_NAME}`"
            )));
        }
        Some(Value::String(s)) if !s.trim().is_empty() => s.as_str(),
        Some(_) => {
            return Err(ToolArgError::InvalidParams(format!(
                "parameter `action` for `{GROUPED_TOOL_NAME}` must be a non-empty string"
            )));
        }
    };

    let spec = find_tool(action).ok_or_else(|| ToolArgError::UnknownTool(action.to_owned()))?;

    let file = match map.get("file") {
        None | Some(Value::Null) => {
            return Err(ToolArgError::InvalidParams(format!(
                "missing required parameter `file` for `{GROUPED_TOOL_NAME}`"
            )));
        }
        Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
        Some(_) => {
            return Err(ToolArgError::InvalidParams(format!(
                "parameter `file` for `{GROUPED_TOOL_NAME}` must be a non-empty string"
            )));
        }
    };

    let mut merged = match map.get("args") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(inner)) => inner.clone(),
        Some(_) => {
            return Err(ToolArgError::InvalidContainer(format!(
                "parameter `args` for `{GROUPED_TOOL_NAME}` must be a JSON object"
            )));
        }
    };

    if let Some(existing_file) = merged.get("file") {
        match existing_file.as_str() {
            Some(existing) if existing == file => {}
            _ => {
                return Err(ToolArgError::InvalidParams(format!(
                    "`args.file` conflicts with top-level `file` for `{GROUPED_TOOL_NAME}`"
                )));
            }
        }
    } else {
        merged.insert("file".to_owned(), Value::String(file));
    }

    let merged_val = Value::Object(merged);
    let parsed = parse_tool_call(spec, Some(&merged_val))?;
    Ok((spec, parsed))
}

fn validate_keys_and_types(spec: &ToolSpec, map: &Map<String, Value>) -> Result<(), ToolArgError> {
    for key in map.keys() {
        if !spec.params.iter().any(|p| p.name == key) {
            return Err(ToolArgError::UnknownArgument {
                tool: spec.name.to_owned(),
                key: key.clone(),
            });
        }
    }

    for param in spec.params {
        match map.get(param.name) {
            None | Some(Value::Null) => {
                if param.required {
                    return Err(ToolArgError::InvalidParams(format!(
                        "missing required parameter `{}` for `{}`",
                        param.name, spec.name
                    )));
                }
            }
            Some(value) => validate_param_value(spec.name, param, value)?,
        }
    }

    Ok(())
}

fn validate_param_value(
    tool_name: &str,
    param: &ParamSpec,
    value: &Value,
) -> Result<(), ToolArgError> {
    match param.param_type {
        ParamType::String => {
            let Some(s) = value.as_str() else {
                return Err(ToolArgError::InvalidParams(format!(
                    "parameter `{}` for `{tool_name}` must be a string",
                    param.name
                )));
            };
            if s.trim().is_empty() {
                return Err(ToolArgError::InvalidParams(format!(
                    "parameter `{}` for `{tool_name}` must not be empty",
                    param.name
                )));
            }
        }
        ParamType::Integer => {
            let valid = value.as_u64().and_then(|n| u32::try_from(n).ok()).is_some();
            if !valid {
                return Err(ToolArgError::InvalidParams(format!(
                    "parameter `{}` for `{tool_name}` must be a non-negative 32-bit integer",
                    param.name
                )));
            }
        }
        ParamType::Number => {
            if !value.as_f64().is_some_and(f64::is_finite) {
                return Err(ToolArgError::InvalidParams(format!(
                    "parameter `{}` for `{tool_name}` must be a finite number",
                    param.name
                )));
            }
        }
        ParamType::Boolean => {
            if !value.is_boolean() {
                return Err(ToolArgError::InvalidParams(format!(
                    "parameter `{}` for `{tool_name}` must be a boolean",
                    param.name
                )));
            }
        }
        ParamType::StringArray => {
            let Some(items) = value.as_array() else {
                return Err(ToolArgError::InvalidParams(format!(
                    "parameter `{}` for `{tool_name}` must be an array of strings",
                    param.name
                )));
            };
            for item in items {
                match item.as_str() {
                    Some(s) if !s.trim().is_empty() => {}
                    _ => {
                        return Err(ToolArgError::InvalidParams(format!(
                            "every element of `{}` for `{tool_name}` must be a non-empty string",
                            param.name
                        )));
                    }
                }
            }
        }
        ParamType::StringEnum(allowed) => {
            let Some(s) = value.as_str() else {
                return Err(ToolArgError::InvalidParams(format!(
                    "parameter `{}` for `{tool_name}` must be one of: {}",
                    param.name,
                    allowed.join(", ")
                )));
            };
            if !allowed.contains(&s) {
                return Err(ToolArgError::InvalidParams(format!(
                    "invalid `{}` `{s}` for `{tool_name}`; expected one of: {}",
                    param.name,
                    allowed.join(", ")
                )));
            }
        }
    }
    Ok(())
}

fn required_string(map: &Map<String, Value>, key: &str) -> Result<String, ToolArgError> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| ToolArgError::InvalidParams(format!("missing required parameter `{key}`")))
}

fn optional_string(map: &Map<String, Value>, key: &str) -> Option<String> {
    map.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn optional_u32(map: &Map<String, Value>, key: &str) -> Option<u32> {
    map.get(key)
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
}

fn parse_get_metadata(map: &Map<String, Value>) -> Result<ParsedToolCall, ToolArgError> {
    Ok(ParsedToolCall::GetMetadata(GetMetadataArgs {
        file: required_string(map, "file")?,
        node_id: optional_string(map, "nodeId"),
        max_depth: optional_u32(map, "maxDepth"),
    }))
}

fn parse_get_design_context(map: &Map<String, Value>) -> Result<ParsedToolCall, ToolArgError> {
    let mode = optional_string(map, "mode");
    let theme = optional_string(map, "theme");
    let overlay = parse_theme_overlay(mode.as_deref(), theme.as_deref())?;
    let viewport = match optional_string(map, "size") {
        Some(raw) => Some(parse_viewport_size(&raw)?),
        None => None,
    };
    Ok(ParsedToolCall::GetDesignContext(GetDesignContextArgs {
        file: required_string(map, "file")?,
        node_id: required_string(map, "nodeId")?,
        client_frameworks: optional_string(map, "clientFrameworks"),
        client_languages: optional_string(map, "clientLanguages"),
        overlay,
        viewport,
    }))
}

fn parse_get_variable_defs(map: &Map<String, Value>) -> Result<ParsedToolCall, ToolArgError> {
    let mode = optional_string(map, "mode");
    let theme = optional_string(map, "theme");
    let overlay = parse_theme_overlay(mode.as_deref(), theme.as_deref())?;
    Ok(ParsedToolCall::GetVariableDefs(GetVariableDefsArgs {
        file: required_string(map, "file")?,
        node_id: optional_string(map, "nodeId"),
        overlay,
        format: optional_string(map, "format"),
    }))
}

fn parse_get_screenshot(map: &Map<String, Value>) -> Result<ParsedToolCall, ToolArgError> {
    let scale = match map.get("scale") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_f64().map(|n| n as f32) {
            Some(val) if val.is_finite() && val > 0.0 => Some(val),
            _ => {
                return Err(ToolArgError::InvalidParams(
                    "parameter `scale` for `get_screenshot` must be a finite number > 0".to_owned(),
                ));
            }
        },
    };
    let max_edge = optional_u32(map, "maxEdge");
    if let Some(edge) = max_edge
        && edge == 0
    {
        return Err(ToolArgError::InvalidParams(
            "parameter `maxEdge` for `get_screenshot` must be > 0".to_owned(),
        ));
    }
    let mode = optional_string(map, "mode");
    let theme = optional_string(map, "theme");
    let overlay = parse_theme_overlay(mode.as_deref(), theme.as_deref())?;
    let viewport = match optional_string(map, "size") {
        Some(raw) => Some(parse_viewport_size(&raw)?),
        None => None,
    };
    Ok(ParsedToolCall::GetScreenshot(GetScreenshotArgs {
        file: required_string(map, "file")?,
        node_id: optional_string(map, "nodeId"),
        scale,
        max_edge,
        overlay,
        viewport,
    }))
}

fn parse_get_code_connect_map(map: &Map<String, Value>) -> Result<ParsedToolCall, ToolArgError> {
    let node_ids = map.get("nodeIds").and_then(Value::as_array).map(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    });
    Ok(ParsedToolCall::GetCodeConnectMap(GetCodeConnectMapArgs {
        file: required_string(map, "file")?,
        node_ids,
    }))
}

fn parse_verify_design(
    spec: &ToolSpec,
    map: &Map<String, Value>,
) -> Result<ParsedToolCall, ToolArgError> {
    let file = required_string(map, "file")?;
    let mode_str = required_string(map, "mode")?;
    let mode = VerifyMode::parse(&mode_str).ok_or_else(|| {
        ToolArgError::InvalidParams(format!(
            "invalid `mode` `{mode_str}` for `verify_design`; expected one of: {}",
            VERIFY_MODE_NAMES.join(", ")
        ))
    })?;

    let mode_spec = spec
        .verify_modes
        .iter()
        .find(|m| m.mode == mode.as_str())
        .ok_or_else(|| {
            ToolArgError::InvalidParams(format!("unsupported verify_design mode `{mode_str}`"))
        })?;

    for req in mode_spec.required_params {
        match map.get(*req) {
            Some(Value::String(s)) if !s.trim().is_empty() => {}
            _ => {
                return Err(ToolArgError::InvalidParams(format!(
                    "verify_design mode `{mode_str}` requires parameter `{req}`"
                )));
            }
        }
    }

    let mut params_obj = Map::new();
    for (key, value) in map {
        if key == "file" || key == "mode" || value.is_null() {
            continue;
        }
        if !mode_spec.allowed_params.contains(&key.as_str()) {
            return Err(ToolArgError::InvalidParams(format!(
                "parameter `{key}` is not allowed for verify_design mode `{mode_str}`"
            )));
        }
        params_obj.insert(key.clone(), value.clone());
    }

    if let Some(size_str) = params_obj.get("size").and_then(Value::as_str) {
        let _ = parse_viewport_size(size_str)?;
    }
    if let Some(scale) = params_obj.get("scale").and_then(Value::as_f64)
        && (!(scale as f32).is_finite() || scale <= 0.0)
    {
        return Err(ToolArgError::InvalidParams(
            "parameter `scale` for `verify_design` must be a finite number > 0".to_owned(),
        ));
    }
    if let Some(threshold) = params_obj.get("threshold").and_then(Value::as_f64)
        && !(0.0..=1.0).contains(&threshold)
    {
        return Err(ToolArgError::InvalidParams(
            "parameter `threshold` for `verify_design` must be within 0.0..=1.0".to_owned(),
        ));
    }

    Ok(ParsedToolCall::VerifyDesign(VerifyDesignArgs {
        file,
        mode,
        params: Value::Object(params_obj),
    }))
}
