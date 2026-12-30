use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::error::{DesignError, DesignResult};
use crate::ir::layout::ViewportSpec;
use crate::ir::preserved::SharedPreservedFigData;
use crate::ir::resolved::{AssetSourceHandle, AssetStore, AssetStream, ParityManifest};
use crate::ir::variable::VariableValue;
use crate::ir::{AkDesignDocument, DocumentColorProfile, NodeId};
use crate::limits::DesignLimits;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LimitsProfile {
    #[default]
    Default,
    LargeFile,
}

impl LimitsProfile {
    pub fn to_limits(self) -> DesignLimits {
        match self {
            Self::Default => DesignLimits::default(),
            Self::LargeFile => DesignLimits::large_file(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ProjectLimitsConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<LimitsProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_fig_input_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_zip_uncompressed_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_zip_entries: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_kiwi_decompressed_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_zstd_window_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_schema_defs: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_node_changes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_source_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ast_depth: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_nodes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_artboards: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_project_files: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_project_total_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_image_edge: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_image_decoded_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_expanded_instances: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_instance_depth: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_render_edge: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_render_pixels: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_peak_request_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_overlap_checks: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_overlap_reports: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_max_matrix: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_mcp_request_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_mcp_response_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_inspector_json_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_inspector_depth: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_fig_container_bytes: Option<u64>,
}

impl ProjectLimitsConfig {
    pub fn to_validated_limits(&self) -> DesignResult<DesignLimits> {
        let mut limits = self.profile.unwrap_or_default().to_limits();
        let zero_error =
            |field: &str| DesignError::Validation(format!("limits.{field} must be >= 1"));
        macro_rules! apply_override {
            ($field:ident) => {
                if let Some(value) = self.$field {
                    if value == 0 {
                        return Err(zero_error(stringify!($field)));
                    }
                    limits.$field = value;
                }
            };
        }
        apply_override!(max_fig_input_bytes);
        apply_override!(max_zip_uncompressed_bytes);
        apply_override!(max_zip_entries);
        apply_override!(max_kiwi_decompressed_bytes);
        apply_override!(max_zstd_window_bytes);
        apply_override!(max_schema_defs);
        apply_override!(max_node_changes);
        apply_override!(max_source_bytes);
        apply_override!(max_ast_depth);
        apply_override!(max_nodes);
        apply_override!(max_artboards);
        apply_override!(max_project_files);
        apply_override!(max_project_total_bytes);
        apply_override!(max_image_edge);
        apply_override!(max_image_decoded_bytes);
        apply_override!(max_expanded_instances);
        apply_override!(max_instance_depth);
        apply_override!(max_render_edge);
        apply_override!(max_render_pixels);
        apply_override!(max_peak_request_bytes);
        apply_override!(max_overlap_checks);
        apply_override!(max_overlap_reports);
        apply_override!(default_max_matrix);
        apply_override!(max_mcp_request_bytes);
        apply_override!(max_mcp_response_bytes);
        apply_override!(max_inspector_json_bytes);
        apply_override!(max_inspector_depth);
        if let Some(value) = self.max_fig_container_bytes {
            if value == 0 {
                return Err(zero_error("max_fig_container_bytes"));
            }
            limits.max_fig_container_bytes = Some(value);
        }
        Ok(limits.clamped_to_hard_ceilings())
    }

    /// The limits stated here that `caller` has raised above both this and the default, as `name: stated -> used`.
    pub(crate) fn raised_by(&self, caller: &DesignLimits) -> Vec<String> {
        let (caller, default) = (caller.clamped_to_hard_ceilings(), DesignLimits::default());
        let mut raised = Vec::new();
        macro_rules! compare {
            ($($field:ident),+ $(,)?) => {$(
                if let Some(stated) = self.$field
                    && caller.$field > default.$field.max(stated)
                {
                    raised.push(format!("{}: {stated} -> {}", stringify!($field), caller.$field));
                }
            )+};
        }
        compare!(
            max_fig_input_bytes,
            max_zip_uncompressed_bytes,
            max_zip_entries,
            max_kiwi_decompressed_bytes,
            max_zstd_window_bytes,
            max_schema_defs,
            max_node_changes,
            max_source_bytes,
            max_ast_depth,
            max_nodes,
            max_artboards,
            max_project_files,
            max_project_total_bytes,
            max_image_edge,
            max_image_decoded_bytes,
            max_expanded_instances,
            max_instance_depth,
            max_render_edge,
            max_render_pixels,
            max_peak_request_bytes,
            max_overlap_checks,
            max_overlap_reports,
            default_max_matrix,
            max_mcp_request_bytes,
            max_mcp_response_bytes,
            max_inspector_json_bytes,
            max_inspector_depth,
        );
        raised
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectRules {
    #[serde(default = "default_true")]
    pub strict_ids: bool,
    #[serde(default = "default_true")]
    pub forbid_placeholder_names: bool,
    #[serde(default = "default_min_duplicate_nodes")]
    pub min_duplicate_nodes: usize,
    #[serde(default)]
    pub allow_orphan_assets: bool,
    #[serde(default = "default_max_matrix")]
    pub max_matrix: usize,
    #[serde(default = "default_max_artboards_per_screen")]
    pub max_artboards_per_screen: usize,
    #[serde(default)]
    pub require_tokens: bool,
    /// Grid step for `consistent-spacing`; absent means the lint default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spacing_grid: Option<f32>,
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, toml::Value>,
}

/// A lint grid step must be finite and positive.
pub fn is_valid_spacing_grid(grid: f32) -> bool {
    grid.is_finite() && grid > 0.0
}

fn default_true() -> bool {
    true
}

fn default_min_duplicate_nodes() -> usize {
    4
}

fn default_max_matrix() -> usize {
    16
}

fn default_max_artboards_per_screen() -> usize {
    1
}

impl Default for ProjectRules {
    fn default() -> Self {
        Self {
            strict_ids: true,
            forbid_placeholder_names: true,
            min_duplicate_nodes: 4,
            allow_orphan_assets: false,
            max_matrix: 16,
            max_artboards_per_screen: 1,
            require_tokens: false,
            spacing_grid: None,
            extra: BTreeMap::new(),
        }
    }
}

/// The `[lint]` table: rules switched off for the project, and thresholds that replace the lint defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ProjectLintConfig {
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub disabled: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_repeated_siblings: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_repeated_paints: Option<usize>,
}

impl ProjectLintConfig {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ProjectManifest {
    pub name: String,
    #[serde(default)]
    pub default_mode: Option<String>,
    #[serde(default)]
    pub color_profile: Option<DocumentColorProfile>,
    #[serde(default)]
    pub pages: Vec<String>,
    #[serde(default)]
    pub rules: ProjectRules,
    #[serde(default, skip_serializing_if = "ProjectLintConfig::is_empty")]
    pub lint: ProjectLintConfig,
    #[serde(default)]
    pub viewports: BTreeMap<String, ViewportSpec>,
    #[serde(default)]
    pub parity: Option<ParityManifest>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub page_root_order: BTreeMap<String, Vec<String>>,
    /// The children of each layer that has a component with a file of its own among them, by the id of the layer.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub child_order: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<ProjectLimitsConfig>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ModuleKind {
    Token,
    Theme,
    Component,
    Screen,
    Page,
    #[default]
    SingleFile,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct SourceSpan {
    pub file: String,
    pub start_byte: usize,
    pub end_byte: usize,
    pub line: u32,
    pub col: u32,
}

impl SourceSpan {
    /// Creates a span that identifies only the file, with no source position.
    pub fn file_only(file: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            start_byte: 0,
            end_byte: 0,
            line: 0,
            col: 0,
        }
    }

    /// Returns the 1-based `(line, col)` position, or `None` when `line` is 0.
    pub fn position(&self) -> Option<(u32, u32)> {
        (self.line != 0).then_some((self.line, self.col))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct UseDecl {
    pub module_path: String,
    pub alias: String,
    pub span: Option<SourceSpan>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SlotDecl {
    pub name: String,
    pub default_children: Vec<NodeId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SlotFill {
    pub slot_name: String,
    pub children: Vec<NodeId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ParsedModule {
    pub kind: ModuleKind,
    pub rel_path: String,
    pub uses: Vec<UseDecl>,
    pub slots: BTreeMap<NodeId, Vec<SlotDecl>>,
    pub slot_fills: BTreeMap<NodeId, Vec<SlotFill>>,
    pub document: AkDesignDocument,
    pub spans: BTreeMap<NodeId, SourceSpan>,
    pub preservation_ref: Option<String>,
    /// The ids that the parser made from names, because the text states none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub made_ids: Vec<NodeId>,
}

impl ParsedModule {
    /// Whether the ids of a `.fig` file are at home here; `project_preserved` says that the project has a preservation sidecar.
    pub(crate) fn keeps_file_ids(&self, project_preserved: bool, rules: &ProjectRules) -> bool {
        project_preserved || self.preservation_ref.is_some() || !rules.strict_ids
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ProjectProvenance {
    pub root_manifest: Option<String>,
    pub module_files: BTreeMap<String, String>,
    pub node_sources: BTreeMap<NodeId, SourceSpan>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ThemeOverlay {
    pub active_modes: BTreeMap<String, String>,
    pub token_overrides: BTreeMap<String, VariableValue>,
    pub theme_file: Option<String>,
}

impl ThemeOverlay {
    pub fn normalize(&mut self) {
        for val in self.token_overrides.values_mut() {
            val.normalize();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SplitManifest {
    pub manifest_toml: String,
    pub files: BTreeMap<String, ModuleKind>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SplitProject {
    pub manifest: ProjectManifest,
    pub modules: BTreeMap<String, ParsedModule>,
    pub preservation: Option<SharedPreservedFigData>,
    pub assets: AssetStore,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FilePrecondition {
    #[default]
    Absent,
    Existing {
        mtime_secs: i64,
        mtime_nanos: u32,
        sha256: String,
    },
}

impl FilePrecondition {
    pub fn from_digest(digest: &crate::fs::FileDigest) -> Self {
        Self::Existing {
            mtime_secs: digest.mtime_nanos.div_euclid(1_000_000_000) as i64,
            mtime_nanos: digest.mtime_nanos.rem_euclid(1_000_000_000) as u32,
            sha256: digest.sha256.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedStreamSource {
    /// Lowercase hex digest of the streamed bytes.
    pub sha256: String,
    pub byte_len: u64,
    #[serde(skip)]
    pub source: Option<AssetSourceHandle>,
}

impl PlannedStreamSource {
    pub fn new(sha256: impl Into<String>, source: AssetSourceHandle) -> Self {
        Self {
            sha256: sha256.into(),
            byte_len: source.byte_len(),
            source: Some(source),
        }
    }

    /// Opens a fresh reader; fails for a deserialized plan, which carries no source.
    pub fn open(&self) -> DesignResult<AssetStream<'_>> {
        match &self.source {
            Some(source) => source.open(),
            None => Err(DesignError::Validation(format!(
                "planned stream {} ({} bytes) has no attached source",
                self.sha256, self.byte_len
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PlannedFileWrite {
    pub rel_path: String,
    pub contents: Vec<u8>,
    pub precondition: FilePrecondition,
    /// When set, the bytes come from this source and `contents` is empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_source: Option<PlannedStreamSource>,
}

impl PlannedFileWrite {
    pub fn planned_len(&self) -> u64 {
        match &self.stream_source {
            Some(stream) => stream.byte_len,
            None => self.contents.len() as u64,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PlannedFileDelete {
    pub rel_path: String,
    pub precondition: FilePrecondition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct EditPlan {
    pub description: String,
    pub writes: Vec<PlannedFileWrite>,
    pub deletes: Vec<PlannedFileDelete>,
}
