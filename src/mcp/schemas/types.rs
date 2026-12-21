use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::ir::{ThemeOverlay, ViewportSpec};

use super::{GROUPED_TOOL_NAME, TOOL_REGISTRY};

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
