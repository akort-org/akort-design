pub mod schema;
pub mod structured;

pub use schema::*;
pub use structured::*;

use std::collections::BTreeMap;
use std::fmt;

use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::ir::property::PropertyValue;
use crate::ir::resolved::{McpContentBlock, McpToolResult};

/// `serde_json` routes lexical `-0` via `visit_f64(-0.0)` identically to `-0.0`/`-0e0`, so `Deserialize` rejects floats while `McpRequest::parse_json_str`/`parse_json_slice` inspect raw `"id"` bytes to map integer `-0` to `Int(0)`.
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
        let envelope: RawRequestEnvelope = serde_json::from_str(raw)
            .map_err(|err| McpRequestParseError::ParseError(err.to_string()))?;
        envelope.into_mcp_request(Some(raw.as_bytes()))
    }

    pub fn parse_json_slice(raw: &[u8]) -> Result<Self, McpRequestParseError> {
        let raw_str = std::str::from_utf8(raw)
            .map_err(|err| McpRequestParseError::ParseError(err.to_string()))?;
        Self::parse_json_str(raw_str)
    }
}

enum RawRequestEnvelope {
    NotObject,
    Object {
        jsonrpc: Option<PropertyValue>,
        id: Option<PropertyValue>,
        method: Option<PropertyValue>,
        params: Option<PendingMcpParams>,
        id_duplicated: bool,
        duplicate_field: Option<&'static str>,
    },
}

impl RawRequestEnvelope {
    fn into_mcp_request(
        self,
        raw_bytes: Option<&[u8]>,
    ) -> Result<McpRequest, McpRequestParseError> {
        let Self::Object {
            jsonrpc,
            id,
            method,
            params,
            id_duplicated,
            duplicate_field,
        } = self
        else {
            return Err(McpRequestParseError::InvalidRequest {
                id: None,
                message: "JSON-RPC request must be a JSON object".to_owned(),
            });
        };

        if id_duplicated {
            return Err(McpRequestParseError::InvalidRequest {
                id: None,
                message: "duplicate field `id`".to_owned(),
            });
        }

        // Parse `id` before checking other duplicate/invalid fields so valid `id` is retained.
        let id = match id {
            None => None,
            Some(PropertyValue::Float(v)) if v.to_bits() == (-0.0_f64).to_bits() => {
                if raw_bytes.is_some_and(raw_top_level_id_is_integer_neg_zero) {
                    Some(JsonRpcId::Int(0))
                } else {
                    return Err(McpRequestParseError::InvalidRequest {
                        id: None,
                        message: "JSON-RPC `id` must be null, an integer, or a string".to_owned(),
                    });
                }
            }
            Some(raw_id) => match JsonRpcId::try_from(raw_id) {
                Ok(parsed_id) => Some(parsed_id),
                Err(message) => {
                    return Err(McpRequestParseError::InvalidRequest { id: None, message });
                }
            },
        };

        if let Some(dup) = duplicate_field {
            return Err(McpRequestParseError::InvalidRequest {
                id,
                message: format!("duplicate field `{dup}`"),
            });
        }

        let jsonrpc = match jsonrpc {
            Some(PropertyValue::String(version)) if version == "2.0" => version,
            _ => {
                return Err(McpRequestParseError::InvalidRequest {
                    id,
                    message: "expected JSON-RPC 2.0 request (`jsonrpc` must be \"2.0\")".to_owned(),
                });
            }
        };

        let method = match method {
            Some(PropertyValue::String(m)) if !m.trim().is_empty() => m,
            _ => {
                return Err(McpRequestParseError::InvalidRequest {
                    id,
                    message: "expected JSON-RPC 2.0 request with non-empty string `method`"
                        .to_owned(),
                });
            }
        };

        let params = params.and_then(|pending| pending.into_params(&method));

        Ok(McpRequest {
            jsonrpc,
            id,
            method,
            params,
        })
    }
}

struct RawRequestEnvelopeVisitor;

struct StrictIgnored;

impl<'de> Deserialize<'de> for StrictIgnored {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StrictIgnored;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any valid UTF-8 JSON value")
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(StrictIgnored)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(StrictIgnored)
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(StrictIgnored)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(StrictIgnored)
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(StrictIgnored)
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(StrictIgnored)
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(StrictIgnored)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<StrictIgnored>()?.is_some() {}
                Ok(StrictIgnored)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<StrictIgnored, StrictIgnored>()?.is_some() {}
                Ok(StrictIgnored)
            }
        }
        deserializer.deserialize_any(V)
    }
}

impl<'de> Visitor<'de> for RawRequestEnvelopeVisitor {
    type Value = RawRequestEnvelope;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON-RPC 2.0 request object")
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(RawRequestEnvelope::NotObject)
    }

    fn visit_none<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(RawRequestEnvelope::NotObject)
    }

    fn visit_bool<E>(self, _v: bool) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(RawRequestEnvelope::NotObject)
    }

    fn visit_i64<E>(self, _v: i64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(RawRequestEnvelope::NotObject)
    }

    fn visit_u64<E>(self, _v: u64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(RawRequestEnvelope::NotObject)
    }

    fn visit_f64<E>(self, _v: f64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(RawRequestEnvelope::NotObject)
    }

    fn visit_str<E>(self, _v: &str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(RawRequestEnvelope::NotObject)
    }

    fn visit_string<E>(self, _v: String) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(RawRequestEnvelope::NotObject)
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        while seq.next_element::<StrictIgnored>()?.is_some() {}
        Ok(RawRequestEnvelope::NotObject)
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut jsonrpc: Option<PropertyValue> = None;
        let mut id: Option<PropertyValue> = None;
        let mut method: Option<PropertyValue> = None;
        let mut params: Option<PendingMcpParams> = None;
        let mut id_duplicated = false;
        let mut duplicate_field: Option<&'static str> = None;

        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "jsonrpc" => {
                    if jsonrpc.is_some() {
                        let _ = map.next_value::<StrictIgnored>()?;
                        duplicate_field.get_or_insert("jsonrpc");
                    } else {
                        jsonrpc = Some(map.next_value::<PropertyValue>()?);
                    }
                }
                "id" => {
                    if id.is_some() || id_duplicated {
                        let _ = map.next_value::<StrictIgnored>()?;
                        id_duplicated = true;
                        duplicate_field.get_or_insert("id");
                    } else {
                        id = Some(map.next_value::<PropertyValue>()?);
                    }
                }
                "method" => {
                    if method.is_some() {
                        let _ = map.next_value::<StrictIgnored>()?;
                        duplicate_field.get_or_insert("method");
                    } else {
                        method = Some(map.next_value::<PropertyValue>()?);
                    }
                }
                "params" => {
                    if params.is_some() {
                        let _ = map.next_value::<StrictIgnored>()?;
                        duplicate_field.get_or_insert("params");
                    } else {
                        params = Some(map.next_value::<PendingMcpParams>()?);
                    }
                }
                _ => {
                    let _ = map.next_value::<StrictIgnored>()?;
                }
            }
        }

        Ok(RawRequestEnvelope::Object {
            jsonrpc,
            id,
            method,
            params,
            id_duplicated,
            duplicate_field,
        })
    }
}

impl<'de> Deserialize<'de> for RawRequestEnvelope {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(RawRequestEnvelopeVisitor)
    }
}

impl<'de> Deserialize<'de> for McpRequest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        RawRequestEnvelope::deserialize(deserializer)?
            .into_mcp_request(None)
            .map_err(de::Error::custom)
    }
}

fn skip_json_ws(bytes: &[u8], i: &mut usize) {
    while let Some(&b) = bytes.get(*i) {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            *i += 1;
        } else {
            break;
        }
    }
}

fn scan_json_string_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut i = start + 1;
    while let Some(&b) = bytes.get(i) {
        match b {
            b'\\' => i = i.checked_add(2)?,
            b'"' => return i.checked_add(1),
            _ => i += 1,
        }
    }
    None
}

fn skip_json_value(bytes: &[u8], i: &mut usize) -> bool {
    skip_json_ws(bytes, i);
    let Some(&b) = bytes.get(*i) else {
        return false;
    };
    match b {
        b'"' => {
            let Some(end) = scan_json_string_end(bytes, *i) else {
                return false;
            };
            *i = end;
            true
        }
        b'{' | b'[' => {
            let mut depth: usize = 1;
            *i += 1;
            while let Some(&cur) = bytes.get(*i) {
                match cur {
                    b'"' => {
                        let Some(end) = scan_json_string_end(bytes, *i) else {
                            return false;
                        };
                        *i = end;
                    }
                    b'{' | b'[' => {
                        depth = depth.saturating_add(1);
                        *i += 1;
                    }
                    b'}' | b']' => {
                        *i += 1;
                        depth -= 1;
                        if depth == 0 {
                            return true;
                        }
                    }
                    _ => *i += 1,
                }
            }
            false
        }
        _ => {
            while let Some(&cur) = bytes.get(*i) {
                if matches!(cur, b' ' | b'\t' | b'\r' | b'\n' | b',' | b'}' | b']') {
                    break;
                }
                *i += 1;
            }
            true
        }
    }
}

fn raw_top_level_id_is_integer_neg_zero(raw: &[u8]) -> bool {
    let mut i = 0usize;
    skip_json_ws(raw, &mut i);
    if raw.get(i) != Some(&b'{') {
        return false;
    }
    i += 1;
    loop {
        skip_json_ws(raw, &mut i);
        if matches!(raw.get(i), None | Some(b'}')) {
            return false;
        }
        let Some(key_end) = scan_json_string_end(raw, i) else {
            return false;
        };
        let Some(key_slice) = raw.get(i..key_end) else {
            return false;
        };
        let Ok(key) = serde_json::from_slice::<String>(key_slice) else {
            return false;
        };
        i = key_end;
        skip_json_ws(raw, &mut i);
        if raw.get(i) != Some(&b':') {
            return false;
        }
        i += 1;
        skip_json_ws(raw, &mut i);
        if key == "id" {
            let start = i;
            while let Some(&cur) = raw.get(i) {
                if matches!(cur, b' ' | b'\t' | b'\r' | b'\n' | b',' | b'}') {
                    break;
                }
                i += 1;
            }
            return raw.get(start..i) == Some(b"-0");
        }
        if !skip_json_value(raw, &mut i) {
            return false;
        }
        skip_json_ws(raw, &mut i);
        match raw.get(i) {
            Some(b',') => i += 1,
            Some(b'}') | None => return false,
            _ => return false,
        }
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

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum StrictMcpContentBlock {
    Text {
        text: String,
    },
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StrictMcpToolResult {
    is_error: bool,
    content: Vec<StrictMcpContentBlock>,
    structured_content: McpStructuredContent,
}

fn deserialize_strict_tool_result<'de, D>(deserializer: D) -> Result<Box<McpToolResult>, D::Error>
where
    D: Deserializer<'de>,
{
    let strict = StrictMcpToolResult::deserialize(deserializer)?;
    let content = strict
        .content
        .into_iter()
        .map(|block| match block {
            StrictMcpContentBlock::Text { text } => McpContentBlock::Text { text },
            StrictMcpContentBlock::Image { data, mime_type } => {
                McpContentBlock::Image { data, mime_type }
            }
        })
        .collect();
    McpToolResult::from_parts(strict.is_error, content, strict.structured_content)
        .map_err(de::Error::custom)
        .map(Box::new)
}

#[derive(Deserialize)]
#[serde(untagged)]
enum McpResponseResultWire {
    Empty(EmptyObject),
    Initialize(McpInitializeResult),
    ToolsList(McpToolsListPayload),
    #[serde(deserialize_with = "deserialize_strict_tool_result")]
    ToolCall(Box<McpToolResult>),
    Custom(BTreeMap<String, PropertyValue>),
}

// `Empty` must stay first so `{}` never gets captured by `Custom`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum McpResponseResult {
    Empty(EmptyObject),
    Initialize(McpInitializeResult),
    ToolsList(McpToolsListPayload),
    ToolCall(Box<McpToolResult>),
    Custom(BTreeMap<String, PropertyValue>),
}

impl<'de> Deserialize<'de> for McpResponseResult {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = McpResponseResult;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object for MCP response result")
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                let wire =
                    McpResponseResultWire::deserialize(de::value::MapAccessDeserializer::new(map))?;
                Ok(match wire {
                    McpResponseResultWire::Empty(v) => McpResponseResult::Empty(v),
                    McpResponseResultWire::Initialize(v) => McpResponseResult::Initialize(v),
                    McpResponseResultWire::ToolsList(v) => McpResponseResult::ToolsList(v),
                    McpResponseResultWire::ToolCall(v) => McpResponseResult::ToolCall(v),
                    McpResponseResultWire::Custom(v) => McpResponseResult::Custom(v),
                })
            }
        }
        deserializer.deserialize_map(V)
    }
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
