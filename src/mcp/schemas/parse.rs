use std::collections::BTreeMap;

use crate::ir::{BlurLook, PropertyValue, VerifyDesignParams};

use super::{
    GROUPED_TOOL_NAME, GetAuthoringDocsArgs, GetCodeConnectMapArgs, GetDesignContextArgs,
    GetMetadataArgs, GetScreenshotArgs, GetVariableDefsArgs, ParamSpec, ParamType, ParsedToolCall,
    ToolArgError, ToolId, ToolSpec, VERIFY_MODE_NAMES, VerifyDesignArgs, VerifyMode, find_tool,
    parse_theme_overlay, parse_viewport_size,
};

pub fn parse_tool_call(
    spec: &ToolSpec,
    raw_args: Option<&PropertyValue>,
) -> Result<ParsedToolCall, ToolArgError> {
    let empty = BTreeMap::new();
    let map = match raw_args {
        None | Some(PropertyValue::Null) => &empty,
        Some(PropertyValue::Object(obj)) => obj,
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
        ToolId::GetAuthoringDocs => Ok(parse_get_authoring_docs(map)),
    }
}

pub fn parse_grouped_call(
    raw_args: Option<&PropertyValue>,
) -> Result<(&'static ToolSpec, ParsedToolCall), ToolArgError> {
    let map = match raw_args {
        Some(PropertyValue::Object(obj)) => obj,
        None | Some(PropertyValue::Null) => {
            return Err(ToolArgError::InvalidParams(format!(
                "missing required parameter `action` for `{GROUPED_TOOL_NAME}`"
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
        None | Some(PropertyValue::Null) => {
            return Err(ToolArgError::InvalidParams(format!(
                "missing required parameter `action` for `{GROUPED_TOOL_NAME}`"
            )));
        }
        Some(PropertyValue::String(s)) if !s.trim().is_empty() => s.as_str(),
        Some(_) => {
            return Err(ToolArgError::InvalidParams(format!(
                "parameter `action` for `{GROUPED_TOOL_NAME}` must be a non-empty string"
            )));
        }
    };

    let spec = find_tool(action).ok_or_else(|| ToolArgError::UnknownTool(action.to_owned()))?;

    let takes_file = spec.params.iter().any(|param| param.name == "file");
    let file = match map.get("file") {
        None | Some(PropertyValue::Null) if !takes_file => None,
        None | Some(PropertyValue::Null) => {
            return Err(ToolArgError::InvalidParams(format!(
                "missing required parameter `file` for `{GROUPED_TOOL_NAME}`"
            )));
        }
        Some(PropertyValue::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(_) => {
            return Err(ToolArgError::InvalidParams(format!(
                "parameter `file` for `{GROUPED_TOOL_NAME}` must be a non-empty string"
            )));
        }
    };

    let mut merged = match map.get("args") {
        None | Some(PropertyValue::Null) => BTreeMap::new(),
        Some(PropertyValue::Object(inner)) => inner.clone(),
        Some(_) => {
            return Err(ToolArgError::InvalidContainer(format!(
                "parameter `args` for `{GROUPED_TOOL_NAME}` must be a JSON object"
            )));
        }
    };

    if let Some(file) = file {
        match merged.get("file") {
            Some(existing) if existing.as_str() != Some(&file) => {
                return Err(ToolArgError::InvalidParams(format!(
                    "`args.file` conflicts with top-level `file` for `{GROUPED_TOOL_NAME}`"
                )));
            }
            _ => merged.insert("file".to_owned(), PropertyValue::String(file)),
        };
    }

    let merged_val = PropertyValue::Object(merged);
    let parsed = parse_tool_call(spec, Some(&merged_val))?;
    Ok((spec, parsed))
}

fn validate_keys_and_types(
    spec: &ToolSpec,
    map: &BTreeMap<String, PropertyValue>,
) -> Result<(), ToolArgError> {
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
            None | Some(PropertyValue::Null) => {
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
    value: &PropertyValue,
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
            if value.as_bool().is_none() {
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

fn required_string(
    map: &BTreeMap<String, PropertyValue>,
    key: &str,
) -> Result<String, ToolArgError> {
    map.get(key)
        .and_then(PropertyValue::as_str)
        .map(str::to_owned)
        .ok_or_else(|| ToolArgError::InvalidParams(format!("missing required parameter `{key}`")))
}

fn optional_string(map: &BTreeMap<String, PropertyValue>, key: &str) -> Option<String> {
    map.get(key)
        .and_then(PropertyValue::as_str)
        .map(str::to_owned)
}

fn optional_bool(map: &BTreeMap<String, PropertyValue>, key: &str) -> Option<bool> {
    map.get(key).and_then(PropertyValue::as_bool)
}

fn optional_u32(map: &BTreeMap<String, PropertyValue>, key: &str) -> Option<u32> {
    map.get(key)
        .and_then(PropertyValue::as_u64)
        .and_then(|n| u32::try_from(n).ok())
}

fn optional_usize(
    map: &BTreeMap<String, PropertyValue>,
    key: &str,
) -> Result<Option<usize>, ToolArgError> {
    match map.get(key) {
        None | Some(PropertyValue::Null) => Ok(None),
        Some(v) => {
            let n = v.as_u64().ok_or_else(|| {
                ToolArgError::InvalidParams(format!(
                    "parameter `{key}` must be a non-negative integer"
                ))
            })?;
            let parsed = usize::try_from(n).map_err(|_| {
                ToolArgError::InvalidParams(format!("parameter `{key}` is out of range"))
            })?;
            Ok(Some(parsed))
        }
    }
}

fn parse_get_metadata(
    map: &BTreeMap<String, PropertyValue>,
) -> Result<ParsedToolCall, ToolArgError> {
    Ok(ParsedToolCall::GetMetadata(GetMetadataArgs {
        file: required_string(map, "file")?,
        node_id: optional_string(map, "nodeId"),
        max_depth: optional_u32(map, "maxDepth"),
    }))
}

fn parse_get_design_context(
    map: &BTreeMap<String, PropertyValue>,
) -> Result<ParsedToolCall, ToolArgError> {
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

fn parse_get_variable_defs(
    map: &BTreeMap<String, PropertyValue>,
) -> Result<ParsedToolCall, ToolArgError> {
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

fn parse_get_screenshot(
    map: &BTreeMap<String, PropertyValue>,
) -> Result<ParsedToolCall, ToolArgError> {
    let scale = match map.get("scale") {
        None | Some(PropertyValue::Null) => None,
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
    let look = parse_look(map)?;
    Ok(ParsedToolCall::GetScreenshot(GetScreenshotArgs {
        file: required_string(map, "file")?,
        node_id: optional_string(map, "nodeId"),
        scale,
        max_edge,
        overlay,
        viewport,
        look,
    }))
}

fn parse_look(map: &BTreeMap<String, PropertyValue>) -> Result<BlurLook, ToolArgError> {
    let mut look = BlurLook::DEFAULT;
    match map.get("blurKernel") {
        None | Some(PropertyValue::Null) => {}
        Some(value) => {
            let kernel = value.as_str().and_then(|name| name.parse().ok());
            look.kernel = kernel.ok_or_else(|| {
                ToolArgError::InvalidParams(
                    "parameter `blurKernel` for `get_screenshot` must be `tent` or `gaussian`"
                        .to_owned(),
                )
            })?;
        }
    }
    if let Some(dither) = optional_bool(map, "dither") {
        look.dither = dither;
    }
    Ok(look)
}

fn optional_strings(map: &BTreeMap<String, PropertyValue>, key: &str) -> Option<Vec<String>> {
    let items = map.get(key).and_then(PropertyValue::as_array)?;
    let texts = items.iter().filter_map(PropertyValue::as_str);
    Some(texts.map(str::to_owned).collect())
}

fn parse_get_code_connect_map(
    map: &BTreeMap<String, PropertyValue>,
) -> Result<ParsedToolCall, ToolArgError> {
    Ok(ParsedToolCall::GetCodeConnectMap(GetCodeConnectMapArgs {
        file: required_string(map, "file")?,
        node_ids: optional_strings(map, "nodeIds"),
    }))
}

fn parse_get_authoring_docs(map: &BTreeMap<String, PropertyValue>) -> ParsedToolCall {
    ParsedToolCall::GetAuthoringDocs(GetAuthoringDocsArgs {
        topics: optional_strings(map, "topics").unwrap_or_default(),
        query: optional_string(map, "query"),
    })
}

fn parse_verify_design(
    spec: &ToolSpec,
    map: &BTreeMap<String, PropertyValue>,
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
            Some(PropertyValue::String(s)) if !s.trim().is_empty() => {}
            _ => {
                return Err(ToolArgError::InvalidParams(format!(
                    "verify_design mode `{mode_str}` requires parameter `{req}`"
                )));
            }
        }
    }

    for (key, value) in map {
        if key == "file" || key == "mode" || value.is_null() {
            continue;
        }
        if !mode_spec.allowed_params.contains(&key.as_str()) {
            return Err(ToolArgError::InvalidParams(format!(
                "parameter `{key}` is not allowed for verify_design mode `{mode_str}`"
            )));
        }
    }

    let size = optional_string(map, "size");
    if let Some(size_str) = size.as_deref() {
        let _ = parse_viewport_size(size_str)?;
    }

    let scale = match map.get("scale") {
        None | Some(PropertyValue::Null) => None,
        Some(v) => match v.as_f64().map(|n| n as f32) {
            Some(val) if val.is_finite() && val > 0.0 => Some(val),
            _ => {
                return Err(ToolArgError::InvalidParams(
                    "parameter `scale` for `verify_design` must be a finite number > 0".to_owned(),
                ));
            }
        },
    };
    let threshold = match map.get("threshold") {
        None | Some(PropertyValue::Null) => None,
        Some(v) => match v.as_f64() {
            Some(n) if n.is_finite() && (0.0..=1.0).contains(&n) => Some(n as f32),
            _ => {
                return Err(ToolArgError::InvalidParams(
                    "parameter `threshold` for `verify_design` must be within 0.0..=1.0".to_owned(),
                ));
            }
        },
    };

    let node_id = optional_string(map, "nodeId");
    let params = match mode {
        VerifyMode::Lint => VerifyDesignParams::Lint {
            node_id,
            preset: optional_string(map, "preset"),
            theme_mode: optional_string(map, "themeMode"),
            all_modes: optional_bool(map, "allModes").unwrap_or(false),
            all_viewports: optional_bool(map, "allViewports").unwrap_or(false),
            max_matrix: optional_usize(map, "maxMatrix")?,
        },
        VerifyMode::Overlaps => VerifyDesignParams::Overlaps {
            node_id,
            size,
            all_viewports: optional_bool(map, "allViewports").unwrap_or(false),
            max_matrix: optional_usize(map, "maxMatrix")?,
        },
        VerifyMode::DiffPixels => VerifyDesignParams::DiffPixels {
            target: required_string(map, "target")?,
            node_id,
            scale,
            threshold,
            ignore_aa: optional_bool(map, "ignoreAa").unwrap_or(true),
            include_diff_image: optional_bool(map, "includeDiffImage").unwrap_or(false),
        },
        VerifyMode::DiffDesign => VerifyDesignParams::DiffDesign {
            base: required_string(map, "base")?,
            node_id,
            visual: optional_bool(map, "visual").unwrap_or(false),
            threshold,
            ignore_aa: optional_bool(map, "ignoreAa").unwrap_or(true),
        },
    };

    Ok(ParsedToolCall::VerifyDesign(VerifyDesignArgs {
        file,
        mode,
        params,
    }))
}
