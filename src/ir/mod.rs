mod absent;
pub mod backend;
pub mod binding;
pub mod code_connect;
pub mod diagnostics;
pub mod documentation;
pub(crate) mod effect_words;
pub mod export_preset;
pub mod guides;
pub mod hash;
pub mod layer_visual;
pub mod layout;
pub mod mcp;
pub mod node;
pub mod paint;
pub(crate) mod pattern_words;
pub mod preserved;
pub mod project;
pub mod property;
pub mod proportions;
pub mod render_facts;
pub mod resolved;
mod stand_in;
pub mod stroke_look;
pub mod text;
pub mod text_link;
pub mod text_list;
pub mod text_paint;
pub mod variable;
pub mod vector_blobs;
pub(crate) mod wire_render_only;
pub mod wire_types;
mod wire_types_derived;

pub(crate) use absent::{
    absent_records, absent_style, absent_token, file_id, is_absent, is_file_reference, was_imported,
};
pub use backend::{
    BlurKernel, BlurLook, FigmaRounding, RenderBackend, RenderSettings, ResolvedRenderBackend,
    cpu_approximation_diag, gpu_fallback_diag,
};
pub use binding::*;
pub use code_connect::*;
pub use diagnostics::{
    DiagnosticIndex, DiagnosticList, extend_diagnostics_dedup, summarize_diagnostics,
};
pub use documentation::*;
pub(crate) use effect_words::*;
pub use export_preset::*;
pub use guides::*;
pub use hash::{CanonicalJsonSerializer, sha256_canonical_json, try_sha256_canonical_json};
pub use layer_visual::*;
pub use layout::*;
pub use mcp::{
    ConditionalIf, ConditionalSchema, ConditionalThen, EmptyObject, GroupedToolSchema, InputSchema,
    JsonRpcErrorObject, JsonRpcId, McpCodeConnectEntry, McpDesignContextContent, McpDiffBounds,
    McpErrorDetail, McpErrorEnvelope, McpInitializeParams, McpInitializeResult, McpLintReport,
    McpMatrixSweepCell, McpMetadataContent, McpOverlapAnalysis, McpRequest, McpRequestParams,
    McpRequestParseError, McpResolvedSharedStyle, McpResponse, McpResponseResult,
    McpScreenshotContent, McpServerCapabilities, McpServerInfo, McpStructuredContent,
    McpToolsCallParams, McpToolsCapability, McpToolsListPayload, McpVariableCollectionSummary,
    McpVariableDefsContent, McpVerifyDiffDesignContent, McpVerifyDiffPixelsContent,
    McpVerifyLintContent, McpVerifyLintMatrixContent, McpVerifyOverlapsContent,
    McpVerifyOverlapsMatrixContent, PendingMcpParams, PropertySchema, ResolvedTokenValue,
    ToolSchema, VerifyDesignParams,
};
pub use node::*;
pub use paint::*;
pub(crate) use pattern_words::*;
pub use preserved::*;
pub use project::*;
pub use property::*;
pub(crate) use proportions::assumed_ratios;
pub use proportions::*;
pub use render_facts::*;
pub use resolved::*;
pub(crate) use stand_in::{clear_place, placed_like, stand_in, stands_for};
pub use stroke_look::*;
pub use text::*;
pub use text_link::*;
pub use text_list::*;
pub(crate) use text_paint::stored_paint_conflict;
pub use text_paint::*;
pub use variable::*;
pub use wire_render_only::RenderOnlyMessage;
pub use wire_types::*;

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::{DesignError, DesignResult};

pub fn normalize_f32(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

pub fn normalize_f64(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

pub fn is_valid_source_id(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    for segment in s.split('.') {
        let bytes = segment.as_bytes();
        if bytes.is_empty() || !bytes[0].is_ascii_lowercase() {
            return false;
        }
        if !bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        {
            return false;
        }
    }
    true
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct SourceId(String);

impl<'de> Deserialize<'de> for SourceId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::new(raw).map_err(serde::de::Error::custom)
    }
}

impl SourceId {
    pub fn new(value: impl Into<String>) -> DesignResult<Self> {
        let s = value.into();
        if !is_valid_source_id(&s) {
            return Err(DesignError::Validation(format!(
                "invalid SourceId `{s}`: expected dot-kebab-case `^[a-z][a-z0-9-]*(\\.[a-z][a-z0-9-]*)*$`"
            )));
        }
        Ok(Self(s))
    }

    pub fn new_unchecked(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn capacity(&self) -> usize {
        self.0.capacity()
    }
}

impl fmt::Display for SourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct OccurrenceId(String);

impl OccurrenceId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn from_source(id: &SourceId) -> Self {
        Self(id.as_str().to_owned())
    }

    pub fn child(&self, segment: &str) -> Self {
        if self.0.is_empty() {
            Self(segment.to_owned())
        } else {
            Self(format!("{}/{segment}", self.0))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn capacity(&self) -> usize {
        self.0.capacity()
    }
}

impl fmt::Display for OccurrenceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
pub struct WireGuid {
    pub session_id: u32,
    pub local_id: u32,
}

impl WireGuid {
    pub fn new(session_id: u32, local_id: u32) -> Self {
        Self {
            session_id,
            local_id,
        }
    }

    /// Reads `session:local`; `None` for any other text and for the id that Figma writes for "none".
    pub fn parse(text: &str) -> Option<Self> {
        let part = |digits: &str| {
            let is_number = !digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit());
            digits.parse().ok().filter(|_| is_number)
        };
        let (session, local) = text.split_once(':')?;
        let guid = Self::new(part(session)?, part(local)?);
        (guid != Self::new(u32::MAX, u32::MAX)).then_some(guid)
    }
}

impl fmt::Display for WireGuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.session_id, self.local_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
pub struct NodeId(pub String);

impl NodeId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn capacity(&self) -> usize {
        self.0.capacity()
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<SourceId> for NodeId {
    fn from(id: SourceId) -> Self {
        Self(id.0)
    }
}

impl From<&str> for NodeId {
    fn from(s: &str) -> Self {
        Self(s.to_owned())
    }
}

impl From<String> for NodeId {
    fn from(s: String) -> Self {
        Self(s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ParseMode {
    #[default]
    Strict,
    DraftAssignIds,
    LosslessImport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum DocumentColorProfile {
    #[default]
    Srgb,
    DisplayP3,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PageMeta {
    pub id: NodeId,
    pub name: String,
    pub background: Option<ColorRgba>,
    pub root_children: Vec<NodeId>,
}

impl PageMeta {
    pub fn normalize(&mut self) {
        if let Some(bg) = &mut self.background {
            bg.normalize();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AkDesignDocument {
    pub name: String,
    pub version: u32,
    pub color_profile: DocumentColorProfile,
    pub pages: Vec<PageMeta>,
    pub nodes: BTreeMap<NodeId, NodeRecord>,
    pub collections: BTreeMap<String, VariableCollection>,
    pub styles: BTreeMap<String, SharedStyle>,
    pub code_connect: BTreeMap<String, CodeConnectEntry>,
    pub preserved: Option<SharedPreservedFigData>,
    pub provenance: Option<ProjectProvenance>,
}

impl AkDesignDocument {
    pub fn normalize(&mut self) {
        for page in &mut self.pages {
            page.normalize();
        }
        for node in self.nodes.values_mut() {
            node.normalize();
        }
        for collection in self.collections.values_mut() {
            collection.normalize();
        }
        for style in self.styles.values_mut() {
            style.normalize();
        }
        // Intentionally leave self.preserved untouched so opaque wire-preserved data stays verbatim.
    }
}
