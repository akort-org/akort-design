use std::collections::BTreeMap;

use crate::ir::{
    BlurLook, ConditionalIf, ConditionalSchema, ConditionalThen, GroupedToolSchema, InputSchema,
    McpToolsListPayload, PropertySchema, ThemeOverlay, ToolSchema, VerifyDesignParams,
    ViewportSpec,
};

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
    GetAuthoringDocs,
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
    pub look: BlurLook,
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
    pub params: VerifyDesignParams,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetAuthoringDocsArgs {
    pub topics: Vec<String>,
    pub query: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParsedToolCall {
    GetMetadata(GetMetadataArgs),
    GetDesignContext(GetDesignContextArgs),
    GetVariableDefs(GetVariableDefsArgs),
    GetScreenshot(GetScreenshotArgs),
    GetCodeConnectMap(GetCodeConnectMapArgs),
    VerifyDesign(VerifyDesignArgs),
    GetAuthoringDocs(GetAuthoringDocsArgs),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolArgError {
    UnknownTool(String),
    UnknownArgument { tool: String, key: String },
    InvalidContainer(String),
    InvalidParams(String),
}

fn param_schema(param: &ParamSpec) -> PropertySchema {
    let schema = match param.param_type {
        ParamType::String => PropertySchema::string(),
        ParamType::Integer => PropertySchema::integer(),
        ParamType::Number => PropertySchema::number(),
        ParamType::Boolean => PropertySchema::boolean(),
        ParamType::StringArray => PropertySchema::string_array(),
        ParamType::StringEnum(variants) => PropertySchema::string_enum(variants.iter().copied()),
    };
    schema.with_description(param.description)
}

pub fn tool_schema(spec: &ToolSpec) -> ToolSchema {
    let mut properties = BTreeMap::new();
    let mut required = Vec::new();
    for param in spec.params {
        properties.insert(param.name.to_owned(), param_schema(param));
        if param.required {
            required.push(param.name.to_owned());
        }
    }

    let all_of: Vec<ConditionalSchema> = spec
        .verify_modes
        .iter()
        .filter_map(|m| {
            let required_params: Vec<String> =
                m.required_params.iter().map(|s| (*s).to_owned()).collect();
            let disallowed: BTreeMap<String, bool> = spec
                .params
                .iter()
                .filter(|p| !p.required && !m.allowed_params.contains(&p.name))
                .map(|p| (p.name.to_owned(), false))
                .collect();
            let then_clause = ConditionalThen {
                required: required_params,
                properties: disallowed,
            };
            if then_clause.is_empty() {
                return None;
            }
            Some(ConditionalSchema {
                if_clause: ConditionalIf::const_field("mode", m.mode),
                then_clause,
            })
        })
        .collect();

    let mut input_schema = InputSchema::object(properties, required);
    input_schema.all_of = all_of;

    ToolSchema {
        name: spec.name.to_owned(),
        description: spec.description.to_owned(),
        input_schema,
    }
}

pub fn tools_list_payload() -> McpToolsListPayload {
    McpToolsListPayload {
        tools: TOOL_REGISTRY.iter().map(tool_schema).collect(),
    }
}

pub fn grouped_schema() -> GroupedToolSchema {
    let actions = TOOL_REGISTRY.iter().map(|spec| spec.name);
    let mut properties = BTreeMap::new();
    properties.insert(
        "action".to_owned(),
        PropertySchema::string_enum(actions).with_description("Read-only operation"),
    );
    properties.insert(
        "file".to_owned(),
        PropertySchema::string().with_description("Design file path; none for docs"),
    );
    properties.insert(
        "args".to_owned(),
        PropertySchema::object().with_description("Action-specific options"),
    );

    GroupedToolSchema {
        name: GROUPED_TOOL_NAME.to_owned(),
        description: "Read-only design inspect, render, and verify".to_owned(),
        input_schema: InputSchema::object(properties, vec!["action".to_owned()]),
    }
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
