pub mod schema;
pub mod structured;

pub use schema::*;
pub use structured::*;

use std::collections::BTreeMap;
use std::fmt;

use serde::de::{self, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::ir::property::PropertyValue;
use crate::ir::resolved::McpToolResult;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum JsonRpcId {
    #[default]
    Null,
    Int(i64),
    Uint(u64),
    String(String),
}

impl JsonRpcId {
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            Self::Uint(v) => i64::try_from(*v).ok(),
            Self::Null | Self::String(_) => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Uint(v) => Some(*v),
            Self::Int(v) => u64::try_from(*v).ok(),
            Self::Null | Self::String(_) => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            Self::Null | Self::Int(_) | Self::Uint(_) => None,
        }
    }
}

impl From<i64> for JsonRpcId {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}

impl From<u64> for JsonRpcId {
    fn from(v: u64) -> Self {
        Self::Uint(v)
    }
}

impl From<String> for JsonRpcId {
    fn from(v: String) -> Self {
        Self::String(v)
    }
}

impl From<&str> for JsonRpcId {
    fn from(v: &str) -> Self {
        Self::String(v.to_owned())
    }
}

impl TryFrom<PropertyValue> for JsonRpcId {
    type Error = String;

    fn try_from(value: PropertyValue) -> Result<Self, Self::Error> {
        match value {
            PropertyValue::Null => Ok(Self::Null),
            PropertyValue::Int(v) => Ok(Self::Int(v)),
            PropertyValue::Uint(v) => Ok(Self::Uint(v)),
            PropertyValue::String(s) => Ok(Self::String(s)),
            PropertyValue::Bool(_)
            | PropertyValue::Float(_)
            | PropertyValue::Array(_)
            | PropertyValue::Object(_) => {
                Err("JSON-RPC `id` must be null, an integer, or a string".to_owned())
            }
        }
    }
}

impl Serialize for JsonRpcId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Null => serializer.serialize_unit(),
            Self::Int(v) => serializer.serialize_i64(*v),
            Self::Uint(v) => serializer.serialize_u64(*v),
            Self::String(s) => serializer.serialize_str(s),
        }
    }
}

struct JsonRpcIdVisitor;

impl<'de> Visitor<'de> for JsonRpcIdVisitor {
    type Value = JsonRpcId;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON-RPC id (null, integer, or string)")
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(JsonRpcId::Null)
    }

    fn visit_none<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(JsonRpcId::Null)
    }

    fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(JsonRpcId::Int(v))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(JsonRpcId::Uint(v))
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(JsonRpcId::String(v.to_owned()))
    }

    fn visit_string<E>(self, v: String) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(JsonRpcId::String(v))
    }
}

impl<'de> Deserialize<'de> for JsonRpcId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(JsonRpcIdVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcErrorObject {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<PropertyValue>,
}

impl JsonRpcErrorObject {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(code: i64, message: impl Into<String>, data: PropertyValue) -> Self {
        Self {
            code,
            message: message.into(),
            data: Some(data),
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum VerifyDesignParams {
    Lint {
        #[serde(default, rename = "nodeId")]
        node_id: Option<String>,
        #[serde(default)]
        preset: Option<String>,
        #[serde(default, rename = "themeMode")]
        theme_mode: Option<String>,
        #[serde(default, rename = "allModes")]
        all_modes: bool,
        #[serde(default, rename = "allViewports")]
        all_viewports: bool,
        #[serde(default, rename = "maxMatrix")]
        max_matrix: Option<usize>,
    },
    Overlaps {
        #[serde(default, rename = "nodeId")]
        node_id: Option<String>,
        #[serde(default)]
        size: Option<String>,
        #[serde(default, rename = "allViewports")]
        all_viewports: bool,
        #[serde(default, rename = "maxMatrix")]
        max_matrix: Option<usize>,
    },
    DiffPixels {
        target: String,
        #[serde(default, rename = "nodeId")]
        node_id: Option<String>,
        #[serde(default)]
        scale: Option<f32>,
        #[serde(default)]
        threshold: Option<f32>,
        #[serde(default = "default_true", rename = "ignoreAa")]
        ignore_aa: bool,
        #[serde(default, rename = "includeDiffImage")]
        include_diff_image: bool,
    },
    DiffDesign {
        base: String,
        #[serde(default, rename = "nodeId")]
        node_id: Option<String>,
        #[serde(default)]
        visual: bool,
        #[serde(default)]
        threshold: Option<f32>,
        #[serde(default = "default_true", rename = "ignoreAa")]
        ignore_aa: bool,
    },
}

impl VerifyDesignParams {
    pub fn mode_str(&self) -> &'static str {
        match self {
            Self::Lint { .. } => "lint",
            Self::Overlaps { .. } => "overlaps",
            Self::DiffPixels { .. } => "diff_pixels",
            Self::DiffDesign { .. } => "diff_design",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct McpInitializeParams {
    #[serde(
        default,
        rename = "protocolVersion",
        skip_serializing_if = "Option::is_none"
    )]
    pub protocol_version: Option<String>,
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, PropertyValue>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpToolsCallParams {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<PropertyValue>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PendingMcpParams(pub PropertyValue);

impl PendingMcpParams {
    pub fn into_params(self, method: &str) -> Option<McpRequestParams> {
        if matches!(self.0, PropertyValue::Null) {
            return None;
        }
        Some(match method {
            "initialize" => match self.0 {
                PropertyValue::Object(mut map) => {
                    let valid_version = matches!(
                        map.get("protocolVersion"),
                        None | Some(PropertyValue::Null | PropertyValue::String(_))
                    );
                    if valid_version {
                        let protocol_version = match map.remove("protocolVersion") {
                            Some(PropertyValue::String(s)) => Some(s),
                            _ => None,
                        };
                        McpRequestParams::Initialize(McpInitializeParams {
                            protocol_version,
                            extra: map,
                        })
                    } else {
                        McpRequestParams::Raw(PropertyValue::Object(map))
                    }
                }
                other => McpRequestParams::Raw(other),
            },
            "tools/call" => match self.0 {
                PropertyValue::Object(mut map) => {
                    // Keep unknown keys or non-string `name` in `Raw` so dispatch emits `-32602`.
                    let all_keys_known = map
                        .keys()
                        .all(|k| matches!(k.as_str(), "name" | "arguments" | "_meta"));
                    if all_keys_known && matches!(map.get("name"), Some(PropertyValue::String(_))) {
                        let name = match map.remove("name") {
                            Some(PropertyValue::String(s)) => s,
                            _ => unreachable!(),
                        };
                        let arguments = match map.remove("arguments") {
                            None | Some(PropertyValue::Null) => None,
                            Some(val) => Some(val),
                        };
                        McpRequestParams::ToolsCall(McpToolsCallParams { name, arguments })
                    } else {
                        McpRequestParams::Raw(PropertyValue::Object(map))
                    }
                }
                other => McpRequestParams::Raw(other),
            },
            _ => match self.0 {
                PropertyValue::Object(map) if map.is_empty() => McpRequestParams::Empty,
                other => McpRequestParams::Raw(other),
            },
        })
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum McpRequestParams {
    #[default]
    Empty,
    Initialize(McpInitializeParams),
    ToolsCall(McpToolsCallParams),
    Raw(PropertyValue),
}

impl Serialize for McpRequestParams {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Empty => EmptyObject {}.serialize(serializer),
            Self::Initialize(params) => params.serialize(serializer),
            Self::ToolsCall(params) => params.serialize(serializer),
            Self::Raw(value) => value.serialize(serializer),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpRequestParseError {
    ParseError(String),
    InvalidRequest {
        id: Option<JsonRpcId>,
        message: String,
    },
}

impl fmt::Display for McpRequestParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ParseError(msg) => write!(f, "JSON parse error: {msg}"),
            Self::InvalidRequest { message, .. } => {
                write!(f, "invalid JSON-RPC request: {message}")
            }
        }
    }
}

impl std::error::Error for McpRequestParseError {}

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct McpRequest {
    pub jsonrpc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<JsonRpcId>,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<McpRequestParams>,
}

impl McpRequest {
    pub fn parse_json_str(raw: &str) -> Result<Self, McpRequestParseError> {
        let parsed: PropertyValue = serde_json::from_str(raw)
            .map_err(|err| McpRequestParseError::ParseError(err.to_string()))?;
        Self::from_property_value(parsed)
    }

    pub fn parse_json_slice(raw: &[u8]) -> Result<Self, McpRequestParseError> {
        let parsed: PropertyValue = serde_json::from_slice(raw)
            .map_err(|err| McpRequestParseError::ParseError(err.to_string()))?;
        Self::from_property_value(parsed)
    }

    fn from_property_value(value: PropertyValue) -> Result<Self, McpRequestParseError> {
        let PropertyValue::Object(mut map) = value else {
            return Err(McpRequestParseError::InvalidRequest {
                id: None,
                message: "JSON-RPC request must be a JSON object".to_owned(),
            });
        };

        let id = match map.remove("id") {
            None => None,
            Some(raw_id) => match JsonRpcId::try_from(raw_id) {
                Ok(parsed_id) => Some(parsed_id),
                Err(message) => {
                    return Err(McpRequestParseError::InvalidRequest { id: None, message });
                }
            },
        };

        let jsonrpc = match map.remove("jsonrpc") {
            Some(PropertyValue::String(version)) if version == "2.0" => version,
            _ => {
                return Err(McpRequestParseError::InvalidRequest {
                    id,
                    message: "expected JSON-RPC 2.0 request (`jsonrpc` must be \"2.0\")".to_owned(),
                });
            }
        };

        let method = match map.remove("method") {
            Some(PropertyValue::String(m)) if !m.trim().is_empty() => m,
            _ => {
                return Err(McpRequestParseError::InvalidRequest {
                    id,
                    message: "expected JSON-RPC 2.0 request with non-empty string `method`"
                        .to_owned(),
                });
            }
        };

        let params = map
            .remove("params")
            .and_then(|raw| PendingMcpParams(raw).into_params(&method));

        Ok(Self {
            jsonrpc,
            id,
            method,
            params,
        })
    }
}

struct McpRequestVisitor;

impl<'de> Visitor<'de> for McpRequestVisitor {
    type Value = McpRequest;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON-RPC 2.0 request object")
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut jsonrpc: Option<String> = None;
        let mut id: Option<JsonRpcId> = None;
        let mut method: Option<String> = None;
        let mut pending_params: Option<PendingMcpParams> = None;

        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "jsonrpc" => {
                    if jsonrpc.is_some() {
                        return Err(de::Error::duplicate_field("jsonrpc"));
                    }
                    jsonrpc = Some(map.next_value::<String>()?);
                }
                "id" => {
                    if id.is_some() {
                        return Err(de::Error::duplicate_field("id"));
                    }
                    id = Some(map.next_value::<JsonRpcId>()?);
                }
                "method" => {
                    if method.is_some() {
                        return Err(de::Error::duplicate_field("method"));
                    }
                    method = Some(map.next_value::<String>()?);
                }
                "params" => {
                    if pending_params.is_some() {
                        return Err(de::Error::duplicate_field("params"));
                    }
                    pending_params = Some(map.next_value::<PendingMcpParams>()?);
                }
                _ => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
        }

        let jsonrpc = jsonrpc.ok_or_else(|| de::Error::missing_field("jsonrpc"))?;
        if jsonrpc != "2.0" {
            return Err(de::Error::custom(
                "expected JSON-RPC 2.0 request (`jsonrpc` must be \"2.0\")",
            ));
        }

        let method = method.ok_or_else(|| de::Error::missing_field("method"))?;
        if method.trim().is_empty() {
            return Err(de::Error::custom(
                "expected JSON-RPC 2.0 request with non-empty `method`",
            ));
        }

        let params = pending_params.and_then(|pending| pending.into_params(&method));

        Ok(McpRequest {
            jsonrpc,
            id,
            method,
            params,
        })
    }
}

impl<'de> Deserialize<'de> for McpRequest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_map(McpRequestVisitor)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpToolsCapability {
    #[serde(rename = "listChanged")]
    pub list_changed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerCapabilities {
    pub tools: McpToolsCapability,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerInfo {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpInitializeResult {
    #[serde(rename = "protocolVersion")]
    pub protocol_version: String,
    pub capabilities: McpServerCapabilities,
    #[serde(rename = "serverInfo")]
    pub server_info: McpServerInfo,
}

// `Empty` must stay first so `{}` never gets captured by `Custom`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum McpResponseResult {
    Empty(EmptyObject),
    Initialize(McpInitializeResult),
    ToolsList(McpToolsListPayload),
    ToolCall(Box<McpToolResult>),
    Custom(BTreeMap<String, PropertyValue>),
}

impl Default for McpResponseResult {
    fn default() -> Self {
        Self::empty()
    }
}

impl McpResponseResult {
    pub fn empty() -> Self {
        Self::Empty(EmptyObject {})
    }
}

fn deserialize_explicit_id<'de, D>(deserializer: D) -> Result<Option<JsonRpcId>, D::Error>
where
    D: Deserializer<'de>,
{
    JsonRpcId::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct McpResponse {
    pub jsonrpc: String,
    #[serde(
        default,
        deserialize_with = "deserialize_explicit_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub id: Option<JsonRpcId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<McpResponseResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcErrorObject>,
}
