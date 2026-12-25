use std::collections::BTreeMap;
use std::fmt;

use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::error::ErrorCode;
use crate::ir::backend::BlurKernel;
use crate::ir::code_connect::{
    CapabilityDiagnostic, CodeConnectEntry, DiffReport, LintIssue, OverlapReport, PixelDiffReport,
};
use crate::ir::layout::{LayoutBox, ViewportSpec};
use crate::ir::paint::{Effect, Paint};
use crate::ir::property::PropertyValue;
use crate::ir::resolved::CompiledFigArtifact;
use crate::ir::text::TextStyle;
use crate::ir::variable::{SharedStyleKind, VariableMode, VariableValue};
use crate::ir::{OccurrenceId, normalize_f32};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct EmptyObject {}

struct EmptyObjectVisitor;

impl<'de> Visitor<'de> for EmptyObjectVisitor {
    type Value = EmptyObject;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an empty JSON object `{}`")
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        if let Some(key) = map.next_key::<String>()? {
            return Err(de::Error::custom(format!(
                "unexpected field `{key}` in empty object"
            )));
        }
        Ok(EmptyObject {})
    }
}

impl<'de> Deserialize<'de> for EmptyObject {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_map(EmptyObjectVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpErrorDetail {
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpErrorEnvelope {
    pub error: McpErrorDetail,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpOverlapAnalysis {
    pub reports: Vec<OverlapReport>,
    pub checks_performed: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpLintReport {
    pub issues: Vec<LintIssue>,
    pub overlaps: McpOverlapAnalysis,
    pub error_count: usize,
    pub warning_count: usize,
    pub info_count: usize,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpMatrixSweepCell {
    pub active_modes: BTreeMap<String, String>,
    pub viewport: Option<ViewportSpec>,
    pub artifact: Option<CompiledFigArtifact>,
    pub lint: Option<McpLintReport>,
    pub overlaps: Option<McpOverlapAnalysis>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpVerifyLintContent {
    pub mode: String,
    pub file: String,
    #[serde(rename = "nodeId")]
    pub node_id: Option<String>,
    pub passed: bool,
    pub error_count: usize,
    pub warning_count: usize,
    pub info_count: usize,
    pub issues: Vec<LintIssue>,
    pub overlaps: McpOverlapAnalysis,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpVerifyLintMatrixContent {
    pub mode: String,
    pub file: String,
    #[serde(rename = "nodeId")]
    pub node_id: Option<String>,
    pub total_combinations: usize,
    pub max_matrix: usize,
    pub error_count: usize,
    pub warning_count: usize,
    pub info_count: usize,
    pub passed: bool,
    pub cells: Vec<McpMatrixSweepCell>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpVerifyOverlapsContent {
    pub mode: String,
    pub file: String,
    #[serde(rename = "nodeId")]
    pub node_id: Option<String>,
    pub passed: bool,
    pub overlap_count: usize,
    pub checks_performed: usize,
    pub truncated: bool,
    pub reports: Vec<OverlapReport>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpVerifyOverlapsMatrixContent {
    pub mode: String,
    pub file: String,
    #[serde(rename = "nodeId")]
    pub node_id: Option<String>,
    pub total_combinations: usize,
    pub max_matrix: usize,
    pub overlap_count: usize,
    pub truncated: bool,
    pub passed: bool,
    pub cells: Vec<McpMatrixSweepCell>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpDiffBounds {
    pub min_x: u32,
    pub min_y: u32,
    pub max_x: u32,
    pub max_y: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpVerifyDiffPixelsContent {
    pub mode: String,
    pub file: String,
    pub target: String,
    #[serde(rename = "nodeId")]
    pub node_id: Option<String>,
    pub compiled_fig_path: Option<String>,
    pub compiled_fig_in_memory: bool,
    pub compiled_fig_sha256: String,
    pub cache_hit: bool,
    pub width: u32,
    pub height: u32,
    pub total_pixels: u64,
    pub changed_pixels: u64,
    pub diff_pct: f64,
    pub ssim: f64,
    pub diff_bounds: Option<McpDiffBounds>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<CapabilityDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpVerifyDiffDesignContent {
    pub mode: String,
    pub base: String,
    pub head: String,
    #[serde(rename = "nodeId")]
    pub node_id: Option<String>,
    pub semantic: DiffReport,
    pub visual: Option<PixelDiffReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<CapabilityDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpScreenshotContent {
    pub file: String,
    #[serde(rename = "nodeId")]
    pub node_id: Option<String>,
    pub compiled_fig_path: Option<String>,
    pub compiled_fig_in_memory: bool,
    pub compiled_fig_sha256: String,
    pub png_sha256: String,
    pub width: u32,
    pub height: u32,
    pub scale_applied: f32,
    pub cache_hit: bool,
    /// This and `dither` only for a look that is not Figma's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blur_kernel: Option<BlurKernel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dither: Option<bool>,
    pub diagnostics: Vec<CapabilityDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ResolvedTokenValue {
    Null,
    Bool(bool),
    Number(f32),
    String(String),
    Alias { alias: String },
}

impl ResolvedTokenValue {
    pub fn normalize(&mut self) {
        if let Self::Number(v) = self {
            *v = normalize_f32(*v);
        }
    }
}

impl From<&VariableValue> for ResolvedTokenValue {
    fn from(val: &VariableValue) -> Self {
        match val {
            VariableValue::Color(color) => Self::String(color.to_hex_string()),
            VariableValue::Float(num) => Self::Number(normalize_f32(*num)),
            VariableValue::String(text) => Self::String(text.clone()),
            VariableValue::Boolean(flag) => Self::Bool(*flag),
            VariableValue::Alias { collection, name } => Self::Alias {
                alias: format!("{collection}/{name}"),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpDesignContextContent {
    pub node_id: String,
    pub framework: String,
    pub language: String,
    pub code: String,
    pub layout_boxes: BTreeMap<String, LayoutBox>,
    pub resolved_tokens: BTreeMap<String, ResolvedTokenValue>,
    pub code_connect_hints: BTreeMap<String, CodeConnectEntry>,
    pub diagnostics: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpResolvedSharedStyle {
    pub name: String,
    pub kind: SharedStyleKind,
    pub paints: Vec<Paint>,
    pub text_style: Option<TextStyle>,
    pub effects: Vec<Effect>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpVariableCollectionSummary {
    pub name: String,
    pub default_mode: String,
    pub active_mode: String,
    pub modes: Vec<VariableMode>,
    pub variable_count: usize,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpVariableDefsContent {
    pub node_id: Option<String>,
    pub active_modes: BTreeMap<String, String>,
    pub collections: BTreeMap<String, McpVariableCollectionSummary>,
    pub values: BTreeMap<String, VariableValue>,
    pub styles: BTreeMap<String, McpResolvedSharedStyle>,
    pub bindings: BTreeMap<OccurrenceId, BTreeMap<String, VariableValue>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formatted: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<CapabilityDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpMetadataContent {
    pub xml: String,
    pub file: String,
    #[serde(rename = "nodeId")]
    pub node_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpCodeConnectEntry {
    pub source: String,
    pub component_name: String,
    pub label: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum McpStructuredContentWire {
    Empty(EmptyObject),
    Error(McpErrorEnvelope),
    VerifyLint(McpVerifyLintContent),
    VerifyLintMatrix(McpVerifyLintMatrixContent),
    VerifyOverlaps(McpVerifyOverlapsContent),
    VerifyOverlapsMatrix(McpVerifyOverlapsMatrixContent),
    VerifyDiffPixels(McpVerifyDiffPixelsContent),
    VerifyDiffDesign(McpVerifyDiffDesignContent),
    Screenshot(McpScreenshotContent),
    DesignContext(Box<McpDesignContextContent>),
    VariableDefs(Box<McpVariableDefsContent>),
    Metadata(McpMetadataContent),
    CodeConnectMap(BTreeMap<String, McpCodeConnectEntry>),
    Custom(BTreeMap<String, PropertyValue>),
}

// `Empty` must stay first so `{}` never gets captured by `CodeConnectMap` or `Custom`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum McpStructuredContent {
    Empty(EmptyObject),
    Error(McpErrorEnvelope),
    VerifyLint(McpVerifyLintContent),
    VerifyLintMatrix(McpVerifyLintMatrixContent),
    VerifyOverlaps(McpVerifyOverlapsContent),
    VerifyOverlapsMatrix(McpVerifyOverlapsMatrixContent),
    VerifyDiffPixels(McpVerifyDiffPixelsContent),
    VerifyDiffDesign(McpVerifyDiffDesignContent),
    Screenshot(McpScreenshotContent),
    DesignContext(Box<McpDesignContextContent>),
    VariableDefs(Box<McpVariableDefsContent>),
    Metadata(McpMetadataContent),
    CodeConnectMap(BTreeMap<String, McpCodeConnectEntry>),
    Custom(BTreeMap<String, PropertyValue>),
}

impl<'de> Deserialize<'de> for McpStructuredContent {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ObjectOnlyStructuredVisitor;

        impl<'de> serde::de::Visitor<'de> for ObjectOnlyStructuredVisitor {
            type Value = McpStructuredContent;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object for MCP structuredContent")
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let wire = McpStructuredContentWire::deserialize(
                    serde::de::value::MapAccessDeserializer::new(map),
                )?;
                Ok(match wire {
                    McpStructuredContentWire::Empty(v) => McpStructuredContent::Empty(v),
                    McpStructuredContentWire::Error(v) => McpStructuredContent::Error(v),
                    McpStructuredContentWire::VerifyLint(v) => McpStructuredContent::VerifyLint(v),
                    McpStructuredContentWire::VerifyLintMatrix(v) => {
                        McpStructuredContent::VerifyLintMatrix(v)
                    }
                    McpStructuredContentWire::VerifyOverlaps(v) => {
                        McpStructuredContent::VerifyOverlaps(v)
                    }
                    McpStructuredContentWire::VerifyOverlapsMatrix(v) => {
                        McpStructuredContent::VerifyOverlapsMatrix(v)
                    }
                    McpStructuredContentWire::VerifyDiffPixels(v) => {
                        McpStructuredContent::VerifyDiffPixels(v)
                    }
                    McpStructuredContentWire::VerifyDiffDesign(v) => {
                        McpStructuredContent::VerifyDiffDesign(v)
                    }
                    McpStructuredContentWire::Screenshot(v) => McpStructuredContent::Screenshot(v),
                    McpStructuredContentWire::DesignContext(v) => {
                        McpStructuredContent::DesignContext(v)
                    }
                    McpStructuredContentWire::VariableDefs(v) => {
                        McpStructuredContent::VariableDefs(v)
                    }
                    McpStructuredContentWire::Metadata(v) => McpStructuredContent::Metadata(v),
                    McpStructuredContentWire::CodeConnectMap(v) => {
                        McpStructuredContent::CodeConnectMap(v)
                    }
                    McpStructuredContentWire::Custom(v) => McpStructuredContent::Custom(v),
                })
            }
        }

        deserializer.deserialize_map(ObjectOnlyStructuredVisitor)
    }
}

impl Default for McpStructuredContent {
    fn default() -> Self {
        Self::empty()
    }
}

impl McpStructuredContent {
    pub fn empty() -> Self {
        Self::Empty(EmptyObject {})
    }

    pub fn error(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Error(McpErrorEnvelope {
            error: McpErrorDetail {
                code,
                message: message.into(),
            },
        })
    }

    pub fn is_empty(&self) -> bool {
        match self {
            Self::Empty(_) => true,
            Self::CodeConnectMap(map) => map.is_empty(),
            Self::Custom(map) => map.is_empty(),
            _ => false,
        }
    }
}
