use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, ColorRgba, CornerRadii, LayoutBox, LayoutMode, NodeId, NodeKind, NodeRecord,
    OccurrenceId, Paint, PaintKind, SourceId, VariableCollection, VariableValue, normalize_f64,
};
use crate::limits::{MAX_ARTBOARDS, MAX_INSPECTOR_DEPTH, MAX_INSPECTOR_JSON_BYTES, MAX_NODES};

pub const SCHEMA_VERSION: u32 = 1;

const MAX_COORD: f64 = 1_000_000.0;
const MAX_FONT_SIZE: f64 = 1_000.0;
const MAX_TEXT_BYTES: usize = 4_096;
const MAX_TOKENS_PER_GROUP: usize = 256;
const MAX_ID_BYTES: usize = 64;
const MAX_NODE_ID_BYTES: usize = 32;
const MAX_NAME_CHARS: usize = 128;
const MAX_ASSET_BYTES: usize = 256;
const MAX_FIG_URL_BYTES: usize = 512;
const MAX_ALIAS_DEPTH: usize = 32;
const DEFAULT_FONT_SIZE: f64 = 14.0;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectorFigRef {
    pub file_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectionOptions {
    pub fig: Option<InspectorFigRef>,
    pub fallback_png_assets: BTreeMap<NodeId, String>,
    pub active_mode: Option<String>,
    pub pretty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionResult {
    pub json: String,
    pub warnings: Vec<String>,
    pub truncated_layers: usize,
    pub artboard_count: usize,
    pub layer_count: usize,
}

#[derive(Debug, Clone, Serialize)]
struct RootJson {
    schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tokens: Option<TokensJson>,
    artboards: Vec<ArtboardJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fig: Option<InspectorFigRef>,
}

#[derive(Debug, Clone, Default, Serialize)]
struct TokensJson {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    colors: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    spacing: BTreeMap<String, f64>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    font_sizes: BTreeMap<String, f64>,
}

impl TokensJson {
    fn is_empty(&self) -> bool {
        self.colors.is_empty() && self.spacing.is_empty() && self.font_sizes.is_empty()
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum StackJson {
    Row,
    Column,
}

#[derive(Debug, Clone, Serialize)]
struct ArtboardJson {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    fill: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    layout: Option<StackJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gap: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    padding: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    children: Vec<LayerJson>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum LayerJson {
    Frame {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        x: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        y: Option<f64>,
        width: f64,
        height: f64,
        #[serde(skip_serializing_if = "Option::is_none")]
        fill: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        radius: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        layout: Option<StackJson>,
        #[serde(skip_serializing_if = "Option::is_none")]
        gap: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        padding: Option<f64>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        children: Vec<LayerJson>,
    },
    Rect {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        x: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        y: Option<f64>,
        width: f64,
        height: f64,
        #[serde(skip_serializing_if = "Option::is_none")]
        fill: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        radius: Option<f64>,
    },
    Text {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        x: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        y: Option<f64>,
        text: String,
        font_size: f64,
        #[serde(skip_serializing_if = "Option::is_none")]
        fill: Option<String>,
    },
    Image {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        x: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        y: Option<f64>,
        width: f64,
        height: f64,
        asset: String,
    },
}

struct IdRegistry {
    used: HashSet<String>,
}

impl IdRegistry {
    fn new() -> Self {
        Self {
            used: HashSet::new(),
        }
    }

    fn allocate(&mut self, raw: &str) -> String {
        let base = sanitize_id_base(raw);
        if self.used.insert(base.clone()) {
            return base;
        }
        for suffix in 2usize.. {
            let tag = format!("-{suffix}");
            let prefix_len = MAX_ID_BYTES.saturating_sub(tag.len());
            let prefix = &base[..base.len().min(prefix_len)];
            let candidate = format!("{prefix}{tag}");
            if self.used.insert(candidate.clone()) {
                return candidate;
            }
        }
        unreachable!("suffix space is unbounded")
    }
}

struct TokenTable {
    tokens: TokensJson,
    color_ref_to_key: BTreeMap<String, String>,
}

impl TokenTable {
    fn lookup_color_key(&self, raw_ref: &str) -> Option<&str> {
        let stripped = raw_ref.strip_prefix('$').unwrap_or(raw_ref);
        if let Some(found) = self.tokens.colors.get_key_value(stripped) {
            return Some(found.0.as_str());
        }
        if let Some(found) = self.color_ref_to_key.get(stripped) {
            return Some(found.as_str());
        }
        let sanitized = sanitize_id_base(stripped);
        if self.tokens.colors.contains_key(&sanitized) {
            return self
                .tokens
                .colors
                .get_key_value(&sanitized)
                .map(|(k, _)| k.as_str());
        }
        self.color_ref_to_key.get(&sanitized).map(String::as_str)
    }
}

pub fn project_to_inspector_v1(
    doc: &AkDesignDocument,
    layout: &BTreeMap<OccurrenceId, LayoutBox>,
    opts: &ProjectionOptions,
) -> DesignResult<ProjectionResult> {
    if let Some(fig) = &opts.fig {
        validate_fig_ref(fig)?;
    }

    let mut warnings = Vec::new();
    let token_table = extract_tokens(doc, opts.active_mode.as_deref(), &mut warnings);

    let mut artboard_ids = collect_artboard_ids(doc);
    if artboard_ids.is_empty() {
        return Err(DesignError::Validation(
            "document contains no projectable artboards".to_owned(),
        ));
    }
    if artboard_ids.len() > MAX_ARTBOARDS {
        warnings.push(format!(
            "artboard count {} exceeds v1 limit {MAX_ARTBOARDS}; kept first {MAX_ARTBOARDS}",
            artboard_ids.len()
        ));
        artboard_ids.truncate(MAX_ARTBOARDS);
    }

    let (root_name, root_name_modified) = sanitize_name(&doc.name);
    if root_name_modified {
        warnings.push("document name was sanitized or truncated to fit v1 rules".to_owned());
    }

    let mut projector = Projector {
        doc,
        layout,
        opts,
        tokens: &token_table,
        ids: IdRegistry::new(),
        warnings: &mut warnings,
        remaining_layers: MAX_NODES,
        layer_count: 0,
        truncated_layers: 0,
        depth_truncated_count: 0,
        layer_cap_truncated_count: 0,
    };

    let mut artboards = Vec::with_capacity(artboard_ids.len());
    for node_id in artboard_ids {
        if let Some(artboard) = projector.project_artboard(&node_id) {
            artboards.push(artboard);
        }
    }

    if projector.depth_truncated_count > 0 {
        projector.warnings.push(format!(
            "truncated {} descendant layers beyond v1 max depth {MAX_INSPECTOR_DEPTH}",
            projector.depth_truncated_count
        ));
    }
    if projector.layer_cap_truncated_count > 0 {
        projector.warnings.push(format!(
            "truncated {} layers exceeding v1 max node limit {MAX_NODES}",
            projector.layer_cap_truncated_count
        ));
    }

    let mut truncated_layers = projector.truncated_layers;
    let mut layer_count = projector.layer_count;

    if artboards.is_empty() {
        return Err(DesignError::Validation(
            "document contains no projectable artboards".to_owned(),
        ));
    }

    let tokens_opt = if token_table.tokens.is_empty() {
        None
    } else {
        Some(token_table.tokens)
    };

    let root = RootJson {
        schema_version: SCHEMA_VERSION,
        name: root_name,
        tokens: tokens_opt,
        artboards,
        fig: opts.fig.clone(),
    };

    let mut json = serialize_root(&root, opts.pretty)?;
    if json.len() > MAX_INSPECTOR_JSON_BYTES && opts.pretty {
        let compact = serialize_root(&root, false)?;
        if compact.len() <= json.len() {
            warnings
                .push("pretty JSON exceeded 1 MiB limit; emitted compact JSON instead".to_owned());
            json = compact;
        }
    }

    if json.len() > MAX_INSPECTOR_JSON_BYTES {
        let (fitted_json, kept, dropped) = fit_root_within_byte_limit(&root)?;
        json = fitted_json;
        truncated_layers += dropped;
        layer_count = kept;
        warnings.push(format!(
            "JSON exceeded {MAX_INSPECTOR_JSON_BYTES} bytes; pruned {dropped} layers to fit within v1 byte limit"
        ));
    }

    let artboard_count = root.artboards.len();

    validate_inspector_v1_json(json.as_bytes())?;

    Ok(ProjectionResult {
        json,
        warnings,
        truncated_layers,
        artboard_count,
        layer_count,
    })
}

fn serialize_root(root: &RootJson, pretty: bool) -> DesignResult<String> {
    if pretty {
        serde_json::to_string_pretty(root)
    } else {
        serde_json::to_string(root)
    }
    .map_err(|err| DesignError::Internal(format!("failed to serialize inspector v1 JSON: {err}")))
}

fn fit_root_within_byte_limit(root: &RootJson) -> DesignResult<(String, usize, usize)> {
    let total_layers = count_artboards_layers(&root.artboards);
    let mut low = 0usize;
    let mut high = total_layers;
    let mut best: Option<(String, usize)> = None;

    while low <= high {
        let mid = low + (high - low) / 2;
        let (trimmed, kept) = trim_artboards_to_cap(&root.artboards, mid);
        let candidate = RootJson {
            schema_version: root.schema_version,
            name: root.name.clone(),
            tokens: root.tokens.clone(),
            artboards: trimmed,
            fig: root.fig.clone(),
        };
        let bytes = serialize_root(&candidate, false)?;
        if bytes.len() <= MAX_INSPECTOR_JSON_BYTES {
            best = Some((bytes, kept));
            if mid == total_layers {
                break;
            }
            low = mid + 1;
        } else {
            if mid == 0 {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_INSPECTOR_JSON_BYTES",
                    actual: bytes.len() as u64,
                    max: MAX_INSPECTOR_JSON_BYTES as u64,
                });
            }
            high = mid - 1;
        }
    }

    match best {
        Some((json, kept)) => Ok((json, kept, total_layers.saturating_sub(kept))),
        None => Err(DesignError::LimitExceeded {
            limit: "MAX_INSPECTOR_JSON_BYTES",
            actual: serialize_root(root, false)?.len() as u64,
            max: MAX_INSPECTOR_JSON_BYTES as u64,
        }),
    }
}

fn count_artboards_layers(artboards: &[ArtboardJson]) -> usize {
    artboards
        .iter()
        .map(|board| count_layer_slice(&board.children))
        .sum()
}

fn count_layer_slice(layers: &[LayerJson]) -> usize {
    layers
        .iter()
        .map(|layer| match layer {
            LayerJson::Frame { children, .. } => 1 + count_layer_slice(children),
            LayerJson::Rect { .. } | LayerJson::Text { .. } | LayerJson::Image { .. } => 1,
        })
        .sum()
}

fn trim_artboards_to_cap(artboards: &[ArtboardJson], cap: usize) -> (Vec<ArtboardJson>, usize) {
    let mut remaining = cap;
    let mut kept = 0usize;
    let trimmed = artboards
        .iter()
        .map(|board| {
            let mut copy = board.clone();
            copy.children = trim_layers_to_cap(&board.children, &mut remaining, &mut kept);
            copy
        })
        .collect();
    (trimmed, kept)
}

fn trim_layers_to_cap(
    layers: &[LayerJson],
    remaining: &mut usize,
    kept: &mut usize,
) -> Vec<LayerJson> {
    let mut out = Vec::new();
    for layer in layers {
        if *remaining == 0 {
            break;
        }
        *remaining -= 1;
        *kept += 1;
        match layer {
            LayerJson::Frame {
                id,
                x,
                y,
                width,
                height,
                fill,
                radius,
                layout,
                gap,
                padding,
                children,
            } => {
                let trimmed_children = trim_layers_to_cap(children, remaining, kept);
                out.push(LayerJson::Frame {
                    id: id.clone(),
                    x: *x,
                    y: *y,
                    width: *width,
                    height: *height,
                    fill: fill.clone(),
                    radius: *radius,
                    layout: *layout,
                    gap: *gap,
                    padding: *padding,
                    children: trimmed_children,
                });
            }
            LayerJson::Rect { .. } | LayerJson::Text { .. } | LayerJson::Image { .. } => {
                out.push(layer.clone());
            }
        }
    }
    out
}

struct Projector<'a> {
    doc: &'a AkDesignDocument,
    layout: &'a BTreeMap<OccurrenceId, LayoutBox>,
    opts: &'a ProjectionOptions,
    tokens: &'a TokenTable,
    ids: IdRegistry,
    warnings: &'a mut Vec<String>,
    remaining_layers: usize,
    layer_count: usize,
    truncated_layers: usize,
    depth_truncated_count: usize,
    layer_cap_truncated_count: usize,
}

impl Projector<'_> {
    fn project_artboard(&mut self, node_id: &NodeId) -> Option<ArtboardJson> {
        let node = self.doc.nodes.get(node_id)?;
        let raw_id = node
            .source_id
            .as_ref()
            .map(SourceId::as_str)
            .unwrap_or_else(|| node.id.as_str());
        let id = self.ids.allocate(raw_id);

        let (name, name_modified) = sanitize_name(&node.name);
        if name_modified {
            self.warnings.push(format!(
                "artboard `{id}` name was sanitized or truncated to fit v1 rules"
            ));
        }

        let (occ, bx) = lookup_layout(self.layout, node, None);
        let x = clamp_coord(
            bx.map(|b| f64::from(b.x))
                .unwrap_or_else(|| f64::from(node.transform.m02)),
        );
        let y = clamp_coord(
            bx.map(|b| f64::from(b.y))
                .unwrap_or_else(|| f64::from(node.transform.m12)),
        );
        let raw_w = bx
            .map(|b| f64::from(b.width))
            .unwrap_or_else(|| f64::from(node.width));
        let raw_h = bx
            .map(|b| f64::from(b.height))
            .unwrap_or_else(|| f64::from(node.height));
        let width = clamp_positive_extent(raw_w, &id, "width", self.warnings);
        let height = clamp_positive_extent(raw_h, &id, "height", self.warnings);
        let fill = flatten_fills(&node.fills, self.tokens);

        let (stack, gap, padding) = self.resolve_container_stack(node);
        let mut active = HashSet::new();
        active.insert(node.id.clone());
        let children =
            self.project_children(&node.children, &occ, bx, stack.is_some(), 1, &mut active);

        Some(ArtboardJson {
            id,
            name,
            x,
            y,
            width,
            height,
            fill,
            layout: stack,
            gap,
            padding,
            children,
        })
    }

    fn resolve_container_stack(
        &self,
        node: &NodeRecord,
    ) -> (Option<StackJson>, Option<f64>, Option<f64>) {
        let Some(al) = &node.auto_layout else {
            return (None, None, None);
        };
        let stack = match al.mode {
            LayoutMode::Horizontal if !al.wrap => StackJson::Row,
            LayoutMode::Vertical if !al.wrap => StackJson::Column,
            LayoutMode::None | LayoutMode::Grid | LayoutMode::Horizontal | LayoutMode::Vertical => {
                return (None, None, None);
            }
        };
        let has_absolute_visible_child = node.children.iter().any(|child_id| {
            self.doc
                .nodes
                .get(child_id)
                .is_some_and(|child| child.visible && child.layout_positioning_absolute)
        });
        if has_absolute_visible_child {
            return (None, None, None);
        }
        let gap_val = clamp_extent(f64::from(al.gap));
        let gap = if gap_val > 0.0 { Some(gap_val) } else { None };
        let pad_val = clamp_extent(uniform_padding(al));
        let padding = if pad_val > 0.0 { Some(pad_val) } else { None };
        (Some(stack), gap, padding)
    }

    fn project_children(
        &mut self,
        child_ids: &[NodeId],
        parent_occ: &OccurrenceId,
        parent_box: Option<LayoutBox>,
        parent_stacked: bool,
        depth: usize,
        active: &mut HashSet<NodeId>,
    ) -> Vec<LayerJson> {
        let mut out = Vec::new();
        for child_id in child_ids {
            let Some(child) = self.doc.nodes.get(child_id) else {
                continue;
            };
            if !child.visible {
                continue;
            }
            if active.contains(&child.id) {
                self.warnings.push(format!(
                    "skipped cyclic child reference `{}`",
                    child.id.as_str()
                ));
                continue;
            }
            if depth > MAX_INSPECTOR_DEPTH {
                let dropped = self.count_visible_subtree(child, active);
                self.truncated_layers += dropped;
                self.depth_truncated_count += dropped;
                continue;
            }
            if self.remaining_layers == 0 {
                let dropped = self.count_visible_subtree(child, active);
                self.truncated_layers += dropped;
                self.layer_cap_truncated_count += dropped;
                continue;
            }

            self.remaining_layers -= 1;
            self.layer_count += 1;

            active.insert(child.id.clone());
            let layer =
                self.project_layer(child, parent_occ, parent_box, parent_stacked, depth, active);
            active.remove(&child.id);
            out.push(layer);
        }
        out
    }

    fn project_layer(
        &mut self,
        node: &NodeRecord,
        parent_occ: &OccurrenceId,
        parent_box: Option<LayoutBox>,
        parent_stacked: bool,
        depth: usize,
        active: &mut HashSet<NodeId>,
    ) -> LayerJson {
        let raw_id = node
            .source_id
            .as_ref()
            .map(SourceId::as_str)
            .unwrap_or_else(|| node.id.as_str());
        let id = self.ids.allocate(raw_id);

        let (occ, bx) = lookup_layout(self.layout, node, Some(parent_occ));
        let (x, y) = if parent_stacked {
            (None, None)
        } else {
            let rel_x = match (bx, parent_box) {
                (Some(cb), Some(pb)) => f64::from(cb.x) - f64::from(pb.x),
                (Some(cb), None) => f64::from(cb.x),
                (None, _) => f64::from(node.transform.m02),
            };
            let rel_y = match (bx, parent_box) {
                (Some(cb), Some(pb)) => f64::from(cb.y) - f64::from(pb.y),
                (Some(cb), None) => f64::from(cb.y),
                (None, _) => f64::from(node.transform.m12),
            };
            (Some(clamp_coord(rel_x)), Some(clamp_coord(rel_y)))
        };

        let width = clamp_extent(
            bx.map(|b| f64::from(b.width))
                .unwrap_or_else(|| f64::from(node.width)),
        );
        let height = clamp_extent(
            bx.map(|b| f64::from(b.height))
                .unwrap_or_else(|| f64::from(node.height)),
        );

        match node.kind {
            NodeKind::Frame
            | NodeKind::Group
            | NodeKind::Section
            | NodeKind::Component
            | NodeKind::ComponentSet
            | NodeKind::Instance
            | NodeKind::Document
            | NodeKind::Canvas => {
                if matches!(node.kind, NodeKind::Document | NodeKind::Canvas) {
                    self.warnings.push(format!(
                        "node `{id}` ({:?}) projected as frame fallback",
                        node.kind
                    ));
                }
                let fill = flatten_fills(&node.fills, self.tokens);
                let radius = extract_radius(&node.corner_radii);
                let (stack, gap, padding) = self.resolve_container_stack(node);
                let children = self.project_children(
                    &node.children,
                    &occ,
                    bx,
                    stack.is_some(),
                    depth + 1,
                    active,
                );
                LayerJson::Frame {
                    id,
                    x,
                    y,
                    width,
                    height,
                    fill,
                    radius,
                    layout: stack,
                    gap,
                    padding,
                    children,
                }
            }
            NodeKind::Rectangle | NodeKind::RoundedRectangle => LayerJson::Rect {
                id,
                x,
                y,
                width,
                height,
                fill: flatten_fills(&node.fills, self.tokens),
                radius: extract_radius(&node.corner_radii),
            },
            NodeKind::Text | NodeKind::TextPath => {
                if let Some(text_data) = &node.text {
                    let (text, text_modified) = sanitize_text(&text_data.content);
                    if text_modified {
                        self.warnings.push(format!(
                            "text layer `{id}` content was sanitized or truncated to fit v1 rules"
                        ));
                    }
                    let raw_fs = f64::from(text_data.default_style.font_size);
                    let font_size = if raw_fs.is_finite() && raw_fs > 0.0 {
                        normalize_f64(raw_fs.min(MAX_FONT_SIZE))
                    } else {
                        self.warnings.push(format!(
                            "text layer `{id}` had invalid font_size; defaulted to {DEFAULT_FONT_SIZE}"
                        ));
                        DEFAULT_FONT_SIZE
                    };
                    let fill = text_data
                        .default_style
                        .color_token
                        .as_deref()
                        .and_then(|tok| self.tokens.lookup_color_key(tok))
                        .map(|key| format!("${key}"))
                        .or_else(|| text_data.default_style.color.and_then(color_to_valid_hex))
                        .or_else(|| flatten_fills(&node.fills, self.tokens));
                    LayerJson::Text {
                        id,
                        x,
                        y,
                        text,
                        font_size,
                        fill,
                    }
                } else {
                    self.warnings.push(format!(
                        "text layer `{id}` missing text payload; emitted rect fallback"
                    ));
                    LayerJson::Rect {
                        id,
                        x,
                        y,
                        width,
                        height,
                        fill: flatten_fills(&node.fills, self.tokens),
                        radius: extract_radius(&node.corner_radii),
                    }
                }
            }
            NodeKind::Image => {
                let candidate = node.image_asset.as_deref().or_else(|| {
                    self.opts
                        .fallback_png_assets
                        .get(&node.id)
                        .map(String::as_str)
                });
                if let Some(asset) = candidate.filter(|path| is_valid_asset_path(path)) {
                    LayerJson::Image {
                        id,
                        x,
                        y,
                        width,
                        height,
                        asset: asset.to_owned(),
                    }
                } else {
                    self.warnings.push(format!(
                        "image layer `{id}` has no valid relative .png asset path; emitted rect fallback"
                    ));
                    LayerJson::Rect {
                        id,
                        x,
                        y,
                        width,
                        height,
                        fill: flatten_fills(&node.fills, self.tokens),
                        radius: extract_radius(&node.corner_radii),
                    }
                }
            }
            NodeKind::Ellipse
            | NodeKind::Vector
            | NodeKind::Star
            | NodeKind::Polygon
            | NodeKind::Line
            | NodeKind::BooleanOperation
            | NodeKind::Icon => {
                if let Some(asset) = self
                    .opts
                    .fallback_png_assets
                    .get(&node.id)
                    .filter(|path| is_valid_asset_path(path))
                {
                    LayerJson::Image {
                        id,
                        x,
                        y,
                        width,
                        height,
                        asset: asset.clone(),
                    }
                } else {
                    let radius = if node.kind == NodeKind::Ellipse {
                        let r = clamp_extent(width.min(height) / 2.0);
                        if r > 0.0 { Some(r) } else { None }
                    } else {
                        extract_radius(&node.corner_radii)
                    };
                    self.warnings.push(format!(
                        "node `{id}` ({:?}) is unsupported in v1; emitted rect fallback",
                        node.kind
                    ));
                    LayerJson::Rect {
                        id,
                        x,
                        y,
                        width,
                        height,
                        fill: flatten_fills(&node.fills, self.tokens),
                        radius,
                    }
                }
            }
        }
    }

    fn count_visible_subtree(&self, node: &NodeRecord, active: &mut HashSet<NodeId>) -> usize {
        if active.contains(&node.id) {
            return 0;
        }
        active.insert(node.id.clone());
        let mut count = 1usize;
        for child_id in &node.children {
            if let Some(child) = self.doc.nodes.get(child_id)
                && child.visible
            {
                count += self.count_visible_subtree(child, active);
            }
        }
        active.remove(&node.id);
        count
    }
}

fn collect_artboard_ids(doc: &AkDesignDocument) -> Vec<NodeId> {
    let mut artboards = Vec::new();
    let mut seen = HashSet::new();

    for page in &doc.pages {
        let mut active = HashSet::new();
        for root_id in &page.root_children {
            collect_artboards_from_root(doc, root_id, &mut artboards, &mut seen, &mut active);
        }
    }
    if !artboards.is_empty() {
        return artboards;
    }

    for node in doc.nodes.values() {
        if node.visible && node.is_artboard && seen.insert(node.id.clone()) {
            artboards.push(node.id.clone());
        }
    }
    if !artboards.is_empty() {
        return artboards;
    }

    for page in &doc.pages {
        for root_id in &page.root_children {
            let Some(node) = doc.nodes.get(root_id) else {
                continue;
            };
            if !node.visible {
                continue;
            }
            if matches!(node.kind, NodeKind::Document | NodeKind::Canvas) {
                for nested_id in &node.children {
                    if let Some(nested) = doc.nodes.get(nested_id)
                        && nested.visible
                        && seen.insert(nested.id.clone())
                    {
                        artboards.push(nested.id.clone());
                    }
                }
            } else if seen.insert(node.id.clone()) {
                artboards.push(node.id.clone());
            }
        }
    }
    if !artboards.is_empty() {
        return artboards;
    }

    for node in doc.nodes.values() {
        if node.visible
            && node.parent.is_none()
            && !matches!(node.kind, NodeKind::Document | NodeKind::Canvas)
            && seen.insert(node.id.clone())
        {
            artboards.push(node.id.clone());
        }
    }
    artboards
}

fn collect_artboards_from_root(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    artboards: &mut Vec<NodeId>,
    seen: &mut HashSet<NodeId>,
    active: &mut HashSet<NodeId>,
) {
    let Some(node) = doc.nodes.get(node_id) else {
        return;
    };
    if !node.visible || !active.insert(node.id.clone()) {
        return;
    }
    if node.is_artboard {
        if seen.insert(node.id.clone()) {
            artboards.push(node.id.clone());
        }
        active.remove(&node.id);
        return;
    }
    if matches!(node.kind, NodeKind::Document | NodeKind::Canvas) || !node.children.is_empty() {
        for child_id in &node.children {
            collect_artboards_from_root(doc, child_id, artboards, seen, active);
        }
    }
    active.remove(&node.id);
}

fn lookup_layout(
    layout: &BTreeMap<OccurrenceId, LayoutBox>,
    node: &NodeRecord,
    parent_occ: Option<&OccurrenceId>,
) -> (OccurrenceId, Option<LayoutBox>) {
    let default_occ = match parent_occ {
        Some(parent) => {
            let segment = node
                .source_id
                .as_ref()
                .map(SourceId::as_str)
                .unwrap_or_else(|| node.id.as_str());
            parent.child(segment)
        }
        None => node
            .source_id
            .as_ref()
            .map(OccurrenceId::from_source)
            .unwrap_or_else(|| OccurrenceId::new(node.id.as_str())),
    };

    if let Some(bx) = layout.get(&default_occ) {
        return (default_occ, Some(*bx));
    }
    if let Some(parent) = parent_occ {
        if let Some(source_id) = &node.source_id {
            let candidate = parent.child(source_id.as_str());
            if let Some(bx) = layout.get(&candidate) {
                return (candidate, Some(*bx));
            }
        }
        let candidate = parent.child(node.id.as_str());
        if let Some(bx) = layout.get(&candidate) {
            return (candidate, Some(*bx));
        }
    }
    if let Some(source_id) = &node.source_id {
        let key = OccurrenceId::from_source(source_id);
        if let Some(bx) = layout.get(&key) {
            return (key, Some(*bx));
        }
    }
    let id_key = OccurrenceId::new(node.id.as_str());
    if let Some(bx) = layout.get(&id_key) {
        return (id_key, Some(*bx));
    }
    (default_occ, None)
}

fn extract_tokens(
    doc: &AkDesignDocument,
    active_mode: Option<&str>,
    warnings: &mut Vec<String>,
) -> TokenTable {
    let mut table = TokenTable {
        tokens: TokensJson::default(),
        color_ref_to_key: BTreeMap::new(),
    };
    let mut color_ids = IdRegistry::new();
    let mut spacing_ids = IdRegistry::new();
    let mut font_size_ids = IdRegistry::new();
    let mut colors_capped = false;
    let mut spacing_capped = false;
    let mut font_sizes_capped = false;

    for (col_key, collection) in &doc.collections {
        let Some(mode_key) = pick_mode_key(collection, active_mode) else {
            continue;
        };
        for (var_key, var_def) in &collection.variables {
            let Some(raw_value) = var_def
                .values_by_mode
                .get(&mode_key)
                .or_else(|| var_def.values_by_mode.values().next())
            else {
                continue;
            };
            let mut visited = HashSet::new();
            visited.insert((col_key.clone(), var_key.clone()));
            let Some(resolved) =
                resolve_variable_value(doc, raw_value, active_mode, &mut visited, 0, warnings)
            else {
                continue;
            };

            let raw_name = if var_def.name.is_empty() {
                var_key.as_str()
            } else {
                var_def.name.as_str()
            };

            match resolved {
                VariableValue::Color(color) => {
                    if table.tokens.colors.len() >= MAX_TOKENS_PER_GROUP {
                        if !colors_capped {
                            warnings.push(format!(
                                "tokens.colors exceeds v1 limit {MAX_TOKENS_PER_GROUP}; extra color tokens dropped"
                            ));
                            colors_capped = true;
                        }
                        continue;
                    }
                    let Some(hex) = color_to_valid_hex(*color) else {
                        continue;
                    };
                    let emitted_key = color_ids.allocate(raw_name);
                    table.tokens.colors.insert(emitted_key.clone(), hex);
                    record_color_aliases(
                        &mut table.color_ref_to_key,
                        col_key,
                        &collection.name,
                        var_key,
                        raw_name,
                        &emitted_key,
                    );
                }
                VariableValue::Float(v) => {
                    let val = f64::from(*v);
                    if !val.is_finite() {
                        continue;
                    }
                    if is_font_size_token(raw_name, &collection.name) {
                        if val <= 0.0 || val > MAX_FONT_SIZE {
                            continue;
                        }
                        if table.tokens.font_sizes.len() >= MAX_TOKENS_PER_GROUP {
                            if !font_sizes_capped {
                                warnings.push(format!(
                                    "tokens.font_sizes exceeds v1 limit {MAX_TOKENS_PER_GROUP}; extra font_size tokens dropped"
                                ));
                                font_sizes_capped = true;
                            }
                            continue;
                        }
                        let emitted_key = font_size_ids.allocate(raw_name);
                        table
                            .tokens
                            .font_sizes
                            .insert(emitted_key, normalize_f64(val));
                    } else if (0.0..=MAX_COORD).contains(&val) {
                        if table.tokens.spacing.len() >= MAX_TOKENS_PER_GROUP {
                            if !spacing_capped {
                                warnings.push(format!(
                                    "tokens.spacing exceeds v1 limit {MAX_TOKENS_PER_GROUP}; extra spacing tokens dropped"
                                ));
                                spacing_capped = true;
                            }
                            continue;
                        }
                        let emitted_key = spacing_ids.allocate(raw_name);
                        table.tokens.spacing.insert(emitted_key, normalize_f64(val));
                    }
                }
                VariableValue::String(_)
                | VariableValue::Boolean(_)
                | VariableValue::Alias { .. } => {}
            }
        }
    }

    table
}

fn record_color_aliases(
    map: &mut BTreeMap<String, String>,
    col_key: &str,
    col_name: &str,
    var_key: &str,
    var_name: &str,
    emitted_key: &str,
) {
    let candidates = [
        var_name.to_owned(),
        var_key.to_owned(),
        sanitize_id_base(var_name),
        sanitize_id_base(var_key),
        format!("{col_key}.{var_name}"),
        format!("{col_key}.{var_key}"),
        format!("{col_name}.{var_name}"),
        format!("{col_key}/{var_name}"),
        format!("{col_name}/{var_name}"),
    ];
    for candidate in candidates {
        map.entry(candidate)
            .or_insert_with(|| emitted_key.to_owned());
    }
}

fn is_font_size_token(var_name: &str, collection_name: &str) -> bool {
    let v = var_name.to_ascii_lowercase();
    let c = collection_name.to_ascii_lowercase();
    v.contains("font-size")
        || v.contains("font_size")
        || v.contains("font.size")
        || v.contains("fontsize")
        || v.contains("text-size")
        || v.contains("text_size")
        || v.contains("text.size")
        || v.contains("type-size")
        || v.contains("type_size")
        || (v.contains("font") && v.contains("size"))
        || (c.contains("font") && v.contains("size"))
}

fn pick_mode_key(collection: &VariableCollection, active_mode: Option<&str>) -> Option<String> {
    if let Some(requested) = active_mode
        && let Some(key) = find_mode_key(collection, requested)
    {
        return Some(key);
    }
    if !collection.default_mode.is_empty()
        && let Some(key) = find_mode_key(collection, &collection.default_mode)
    {
        return Some(key);
    }
    for mode in &collection.modes {
        if let Some(key) = find_mode_key(collection, &mode.id) {
            return Some(key);
        }
        if let Some(key) = find_mode_key(collection, &mode.name) {
            return Some(key);
        }
    }
    collection
        .variables
        .values()
        .find_map(|var| var.values_by_mode.keys().next().cloned())
}

fn find_mode_key(collection: &VariableCollection, target: &str) -> Option<String> {
    for var in collection.variables.values() {
        if var.values_by_mode.contains_key(target) {
            return Some(target.to_owned());
        }
    }
    for mode in &collection.modes {
        if mode.id == target || mode.name == target {
            for var in collection.variables.values() {
                if var.values_by_mode.contains_key(&mode.id) {
                    return Some(mode.id.clone());
                }
                if var.values_by_mode.contains_key(&mode.name) {
                    return Some(mode.name.clone());
                }
            }
        }
    }
    None
}

fn resolve_variable_value<'a>(
    doc: &'a AkDesignDocument,
    value: &'a VariableValue,
    active_mode: Option<&str>,
    visited: &mut HashSet<(String, String)>,
    depth: usize,
    warnings: &mut Vec<String>,
) -> Option<&'a VariableValue> {
    let VariableValue::Alias { collection, name } = value else {
        return Some(value);
    };
    if depth >= MAX_ALIAS_DEPTH {
        warnings.push(format!(
            "variable alias `{collection}.{name}` exceeded max resolution depth {MAX_ALIAS_DEPTH}"
        ));
        return None;
    }
    let (col_key, col) = doc
        .collections
        .get_key_value(collection)
        .or_else(|| doc.collections.iter().find(|(_, c)| c.name == *collection))?;
    let (var_key, var_def) = col
        .variables
        .get_key_value(name)
        .or_else(|| col.variables.iter().find(|(_, v)| v.name == *name))?;
    if !visited.insert((col_key.clone(), var_key.clone())) {
        warnings.push(format!(
            "detected cyclic variable alias referencing `{collection}.{name}`"
        ));
        return None;
    }
    let mode_key = pick_mode_key(col, active_mode)?;
    let next = var_def
        .values_by_mode
        .get(&mode_key)
        .or_else(|| var_def.values_by_mode.values().next())?;
    resolve_variable_value(doc, next, active_mode, visited, depth + 1, warnings)
}

fn flatten_fills(fills: &[Paint], tokens: &TokenTable) -> Option<String> {
    // Figma and IR store fills bottom-to-top, so the last visible solid fill wins.
    for paint in fills.iter().rev() {
        if !paint.visible || !paint.opacity.is_finite() || paint.opacity <= 0.0 {
            continue;
        }
        if let PaintKind::Solid { color, token_ref } = &paint.kind {
            if let Some(tok) = token_ref.as_deref()
                && let Some(key) = tokens.lookup_color_key(tok)
            {
                return Some(format!("${key}"));
            }
            if !color.r.is_finite()
                || !color.g.is_finite()
                || !color.b.is_finite()
                || !color.a.is_finite()
            {
                continue;
            }
            let combined_a = color.a.clamp(0.0, 1.0) * paint.opacity.clamp(0.0, 1.0);
            let combined = ColorRgba::new(color.r, color.g, color.b, combined_a);
            return Some(combined.to_hex_string());
        }
    }
    None
}

fn color_to_valid_hex(color: ColorRgba) -> Option<String> {
    if !color.r.is_finite() || !color.g.is_finite() || !color.b.is_finite() || !color.a.is_finite()
    {
        return None;
    }
    Some(color.to_hex_string())
}

fn uniform_padding(al: &crate::ir::AutoLayout) -> f64 {
    let t = f64::from(al.padding.top);
    let r = f64::from(al.padding.right);
    let b = f64::from(al.padding.bottom);
    let l = f64::from(al.padding.left);
    if !t.is_finite() || !r.is_finite() || !b.is_finite() || !l.is_finite() {
        return 0.0;
    }
    if t == r && r == b && b == l {
        t
    } else {
        (t + r + b + l) / 4.0
    }
}

fn extract_radius(radii: &CornerRadii) -> Option<f64> {
    let vals = [
        f64::from(radii.top_left),
        f64::from(radii.top_right),
        f64::from(radii.bottom_right),
        f64::from(radii.bottom_left),
    ];
    if vals.iter().any(|v| !v.is_finite()) {
        return None;
    }
    let avg = vals.iter().sum::<f64>() / 4.0;
    let clamped = clamp_extent(avg);
    if clamped > 0.0 { Some(clamped) } else { None }
}

fn clamp_coord(v: f64) -> f64 {
    if !v.is_finite() {
        0.0
    } else {
        normalize_f64(v.clamp(-MAX_COORD, MAX_COORD))
    }
}

fn clamp_extent(v: f64) -> f64 {
    if !v.is_finite() {
        0.0
    } else {
        normalize_f64(v.clamp(0.0, MAX_COORD))
    }
}

fn clamp_positive_extent(v: f64, id: &str, field: &str, warnings: &mut Vec<String>) -> f64 {
    if v.is_finite() && v > 0.0 {
        normalize_f64(v.min(MAX_COORD))
    } else {
        warnings.push(format!(
            "artboard `{id}` had non-positive {field}; defaulted to 1.0"
        ));
        1.0
    }
}

fn sanitize_id_base(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_ID_BYTES));
    for b in raw.bytes().take(MAX_ID_BYTES) {
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.') {
            out.push(b as char);
        } else {
            out.push('-');
        }
    }
    if out.is_empty() {
        "node".to_owned()
    } else {
        out
    }
}

fn sanitize_name(raw: &str) -> (Option<String>, bool) {
    let mut out = String::with_capacity(raw.len().min(MAX_NAME_CHARS * 4));
    let mut modified = false;
    let mut chars_count = 0usize;
    let mut prev_was_cr = false;

    for c in raw.chars() {
        if chars_count >= MAX_NAME_CHARS {
            modified = true;
            break;
        }
        if c == '\r' {
            out.push(' ');
            chars_count += 1;
            modified = true;
            prev_was_cr = true;
            continue;
        }
        if c == '\n' {
            if prev_was_cr {
                prev_was_cr = false;
                modified = true;
                continue;
            }
            out.push(' ');
            chars_count += 1;
            modified = true;
            continue;
        }
        prev_was_cr = false;
        if c == '\t' {
            out.push(' ');
            chars_count += 1;
            modified = true;
            continue;
        }
        if is_forbidden_xml_char(c) {
            modified = true;
            continue;
        }
        out.push(c);
        chars_count += 1;
    }

    let trimmed = out.trim();
    if trimmed.is_empty() {
        (None, modified)
    } else {
        (Some(trimmed.to_owned()), modified)
    }
}

fn sanitize_text(raw: &str) -> (String, bool) {
    let mut out = String::with_capacity(raw.len().min(MAX_TEXT_BYTES));
    let mut modified = false;
    let mut prev_was_cr = false;

    for c in raw.chars() {
        let replacement = if c == '\r' {
            modified = true;
            prev_was_cr = true;
            Some(' ')
        } else if c == '\n' {
            if prev_was_cr {
                prev_was_cr = false;
                modified = true;
                None
            } else {
                modified = true;
                Some(' ')
            }
        } else {
            prev_was_cr = false;
            if c == '\t' {
                modified = true;
                Some(' ')
            } else if is_forbidden_xml_char(c) {
                modified = true;
                None
            } else {
                Some(c)
            }
        };

        let Some(ch) = replacement else {
            continue;
        };
        if out.len() + ch.len_utf8() > MAX_TEXT_BYTES {
            modified = true;
            break;
        }
        out.push(ch);
    }

    (out, modified)
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn is_hex_color(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.first() == Some(&b'#')
        && matches!(bytes.len(), 4 | 7 | 9)
        && bytes[1..].iter().all(|b| hex_digit(*b).is_some())
}

fn is_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_ID_BYTES
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn is_forbidden_xml_char(c: char) -> bool {
    c.is_control() || matches!(c, '\u{FFFE}' | '\u{FFFF}')
}

fn is_valid_name(s: &str) -> bool {
    s.chars().count() <= MAX_NAME_CHARS && !s.chars().any(is_forbidden_xml_char)
}

fn is_valid_asset_path(asset: &str) -> bool {
    asset.len() <= MAX_ASSET_BYTES
        && asset.ends_with(".png")
        && asset.split('/').all(|segment| {
            !matches!(segment, "" | "." | "..")
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        })
}

fn validate_fig_ref(fig: &InspectorFigRef) -> DesignResult<()> {
    let key_ok = !fig.file_key.is_empty()
        && fig.file_key.len() <= MAX_ID_BYTES
        && fig
            .file_key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    if !key_ok {
        return Err(DesignError::Validation(
            "invalid design at fig: file_key must be 1-64 of [A-Za-z0-9_-]".to_owned(),
        ));
    }
    if let Some(node) = &fig.node_id {
        let ok = !node.is_empty()
            && node.len() <= MAX_NODE_ID_BYTES
            && node
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b';' | b'_' | b'-'));
        if !ok {
            return Err(DesignError::Validation(
                "invalid design at fig: node_id must be 1-32 of [A-Za-z0-9:;_-]".to_owned(),
            ));
        }
    }
    if let Some(url) = &fig.url {
        let host_ok =
            url.starts_with("https://www.figma.com/") || url.starts_with("https://figma.com/");
        let chars_ok = url.len() <= MAX_FIG_URL_BYTES
            && url
                .bytes()
                .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'<' | b'>' | b'\\' | b'@'));
        if !(host_ok && chars_ok) {
            return Err(DesignError::Validation(
                "invalid design at fig: url must be an https://figma.com/ or https://www.figma.com/ link"
                    .to_owned(),
            ));
        }
    }
    Ok(())
}

pub fn validate_inspector_v1_json(bytes: &[u8]) -> DesignResult<()> {
    if bytes.len() > MAX_INSPECTOR_JSON_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_INSPECTOR_JSON_BYTES",
            actual: bytes.len() as u64,
            max: MAX_INSPECTOR_JSON_BYTES as u64,
        });
    }
    let root: Value = serde_json::from_slice(bytes)
        .map_err(|err| DesignError::Validation(format!("malformed design json: {err}")))?;
    let obj = expect_object(&root, "root")?;
    reject_unknown(
        obj,
        &["schema_version", "name", "tokens", "artboards", "fig"],
        "root",
    )?;
    let schema_version = obj
        .get("schema_version")
        .and_then(json_u32)
        .ok_or_else(|| {
            validation_err("invalid design at root: missing or invalid schema_version")
        })?;
    if schema_version != SCHEMA_VERSION {
        return Err(validation_err(format!(
            "unsupported design schema version {schema_version}"
        )));
    }
    validate_optional_name(obj, "root")?;
    let color_tokens = validate_tokens(obj.get("tokens"))?;

    let artboards_value = obj
        .get("artboards")
        .ok_or_else(|| validation_err("invalid design at root: missing field `artboards`"))?;
    let artboards = artboards_value
        .as_array()
        .ok_or_else(|| validation_err("invalid design at root: `artboards` must be an array"))?;
    if artboards.is_empty() {
        return Err(validation_err(
            "invalid design at root: at least one artboard is required",
        ));
    }
    if artboards.len() > MAX_ARTBOARDS {
        return Err(validation_err(format!(
            "invalid design at artboards: exceeds {MAX_ARTBOARDS} artboards"
        )));
    }

    let mut validator = ValidatorState {
        color_tokens: &color_tokens,
        ids: HashSet::new(),
        total_layers: 0,
    };
    for (index, value) in artboards.iter().enumerate() {
        validator.validate_artboard(value, index)?;
    }

    validate_fig_value(obj.get("fig"))?;
    Ok(())
}

struct ValidatorState<'a> {
    color_tokens: &'a HashSet<String>,
    ids: HashSet<String>,
    total_layers: usize,
}

impl ValidatorState<'_> {
    fn validate_artboard(&mut self, value: &Value, index: usize) -> DesignResult<()> {
        let at = format!("artboards[{index}]");
        let obj = expect_object(value, &at)?;
        reject_unknown(
            obj,
            &[
                "id", "name", "x", "y", "width", "height", "fill", "layout", "gap", "padding",
                "children",
            ],
            &at,
        )?;
        let id = required_string(obj, "id", &at)?;
        if !is_id(id) {
            return Err(validation_err(format!(
                "invalid design at {at}: id must be 1-64 of [A-Za-z0-9_.-]"
            )));
        }
        if !self.ids.insert(id.to_owned()) {
            return Err(validation_err(format!(
                "invalid design at {at}: duplicate id `{id}`"
            )));
        }
        validate_optional_name(obj, &at)?;
        let _ = optional_coord(obj, "x", &at)?;
        let _ = optional_coord(obj, "y", &at)?;
        let _ = required_positive(obj, "width", MAX_COORD, &at)?;
        let _ = required_positive(obj, "height", MAX_COORD, &at)?;
        validate_fill(obj, self.color_tokens, &at)?;
        let stacked = validate_stack(obj, &at)?;
        let _ = optional_extent(obj, "gap", &at)?;
        let _ = optional_extent(obj, "padding", &at)?;
        self.validate_children(obj, stacked, 1, &at)
    }

    fn validate_children(
        &mut self,
        obj: &Map<String, Value>,
        stacked: bool,
        depth: usize,
        at: &str,
    ) -> DesignResult<()> {
        let Some(value) = obj.get("children") else {
            return Ok(());
        };
        if value.is_null() {
            return Ok(());
        }
        let array = value.as_array().ok_or_else(|| {
            validation_err(format!("invalid design at {at}: children must be an array"))
        })?;
        for (index, item) in array.iter().enumerate() {
            if depth > MAX_INSPECTOR_DEPTH {
                return Err(validation_err(format!(
                    "invalid design at {at}: depth exceeds {MAX_INSPECTOR_DEPTH}"
                )));
            }
            let child_at = format!("{at}.children[{index}]");
            self.validate_layer(item, stacked, depth, &child_at)?;
        }
        Ok(())
    }

    fn validate_layer(
        &mut self,
        value: &Value,
        stacked: bool,
        depth: usize,
        at: &str,
    ) -> DesignResult<()> {
        self.total_layers += 1;
        if self.total_layers > MAX_NODES {
            return Err(validation_err(format!(
                "invalid design at {at}: total layers exceed {MAX_NODES}"
            )));
        }

        let obj = expect_object(value, at)?;
        let kind = required_string(obj, "type", at)?;
        let id = required_string(obj, "id", at)?;
        if !is_id(id) {
            return Err(validation_err(format!(
                "invalid design at {at}: id must be 1-64 of [A-Za-z0-9_.-]"
            )));
        }
        if !self.ids.insert(id.to_owned()) {
            return Err(validation_err(format!(
                "invalid design at {id}: duplicate id"
            )));
        }
        let x = optional_coord(obj, "x", id)?;
        let y = optional_coord(obj, "y", id)?;
        if stacked && (x.is_some() || y.is_some()) {
            return Err(validation_err(format!(
                "invalid design at {id}: a child of a row or column stack must not set x or y"
            )));
        }

        match kind {
            "frame" => {
                reject_unknown(
                    obj,
                    &[
                        "type", "id", "x", "y", "width", "height", "fill", "radius", "layout",
                        "gap", "padding", "children",
                    ],
                    id,
                )?;
                let _ = required_extent(obj, "width", id)?;
                let _ = required_extent(obj, "height", id)?;
                validate_fill(obj, self.color_tokens, id)?;
                let _ = optional_extent(obj, "radius", id)?;
                let child_stacked = validate_stack(obj, id)?;
                let _ = optional_extent(obj, "gap", id)?;
                let _ = optional_extent(obj, "padding", id)?;
                self.validate_children(obj, child_stacked, depth + 1, id)
            }
            "rect" => {
                reject_unknown(
                    obj,
                    &["type", "id", "x", "y", "width", "height", "fill", "radius"],
                    id,
                )?;
                let _ = required_extent(obj, "width", id)?;
                let _ = required_extent(obj, "height", id)?;
                validate_fill(obj, self.color_tokens, id)?;
                let _ = optional_extent(obj, "radius", id)?;
                Ok(())
            }
            "text" => {
                reject_unknown(
                    obj,
                    &["type", "id", "x", "y", "text", "font_size", "fill"],
                    id,
                )?;
                let text = required_string(obj, "text", id)?;
                if text.len() > MAX_TEXT_BYTES {
                    return Err(validation_err(format!(
                        "invalid design at {id}: text exceeds {MAX_TEXT_BYTES} bytes"
                    )));
                }
                if text.chars().any(is_forbidden_xml_char) {
                    return Err(validation_err(format!(
                        "invalid design at {id}: text must not contain control or noncharacter characters"
                    )));
                }
                let _ = required_positive(obj, "font_size", MAX_FONT_SIZE, id)?;
                validate_fill(obj, self.color_tokens, id)
            }
            "image" => {
                reject_unknown(
                    obj,
                    &["type", "id", "x", "y", "width", "height", "asset"],
                    id,
                )?;
                let _ = required_extent(obj, "width", id)?;
                let _ = required_extent(obj, "height", id)?;
                let asset = required_string(obj, "asset", id)?;
                if !is_valid_asset_path(asset) {
                    return Err(validation_err(format!(
                        "invalid design at {id}: asset must be a relative .png path"
                    )));
                }
                Ok(())
            }
            other => Err(validation_err(format!(
                "invalid design at {at}: unknown layer type `{other}`"
            ))),
        }
    }
}

fn validate_tokens(value: Option<&Value>) -> DesignResult<HashSet<String>> {
    let mut color_keys = HashSet::new();
    let Some(value) = value else {
        return Ok(color_keys);
    };
    let obj = expect_object(value, "tokens")?;
    reject_unknown(obj, &["colors", "spacing", "font_sizes"], "tokens")?;

    if let Some(colors_val) = obj.get("colors") {
        let colors = colors_val
            .as_object()
            .ok_or_else(|| validation_err("invalid design at tokens.colors: expected an object"))?;
        if colors.len() > MAX_TOKENS_PER_GROUP {
            return Err(validation_err(format!(
                "invalid design at tokens.colors: exceeds {MAX_TOKENS_PER_GROUP} tokens"
            )));
        }
        for (key, value) in colors {
            let s = value.as_str().ok_or_else(|| {
                validation_err(format!(
                    "invalid design at tokens.colors.{key}: must be a string"
                ))
            })?;
            if !is_id(key) || !is_hex_color(s) {
                return Err(validation_err(format!(
                    "invalid design at tokens.colors.{key}: token needs an id key and a #rgb, #rrggbb or #rrggbbaa value"
                )));
            }
            color_keys.insert(key.clone());
        }
    }
    if let Some(spacing_val) = obj.get("spacing") {
        let spacing = spacing_val.as_object().ok_or_else(|| {
            validation_err("invalid design at tokens.spacing: expected an object")
        })?;
        if spacing.len() > MAX_TOKENS_PER_GROUP {
            return Err(validation_err(format!(
                "invalid design at tokens.spacing: exceeds {MAX_TOKENS_PER_GROUP} tokens"
            )));
        }
        for (key, value) in spacing {
            if !is_id(key) {
                return Err(validation_err(format!(
                    "invalid design at tokens.spacing.{key}: bad token key"
                )));
            }
            let n = value.as_f64().ok_or_else(|| {
                validation_err(format!(
                    "invalid design at tokens.spacing.{key}: must be a number"
                ))
            })?;
            let _ = check_range(n, 0.0, MAX_COORD, &format!("tokens.spacing.{key}"), "value")?;
        }
    }
    if let Some(font_sizes_val) = obj.get("font_sizes") {
        let font_sizes = font_sizes_val.as_object().ok_or_else(|| {
            validation_err("invalid design at tokens.font_sizes: expected an object")
        })?;
        if font_sizes.len() > MAX_TOKENS_PER_GROUP {
            return Err(validation_err(format!(
                "invalid design at tokens.font_sizes: exceeds {MAX_TOKENS_PER_GROUP} tokens"
            )));
        }
        for (key, value) in font_sizes {
            if !is_id(key) {
                return Err(validation_err(format!(
                    "invalid design at tokens.font_sizes.{key}: bad token key"
                )));
            }
            let n = value.as_f64().ok_or_else(|| {
                validation_err(format!(
                    "invalid design at tokens.font_sizes.{key}: must be a number"
                ))
            })?;
            if n <= 0.0 {
                return Err(validation_err(format!(
                    "invalid design at tokens.font_sizes.{key}: value must be positive"
                )));
            }
            let _ = check_range(
                n,
                0.0,
                MAX_FONT_SIZE,
                &format!("tokens.font_sizes.{key}"),
                "value",
            )?;
        }
    }
    Ok(color_keys)
}

fn validate_fig_value(value: Option<&Value>) -> DesignResult<()> {
    let Some(value) = value else {
        return Ok(());
    };
    if value.is_null() {
        return Ok(());
    }
    let obj = expect_object(value, "fig")?;
    reject_unknown(obj, &["file_key", "node_id", "url"], "fig")?;
    let fig = InspectorFigRef {
        file_key: required_string(obj, "file_key", "fig")?.to_owned(),
        node_id: optional_string(obj, "node_id", "fig")?,
        url: optional_string(obj, "url", "fig")?,
    };
    validate_fig_ref(&fig)
}

fn validation_err(message: impl Into<String>) -> DesignError {
    DesignError::Validation(message.into())
}

fn json_u32(value: &Value) -> Option<u32> {
    if let Some(n) = value.as_u64() {
        return u32::try_from(n).ok();
    }
    let n = value.as_f64()?;
    if n.is_finite() && n.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(&n) {
        Some(n as u32)
    } else {
        None
    }
}

fn expect_object<'a>(value: &'a Value, at: &str) -> DesignResult<&'a Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| validation_err(format!("invalid design at {at}: expected an object")))
}

fn reject_unknown(obj: &Map<String, Value>, allowed: &[&str], at: &str) -> DesignResult<()> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(validation_err(format!(
                "invalid design at {at}: unknown field `{key}`"
            )));
        }
    }
    Ok(())
}

fn required_string<'a>(obj: &'a Map<String, Value>, key: &str, at: &str) -> DesignResult<&'a str> {
    match obj.get(key) {
        Some(value) => value.as_str().ok_or_else(|| {
            validation_err(format!("invalid design at {at}: `{key}` must be a string"))
        }),
        None => Err(validation_err(format!(
            "invalid design at {at}: missing field `{key}`"
        ))),
    }
}

fn optional_string(obj: &Map<String, Value>, key: &str, at: &str) -> DesignResult<Option<String>> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_str().map(|s| Some(s.to_owned())).ok_or_else(|| {
            validation_err(format!("invalid design at {at}: `{key}` must be a string"))
        }),
    }
}

fn check_range(v: f64, lo: f64, hi: f64, at: &str, field: &str) -> DesignResult<f64> {
    if v.is_finite() && (lo..=hi).contains(&v) {
        Ok(v)
    } else {
        Err(validation_err(format!(
            "invalid design at {at}: {field} out of range"
        )))
    }
}

fn required_number(obj: &Map<String, Value>, key: &str, at: &str) -> DesignResult<f64> {
    let value = obj.get(key).and_then(Value::as_f64).ok_or_else(|| {
        validation_err(format!("invalid design at {at}: `{key}` must be a number"))
    })?;
    if value.is_finite() {
        Ok(value)
    } else {
        Err(validation_err(format!(
            "invalid design at {at}: {key} out of range"
        )))
    }
}

fn optional_number(
    obj: &Map<String, Value>,
    key: &str,
    at: &str,
    lo: f64,
    hi: f64,
) -> DesignResult<Option<f64>> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            let n = value.as_f64().ok_or_else(|| {
                validation_err(format!("invalid design at {at}: `{key}` must be a number"))
            })?;
            Ok(Some(check_range(n, lo, hi, at, key)?))
        }
    }
}

fn optional_extent(obj: &Map<String, Value>, key: &str, at: &str) -> DesignResult<Option<f64>> {
    optional_number(obj, key, at, 0.0, MAX_COORD)
}

fn required_extent(obj: &Map<String, Value>, key: &str, at: &str) -> DesignResult<f64> {
    check_range(required_number(obj, key, at)?, 0.0, MAX_COORD, at, key)
}

fn required_positive(obj: &Map<String, Value>, key: &str, hi: f64, at: &str) -> DesignResult<f64> {
    let value = required_number(obj, key, at)?;
    if value > 0.0 {
        check_range(value, 0.0, hi, at, key)
    } else {
        Err(validation_err(format!(
            "invalid design at {at}: {key} must be positive"
        )))
    }
}

fn optional_coord(obj: &Map<String, Value>, key: &str, at: &str) -> DesignResult<Option<f64>> {
    optional_number(obj, key, at, -MAX_COORD, MAX_COORD)
}

fn validate_optional_name(obj: &Map<String, Value>, at: &str) -> DesignResult<()> {
    if let Some(name) = optional_string(obj, "name", at)?
        && !is_valid_name(&name)
    {
        return Err(validation_err(format!(
            "invalid design at {at}: name must be short single-line text"
        )));
    }
    Ok(())
}

fn validate_fill(
    obj: &Map<String, Value>,
    color_tokens: &HashSet<String>,
    at: &str,
) -> DesignResult<()> {
    let Some(fill) = optional_string(obj, "fill", at)? else {
        return Ok(());
    };
    let valid = match fill.strip_prefix('$') {
        Some(name) => color_tokens.contains(name),
        None => is_hex_color(&fill),
    };
    if valid {
        Ok(())
    } else {
        Err(validation_err(format!(
            "invalid design at {at}: fill must be #rgb, #rrggbb, #rrggbbaa or $token"
        )))
    }
}

fn validate_stack(obj: &Map<String, Value>, at: &str) -> DesignResult<bool> {
    match obj.get("layout") {
        None | Some(Value::Null) => Ok(false),
        Some(value) => match value.as_str() {
            Some("row") | Some("column") => Ok(true),
            _ => Err(validation_err(format!(
                "invalid design at {at}: layout must be \"row\" or \"column\""
            ))),
        },
    }
}
