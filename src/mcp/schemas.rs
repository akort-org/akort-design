use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::ir::{ThemeOverlay, ViewportSpec};

pub const STANDALONE_TOKEN_BUDGET: usize = 900;
pub const GROUPED_TOKEN_BUDGET: usize = 160;
pub const GROUPED_TOOL_NAME: &str = "akort.design";

pub const VARIABLE_FORMATS: &[&str] = &["json", "css", "tailwind", "dtcg", "gpui"];
pub const VERIFY_MODE_NAMES: &[&str] = &["lint", "overlaps", "diff_pixels", "diff_design"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolId {
    GetMetadata,
    GetDesignContext,
    GetVariableDefs,
    /// Read-only PNG render; `compiled_fig_path` is `null` (`compiled_fig_in_memory: true`) on cold cache misses.
    GetScreenshot,
    GetCodeConnectMap,
    VerifyDesign,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamType {
    String,
    Integer,
    Number,
    Boolean,
    StringArray,
    StringEnum(&'static [&'static str]),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParamSpec {
    pub name: &'static str,
    pub param_type: ParamType,
    pub required: bool,
    pub description: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifyModeSpec {
    pub mode: &'static str,
    pub required_params: &'static [&'static str],
    pub allowed_params: &'static [&'static str],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolSpec {
    pub id: ToolId,
    pub name: &'static str,
    pub description: &'static str,
    pub params: &'static [ParamSpec],
    pub verify_modes: &'static [VerifyModeSpec],
}

const GET_METADATA_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file",
        param_type: ParamType::String,
        required: true,
        description: "",
    },
    ParamSpec {
        name: "nodeId",
        param_type: ParamType::String,
        required: false,
        description: "",
    },
    ParamSpec {
        name: "maxDepth",
        param_type: ParamType::Integer,
        required: false,
        description: "",
    },
];

const GET_DESIGN_CONTEXT_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file",
        param_type: ParamType::String,
        required: true,
        description: "",
    },
    ParamSpec {
        name: "nodeId",
        param_type: ParamType::String,
        required: true,
        description: "",
    },
    ParamSpec {
        name: "clientFrameworks",
        param_type: ParamType::String,
        required: false,
        description: "",
    },
    ParamSpec {
        name: "clientLanguages",
        param_type: ParamType::String,
        required: false,
        description: "",
    },
    ParamSpec {
        name: "mode",
        param_type: ParamType::String,
        required: false,
        description: "Collection=mode",
    },
    ParamSpec {
        name: "theme",
        param_type: ParamType::String,
        required: false,
        description: "Theme path",
    },
    ParamSpec {
        name: "size",
        param_type: ParamType::String,
        required: false,
        description: "Viewport WxH",
    },
];

const GET_VARIABLE_DEFS_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file",
        param_type: ParamType::String,
        required: true,
        description: "",
    },
    ParamSpec {
        name: "nodeId",
        param_type: ParamType::String,
        required: false,
        description: "",
    },
    ParamSpec {
        name: "mode",
        param_type: ParamType::String,
        required: false,
        description: "Collection=mode",
    },
    ParamSpec {
        name: "theme",
        param_type: ParamType::String,
        required: false,
        description: "Theme path",
    },
    ParamSpec {
        name: "format",
        param_type: ParamType::StringEnum(VARIABLE_FORMATS),
        required: false,
        description: "",
    },
];

/// Read-only render: warm cache hits return `compiled_fig_path` (`compiled_fig_in_memory: false`); cold misses return `null` (`compiled_fig_in_memory: true`, zero filesystem writes).
const GET_SCREENSHOT_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file",
        param_type: ParamType::String,
        required: true,
        description: "",
    },
    ParamSpec {
        name: "nodeId",
        param_type: ParamType::String,
        required: false,
        description: "",
    },
    ParamSpec {
        name: "scale",
        param_type: ParamType::Number,
        required: false,
        description: "",
    },
    ParamSpec {
        name: "maxEdge",
        param_type: ParamType::Integer,
        required: false,
        description: "",
    },
    ParamSpec {
        name: "mode",
        param_type: ParamType::String,
        required: false,
        description: "Collection=mode",
    },
    ParamSpec {
        name: "theme",
        param_type: ParamType::String,
        required: false,
        description: "Theme path",
    },
    ParamSpec {
        name: "size",
        param_type: ParamType::String,
        required: false,
        description: "Viewport WxH",
    },
];

const GET_CODE_CONNECT_MAP_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file",
        param_type: ParamType::String,
        required: true,
        description: "",
    },
    ParamSpec {
        name: "nodeIds",
        param_type: ParamType::StringArray,
        required: false,
        description: "",
    },
];

const VERIFY_DESIGN_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file",
        param_type: ParamType::String,
        required: true,
        description: "",
    },
    ParamSpec {
        name: "mode",
        param_type: ParamType::StringEnum(VERIFY_MODE_NAMES),
        required: true,
        description: "",
    },
    ParamSpec {
        name: "nodeId",
        param_type: ParamType::String,
        required: false,
        description: "",
    },
    ParamSpec {
        name: "preset",
        param_type: ParamType::String,
        required: false,
        description: "",
    },
    ParamSpec {
        name: "themeMode",
        param_type: ParamType::String,
        required: false,
        description: "",
    },
    ParamSpec {
        name: "allModes",
        param_type: ParamType::Boolean,
        required: false,
        description: "",
    },
    ParamSpec {
        name: "allViewports",
        param_type: ParamType::Boolean,
        required: false,
        description: "",
    },
    ParamSpec {
        name: "size",
        param_type: ParamType::String,
        required: false,
        description: "Viewport WxH",
    },
    ParamSpec {
        name: "target",
        param_type: ParamType::String,
        required: false,
        description: "Target PNG",
    },
    ParamSpec {
        name: "scale",
        param_type: ParamType::Number,
        required: false,
        description: "",
    },
    ParamSpec {
        name: "threshold",
        param_type: ParamType::Number,
        required: false,
        description: "",
    },
    ParamSpec {
        name: "ignoreAa",
        param_type: ParamType::Boolean,
        required: false,
        description: "",
    },
    ParamSpec {
        name: "base",
        param_type: ParamType::String,
        required: false,
        description: "Base design",
    },
    ParamSpec {
        name: "visual",
        param_type: ParamType::Boolean,
        required: false,
        description: "",
    },
];

const VERIFY_MODES: &[VerifyModeSpec] = &[
    VerifyModeSpec {
        mode: "lint",
        required_params: &[],
        allowed_params: &["preset", "nodeId", "themeMode", "allModes", "allViewports"],
    },
    VerifyModeSpec {
        mode: "overlaps",
        required_params: &[],
        allowed_params: &["nodeId", "size", "allViewports"],
    },
    VerifyModeSpec {
        mode: "diff_pixels",
        required_params: &["target"],
        allowed_params: &["target", "nodeId", "scale", "threshold", "ignoreAa"],
    },
    VerifyModeSpec {
        mode: "diff_design",
        required_params: &["base"],
        allowed_params: &["base", "nodeId", "visual"],
    },
];

pub const TOOL_REGISTRY: &[ToolSpec] = &[
    ToolSpec {
        id: ToolId::GetMetadata,
        name: "get_metadata",
        description: "XML node tree with bounds",
        params: GET_METADATA_PARAMS,
        verify_modes: &[],
    },
    ToolSpec {
        id: ToolId::GetDesignContext,
        name: "get_design_context",
        description: "Layout, tokens, code, and Code Connect",
        params: GET_DESIGN_CONTEXT_PARAMS,
        verify_modes: &[],
    },
    ToolSpec {
        id: ToolId::GetVariableDefs,
        name: "get_variable_defs",
        description: "Variable collections, modes, styles, bindings",
        params: GET_VARIABLE_DEFS_PARAMS,
        verify_modes: &[],
    },
    ToolSpec {
        id: ToolId::GetScreenshot,
        name: "get_screenshot",
        description: "Render PNG (read-only; cache or in-memory)",
        params: GET_SCREENSHOT_PARAMS,
        verify_modes: &[],
    },
    ToolSpec {
        id: ToolId::GetCodeConnectMap,
        name: "get_code_connect_map",
        description: "Map node IDs to source components",
        params: GET_CODE_CONNECT_MAP_PARAMS,
        verify_modes: &[],
    },
    ToolSpec {
        id: ToolId::VerifyDesign,
        name: "verify_design",
        description: "Run lint, overlaps, diff_pixels, or diff_design",
        params: VERIFY_DESIGN_PARAMS,
        verify_modes: VERIFY_MODES,
    },
];

#[derive(Debug, Clone, PartialEq)]
pub struct GetMetadataArgs {
    pub file: String,
    pub node_id: Option<String>,
    pub max_depth: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GetDesignContextArgs {
    pub file: String,
    pub node_id: String,
    pub client_frameworks: Option<String>,
    pub client_languages: Option<String>,
    pub overlay: Option<ThemeOverlay>,
    pub viewport: Option<ViewportSpec>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GetVariableDefsArgs {
    pub file: String,
    pub node_id: Option<String>,
    pub overlay: Option<ThemeOverlay>,
    pub format: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GetScreenshotArgs {
    pub file: String,
    pub node_id: Option<String>,
    pub scale: Option<f32>,
    pub max_edge: Option<u32>,
    pub overlay: Option<ThemeOverlay>,
    pub viewport: Option<ViewportSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetCodeConnectMapArgs {
    pub file: String,
    pub node_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VerifyMode {
    Lint,
    Overlaps,
    DiffPixels,
    DiffDesign,
}

impl VerifyMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lint => "lint",
            Self::Overlaps => "overlaps",
            Self::DiffPixels => "diff_pixels",
            Self::DiffDesign => "diff_design",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "lint" => Some(Self::Lint),
            "overlaps" => Some(Self::Overlaps),
            "diff_pixels" => Some(Self::DiffPixels),
            "diff_design" => Some(Self::DiffDesign),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct VerifyDesignArgs {
    pub file: String,
    pub mode: VerifyMode,
    pub params: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParsedToolCall {
    GetMetadata(GetMetadataArgs),
    GetDesignContext(GetDesignContextArgs),
    GetVariableDefs(GetVariableDefsArgs),
    GetScreenshot(GetScreenshotArgs),
    GetCodeConnectMap(GetCodeConnectMapArgs),
    VerifyDesign(VerifyDesignArgs),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolArgError {
    UnknownTool(String),
    UnknownArgument { tool: String, key: String },
    InvalidContainer(String),
    InvalidParams(String),
}

pub fn find_tool(name: &str) -> Option<&'static ToolSpec> {
    TOOL_REGISTRY.iter().find(|spec| spec.name == name)
}

pub fn estimate_tokens(value: &Value) -> usize {
    serde_json::to_string(value).map_or(0, |s| s.len().div_ceil(4))
}

fn param_schema(param: &ParamSpec) -> Value {
    let mut obj = Map::new();
    match param.param_type {
        ParamType::String => {
            obj.insert("type".to_owned(), json!("string"));
        }
        ParamType::Integer => {
            obj.insert("type".to_owned(), json!("integer"));
        }
        ParamType::Number => {
            obj.insert("type".to_owned(), json!("number"));
        }
        ParamType::Boolean => {
            obj.insert("type".to_owned(), json!("boolean"));
        }
        ParamType::StringArray => {
            obj.insert("type".to_owned(), json!("array"));
            obj.insert("items".to_owned(), json!({ "type": "string" }));
        }
        ParamType::StringEnum(variants) => {
            obj.insert("type".to_owned(), json!("string"));
            obj.insert("enum".to_owned(), json!(variants));
        }
    }
    if !param.description.is_empty() {
        obj.insert("description".to_owned(), json!(param.description));
    }
    Value::Object(obj)
}

pub fn tool_schema(spec: &ToolSpec) -> Value {
    let mut properties = Map::new();
    let mut required = Vec::new();
    for param in spec.params {
        properties.insert(param.name.to_owned(), param_schema(param));
        if param.required {
            required.push(Value::String(param.name.to_owned()));
        }
    }
    let mut input_schema = Map::new();
    input_schema.insert("type".to_owned(), json!("object"));
    input_schema.insert("properties".to_owned(), Value::Object(properties));
    input_schema.insert("required".to_owned(), Value::Array(required));
    input_schema.insert("additionalProperties".to_owned(), json!(false));

    let all_of: Vec<Value> = spec
        .verify_modes
        .iter()
        .filter_map(|m| {
            let mut then_obj = Map::new();
            if !m.required_params.is_empty() {
                then_obj.insert("required".to_owned(), json!(m.required_params));
            }
            let disallowed: Map<String, Value> = spec
                .params
                .iter()
                .filter(|p| !p.required && !m.allowed_params.contains(&p.name))
                .map(|p| (p.name.to_owned(), Value::Bool(false)))
                .collect();
            if !disallowed.is_empty() {
                then_obj.insert("properties".to_owned(), Value::Object(disallowed));
            }
            if then_obj.is_empty() {
                return None;
            }
            Some(json!({
                "if": {
                    "properties": {
                        "mode": { "const": m.mode }
                    },
                    "required": ["mode"]
                },
                "then": Value::Object(then_obj)
            }))
        })
        .collect();
    if !all_of.is_empty() {
        input_schema.insert("allOf".to_owned(), Value::Array(all_of));
    }

    json!({
        "name": spec.name,
        "description": spec.description,
        "inputSchema": Value::Object(input_schema)
    })
}

pub fn tools_list_payload() -> Value {
    let tools: Vec<Value> = TOOL_REGISTRY.iter().map(tool_schema).collect();
    json!({ "tools": tools })
}

pub fn grouped_schema() -> Value {
    let actions: Vec<&str> = TOOL_REGISTRY.iter().map(|spec| spec.name).collect();
    json!({
        "name": GROUPED_TOOL_NAME,
        "description": "Read-only design inspect, render, and verify",
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": actions,
                    "description": "Read-only operation"
                },
                "file": {
                    "type": "string",
                    "description": "Design file path"
                },
                "args": {
                    "type": "object",
                    "description": "Action-specific options"
                }
            },
            "required": ["action", "file"],
            "additionalProperties": false
        }
    })
}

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

pub fn parse_theme_overlay(
    mode: Option<&str>,
    theme: Option<&str>,
) -> Result<Option<ThemeOverlay>, ToolArgError> {
    if mode.is_none() && theme.is_none() {
        return Ok(None);
    }

    let mut active_modes = BTreeMap::new();
    if let Some(raw_mode) = mode {
        for segment in raw_mode.split(',') {
            let entry = segment.trim();
            if entry.is_empty() {
                return Err(ToolArgError::InvalidParams(format!(
                    "invalid mode `{raw_mode}`: expected `Collection=mode` pairs"
                )));
            }
            if let Some((col, mode_val)) = entry.split_once('=') {
                let col = col.trim();
                let mode_val = mode_val.trim();
                if col.is_empty() || mode_val.is_empty() || mode_val.contains('=') {
                    return Err(ToolArgError::InvalidParams(format!(
                        "invalid mode entry `{entry}`: expected `Collection=mode`"
                    )));
                }
                active_modes.insert(col.to_owned(), mode_val.to_owned());
            } else {
                active_modes.insert("Theme".to_owned(), entry.to_owned());
            }
        }
    }

    let theme_file = match theme {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(ToolArgError::InvalidParams(
                    "parameter `theme` must not be empty".to_owned(),
                ));
            }
            Some(trimmed.to_owned())
        }
        None => None,
    };

    Ok(Some(ThemeOverlay {
        active_modes,
        token_overrides: BTreeMap::new(),
        theme_file,
    }))
}

pub fn parse_viewport_size(raw: &str) -> Result<ViewportSpec, ToolArgError> {
    let trimmed = raw.trim();
    let (w_str, h_str) = trimmed.split_once(['x', 'X']).ok_or_else(|| {
        ToolArgError::InvalidParams(format!("invalid size `{raw}`: expected `WxH`"))
    })?;
    let width = w_str.parse::<u32>().map_err(|_| {
        ToolArgError::InvalidParams(format!("invalid width in size `{raw}`: expected `WxH`"))
    })?;
    let height = h_str.parse::<u32>().map_err(|_| {
        ToolArgError::InvalidParams(format!("invalid height in size `{raw}`: expected `WxH`"))
    })?;
    if width == 0 || height == 0 {
        return Err(ToolArgError::InvalidParams(format!(
            "size `{raw}` must have positive width and height"
        )));
    }
    Ok(ViewportSpec {
        name: None,
        width,
        height,
        scale: 1.0,
    })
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
