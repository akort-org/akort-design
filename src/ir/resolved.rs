use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::error::ErrorCode;
use crate::ir::backend::ResolvedRenderBackend;
use crate::ir::code_connect::{CapabilityDiagnostic, PixelDiffReport};
use crate::ir::layout::{LayoutBox, ViewportSpec};
use crate::ir::mcp::McpStructuredContent;
use crate::ir::node::{NodeRecord, Transform2D};
use crate::ir::paint::{Effect, Paint};
use crate::ir::project::SourceSpan;
use crate::ir::text::TextStyle;
use crate::ir::variable::VariableValue;
use crate::ir::{FixReplacement, NodeId, OccurrenceId, normalize_f32, normalize_f64};
use crate::limits::{MemoryReservation, ReservationHandle};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AssetSnapshot {
    pub sha256: String,
    pub ext: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub byte_len: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AssetStore {
    pub blobs: BTreeMap<String, Vec<u8>>,
    pub meta: BTreeMap<String, AssetSnapshot>,
    #[serde(skip)]
    pub budget_guard: ReservationHandle,
}

impl AssetStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, sha256: impl Into<String>, bytes: Vec<u8>, meta: AssetSnapshot) {
        let key = sha256.into();
        self.blobs.insert(key.clone(), bytes);
        self.meta.insert(key, meta);
    }

    pub fn attach_reservation(&mut self, res: MemoryReservation) {
        self.budget_guard.push(res);
    }

    pub fn insert_with_reservation(
        &mut self,
        sha256: impl Into<String>,
        bytes: Vec<u8>,
        meta: AssetSnapshot,
        res: MemoryReservation,
    ) {
        self.insert(sha256, bytes, meta);
        self.budget_guard.push(res);
    }

    pub fn get(&self, sha256: &str) -> Option<&[u8]> {
        self.blobs.get(sha256).map(Vec::as_slice)
    }

    pub fn extend_budget_guard(&mut self, other: ReservationHandle) {
        self.budget_guard.extend(other);
    }

    pub fn merge_from(&mut self, other: AssetStore) {
        self.blobs.extend(other.blobs);
        self.meta.extend(other.meta);
        self.budget_guard.extend(other.budget_guard);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompiledGeometry {
    pub node_id: OccurrenceId,
    pub layout: LayoutBox,
    pub derived_text: Option<ShapedText>,
}

impl CompiledGeometry {
    pub fn normalize(&mut self) {
        self.layout.normalize();
        if let Some(text) = &mut self.derived_text {
            text.normalize();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct TextMetrics {
    pub width: f32,
    pub height: f32,
    pub baseline: f32,
    pub line_count: usize,
}

impl TextMetrics {
    pub fn normalize(&mut self) {
        self.width = normalize_f32(self.width);
        self.height = normalize_f32(self.height);
        self.baseline = normalize_f32(self.baseline);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FontFaceData {
    pub face_id: String,
    pub family: String,
    /// 0-based index within a TrueType/OpenType font collection (`.ttc`/`.otc`), `0` for single-face fonts.
    pub face_index: u32,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct PositionedGlyph {
    pub glyph_id: u16,
    pub x: f32,
    pub y: f32,
    pub x_advance: f32,
    /// 0-based UTF-8 byte offset into the parent `TextData::content` string.
    pub cluster: u32,
}

impl PositionedGlyph {
    pub fn normalize(&mut self) {
        self.x = normalize_f32(self.x);
        self.y = normalize_f32(self.y);
        self.x_advance = normalize_f32(self.x_advance);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ShapedGlyphRun {
    pub font_family: String,
    pub font_weight: u16,
    pub font_italic: bool,
    pub font_size: f32,
    pub face_id: String,
    pub face_index: u32,
    pub line_y: f32,
    pub text: String,
    pub x: f32,
    pub width: f32,
    pub glyphs: Vec<PositionedGlyph>,
}

impl ShapedGlyphRun {
    pub fn normalize(&mut self) {
        self.font_size = normalize_f32(self.font_size);
        self.line_y = normalize_f32(self.line_y);
        self.x = normalize_f32(self.x);
        self.width = normalize_f32(self.width);
        for glyph in &mut self.glyphs {
            glyph.normalize();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ShapedText {
    pub metrics: TextMetrics,
    pub runs: Vec<ShapedGlyphRun>,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<CapabilityDiagnostic>,
    #[serde(skip)]
    pub budget_guard: ReservationHandle,
}

impl ShapedText {
    pub fn normalize(&mut self) {
        self.metrics.normalize();
        for run in &mut self.runs {
            run.normalize();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PreparedRenderData {
    pub geometries: BTreeMap<OccurrenceId, CompiledGeometry>,
    /// Exact font faces referenced by `ShapedGlyphRun::face_id` (including system fallback faces).
    #[serde(default)]
    pub font_faces: BTreeMap<String, FontFaceData>,
    pub invalidated_nodes: BTreeSet<NodeId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<CapabilityDiagnostic>,
    #[serde(skip)]
    pub budget_guard: ReservationHandle,
}

impl PreparedRenderData {
    pub fn normalize(&mut self) {
        for geom in self.geometries.values_mut() {
            geom.normalize();
        }
        self.diagnostics.sort_by(|a, b| {
            (&a.code, &a.node_id, &a.message).cmp(&(&b.code, &b.node_id, &b.message))
        });
        self.diagnostics.dedup();
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ResolvedTokens {
    pub active_modes: BTreeMap<String, String>,
    pub values: BTreeMap<String, VariableValue>,
}

impl ResolvedTokens {
    pub fn normalize(&mut self) {
        for val in self.values.values_mut() {
            val.normalize();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ResolvedStyleSnapshot {
    pub style_name: String,
    pub style_kind: String,
    #[serde(default)]
    pub paints: Vec<Paint>,
    #[serde(default)]
    pub effects: Vec<Effect>,
    #[serde(default)]
    pub text_style: Option<TextStyle>,
    #[serde(default)]
    pub resolved_tokens: BTreeMap<String, VariableValue>,
}

impl ResolvedStyleSnapshot {
    pub fn normalize(&mut self) {
        for p in &mut self.paints {
            p.normalize();
        }
        for e in &mut self.effects {
            e.normalize();
        }
        if let Some(ts) = &mut self.text_style {
            ts.normalize();
        }
        for val in self.resolved_tokens.values_mut() {
            val.normalize();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ResolvedBindings {
    pub node_values: BTreeMap<OccurrenceId, BTreeMap<String, VariableValue>>,
    #[serde(default)]
    pub resolved_styles: BTreeMap<OccurrenceId, BTreeMap<String, ResolvedStyleSnapshot>>,
}

impl ResolvedBindings {
    pub fn normalize(&mut self) {
        for props in self.node_values.values_mut() {
            for val in props.values_mut() {
                val.normalize();
            }
        }
        for styles in self.resolved_styles.values_mut() {
            for style in styles.values_mut() {
                style.normalize();
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExpandedInstance {
    pub occurrence_id: OccurrenceId,
    pub source_node_id: NodeId,
    pub component_id: Option<NodeId>,
    pub parent: Option<OccurrenceId>,
    pub children: Vec<OccurrenceId>,
    pub effective_node: NodeRecord,
}

impl ExpandedInstance {
    pub fn normalize(&mut self) {
        self.effective_node.normalize();
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ResolvedView {
    pub active_modes: BTreeMap<String, String>,
    pub viewport: Option<ViewportSpec>,
    pub tokens: ResolvedTokens,
    pub bindings: ResolvedBindings,
    pub instances: BTreeMap<OccurrenceId, ExpandedInstance>,
    pub layout: BTreeMap<OccurrenceId, LayoutBox>,
    #[serde(default)]
    pub world_transforms: BTreeMap<OccurrenceId, Transform2D>,
    pub diagnostics: Vec<CapabilityDiagnostic>,
}

impl ResolvedView {
    pub fn normalize(&mut self) {
        if let Some(vp) = &mut self.viewport {
            vp.normalize();
        }
        self.tokens.normalize();
        self.bindings.normalize();
        for inst in self.instances.values_mut() {
            inst.normalize();
        }
        for bx in self.layout.values_mut() {
            bx.normalize();
        }
        for tf in self.world_transforms.values_mut() {
            tf.normalize();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ProjectSourceIndex {
    pub node_to_file: BTreeMap<NodeId, SourceSpan>,
    pub component_files: BTreeMap<String, String>,
    pub all_files: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LintFixOp {
    pub node_id: NodeId,
    pub property: String,
    pub replacement: FixReplacement,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LintFixPlan {
    pub ops: Vec<LintFixOp>,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParityTarget {
    pub name: String,
    pub source: String,
    #[serde(default)]
    pub node_id: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub theme: Option<String>,
    #[serde(default)]
    pub viewport: Option<ViewportSpec>,
    #[serde(default)]
    pub target_png: Option<String>,
    #[serde(default)]
    pub capture_cmd: Option<String>,
    #[serde(default = "default_parity_scale")]
    pub scale: f32,
    #[serde(default = "default_max_diff_pct")]
    pub max_diff_pct: f64,
    #[serde(default = "default_color_threshold")]
    pub color_threshold: f32,
    #[serde(default = "default_min_ssim")]
    pub min_ssim: f64,
    #[serde(default = "default_ignore_aa")]
    pub ignore_aa: bool,
}

fn default_parity_scale() -> f32 {
    1.0
}

fn default_max_diff_pct() -> f64 {
    2.0
}

fn default_color_threshold() -> f32 {
    0.1
}

fn default_min_ssim() -> f64 {
    0.96
}

fn default_ignore_aa() -> bool {
    true
}

impl Default for ParityTarget {
    fn default() -> Self {
        Self {
            name: String::new(),
            source: String::new(),
            node_id: None,
            mode: None,
            theme: None,
            viewport: None,
            target_png: None,
            capture_cmd: None,
            scale: 1.0,
            max_diff_pct: 2.0,
            color_threshold: 0.1,
            min_ssim: 0.96,
            ignore_aa: true,
        }
    }
}

impl ParityTarget {
    pub fn normalize(&mut self) {
        if let Some(vp) = &mut self.viewport {
            vp.normalize();
        }
        self.scale = normalize_f32(self.scale);
        self.max_diff_pct = normalize_f64(self.max_diff_pct);
        self.color_threshold = normalize_f32(self.color_threshold);
        self.min_ssim = normalize_f64(self.min_ssim);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ParityManifest {
    #[serde(default)]
    pub targets: Vec<ParityTarget>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ParityReport {
    pub target_name: String,
    pub passed: bool,
    pub diff: Option<PixelDiffReport>,
    pub compiled_fig_path: Option<String>,
    pub compiled_fig_sha256: Option<String>,
    pub diagnostics: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_used: Option<ResolvedRenderBackend>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum McpContentBlock {
    Text {
        text: String,
    },
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolResult {
    is_error: bool,
    content: Vec<McpContentBlock>,
    structured_content: McpStructuredContent,
    #[serde(skip)]
    response_limit_bytes: Option<usize>,
}

impl PartialEq for McpToolResult {
    fn eq(&self, other: &Self) -> bool {
        self.is_error == other.is_error
            && self.content == other.content
            && self.structured_content == other.structured_content
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawMcpToolResult {
    is_error: bool,
    content: Vec<McpContentBlock>,
    structured_content: McpStructuredContent,
}

impl<'de> Deserialize<'de> for McpToolResult {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = RawMcpToolResult::deserialize(deserializer)?;
        Self::from_parts(raw.is_error, raw.content, raw.structured_content)
            .map_err(serde::de::Error::custom)
    }
}

impl McpToolResult {
    pub(crate) fn from_parts(
        is_error: bool,
        content: Vec<McpContentBlock>,
        structured_content: McpStructuredContent,
    ) -> Result<Self, &'static str> {
        let result = Self {
            is_error,
            content,
            structured_content,
            response_limit_bytes: None,
        };
        if !result.has_text_content() {
            return Err("McpToolResult.content must contain at least one non-empty text block");
        }
        Ok(result)
    }

    pub fn ok(text: impl Into<String>, structured_content: McpStructuredContent) -> Self {
        Self::ok_with_blocks(text, Vec::new(), structured_content)
    }

    pub fn ok_with_blocks(
        text: impl Into<String>,
        extra_blocks: Vec<McpContentBlock>,
        structured_content: McpStructuredContent,
    ) -> Self {
        let text = text.into();
        let text = if text.is_empty() {
            "ok".to_owned()
        } else {
            text
        };
        let mut content = Vec::with_capacity(1 + extra_blocks.len());
        content.push(McpContentBlock::Text { text });
        content.extend(extra_blocks);
        Self {
            is_error: false,
            content,
            structured_content,
            response_limit_bytes: None,
        }
    }

    pub fn err(code: ErrorCode, message: impl Into<String>) -> Self {
        let message = message.into();
        let message = if message.is_empty() {
            format!("{code:?}")
        } else {
            message
        };
        Self {
            is_error: true,
            content: vec![McpContentBlock::Text {
                text: message.clone(),
            }],
            structured_content: McpStructuredContent::error(code, message),
            response_limit_bytes: None,
        }
    }

    pub fn with_response_limit_bytes(mut self, max_bytes: usize) -> Self {
        self.response_limit_bytes = Some(max_bytes);
        self
    }

    pub fn response_limit_bytes(&self) -> Option<usize> {
        self.response_limit_bytes
    }

    pub fn is_error(&self) -> bool {
        self.is_error
    }

    pub fn content(&self) -> &[McpContentBlock] {
        &self.content
    }

    pub fn structured_content(&self) -> &McpStructuredContent {
        &self.structured_content
    }

    pub fn has_text_content(&self) -> bool {
        self.content
            .iter()
            .any(|block| matches!(block, McpContentBlock::Text { text } if !text.is_empty()))
    }
}

impl Default for McpToolResult {
    fn default() -> Self {
        Self::ok("ok", McpStructuredContent::empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CompiledFigArtifact {
    pub path: String,
    pub sha256: String,
    pub bytes_len: usize,
    pub cache_hit: bool,
}
