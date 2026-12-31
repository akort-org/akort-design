use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{Cursor, Read};
use std::ops::Range;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::error::{DesignError, DesignResult, ErrorCode};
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

/// Uncompressed asset bytes behind a reader, with their exact length.
pub struct AssetStream<'a> {
    pub byte_len: u64,
    pub reader: Box<dyn Read + Send + 'a>,
}

impl<'a> AssetStream<'a> {
    pub fn from_slice(bytes: &'a [u8]) -> Self {
        Self {
            byte_len: bytes.len() as u64,
            reader: Box::new(Cursor::new(bytes)),
        }
    }
}

impl fmt::Debug for AssetStream<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AssetStream")
            .field("byte_len", &self.byte_len)
            .finish_non_exhaustive()
    }
}

/// A ZIP member as the central directory describes it.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntry {
    pub name: String,
    pub method: u16,
    pub crc32: u32,
    pub compressed_size: u64,
    pub uncompressed_size: u64,
    /// From its local header to the end of its data.
    pub bytes: Range<u64>,
}

pub trait AssetStreamSource: Send + Sync {
    fn byte_len(&self) -> u64;
    /// Opens a fresh reader at offset 0; may be called more than once.
    fn open(&self) -> DesignResult<AssetStream<'_>>;
    /// The ZIP member behind the asset; `None` for any other source.
    #[doc(hidden)]
    fn archive_entry(&self) -> DesignResult<Option<ArchiveEntry>> {
        Ok(None)
    }
}

#[derive(Clone)]
pub struct AssetSourceHandle(Arc<dyn AssetStreamSource>);

impl AssetSourceHandle {
    pub fn new(source: impl AssetStreamSource + 'static) -> Self {
        Self(Arc::new(source))
    }

    pub fn byte_len(&self) -> u64 {
        self.0.byte_len()
    }

    pub fn open(&self) -> DesignResult<AssetStream<'_>> {
        self.0.open()
    }

    pub(crate) fn archive_entry(&self) -> DesignResult<Option<ArchiveEntry>> {
        self.0.archive_entry()
    }
}

impl fmt::Debug for AssetSourceHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AssetSourceHandle")
            .field("byte_len", &self.byte_len())
            .finish_non_exhaustive()
    }
}

impl PartialEq for AssetSourceHandle {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for AssetSourceHandle {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AssetStore {
    pub blobs: BTreeMap<String, Vec<u8>>,
    pub meta: BTreeMap<String, AssetSnapshot>,
    #[serde(skip)]
    pub lazy_sources: BTreeMap<String, AssetSourceHandle>,
    /// SHA-256 of an image to that of the reduced image the file stores for it.
    #[serde(skip)]
    pub thumbnails: BTreeMap<String, String>,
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

    /// Registers a streamed asset; an in-memory blob with the same key keeps precedence.
    pub fn insert_lazy(
        &mut self,
        sha256: impl Into<String>,
        source: AssetSourceHandle,
        meta: AssetSnapshot,
    ) {
        let key = sha256.into();
        if !self.blobs.contains_key(&key) {
            self.meta.insert(key.clone(), meta);
        }
        self.lazy_sources.insert(key, source);
    }

    /// Returns whether the entry is new; the first thumbnail registered for an image stays.
    pub fn register_thumbnail(
        &mut self,
        image: impl Into<String>,
        thumbnail: impl Into<String>,
    ) -> bool {
        match self.thumbnails.entry(image.into()) {
            Entry::Vacant(slot) => {
                slot.insert(thumbnail.into());
                true
            }
            Entry::Occupied(_) => false,
        }
    }

    pub fn thumbnail_of(&self, sha256: &str) -> Option<&str> {
        self.thumbnails.get(sha256).map(String::as_str)
    }

    /// Returns in-memory bytes only: `None` for lazy assets, which must be read through `open`.
    pub fn get(&self, sha256: &str) -> Option<&[u8]> {
        self.blobs.get(sha256).map(Vec::as_slice)
    }

    pub fn contains(&self, sha256: &str) -> bool {
        self.blobs.contains_key(sha256) || self.lazy_sources.contains_key(sha256)
    }

    /// Streams an asset from its blob, else its lazy source; `Ok(None)` when it is unknown.
    pub fn open(&self, sha256: &str) -> DesignResult<Option<AssetStream<'_>>> {
        if let Some(bytes) = self.get(sha256) {
            return Ok(Some(AssetStream::from_slice(bytes)));
        }
        self.lazy_sources
            .get(sha256)
            .map(AssetSourceHandle::open)
            .transpose()
    }

    /// Fails when lazy assets exist, for callers that only read `blobs`.
    pub fn require_materialized(&self, operation: &str) -> DesignResult<()> {
        if self.lazy_sources.is_empty() {
            return Ok(());
        }
        Err(DesignError::UnsupportedFeature(format!(
            "{operation} does not support streamed assets ({} not loaded in memory)",
            self.lazy_sources.len()
        )))
    }

    pub fn extend_budget_guard(&mut self, other: ReservationHandle) {
        self.budget_guard.extend(other);
    }

    pub fn merge_from(&mut self, other: AssetStore) {
        self.blobs.extend(other.blobs);
        self.meta.extend(other.meta);
        self.lazy_sources.extend(other.lazy_sources);
        self.thumbnails.extend(other.thumbnails);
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
    /// The bullet or number of a list item, which stands for no character.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_marker: bool,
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
    /// What a truncated text does not show, where it is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut: Option<TextCut>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<CapabilityDiagnostic>,
    #[serde(skip)]
    pub budget_guard: ReservationHandle,
}

/// The part of a truncated text behind its dots.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TextCut {
    /// How many of the last glyphs that show are the dots.
    pub dots: usize,
    /// The letters that gave way to the dots, then the lines below, all where they would stand.
    pub hidden: Vec<ShapedGlyphRun>,
    /// The height of all lines.
    pub height: f32,
}

impl ShapedText {
    pub fn normalize(&mut self) {
        self.metrics.normalize();
        for run in &mut self.runs {
            run.normalize();
        }
        if let Some(cut) = &mut self.cut {
            cut.height = normalize_f32(cut.height);
            for run in &mut cut.hidden {
                run.normalize();
            }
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
    /// What a theme or `--set` put in place of the authored values, by `collection.name`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub overrides: BTreeMap<String, VariableValue>,
}

impl ResolvedTokens {
    pub fn normalize(&mut self) {
        for val in self.values.values_mut() {
            val.normalize();
        }
        for val in self.overrides.values_mut() {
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
    /// Authored width/height token values of booleans or groups whose effective node dropped or replaced that binding.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub authored_sizes: BTreeMap<OccurrenceId, [Option<f32>; 2]>,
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
        for sizes in self.authored_sizes.values_mut() {
            for side in sizes.iter_mut().flatten() {
                *side = normalize_f32(*side);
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
    /// Occurrences whose box came from stored geometry.
    #[serde(default, skip_serializing)]
    pub stored_geometry: BTreeSet<OccurrenceId>,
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
    /// Fixes that a finding asks for but that are left to the author.
    #[serde(default)]
    pub skipped: Vec<LintFixSkip>,
    pub summary: String,
}

/// A token or style that `property` matches and that is not bound, with the reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LintFixSkip {
    pub node_id: NodeId,
    #[serde(default)]
    pub file: Option<String>,
    pub property: String,
    pub token: String,
    pub reason: String,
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

/// Metadata of the compiled or source `.fig` artifact behind a build or render.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CompiledFigArtifact {
    /// Workspace-relative `.fig` path, or empty for direct `.akd` renders and in-memory fallback compiles when `.akort/design-cache` cannot be written.
    pub path: String,
    /// Lowercase hex SHA-256 of the `.fig` bytes (empty for direct `.akd` renders; populated for in-memory fallback compiles).
    pub sha256: String,
    /// Length in bytes of the `.fig` payload (`0` for direct `.akd` renders; populated for in-memory fallback compiles).
    pub bytes_len: usize,
    /// `true` when an existing cached `.fig` artifact was reused from disk.
    pub cache_hit: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    struct BytesSource(Vec<u8>);

    impl AssetStreamSource for BytesSource {
        fn byte_len(&self) -> u64 {
            self.0.len() as u64
        }

        fn open(&self) -> DesignResult<AssetStream<'_>> {
            Ok(AssetStream::from_slice(&self.0))
        }
    }

    fn lazy(bytes: &[u8]) -> AssetSourceHandle {
        AssetSourceHandle::new(BytesSource(bytes.to_vec()))
    }

    fn read_asset(store: &AssetStore, key: &str) -> Vec<u8> {
        let mut stream = store.open(key).unwrap().expect("asset is known");
        let mut out = Vec::new();
        stream.reader.read_to_end(&mut out).unwrap();
        assert_eq!(stream.byte_len, out.len() as u64);
        out
    }

    #[test]
    fn lazy_source_streams_twice_from_the_start() {
        let mut store = AssetStore::new();
        store.insert_lazy("a", lazy(b"lazy bytes"), AssetSnapshot::default());
        assert!(store.contains("a"));
        assert!(store.get("a").is_none());
        assert_eq!(read_asset(&store, "a"), b"lazy bytes");
        assert_eq!(read_asset(&store, "a"), b"lazy bytes");
    }

    #[test]
    fn blob_wins_over_lazy_source_in_either_insert_order() {
        let blob_meta = AssetSnapshot {
            ext: "png".to_owned(),
            ..AssetSnapshot::default()
        };
        let mut blob_first = AssetStore::new();
        blob_first.insert("a", b"blob".to_vec(), blob_meta.clone());
        blob_first.insert_lazy("a", lazy(b"lazy bytes"), AssetSnapshot::default());
        let mut lazy_first = AssetStore::new();
        lazy_first.insert_lazy("a", lazy(b"lazy bytes"), AssetSnapshot::default());
        lazy_first.insert("a", b"blob".to_vec(), blob_meta.clone());
        for store in [blob_first, lazy_first] {
            assert_eq!(read_asset(&store, "a"), b"blob");
            assert_eq!(store.meta.get("a"), Some(&blob_meta));
        }
    }

    #[test]
    fn merge_from_keeps_lazy_sources() {
        let mut target = AssetStore::new();
        target.insert_lazy("a", lazy(b"first"), AssetSnapshot::default());
        let mut other = AssetStore::new();
        other.insert_lazy("b", lazy(b"second"), AssetSnapshot::default());
        target.merge_from(other);
        assert_eq!(read_asset(&target, "a"), b"first");
        assert_eq!(read_asset(&target, "b"), b"second");
        assert!(target.meta.contains_key("b"));
    }

    #[test]
    fn require_materialized_rejects_only_lazy_stores() {
        let mut store = AssetStore::new();
        store.insert("a", b"blob".to_vec(), AssetSnapshot::default());
        assert!(store.require_materialized("export").is_ok());
        store.insert_lazy("b", lazy(b"lazy bytes"), AssetSnapshot::default());
        let err = store.require_materialized("export").unwrap_err();
        let DesignError::UnsupportedFeature(message) = err else {
            panic!("unexpected error: {err:?}");
        };
        assert!(message.contains("export") && message.contains("(1 "));
    }

    #[test]
    fn unknown_hash_opens_as_none() {
        let store = AssetStore::new();
        assert!(!store.contains("missing"));
        assert!(store.open("missing").unwrap().is_none());
    }

    #[test]
    fn first_thumbnail_stays_and_a_merge_prefers_the_other_store() {
        let mut store = AssetStore::new();
        assert!(store.register_thumbnail("a", "a1"));
        assert!(!store.register_thumbnail("a", "a2"));
        assert!(store.register_thumbnail("b", "b1"));
        assert_eq!(store.thumbnail_of("a"), Some("a1"));

        let mut other = AssetStore::new();
        other.register_thumbnail("b", "b2");
        other.register_thumbnail("c", "c2");
        store.merge_from(other);
        let found = ["a", "b", "c", "d"].map(|image| store.thumbnail_of(image));
        assert_eq!(found, [Some("a1"), Some("b2"), Some("c2"), None]);
    }
}
