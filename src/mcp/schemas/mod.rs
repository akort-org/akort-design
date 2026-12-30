mod parse;
mod types;

pub use parse::{parse_grouped_call, parse_tool_call};
pub use types::{
    GetAuthoringDocsArgs, GetCodeConnectMapArgs, GetDesignContextArgs, GetMetadataArgs,
    GetScreenshotArgs, GetVariableDefsArgs, ParamSpec, ParamType, ParsedToolCall, ToolArgError,
    ToolId, ToolSpec, VerifyDesignArgs, VerifyMode, VerifyModeSpec, grouped_schema,
    parse_theme_overlay, parse_viewport_size, tool_schema, tools_list_payload,
};

pub const STANDALONE_TOKEN_BUDGET: usize = 964;
pub const GROUPED_TOKEN_BUDGET: usize = 160;
pub const GROUPED_TOOL_NAME: &str = "akort.design";

pub const VARIABLE_FORMATS: &[&str] = &["json", "css", "tailwind", "dtcg", "gpui"];
pub const VERIFY_MODE_NAMES: &[&str] = &["lint", "overlaps", "diff_pixels", "diff_design"];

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
    ParamSpec {
        name: "blurKernel",
        param_type: ParamType::String,
        required: false,
        description: "tent|gaussian",
    },
    ParamSpec {
        name: "dither",
        param_type: ParamType::Boolean,
        required: false,
        description: "",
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

const GET_AUTHORING_DOCS_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "topics",
        param_type: ParamType::StringArray,
        required: false,
        description: "",
    },
    ParamSpec {
        name: "query",
        param_type: ParamType::String,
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
        description: "Render PNG (read-only)",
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
    ToolSpec {
        id: ToolId::GetAuthoringDocs,
        name: "get_authoring_docs",
        description: ".akd syntax and CLI docs; no args: index",
        params: GET_AUTHORING_DOCS_PARAMS,
        verify_modes: &[],
    },
];

pub fn find_tool(name: &str) -> Option<&'static ToolSpec> {
    TOOL_REGISTRY.iter().find(|spec| spec.name == name)
}

pub fn estimate_tokens<T: serde::Serialize + ?Sized>(value: &T) -> usize {
    serde_json::to_string(value).map_or(0, |s| s.len().div_ceil(4))
}
