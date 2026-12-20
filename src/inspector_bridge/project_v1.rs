use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, Align, ColorRgba, CornerRadii, ExpandedInstance, InstanceOverride, Justify,
    LayoutBox, LayoutMode, NodeId, NodeKind, NodeRecord, OccurrenceId, OverrideValue, Padding,
    Paint, PaintKind, ResolvedView, SourceId, TextData, VariableCollection, VariableValue,
    normalize_f64,
};
use crate::limits::{
    MAX_ARTBOARDS, MAX_INSPECTOR_DEPTH, MAX_INSPECTOR_JSON_BYTES, MAX_INSTANCE_DEPTH, MAX_NODES,
};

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
const MAX_TRAVERSAL_STEPS: usize = MAX_NODES * 4;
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
    color_key_to_alpha: BTreeMap<String, f32>,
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

    fn lookup_color_with_alpha(&self, raw_ref: &str) -> Option<(&str, f32)> {
        let key = self.lookup_color_key(raw_ref)?;
        let alpha = self.color_key_to_alpha.get(key).copied()?;
        Some((key, alpha))
    }
}

pub fn project_to_inspector_v1(
    doc: &AkDesignDocument,
    layout: &BTreeMap<OccurrenceId, LayoutBox>,
    opts: &ProjectionOptions,
) -> DesignResult<ProjectionResult> {
    project_to_inspector_v1_impl(doc, layout, None, opts)
}

pub fn project_resolved_to_inspector_v1(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    opts: &ProjectionOptions,
) -> DesignResult<ProjectionResult> {
    project_to_inspector_v1_impl(doc, &resolved.layout, Some(&resolved.instances), opts)
}

fn project_to_inspector_v1_impl(
    doc: &AkDesignDocument,
    layout: &BTreeMap<OccurrenceId, LayoutBox>,
    resolved_instances: Option<&BTreeMap<OccurrenceId, ExpandedInstance>>,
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
        resolved_instances,
        opts,
        tokens: &token_table,
        ids: IdRegistry::new(),
        warnings: &mut warnings,
        active_cycles: HashSet::new(),
        remaining_layers: MAX_NODES,
        remaining_truncation_budget: MAX_NODES,
        remaining_work_steps: MAX_TRAVERSAL_STEPS,
        work_budget_exhausted: false,
        truncation_count_capped: false,
        layer_count: 0,
        truncated_layers: 0,
        depth_truncated_count: 0,
        layer_cap_truncated_count: 0,
        next_drop_scope_id: 1,
    };

    let mut artboards = Vec::with_capacity(artboard_ids.len());
    for (node_id, canonical_occ) in artboard_ids {
        if projector.work_budget_exhausted && !artboards.is_empty() {
            break;
        }
        if let Some(artboard) = projector.project_artboard(&node_id, canonical_occ) {
            artboards.push(artboard);
        }
    }

    if projector.depth_truncated_count > 0 {
        if projector.truncation_count_capped {
            projector.warnings.push(format!(
                "truncated at least {} descendant layers beyond v1 max depth {MAX_INSPECTOR_DEPTH} (count capped at {MAX_NODES})",
                projector.depth_truncated_count
            ));
        } else {
            projector.warnings.push(format!(
                "truncated {} descendant layers beyond v1 max depth {MAX_INSPECTOR_DEPTH}",
                projector.depth_truncated_count
            ));
        }
    }
    if projector.layer_cap_truncated_count > 0 {
        if projector.truncation_count_capped {
            projector.warnings.push(format!(
                "truncated at least {} layers exceeding v1 max node limit {MAX_NODES} (count capped at {MAX_NODES})",
                projector.layer_cap_truncated_count
            ));
        } else {
            projector.warnings.push(format!(
                "truncated {} layers exceeding v1 max node limit {MAX_NODES}",
                projector.layer_cap_truncated_count
            ));
        }
    }
    if projector.work_budget_exhausted {
        projector.warnings.push(format!(
            "traversal exceeded max work budget {MAX_TRAVERSAL_STEPS}; remaining unvisited nodes were skipped"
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
    let mut count = 0usize;
    let mut stack: Vec<&[LayerJson]> = vec![layers];
    while let Some(slice) = stack.pop() {
        for layer in slice {
            count += 1;
            if let LayerJson::Frame { children, .. } = layer
                && !children.is_empty()
            {
                stack.push(children.as_slice());
            }
        }
    }
    count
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

struct TrimFrameMeta {
    id: String,
    x: Option<f64>,
    y: Option<f64>,
    width: f64,
    height: f64,
    fill: Option<String>,
    radius: Option<f64>,
    layout: Option<StackJson>,
    gap: Option<f64>,
    padding: Option<f64>,
}

struct TrimFrame<'a> {
    src: &'a [LayerJson],
    next_index: usize,
    out: Vec<LayerJson>,
    frame_meta: Option<TrimFrameMeta>,
}

fn trim_layers_to_cap(
    layers: &[LayerJson],
    remaining: &mut usize,
    kept: &mut usize,
) -> Vec<LayerJson> {
    let mut stack = vec![TrimFrame {
        src: layers,
        next_index: 0,
        out: Vec::new(),
        frame_meta: None,
    }];
    loop {
        let next_layer = {
            let Some(top) = stack.last_mut() else {
                return Vec::new();
            };
            if *remaining > 0 && top.next_index < top.src.len() {
                let slice = top.src;
                let layer = &slice[top.next_index];
                top.next_index += 1;
                *remaining -= 1;
                *kept += 1;
                Some(layer)
            } else {
                None
            }
        };
        if let Some(layer) = next_layer {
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
                    stack.push(TrimFrame {
                        src: children.as_slice(),
                        next_index: 0,
                        out: Vec::new(),
                        frame_meta: Some(TrimFrameMeta {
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
                        }),
                    });
                }
                LayerJson::Rect { .. } | LayerJson::Text { .. } | LayerJson::Image { .. } => {
                    if let Some(top) = stack.last_mut() {
                        top.out.push(layer.clone());
                    }
                }
            }
        } else {
            let Some(finished) = stack.pop() else {
                return Vec::new();
            };
            if let Some(meta) = finished.frame_meta {
                let frame = LayerJson::Frame {
                    id: meta.id,
                    x: meta.x,
                    y: meta.y,
                    width: meta.width,
                    height: meta.height,
                    fill: meta.fill,
                    radius: meta.radius,
                    layout: meta.layout,
                    gap: meta.gap,
                    padding: meta.padding,
                    children: finished.out,
                };
                if let Some(parent) = stack.last_mut() {
                    parent.out.push(frame);
                }
            } else {
                return finished.out;
            }
        }
    }
}

#[derive(Clone)]
struct ScopedOverride {
    target_path: String,
    value: OverrideValue,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum CycleKey {
    Occ(OccurrenceId),
    Node(NodeId),
}

struct SlotFillScope {
    fills: BTreeMap<String, Vec<NodeId>>,
    outer_rel_prefix: String,
    outer_id_prefix: String,
    outer_name_prefix: String,
    outer_overrides: Rc<Vec<ScopedOverride>>,
    outer_component_stack: Rc<Vec<NodeId>>,
    instance_depth: usize,
}

#[derive(Clone)]
struct SlotContext {
    scope: Rc<SlotFillScope>,
    consumed: Rc<RefCell<BTreeSet<String>>>,
}

#[derive(Clone)]
struct TrailingSlots {
    scope: Rc<SlotFillScope>,
    consumed: Rc<RefCell<BTreeSet<String>>>,
    slot_names: Vec<String>,
    next_slot_index: usize,
}

struct PendingSlotFill {
    ids: Vec<NodeId>,
    next_index: usize,
    scope: Rc<SlotFillScope>,
}

#[derive(Clone)]
enum ChildSource {
    Resolved(Vec<OccurrenceId>),
    Doc {
        child_ids: Vec<NodeId>,
        rel_prefix: String,
        rel_id_prefix: String,
        rel_name_prefix: String,
        overrides: Rc<Vec<ScopedOverride>>,
        instance_depth: usize,
        component_stack: Rc<Vec<NodeId>>,
        slot_ctx: Option<SlotContext>,
    },
}

impl ChildSource {
    fn len(&self) -> usize {
        match self {
            Self::Resolved(occs) => occs.len(),
            Self::Doc { child_ids, .. } => child_ids.len(),
        }
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn clone_dry_run(&self, fresh_consumed: &Rc<RefCell<BTreeSet<String>>>) -> Self {
        match self {
            Self::Resolved(occs) => Self::Resolved(occs.clone()),
            Self::Doc {
                child_ids,
                rel_prefix,
                rel_id_prefix,
                rel_name_prefix,
                overrides,
                instance_depth,
                component_stack,
                slot_ctx,
            } => Self::Doc {
                child_ids: child_ids.clone(),
                rel_prefix: rel_prefix.clone(),
                rel_id_prefix: rel_id_prefix.clone(),
                rel_name_prefix: rel_name_prefix.clone(),
                overrides: Rc::clone(overrides),
                instance_depth: *instance_depth,
                component_stack: Rc::clone(component_stack),
                slot_ctx: slot_ctx.as_ref().map(|ctx| SlotContext {
                    scope: Rc::clone(&ctx.scope),
                    consumed: Rc::clone(fresh_consumed),
                }),
            },
        }
    }
}

struct ChildCursor {
    source: ChildSource,
    next_index: usize,
    pending_slot_fill: Option<PendingSlotFill>,
    replaced_slots_here: BTreeSet<String>,
    trailing_slots: Option<TrailingSlots>,
}

impl ChildCursor {
    fn new(source: ChildSource, trailing_slots: Option<TrailingSlots>) -> Self {
        Self {
            source,
            next_index: 0,
            pending_slot_fill: None,
            replaced_slots_here: BTreeSet::new(),
            trailing_slots,
        }
    }

    fn exhaust(&mut self) {
        self.next_index = self.source.len();
        self.pending_slot_fill = None;
        if let Some(trailing) = &mut self.trailing_slots {
            trailing.next_slot_index = trailing.slot_names.len();
        }
    }

    fn take_next(
        &mut self,
        doc: &AkDesignDocument,
        remaining_work_steps: &mut usize,
        work_budget_exhausted: &mut bool,
    ) -> Option<ChildInput> {
        loop {
            if self.pending_slot_fill.is_some() {
                if *remaining_work_steps == 0 {
                    *work_budget_exhausted = true;
                    self.exhaust();
                    return None;
                }
                let taken = {
                    if let Some(pending) = &mut self.pending_slot_fill
                        && pending.next_index < pending.ids.len()
                    {
                        *remaining_work_steps -= 1;
                        let node_id = pending.ids[pending.next_index].clone();
                        pending.next_index += 1;
                        let done = pending.next_index >= pending.ids.len();
                        Some((node_id, Rc::clone(&pending.scope), done))
                    } else {
                        None
                    }
                };
                if let Some((node_id, scope, done)) = taken {
                    if done {
                        self.pending_slot_fill = None;
                    }
                    return Some(ChildInput::Doc {
                        node_id,
                        rel_prefix: scope.outer_rel_prefix.clone(),
                        rel_id_prefix: scope.outer_id_prefix.clone(),
                        rel_name_prefix: scope.outer_name_prefix.clone(),
                        overrides: Rc::clone(&scope.outer_overrides),
                        instance_depth: scope.instance_depth,
                        component_stack: Rc::clone(&scope.outer_component_stack),
                        slot_ctx: None,
                    });
                }
                self.pending_slot_fill = None;
            }

            if self.next_index < self.source.len() {
                if *remaining_work_steps == 0 {
                    *work_budget_exhausted = true;
                    self.exhaust();
                    return None;
                }
                *remaining_work_steps -= 1;
                match &self.source {
                    ChildSource::Resolved(occs) => {
                        let occ = occs[self.next_index].clone();
                        self.next_index += 1;
                        return Some(ChildInput::Resolved(occ));
                    }
                    ChildSource::Doc {
                        child_ids,
                        rel_prefix,
                        rel_id_prefix,
                        rel_name_prefix,
                        overrides,
                        instance_depth,
                        component_stack,
                        slot_ctx,
                    } => {
                        let node_id = child_ids[self.next_index].clone();
                        self.next_index += 1;

                        if let Some(ctx) = slot_ctx
                            && let Some(slot_name) =
                                doc.nodes.get(&node_id).and_then(|n| n.slot_name.as_deref())
                            && let Some(filled_ids) = ctx.scope.fills.get(slot_name)
                        {
                            if self.replaced_slots_here.insert(slot_name.to_owned()) {
                                ctx.consumed.borrow_mut().insert(slot_name.to_owned());
                                if !filled_ids.is_empty() {
                                    self.pending_slot_fill = Some(PendingSlotFill {
                                        ids: filled_ids.clone(),
                                        next_index: 0,
                                        scope: Rc::clone(&ctx.scope),
                                    });
                                }
                            }
                            continue;
                        }

                        return Some(ChildInput::Doc {
                            node_id,
                            rel_prefix: rel_prefix.clone(),
                            rel_id_prefix: rel_id_prefix.clone(),
                            rel_name_prefix: rel_name_prefix.clone(),
                            overrides: Rc::clone(overrides),
                            instance_depth: *instance_depth,
                            component_stack: Rc::clone(component_stack),
                            slot_ctx: slot_ctx.clone(),
                        });
                    }
                }
            }

            if self.trailing_slots.is_some() {
                let mut exhausted_budget = false;
                let mut found: Option<(Vec<NodeId>, Rc<SlotFillScope>)> = None;
                if let Some(trailing) = &mut self.trailing_slots {
                    while trailing.next_slot_index < trailing.slot_names.len() {
                        if *remaining_work_steps == 0 {
                            exhausted_budget = true;
                            break;
                        }
                        *remaining_work_steps -= 1;
                        let slot_name = &trailing.slot_names[trailing.next_slot_index];
                        trailing.next_slot_index += 1;
                        if trailing.consumed.borrow().contains(slot_name) {
                            continue;
                        }
                        if let Some(ids) = trailing.scope.fills.get(slot_name)
                            && !ids.is_empty()
                        {
                            found = Some((ids.clone(), Rc::clone(&trailing.scope)));
                            break;
                        }
                    }
                }
                if exhausted_budget {
                    *work_budget_exhausted = true;
                    self.exhaust();
                    return None;
                }
                if let Some((ids, scope)) = found {
                    self.pending_slot_fill = Some(PendingSlotFill {
                        ids,
                        next_index: 0,
                        scope,
                    });
                    continue;
                }
            }

            return None;
        }
    }
}

enum ChildInput {
    Resolved(OccurrenceId),
    Doc {
        node_id: NodeId,
        rel_prefix: String,
        rel_id_prefix: String,
        rel_name_prefix: String,
        overrides: Rc<Vec<ScopedOverride>>,
        instance_depth: usize,
        component_stack: Rc<Vec<NodeId>>,
        slot_ctx: Option<SlotContext>,
    },
}

struct PreparedNode {
    effective: NodeRecord,
    occ: OccurrenceId,
    source_occ: OccurrenceId,
    source_node_id: NodeId,
    children: ChildSource,
    trailing_slots: Option<TrailingSlots>,
    cycle_key: CycleKey,
    in_instance: bool,
    starts_instance_scope: bool,
}

enum OpenContainerKind {
    Artboard {
        id: String,
        name: Option<String>,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        fill: Option<String>,
        layout: Option<StackJson>,
        gap: Option<f64>,
        padding: Option<f64>,
    },
    Frame {
        id: String,
        x: Option<f64>,
        y: Option<f64>,
        width: f64,
        height: f64,
        fill: Option<String>,
        radius: Option<f64>,
        layout: Option<StackJson>,
        gap: Option<f64>,
        padding: Option<f64>,
    },
}

struct OpenFrame {
    kind: OpenContainerKind,
    occ: OccurrenceId,
    source_occ: OccurrenceId,
    source_node_id: NodeId,
    layout_box: Option<LayoutBox>,
    stacked: bool,
    reverse_paint_order: bool,
    child_depth: usize,
    child_id_prefix: Option<String>,
    cycle_key: CycleKey,
    children: ChildCursor,
    projected_children: Vec<LayerJson>,
}

struct DropCursorFrame {
    cursor: ChildCursor,
    parent_occ: OccurrenceId,
    scope_id: usize,
}

fn is_container_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Frame
            | NodeKind::Group
            | NodeKind::Section
            | NodeKind::Component
            | NodeKind::ComponentSet
            | NodeKind::Instance
            | NodeKind::Document
            | NodeKind::Canvas
    )
}

fn node_segment(node: &NodeRecord) -> &str {
    node.source_id
        .as_ref()
        .map(SourceId::as_str)
        .unwrap_or_else(|| node.id.as_str())
}

fn join_rel(prefix: &str, part: &str) -> String {
    if part.is_empty() {
        prefix.to_owned()
    } else if prefix.is_empty() {
        part.to_owned()
    } else {
        format!("{prefix}/{part}")
    }
}

fn compute_rel_paths(
    node: &NodeRecord,
    rel_prefix: &str,
    rel_id_prefix: &str,
    rel_name_prefix: &str,
) -> (String, String, String) {
    let segment = node_segment(node);
    let rel_path = join_rel(rel_prefix, segment);
    let rel_id_path = join_rel(rel_id_prefix, node.id.as_str());
    let rel_name_path = if node.name.is_empty() {
        String::new()
    } else {
        join_rel(rel_name_prefix, &node.name)
    };
    (rel_path, rel_id_path, rel_name_path)
}

fn override_matches_node(
    target_path: &str,
    node: &NodeRecord,
    segment: &str,
    rel_path: &str,
    rel_id_path: &str,
    rel_name_path: &str,
) -> bool {
    if target_path.is_empty() {
        return false;
    }
    if target_path == rel_path
        || target_path == rel_id_path
        || (!rel_name_path.is_empty() && target_path == rel_name_path)
    {
        return true;
    }
    if !target_path.contains('/') {
        return target_path == segment
            || target_path == node.id.as_str()
            || node.source_id.as_ref().map(SourceId::as_str) == Some(target_path)
            || (!node.name.is_empty() && target_path == node.name);
    }
    false
}

fn effective_visible_with_overrides(
    node: &NodeRecord,
    rel_prefix: &str,
    rel_id_prefix: &str,
    rel_name_prefix: &str,
    overrides: &[ScopedOverride],
) -> bool {
    let mut visible = node.visible;
    if overrides.is_empty() {
        return visible;
    }
    let segment = node_segment(node);
    let (rel_path, rel_id_path, rel_name_path) =
        compute_rel_paths(node, rel_prefix, rel_id_prefix, rel_name_prefix);
    for ov in overrides {
        if let OverrideValue::Visible(v) = ov.value
            && override_matches_node(
                &ov.target_path,
                node,
                segment,
                &rel_path,
                &rel_id_path,
                &rel_name_path,
            )
        {
            visible = v;
        }
    }
    visible
}

fn apply_matching_overrides(
    node: &mut NodeRecord,
    segment: &str,
    rel_path: &str,
    rel_id_path: &str,
    rel_name_path: &str,
    overrides: &[ScopedOverride],
) -> bool {
    let mut fills_overridden = false;
    for ov in overrides {
        if !override_matches_node(
            &ov.target_path,
            node,
            segment,
            rel_path,
            rel_id_path,
            rel_name_path,
        ) {
            continue;
        }
        match &ov.value {
            OverrideValue::Text(content) => {
                if let Some(text) = &mut node.text {
                    text.content = content.clone();
                } else {
                    node.text = Some(TextData {
                        content: content.clone(),
                        ..TextData::default()
                    });
                }
            }
            OverrideValue::Icon(name) => {
                node.icon_name = Some(name.clone());
            }
            OverrideValue::ImageAsset(asset) => {
                node.image_asset = Some(asset.clone());
            }
            OverrideValue::Visible(visible) => {
                node.visible = *visible;
            }
            OverrideValue::Fills(paints) => {
                node.fills = paints.clone();
                fills_overridden = true;
            }
            OverrideValue::Property(_) => {}
        }
    }
    fills_overridden
}

fn inherit_component_properties(
    effective_inst: &mut NodeRecord,
    resolved_comp: &NodeRecord,
    fills_overridden: bool,
) {
    if effective_inst.auto_layout.is_none() {
        effective_inst.auto_layout = resolved_comp.auto_layout.clone();
    }
    if effective_inst.fills.is_empty() && !fills_overridden {
        effective_inst.fills = resolved_comp.fills.clone();
    }
    if effective_inst.strokes.is_empty() {
        effective_inst.strokes = resolved_comp.strokes.clone();
    }
    if effective_inst.stroke_weights.is_none() {
        effective_inst.stroke_weights = resolved_comp.stroke_weights;
    }
    if effective_inst.effects.is_empty() {
        effective_inst.effects = resolved_comp.effects.clone();
    }
    if !effective_inst.clips_content {
        effective_inst.clips_content = resolved_comp.clips_content;
    }
    if effective_inst.corner_radii == CornerRadii::default() {
        effective_inst.corner_radii = resolved_comp.corner_radii;
    }
    if effective_inst.corner_smoothing == 0.0 {
        effective_inst.corner_smoothing = resolved_comp.corner_smoothing;
    }
    if !effective_inst.width.is_finite() || effective_inst.width <= 0.0 {
        effective_inst.width = resolved_comp.width;
    }
    if !effective_inst.height.is_finite() || effective_inst.height <= 0.0 {
        effective_inst.height = resolved_comp.height;
    }
    if effective_inst.min_width.is_none() {
        effective_inst.min_width = resolved_comp.min_width;
    }
    if effective_inst.max_width.is_none() {
        effective_inst.max_width = resolved_comp.max_width;
    }
    if effective_inst.min_height.is_none() {
        effective_inst.min_height = resolved_comp.min_height;
    }
    if effective_inst.max_height.is_none() {
        effective_inst.max_height = resolved_comp.max_height;
    }
}

fn gpui_text_size(text: &str, raw_font_size: f32) -> (f64, f64) {
    let (sanitized, _) = sanitize_text(text);
    let raw_fs = f64::from(raw_font_size);
    let font_size = if raw_fs.is_finite() && raw_fs > 0.0 {
        normalize_f64(raw_fs.min(MAX_FONT_SIZE))
    } else {
        DEFAULT_FONT_SIZE
    };
    (
        sanitized.chars().count() as f64 * font_size * 6.0 / 10.0,
        font_size * 12.0 / 10.0,
    )
}

fn gpui_resolved_child_size(node: &NodeRecord, bx: LayoutBox) -> (f64, f64) {
    if matches!(node.kind, NodeKind::Text | NodeKind::TextPath)
        && let Some(text_data) = &node.text
    {
        return gpui_text_size(&text_data.content, text_data.default_style.font_size);
    }
    (
        clamp_extent(f64::from(bx.width)),
        clamp_extent(f64::from(bx.height)),
    )
}

fn gpui_doc_child_size(
    raw: &NodeRecord,
    rel_prefix: &str,
    rel_id_prefix: &str,
    rel_name_prefix: &str,
    overrides: &[ScopedOverride],
    bx: LayoutBox,
) -> (f64, f64) {
    if matches!(raw.kind, NodeKind::Text | NodeKind::TextPath) {
        let mut overridden_text: Option<&str> = None;
        if !overrides.is_empty() {
            let segment = node_segment(raw);
            let (rel_path, rel_id_path, rel_name_path) =
                compute_rel_paths(raw, rel_prefix, rel_id_prefix, rel_name_prefix);
            for ov in overrides {
                if let OverrideValue::Text(content) = &ov.value
                    && override_matches_node(
                        &ov.target_path,
                        raw,
                        segment,
                        &rel_path,
                        &rel_id_path,
                        &rel_name_path,
                    )
                {
                    overridden_text = Some(content.as_str());
                }
            }
        }
        if let Some(content) = overridden_text {
            let font_size = raw
                .text
                .as_ref()
                .map_or(DEFAULT_FONT_SIZE as f32, |t| t.default_style.font_size);
            return gpui_text_size(content, font_size);
        }
        if let Some(text_data) = &raw.text {
            return gpui_text_size(&text_data.content, text_data.default_style.font_size);
        }
    }
    (
        clamp_extent(f64::from(bx.width)),
        clamp_extent(f64::from(bx.height)),
    )
}

fn build_nested_overrides(
    local_overrides: &[InstanceOverride],
    outer_overrides: &[ScopedOverride],
    rel_path: &str,
    rel_id_path: &str,
    rel_name_path: &str,
) -> Vec<ScopedOverride> {
    let mut combined = Vec::with_capacity(local_overrides.len() + outer_overrides.len());
    for ov in local_overrides {
        combined.push(ScopedOverride {
            target_path: ov.target_path.clone(),
            value: ov.value.clone(),
        });
    }
    let prefixes = [rel_path, rel_id_path, rel_name_path];
    for outer in outer_overrides {
        let mut stripped = None;
        for p in prefixes {
            if p.is_empty() {
                continue;
            }
            if let Some(rest) = outer
                .target_path
                .strip_prefix(p)
                .and_then(|s| s.strip_prefix('/'))
            {
                stripped = Some(rest);
                break;
            }
        }
        if let Some(rest) = stripped {
            combined.push(ScopedOverride {
                target_path: rest.to_owned(),
                value: outer.value.clone(),
            });
        } else if !outer.target_path.contains('/')
            && prefixes
                .iter()
                .any(|p| !p.is_empty() && *p == outer.target_path)
            && matches!(outer.value, OverrideValue::Property(_))
        {
            combined.push(ScopedOverride {
                target_path: String::new(),
                value: outer.value.clone(),
            });
        }
    }
    combined
}

fn parse_variant_pairs(name: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for part in name.split(',') {
        if let Some((k, v)) = part.split_once('=') {
            let key = k.trim();
            let val = v.trim();
            if !key.is_empty() {
                map.insert(key.to_owned(), val.to_owned());
            }
        }
    }
    map
}

fn select_component_variant<'a>(
    doc: &'a AkDesignDocument,
    set_node: &'a NodeRecord,
    overrides: &[ScopedOverride],
    remaining_work_steps: &mut usize,
    work_budget_exhausted: &mut bool,
) -> Option<&'a NodeRecord> {
    let mut requested: BTreeMap<String, String> = BTreeMap::new();
    for ov in overrides {
        if let OverrideValue::Property(val) = &ov.value {
            match val {
                Value::Object(obj) => {
                    for (k, v) in obj {
                        let s = match v {
                            Value::String(st) => st.clone(),
                            other => other.to_string(),
                        };
                        requested.insert(k.clone(), s);
                    }
                }
                Value::String(st) if !ov.target_path.is_empty() => {
                    requested.insert(ov.target_path.clone(), st.clone());
                }
                other if !ov.target_path.is_empty() => {
                    requested.insert(ov.target_path.clone(), other.to_string());
                }
                _ => {}
            }
        }
    }

    let mut first_variant: Option<&'a NodeRecord> = None;
    let mut best: Option<(usize, &'a NodeRecord)> = None;
    for cid in &set_node.children {
        if *remaining_work_steps == 0 {
            *work_budget_exhausted = true;
            break;
        }
        *remaining_work_steps -= 1;
        let Some(variant) = doc.nodes.get(cid).filter(|n| n.kind == NodeKind::Component) else {
            continue;
        };
        if first_variant.is_none() {
            first_variant = Some(variant);
        }
        if requested.is_empty() {
            return Some(variant);
        }
        let pairs = parse_variant_pairs(&variant.name);
        let mut matched_count = 0usize;
        let mut mismatch = false;
        for (k, v) in &requested {
            match pairs.get(k) {
                Some(actual) if actual == v => matched_count += 1,
                Some(_) => {
                    mismatch = true;
                    break;
                }
                None => {}
            }
        }
        if !mismatch
            && matched_count > 0
            && best.is_none_or(|(prev_score, _)| matched_count > prev_score)
        {
            best = Some((matched_count, variant));
        }
    }

    best.map(|(_, chosen)| chosen).or(first_variant)
}

struct Projector<'a> {
    doc: &'a AkDesignDocument,
    layout: &'a BTreeMap<OccurrenceId, LayoutBox>,
    resolved_instances: Option<&'a BTreeMap<OccurrenceId, ExpandedInstance>>,
    opts: &'a ProjectionOptions,
    tokens: &'a TokenTable,
    ids: IdRegistry,
    warnings: &'a mut Vec<String>,
    active_cycles: HashSet<CycleKey>,
    remaining_layers: usize,
    remaining_truncation_budget: usize,
    remaining_work_steps: usize,
    work_budget_exhausted: bool,
    truncation_count_capped: bool,
    layer_count: usize,
    truncated_layers: usize,
    depth_truncated_count: usize,
    layer_cap_truncated_count: usize,
    next_drop_scope_id: usize,
}

impl<'a> Projector<'a> {
    fn project_artboard(
        &mut self,
        node_id: &NodeId,
        canonical_occ: OccurrenceId,
    ) -> Option<ArtboardJson> {
        let raw_node = self.doc.nodes.get(node_id)?;
        let (
            effective,
            occ,
            source_occ,
            source_node_id,
            cycle_key,
            child_source,
            trailing_slots,
            starts_instance,
        ) = if let Some(expanded) = self.lookup_resolved_instance(raw_node, &canonical_occ, None, 0)
        {
            if !expanded.effective_node.visible {
                return None;
            }
            let eff = expanded.effective_node.clone();
            let occ = expanded.occurrence_id.clone();
            let src_occ = if occ.as_str() == eff.id.as_str() {
                eff.source_id
                    .as_ref()
                    .map(OccurrenceId::from_source)
                    .unwrap_or_else(|| occ.clone())
            } else {
                occ.clone()
            };
            let starts = eff.kind == NodeKind::Instance;
            (
                eff,
                occ.clone(),
                src_occ,
                expanded.source_node_id.clone(),
                CycleKey::Occ(occ),
                ChildSource::Resolved(expanded.children.clone()),
                None,
                starts,
            )
        } else {
            if !raw_node.visible {
                return None;
            }
            let mut eff = raw_node.clone();
            let src_occ = if canonical_occ.as_str() == raw_node.id.as_str() {
                raw_node
                    .source_id
                    .as_ref()
                    .map(OccurrenceId::from_source)
                    .unwrap_or_else(|| canonical_occ.clone())
            } else {
                canonical_occ.clone()
            };
            let empty_overrides = Rc::new(Vec::new());
            let empty_comp_stack = Rc::new(Vec::new());
            let (source, trailing, starts) = self.build_doc_child_source(
                &mut eff,
                false,
                "",
                "",
                "",
                &empty_overrides,
                0,
                &empty_comp_stack,
                None,
                true,
            );
            (
                eff,
                canonical_occ,
                src_occ,
                raw_node.id.clone(),
                CycleKey::Node(raw_node.id.clone()),
                source,
                trailing,
                starts,
            )
        };

        let id = self.ids.allocate(node_segment(&effective));
        let (name, name_modified) = sanitize_name(&effective.name);
        if name_modified {
            self.warnings.push(format!(
                "artboard `{id}` name was sanitized or truncated to fit v1 rules"
            ));
        }

        let bx = self.lookup_node_layout(
            &effective,
            &source_node_id,
            &occ,
            &source_occ,
            None,
            None,
            false,
        );
        let x = clamp_coord(
            bx.map(|b| f64::from(b.x))
                .unwrap_or_else(|| f64::from(effective.transform.m02)),
        );
        let y = clamp_coord(
            bx.map(|b| f64::from(b.y))
                .unwrap_or_else(|| f64::from(effective.transform.m12)),
        );
        let raw_w = bx
            .map(|b| f64::from(b.width))
            .unwrap_or_else(|| f64::from(effective.width));
        let raw_h = bx
            .map(|b| f64::from(b.height))
            .unwrap_or_else(|| f64::from(effective.height));
        let width = clamp_positive_extent(raw_w, &id, "width", self.warnings);
        let height = clamp_positive_extent(raw_h, &id, "height", self.warnings);
        let fill = flatten_fills(&effective.fills, self.tokens);

        let (stack, gap, padding) = self.evaluate_container_stack(
            &effective,
            &occ,
            &source_occ,
            &source_node_id,
            bx,
            &child_source,
            trailing_slots.as_ref(),
            starts_instance,
        );
        let reverse_paint_order = stack.is_none()
            && effective
                .auto_layout
                .as_ref()
                .is_some_and(|al| al.reverse_z_index);
        let child_id_prefix = if starts_instance {
            Some(id.clone())
        } else {
            None
        };

        self.active_cycles.insert(cycle_key.clone());
        let mut frames = vec![OpenFrame {
            kind: OpenContainerKind::Artboard {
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
            },
            occ,
            source_occ,
            source_node_id,
            layout_box: bx,
            stacked: stack.is_some(),
            reverse_paint_order,
            child_depth: 1,
            child_id_prefix,
            cycle_key,
            children: ChildCursor::new(child_source, trailing_slots),
            projected_children: Vec::new(),
        }];

        loop {
            let next_step = {
                let top = frames.last_mut()?;
                top.children
                    .take_next(
                        self.doc,
                        &mut self.remaining_work_steps,
                        &mut self.work_budget_exhausted,
                    )
                    .map(|input| {
                        (
                            input,
                            top.occ.clone(),
                            top.source_occ.clone(),
                            top.source_node_id.clone(),
                            top.layout_box,
                            top.stacked,
                            top.child_depth,
                            top.child_id_prefix.clone(),
                        )
                    })
            };

            let Some((
                child_input,
                parent_occ,
                parent_source_occ,
                parent_node_id,
                parent_box,
                parent_stacked,
                child_depth,
                child_id_prefix,
            )) = next_step
            else {
                let mut finished = frames.pop()?;
                self.active_cycles.remove(&finished.cycle_key);
                if finished.reverse_paint_order {
                    finished.projected_children.reverse();
                }
                match finished.kind {
                    OpenContainerKind::Artboard {
                        id,
                        name,
                        x,
                        y,
                        width,
                        height,
                        fill,
                        layout,
                        gap,
                        padding,
                    } => {
                        return Some(ArtboardJson {
                            id,
                            name,
                            x,
                            y,
                            width,
                            height,
                            fill,
                            layout,
                            gap,
                            padding,
                            children: finished.projected_children,
                        });
                    }
                    OpenContainerKind::Frame {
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
                    } => {
                        let layer = LayerJson::Frame {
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
                            children: finished.projected_children,
                        };
                        if let Some(parent) = frames.last_mut() {
                            parent.projected_children.push(layer);
                        }
                    }
                }
                continue;
            };

            if child_depth > MAX_INSPECTOR_DEPTH {
                if self.truncation_count_capped {
                    if let Some(top) = frames.last_mut() {
                        top.children.exhaust();
                    }
                    continue;
                }
                let dropped = self.count_dropped_child(child_input, &parent_occ);
                self.truncated_layers += dropped;
                self.depth_truncated_count += dropped;
                continue;
            }
            if self.remaining_layers == 0 {
                if self.truncation_count_capped {
                    if let Some(top) = frames.last_mut() {
                        top.children.exhaust();
                    }
                    continue;
                }
                let dropped = self.count_dropped_child(child_input, &parent_occ);
                self.truncated_layers += dropped;
                self.layer_cap_truncated_count += dropped;
                continue;
            }

            let Some(prepared) = self.prepare_child(
                child_input,
                &parent_occ,
                &parent_source_occ,
                child_id_prefix.is_some(),
            ) else {
                continue;
            };

            if self.active_cycles.contains(&prepared.cycle_key) {
                self.warnings.push(format!(
                    "skipped cyclic child reference `{}`",
                    prepared.effective.id.as_str()
                ));
                continue;
            }

            self.remaining_layers -= 1;
            self.layer_count += 1;

            let base_id = node_segment(&prepared.effective);
            let id = match &child_id_prefix {
                Some(prefix) => self.ids.allocate(&format!("{prefix}.{base_id}")),
                None => self.ids.allocate(base_id),
            };

            let bx = self.lookup_node_layout(
                &prepared.effective,
                &prepared.source_node_id,
                &prepared.occ,
                &prepared.source_occ,
                Some(&parent_occ),
                Some(&parent_node_id),
                prepared.in_instance,
            );
            let (x, y) = if parent_stacked {
                (None, None)
            } else {
                let rel_x = match (bx, parent_box) {
                    (Some(cb), Some(pb)) => f64::from(cb.x) - f64::from(pb.x),
                    (Some(cb), None) => f64::from(cb.x),
                    (None, _) => f64::from(prepared.effective.transform.m02),
                };
                let rel_y = match (bx, parent_box) {
                    (Some(cb), Some(pb)) => f64::from(cb.y) - f64::from(pb.y),
                    (Some(cb), None) => f64::from(cb.y),
                    (None, _) => f64::from(prepared.effective.transform.m12),
                };
                (Some(clamp_coord(rel_x)), Some(clamp_coord(rel_y)))
            };

            let width = clamp_extent(
                bx.map(|b| f64::from(b.width))
                    .unwrap_or_else(|| f64::from(prepared.effective.width)),
            );
            let height = clamp_extent(
                bx.map(|b| f64::from(b.height))
                    .unwrap_or_else(|| f64::from(prepared.effective.height)),
            );

            if is_container_kind(prepared.effective.kind) {
                if matches!(
                    prepared.effective.kind,
                    NodeKind::Document | NodeKind::Canvas
                ) {
                    self.warnings.push(format!(
                        "node `{id}` ({:?}) projected as frame fallback",
                        prepared.effective.kind
                    ));
                }
                let fill = flatten_fills(&prepared.effective.fills, self.tokens);
                let radius = extract_radius(&prepared.effective.corner_radii);
                let next_id_prefix = if prepared.starts_instance_scope {
                    Some(id.clone())
                } else {
                    child_id_prefix
                };
                let (stack, gap, padding) = self.evaluate_container_stack(
                    &prepared.effective,
                    &prepared.occ,
                    &prepared.source_occ,
                    &prepared.source_node_id,
                    bx,
                    &prepared.children,
                    prepared.trailing_slots.as_ref(),
                    next_id_prefix.is_some(),
                );
                let reverse_paint_order = stack.is_none()
                    && prepared
                        .effective
                        .auto_layout
                        .as_ref()
                        .is_some_and(|al| al.reverse_z_index);

                self.active_cycles.insert(prepared.cycle_key.clone());
                frames.push(OpenFrame {
                    kind: OpenContainerKind::Frame {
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
                    },
                    occ: prepared.occ,
                    source_occ: prepared.source_occ,
                    source_node_id: prepared.source_node_id,
                    layout_box: bx,
                    stacked: stack.is_some(),
                    reverse_paint_order,
                    child_depth: child_depth + 1,
                    child_id_prefix: next_id_prefix,
                    cycle_key: prepared.cycle_key,
                    children: ChildCursor::new(prepared.children, prepared.trailing_slots),
                    projected_children: Vec::new(),
                });
            } else {
                let leaf = self.project_leaf_layer(
                    &prepared.effective,
                    &prepared.source_node_id,
                    id,
                    x,
                    y,
                    width,
                    height,
                );
                if let Some(top) = frames.last_mut() {
                    top.projected_children.push(leaf);
                }
            }
        }
    }

    fn lookup_resolved_instance(
        &self,
        raw: &NodeRecord,
        canonical_occ: &OccurrenceId,
        parent_occ: Option<&OccurrenceId>,
        instance_depth: usize,
    ) -> Option<&'a ExpandedInstance> {
        let instances = self.resolved_instances?;
        if let Some(found) = instances
            .get(canonical_occ)
            .filter(|e| e.source_node_id == raw.id)
        {
            return Some(found);
        }
        if let Some(parent) = parent_occ
            && let Some(sid) = &raw.source_id
            && let Some(found) = instances
                .get(&parent.child(sid.as_str()))
                .filter(|e| e.source_node_id == raw.id)
        {
            return Some(found);
        }
        if instance_depth == 0 {
            if let Some(found) = instances
                .get(&OccurrenceId::new(raw.id.as_str()))
                .filter(|e| e.source_node_id == raw.id)
            {
                return Some(found);
            }
            if let Some(sid) = &raw.source_id
                && let Some(found) = instances
                    .get(&OccurrenceId::from_source(sid))
                    .filter(|e| e.source_node_id == raw.id)
            {
                return Some(found);
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn build_doc_child_source(
        &mut self,
        effective: &mut NodeRecord,
        fills_overridden: bool,
        rel_path: &str,
        rel_id_path: &str,
        rel_name_path: &str,
        overrides: &Rc<Vec<ScopedOverride>>,
        instance_depth: usize,
        component_stack: &Rc<Vec<NodeId>>,
        parent_slot_ctx: Option<&SlotContext>,
        emit_warnings: bool,
    ) -> (ChildSource, Option<TrailingSlots>, bool) {
        if !is_container_kind(effective.kind) {
            return (ChildSource::Resolved(Vec::new()), None, false);
        }

        if effective.kind == NodeKind::Instance
            && let Some(comp_ref) = &effective.component_id
            && let Some(target_node) = self.doc.nodes.get(comp_ref)
        {
            let next_inst_depth = instance_depth + 1;
            if next_inst_depth > MAX_INSTANCE_DEPTH {
                if emit_warnings {
                    self.warnings.push(format!(
                        "instance `{}` exceeded max expansion depth {MAX_INSTANCE_DEPTH}",
                        effective.id.as_str()
                    ));
                }
                return (ChildSource::Resolved(Vec::new()), None, true);
            }
            let combined = build_nested_overrides(
                &effective.instance_overrides,
                overrides,
                rel_path,
                rel_id_path,
                rel_name_path,
            );
            let resolved_comp = match target_node.kind {
                NodeKind::Component => Some(target_node),
                NodeKind::ComponentSet => {
                    let chosen = select_component_variant(
                        self.doc,
                        target_node,
                        &combined,
                        &mut self.remaining_work_steps,
                        &mut self.work_budget_exhausted,
                    );
                    if chosen.is_none() && emit_warnings && !self.work_budget_exhausted {
                        self.warnings.push(format!(
                            "component set `{}` has no Component variants for instance `{}`",
                            target_node.id.as_str(),
                            effective.id.as_str()
                        ));
                    }
                    chosen
                }
                other => {
                    if emit_warnings {
                        self.warnings.push(format!(
                            "instance `{}` target `{}` has kind `{other:?}`, expected Component or ComponentSet",
                            effective.id.as_str(),
                            comp_ref.as_str()
                        ));
                    }
                    None
                }
            };

            let Some(comp) = resolved_comp else {
                return (ChildSource::Resolved(Vec::new()), None, true);
            };
            if component_stack.iter().any(|c| c == &comp.id) {
                if emit_warnings {
                    self.warnings.push(format!(
                        "skipped cyclic component reference `{}`",
                        comp.id.as_str()
                    ));
                }
                return (ChildSource::Resolved(Vec::new()), None, true);
            }

            inherit_component_properties(effective, comp, fills_overridden);

            let mut inst_slot_fills: BTreeMap<String, Vec<NodeId>> = BTreeMap::new();
            for ov in &combined {
                if let Some(slot_name) = ov.target_path.strip_prefix("slot:")
                    && !slot_name.is_empty()
                    && matches!(
                        &ov.value,
                        OverrideValue::Property(Value::Array(arr)) if arr.is_empty()
                    )
                {
                    inst_slot_fills.entry(slot_name.to_owned()).or_default();
                }
            }
            for child_id in &effective.children {
                if self.remaining_work_steps == 0 {
                    self.work_budget_exhausted = true;
                    break;
                }
                self.remaining_work_steps -= 1;
                if let Some(child_node) = self.doc.nodes.get(child_id)
                    && let Some(slot_name) = &child_node.slot_name
                {
                    inst_slot_fills
                        .entry(slot_name.clone())
                        .or_default()
                        .push(child_id.clone());
                }
            }

            let (slot_ctx, trailing_slots) = if inst_slot_fills.is_empty() {
                (None, None)
            } else {
                let mut claimed_slots = BTreeSet::new();
                self.collect_descendant_slot_names(
                    &comp.children,
                    &inst_slot_fills,
                    &mut claimed_slots,
                );
                let unconsumed_slot_names: Vec<String> = if self.work_budget_exhausted {
                    Vec::new()
                } else {
                    inst_slot_fills
                        .keys()
                        .filter(|name| !claimed_slots.contains(*name))
                        .cloned()
                        .collect()
                };
                let scope = Rc::new(SlotFillScope {
                    fills: inst_slot_fills,
                    outer_rel_prefix: rel_path.to_owned(),
                    outer_id_prefix: rel_id_path.to_owned(),
                    outer_name_prefix: rel_name_path.to_owned(),
                    outer_overrides: Rc::clone(overrides),
                    outer_component_stack: Rc::clone(component_stack),
                    instance_depth: next_inst_depth,
                });
                let consumed = Rc::new(RefCell::new(claimed_slots));
                let ctx = SlotContext {
                    scope: Rc::clone(&scope),
                    consumed: Rc::clone(&consumed),
                };
                let trailing = if unconsumed_slot_names.is_empty() {
                    None
                } else {
                    Some(TrailingSlots {
                        scope,
                        consumed,
                        slot_names: unconsumed_slot_names,
                        next_slot_index: 0,
                    })
                };
                (Some(ctx), trailing)
            };

            let mut next_comp_stack = component_stack.to_vec();
            next_comp_stack.push(comp.id.clone());
            return (
                ChildSource::Doc {
                    child_ids: comp.children.clone(),
                    rel_prefix: String::new(),
                    rel_id_prefix: String::new(),
                    rel_name_prefix: String::new(),
                    overrides: Rc::new(combined),
                    instance_depth: next_inst_depth,
                    component_stack: Rc::new(next_comp_stack),
                    slot_ctx,
                },
                trailing_slots,
                true,
            );
        }

        (
            ChildSource::Doc {
                child_ids: effective.children.clone(),
                rel_prefix: rel_path.to_owned(),
                rel_id_prefix: rel_id_path.to_owned(),
                rel_name_prefix: rel_name_path.to_owned(),
                overrides: Rc::clone(overrides),
                instance_depth,
                component_stack: Rc::clone(component_stack),
                slot_ctx: parent_slot_ctx.cloned(),
            },
            None,
            false,
        )
    }

    fn prepare_child(
        &mut self,
        input: ChildInput,
        parent_occ: &OccurrenceId,
        parent_source_occ: &OccurrenceId,
        parent_in_instance: bool,
    ) -> Option<PreparedNode> {
        match input {
            ChildInput::Resolved(occ_id) => {
                let expanded = self.resolved_instances?.get(&occ_id)?;
                if !expanded.effective_node.visible {
                    return None;
                }
                let effective = expanded.effective_node.clone();
                let source_occ = parent_source_occ.child(node_segment(&effective));
                let children = if is_container_kind(effective.kind) {
                    ChildSource::Resolved(expanded.children.clone())
                } else {
                    ChildSource::Resolved(Vec::new())
                };
                let starts_instance_scope = effective.kind == NodeKind::Instance;
                Some(PreparedNode {
                    effective,
                    occ: expanded.occurrence_id.clone(),
                    source_occ,
                    source_node_id: expanded.source_node_id.clone(),
                    children,
                    trailing_slots: None,
                    cycle_key: CycleKey::Occ(expanded.occurrence_id.clone()),
                    in_instance: parent_in_instance
                        || (expanded.component_id.is_some() && !starts_instance_scope),
                    starts_instance_scope,
                })
            }
            ChildInput::Doc {
                node_id,
                rel_prefix,
                rel_id_prefix,
                rel_name_prefix,
                overrides,
                instance_depth,
                component_stack,
                slot_ctx,
            } => {
                let raw = self.doc.nodes.get(&node_id)?;
                let canonical_occ = parent_occ.child(raw.id.as_str());
                if let Some(expanded) = self.lookup_resolved_instance(
                    raw,
                    &canonical_occ,
                    Some(parent_occ),
                    instance_depth,
                ) {
                    if !expanded.effective_node.visible {
                        return None;
                    }
                    let effective = expanded.effective_node.clone();
                    let source_occ = parent_source_occ.child(node_segment(&effective));
                    let children = if is_container_kind(effective.kind) {
                        ChildSource::Resolved(expanded.children.clone())
                    } else {
                        ChildSource::Resolved(Vec::new())
                    };
                    let starts_instance_scope = effective.kind == NodeKind::Instance;
                    return Some(PreparedNode {
                        effective,
                        occ: expanded.occurrence_id.clone(),
                        source_occ,
                        source_node_id: expanded.source_node_id.clone(),
                        children,
                        trailing_slots: None,
                        cycle_key: CycleKey::Occ(expanded.occurrence_id.clone()),
                        in_instance: parent_in_instance
                            || (expanded.component_id.is_some() && !starts_instance_scope),
                        starts_instance_scope,
                    });
                }

                let segment = node_segment(raw);
                let source_occ = parent_source_occ.child(segment);
                let (rel_path, rel_id_path, rel_name_path) =
                    compute_rel_paths(raw, &rel_prefix, &rel_id_prefix, &rel_name_prefix);

                let mut effective = raw.clone();
                let fills_overridden = if !overrides.is_empty() {
                    apply_matching_overrides(
                        &mut effective,
                        segment,
                        &rel_path,
                        &rel_id_path,
                        &rel_name_path,
                        &overrides,
                    )
                } else {
                    false
                };
                if !effective.visible {
                    return None;
                }

                let (children, trailing_slots, starts_instance_scope) = self
                    .build_doc_child_source(
                        &mut effective,
                        fills_overridden,
                        &rel_path,
                        &rel_id_path,
                        &rel_name_path,
                        &overrides,
                        instance_depth,
                        &component_stack,
                        slot_ctx.as_ref(),
                        true,
                    );
                Some(PreparedNode {
                    effective,
                    occ: canonical_occ,
                    source_occ,
                    source_node_id: raw.id.clone(),
                    children,
                    trailing_slots,
                    cycle_key: CycleKey::Node(raw.id.clone()),
                    in_instance: parent_in_instance || instance_depth > 0,
                    starts_instance_scope,
                })
            }
        }
    }

    fn collect_descendant_slot_names(
        &mut self,
        root_children: &[NodeId],
        slot_fills: &BTreeMap<String, Vec<NodeId>>,
        out: &mut BTreeSet<String>,
    ) {
        let mut visited: HashSet<&'a NodeId> = HashSet::new();
        let mut stack: Vec<(&'a [NodeId], usize)> = Vec::new();
        for root_cid in root_children {
            if self.remaining_work_steps == 0 {
                self.work_budget_exhausted = true;
                return;
            }
            self.remaining_work_steps -= 1;
            let Some(root_node) = self.doc.nodes.get(root_cid) else {
                continue;
            };
            if !visited.insert(&root_node.id) {
                continue;
            }
            let mut root_replaced = false;
            if let Some(sname) = &root_node.slot_name {
                out.insert(sname.clone());
                if slot_fills.contains_key(sname) {
                    root_replaced = true;
                }
            }
            if !root_replaced
                && is_container_kind(root_node.kind)
                && root_node.kind != NodeKind::Instance
                && !root_node.children.is_empty()
            {
                stack.push((root_node.children.as_slice(), 0));
            }
            loop {
                let next_cid = {
                    let Some((slice, idx)) = stack.last_mut() else {
                        break;
                    };
                    if self.remaining_work_steps == 0 {
                        self.work_budget_exhausted = true;
                        return;
                    }
                    if *idx >= slice.len() {
                        None
                    } else {
                        let s: &'a [NodeId] = slice;
                        let cid = &s[*idx];
                        *idx += 1;
                        self.remaining_work_steps -= 1;
                        Some(cid)
                    }
                };
                let Some(cid) = next_cid else {
                    stack.pop();
                    continue;
                };
                if !visited.insert(cid) {
                    continue;
                }
                let Some(node) = self.doc.nodes.get(cid) else {
                    continue;
                };
                let mut replaced = false;
                if let Some(sname) = &node.slot_name {
                    out.insert(sname.clone());
                    if slot_fills.contains_key(sname) {
                        replaced = true;
                    }
                }
                if !replaced
                    && is_container_kind(node.kind)
                    && node.kind != NodeKind::Instance
                    && !node.children.is_empty()
                {
                    stack.push((node.children.as_slice(), 0));
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_container_stack(
        &mut self,
        node: &NodeRecord,
        parent_occ: &OccurrenceId,
        parent_source_occ: &OccurrenceId,
        parent_node_id: &NodeId,
        parent_box: Option<LayoutBox>,
        child_source: &ChildSource,
        trailing_slots: Option<&TrailingSlots>,
        children_in_instance: bool,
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
        if al.reverse_z_index || al.justify != Justify::Start || al.align_items != Align::Start {
            return (None, None, None);
        }
        if !al.gap.is_finite() || al.gap < 0.0 {
            return (None, None, None);
        }
        let Some(pad_val) = uniform_padding_strict(&al.padding) else {
            return (None, None, None);
        };
        let gap_val = clamp_extent(f64::from(al.gap));

        let fresh_consumed = Rc::new(RefCell::new(BTreeSet::new()));
        let dry_source = child_source.clone_dry_run(&fresh_consumed);
        let dry_trailing = trailing_slots.map(|t| TrailingSlots {
            scope: Rc::clone(&t.scope),
            consumed: Rc::clone(&fresh_consumed),
            slot_names: t.slot_names.clone(),
            next_slot_index: 0,
        });
        let mut dry_cursor = ChildCursor::new(dry_source, dry_trailing);

        let mut cursor_pos = pad_val;
        let mut can_simulate_cursor = parent_box.is_some();

        while let Some(child_input) = dry_cursor.take_next(
            self.doc,
            &mut self.remaining_work_steps,
            &mut self.work_budget_exhausted,
        ) {
            match child_input {
                ChildInput::Resolved(occ) => {
                    let Some(exp) = self.resolved_instances.and_then(|m| m.get(&occ)) else {
                        continue;
                    };
                    if !exp.effective_node.visible {
                        continue;
                    }
                    if exp.effective_node.layout_positioning_absolute
                        || exp
                            .effective_node
                            .align_self
                            .is_some_and(|a| a != Align::Start)
                    {
                        return (None, None, None);
                    }
                    if can_simulate_cursor {
                        let child_src_occ =
                            parent_source_occ.child(node_segment(&exp.effective_node));
                        let cb = self.lookup_node_layout(
                            &exp.effective_node,
                            &exp.source_node_id,
                            &exp.occurrence_id,
                            &child_src_occ,
                            Some(parent_occ),
                            Some(parent_node_id),
                            children_in_instance,
                        );
                        if let (Some(pb), Some(cb)) = (parent_box, cb) {
                            let (expected_dx, expected_dy) = match stack {
                                StackJson::Row => (cursor_pos, pad_val),
                                StackJson::Column => (pad_val, cursor_pos),
                            };
                            let actual_dx = f64::from(cb.x) - f64::from(pb.x);
                            let actual_dy = f64::from(cb.y) - f64::from(pb.y);
                            if (actual_dx - expected_dx).abs() > 1e-2
                                || (actual_dy - expected_dy).abs() > 1e-2
                            {
                                return (None, None, None);
                            }
                            let (gpui_w, gpui_h) =
                                gpui_resolved_child_size(&exp.effective_node, cb);
                            cursor_pos += match stack {
                                StackJson::Row => gpui_w + gap_val,
                                StackJson::Column => gpui_h + gap_val,
                            };
                        } else {
                            can_simulate_cursor = false;
                        }
                    }
                }
                ChildInput::Doc {
                    node_id,
                    rel_prefix,
                    rel_id_prefix,
                    rel_name_prefix,
                    overrides,
                    instance_depth,
                    ..
                } => {
                    let Some(raw) = self.doc.nodes.get(&node_id) else {
                        continue;
                    };
                    let canonical_occ = parent_occ.child(raw.id.as_str());
                    let child_src_occ = parent_source_occ.child(node_segment(raw));
                    if let Some(exp) = self.lookup_resolved_instance(
                        raw,
                        &canonical_occ,
                        Some(parent_occ),
                        instance_depth,
                    ) {
                        if !exp.effective_node.visible {
                            continue;
                        }
                        if exp.effective_node.layout_positioning_absolute
                            || exp
                                .effective_node
                                .align_self
                                .is_some_and(|a| a != Align::Start)
                        {
                            return (None, None, None);
                        }
                        if can_simulate_cursor {
                            let cb = self.lookup_node_layout(
                                &exp.effective_node,
                                &exp.source_node_id,
                                &exp.occurrence_id,
                                &child_src_occ,
                                Some(parent_occ),
                                Some(parent_node_id),
                                children_in_instance || instance_depth > 0,
                            );
                            if let (Some(pb), Some(cb)) = (parent_box, cb) {
                                let (expected_dx, expected_dy) = match stack {
                                    StackJson::Row => (cursor_pos, pad_val),
                                    StackJson::Column => (pad_val, cursor_pos),
                                };
                                let actual_dx = f64::from(cb.x) - f64::from(pb.x);
                                let actual_dy = f64::from(cb.y) - f64::from(pb.y);
                                if (actual_dx - expected_dx).abs() > 1e-2
                                    || (actual_dy - expected_dy).abs() > 1e-2
                                {
                                    return (None, None, None);
                                }
                                let (gpui_w, gpui_h) =
                                    gpui_resolved_child_size(&exp.effective_node, cb);
                                cursor_pos += match stack {
                                    StackJson::Row => gpui_w + gap_val,
                                    StackJson::Column => gpui_h + gap_val,
                                };
                            } else {
                                can_simulate_cursor = false;
                            }
                        }
                        continue;
                    }

                    if !effective_visible_with_overrides(
                        raw,
                        &rel_prefix,
                        &rel_id_prefix,
                        &rel_name_prefix,
                        &overrides,
                    ) {
                        continue;
                    }
                    if raw.layout_positioning_absolute
                        || raw.align_self.is_some_and(|a| a != Align::Start)
                    {
                        return (None, None, None);
                    }
                    if can_simulate_cursor {
                        let cb = self.lookup_node_layout(
                            raw,
                            &raw.id,
                            &canonical_occ,
                            &child_src_occ,
                            Some(parent_occ),
                            Some(parent_node_id),
                            children_in_instance || instance_depth > 0,
                        );
                        if let (Some(pb), Some(cb)) = (parent_box, cb) {
                            let (expected_dx, expected_dy) = match stack {
                                StackJson::Row => (cursor_pos, pad_val),
                                StackJson::Column => (pad_val, cursor_pos),
                            };
                            let actual_dx = f64::from(cb.x) - f64::from(pb.x);
                            let actual_dy = f64::from(cb.y) - f64::from(pb.y);
                            if (actual_dx - expected_dx).abs() > 1e-2
                                || (actual_dy - expected_dy).abs() > 1e-2
                            {
                                return (None, None, None);
                            }
                            let (gpui_w, gpui_h) = gpui_doc_child_size(
                                raw,
                                &rel_prefix,
                                &rel_id_prefix,
                                &rel_name_prefix,
                                &overrides,
                                cb,
                            );
                            cursor_pos += match stack {
                                StackJson::Row => gpui_w + gap_val,
                                StackJson::Column => gpui_h + gap_val,
                            };
                        } else {
                            can_simulate_cursor = false;
                        }
                    }
                }
            }
        }

        if self.work_budget_exhausted {
            return (None, None, None);
        }

        let gap = if gap_val > 0.0 { Some(gap_val) } else { None };
        let padding = if pad_val > 0.0 { Some(pad_val) } else { None };
        (Some(stack), gap, padding)
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_alias_owned_by_other(
        &self,
        alias: &OccurrenceId,
        canonical_occ: &OccurrenceId,
        node: &NodeRecord,
        source_node_id: &NodeId,
        parent_occ: Option<&OccurrenceId>,
        parent_node_id: Option<&NodeId>,
        in_instance: bool,
    ) -> bool {
        if let Some(exp) = self.resolved_instances.and_then(|m| m.get(alias)) {
            let same_node = exp.source_node_id == node.id || exp.source_node_id == *source_node_id;
            let same_parent = exp.parent.as_ref() == parent_occ;
            if alias != canonical_occ && (!same_node || !same_parent) {
                return true;
            }
        }
        let alias_str = alias.as_str();
        if !alias_str.contains('/') {
            if in_instance
                || (parent_occ.is_some()
                    && self
                        .resolved_instances
                        .is_some_and(|m| m.contains_key(alias)))
            {
                return true;
            }
            return self
                .doc
                .nodes
                .get(&NodeId::new(alias_str))
                .is_some_and(|other| other.id != node.id && other.id != *source_node_id);
        }
        let leaf = alias_str.rsplit('/').next().unwrap_or(alias_str);
        leaf != node.id.as_str()
            && leaf != source_node_id.as_str()
            && self.doc.nodes.get(&NodeId::new(leaf)).is_some_and(|other| {
                other.id != node.id
                    && other.id != *source_node_id
                    && (other.parent == node.parent
                        || parent_node_id.is_some_and(|pid| other.parent.as_ref() == Some(pid)))
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn lookup_node_layout(
        &self,
        node: &NodeRecord,
        source_node_id: &NodeId,
        canonical_occ: &OccurrenceId,
        source_occ: &OccurrenceId,
        parent_occ: Option<&OccurrenceId>,
        parent_node_id: Option<&NodeId>,
        in_instance: bool,
    ) -> Option<LayoutBox> {
        if let Some(&bx) = self.layout.get(canonical_occ) {
            return Some(bx);
        }
        if source_occ != canonical_occ
            && let Some(&bx) = self.layout.get(source_occ)
            && !self.layout_alias_owned_by_other(
                source_occ,
                canonical_occ,
                node,
                source_node_id,
                parent_occ,
                parent_node_id,
                in_instance,
            )
        {
            return Some(bx);
        }
        if let Some(parent) = parent_occ {
            if let Some(source_id) = &node.source_id {
                let candidate = parent.child(source_id.as_str());
                if let Some(&bx) = self.layout.get(&candidate)
                    && !self.layout_alias_owned_by_other(
                        &candidate,
                        canonical_occ,
                        node,
                        source_node_id,
                        parent_occ,
                        parent_node_id,
                        in_instance,
                    )
                {
                    return Some(bx);
                }
            }
            if source_node_id != &node.id {
                let by_source = parent.child(source_node_id.as_str());
                if let Some(&bx) = self.layout.get(&by_source)
                    && !self.layout_alias_owned_by_other(
                        &by_source,
                        canonical_occ,
                        node,
                        source_node_id,
                        parent_occ,
                        parent_node_id,
                        in_instance,
                    )
                {
                    return Some(bx);
                }
            }
        }
        if !in_instance {
            let id_key = OccurrenceId::new(node.id.as_str());
            if let Some(&bx) = self.layout.get(&id_key)
                && !self.layout_alias_owned_by_other(
                    &id_key,
                    canonical_occ,
                    node,
                    source_node_id,
                    parent_occ,
                    parent_node_id,
                    in_instance,
                )
            {
                return Some(bx);
            }
            if let Some(source_id) = &node.source_id {
                let key = OccurrenceId::from_source(source_id);
                if let Some(&bx) = self.layout.get(&key)
                    && !self.layout_alias_owned_by_other(
                        &key,
                        canonical_occ,
                        node,
                        source_node_id,
                        parent_occ,
                        parent_node_id,
                        in_instance,
                    )
                {
                    return Some(bx);
                }
            }
        }
        None
    }

    fn resolve_valid_fallback_asset(
        &self,
        node: &NodeRecord,
        source_node_id: &NodeId,
    ) -> Option<&str> {
        self.opts
            .fallback_png_assets
            .get(&node.id)
            .map(String::as_str)
            .filter(|path| is_valid_asset_path(path))
            .or_else(|| {
                self.opts
                    .fallback_png_assets
                    .get(source_node_id)
                    .map(String::as_str)
                    .filter(|path| is_valid_asset_path(path))
            })
            .or_else(|| {
                let sid = node.source_id.as_ref()?;
                let key = NodeId::new(sid.as_str());
                self.opts
                    .fallback_png_assets
                    .get(&key)
                    .map(String::as_str)
                    .filter(|path| is_valid_asset_path(path))
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn project_leaf_layer(
        &mut self,
        node: &NodeRecord,
        source_node_id: &NodeId,
        id: String,
        x: Option<f64>,
        y: Option<f64>,
        width: f64,
        height: f64,
    ) -> LayerJson {
        match node.kind {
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
                        .and_then(|tok| self.tokens.lookup_color_with_alpha(tok))
                        .map(|(key, alpha)| {
                            if alpha.is_finite() && alpha > 0.0 {
                                Some(format!("${key}"))
                            } else {
                                None
                            }
                        })
                        .unwrap_or_else(|| {
                            text_data
                                .default_style
                                .color
                                .filter(|c| c.a.is_finite() && c.a > 0.0)
                                .and_then(color_to_valid_hex)
                        })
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
                let valid_asset = node
                    .image_asset
                    .as_deref()
                    .filter(|path| is_valid_asset_path(path))
                    .or_else(|| self.resolve_valid_fallback_asset(node, source_node_id));
                if let Some(asset) = valid_asset {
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
                if let Some(asset) = self.resolve_valid_fallback_asset(node, source_node_id) {
                    LayerJson::Image {
                        id,
                        x,
                        y,
                        width,
                        height,
                        asset: asset.to_owned(),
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
            NodeKind::Frame
            | NodeKind::Group
            | NodeKind::Section
            | NodeKind::Component
            | NodeKind::ComponentSet
            | NodeKind::Instance
            | NodeKind::Document
            | NodeKind::Canvas => {
                unreachable!("container kinds are handled before project_leaf_layer")
            }
        }
    }

    fn count_dropped_child(&mut self, root_input: ChildInput, parent_occ: &OccurrenceId) -> usize {
        if self.truncation_count_capped || self.work_budget_exhausted {
            return 0;
        }
        let mut counted = 0usize;
        let mut visited_occs: HashSet<OccurrenceId> = HashSet::new();
        let mut visited_doc: HashSet<(usize, NodeId)> = HashSet::new();
        let initial_scope = match &root_input {
            ChildInput::Resolved(_) => 0,
            ChildInput::Doc { instance_depth, .. } => {
                if *instance_depth == 0 {
                    0
                } else {
                    let scope = self.next_drop_scope_id;
                    self.next_drop_scope_id = self.next_drop_scope_id.saturating_add(1);
                    scope
                }
            }
        };
        let mut first = Some((root_input, parent_occ.clone(), initial_scope));
        let mut stack: Vec<DropCursorFrame> = Vec::new();

        loop {
            if self.work_budget_exhausted {
                self.truncation_count_capped = true;
                break;
            }
            let (item, cur_parent_occ, cur_scope) = if let Some(first_item) = first.take() {
                first_item
            } else {
                let next = {
                    let Some(top) = stack.last_mut() else {
                        break;
                    };
                    top.cursor
                        .take_next(
                            self.doc,
                            &mut self.remaining_work_steps,
                            &mut self.work_budget_exhausted,
                        )
                        .map(|input| (input, top.parent_occ.clone(), top.scope_id))
                };
                match next {
                    Some(pair) => pair,
                    None => {
                        if self.work_budget_exhausted {
                            self.truncation_count_capped = true;
                            break;
                        }
                        stack.pop();
                        continue;
                    }
                }
            };

            match item {
                ChildInput::Resolved(occ) => {
                    if self.active_cycles.contains(&CycleKey::Occ(occ.clone())) {
                        continue;
                    }
                    if !visited_occs.insert(occ.clone()) {
                        continue;
                    }
                    let Some(expanded) = self.resolved_instances.and_then(|m| m.get(&occ)) else {
                        continue;
                    };
                    if !expanded.effective_node.visible {
                        continue;
                    }
                    if self.remaining_truncation_budget == 0 {
                        self.truncation_count_capped = true;
                        break;
                    }
                    counted += 1;
                    self.remaining_truncation_budget -= 1;
                    if is_container_kind(expanded.effective_node.kind)
                        && !expanded.children.is_empty()
                    {
                        stack.push(DropCursorFrame {
                            cursor: ChildCursor::new(
                                ChildSource::Resolved(expanded.children.clone()),
                                None,
                            ),
                            parent_occ: occ,
                            scope_id: cur_scope,
                        });
                    }
                }
                ChildInput::Doc {
                    node_id,
                    rel_prefix,
                    rel_id_prefix,
                    rel_name_prefix,
                    overrides,
                    instance_depth,
                    component_stack,
                    slot_ctx,
                } => {
                    let Some(raw) = self.doc.nodes.get(&node_id) else {
                        continue;
                    };
                    let canonical_occ = cur_parent_occ.child(raw.id.as_str());
                    if let Some(expanded) = self.lookup_resolved_instance(
                        raw,
                        &canonical_occ,
                        Some(&cur_parent_occ),
                        instance_depth,
                    ) {
                        let occ = expanded.occurrence_id.clone();
                        if self.active_cycles.contains(&CycleKey::Occ(occ.clone()))
                            || !visited_occs.insert(occ.clone())
                            || !expanded.effective_node.visible
                        {
                            continue;
                        }
                        if self.remaining_truncation_budget == 0 {
                            self.truncation_count_capped = true;
                            break;
                        }
                        counted += 1;
                        self.remaining_truncation_budget -= 1;
                        if is_container_kind(expanded.effective_node.kind)
                            && !expanded.children.is_empty()
                        {
                            stack.push(DropCursorFrame {
                                cursor: ChildCursor::new(
                                    ChildSource::Resolved(expanded.children.clone()),
                                    None,
                                ),
                                parent_occ: occ,
                                scope_id: cur_scope,
                            });
                        }
                        continue;
                    }
                    if self.active_cycles.contains(&CycleKey::Node(raw.id.clone())) {
                        continue;
                    }
                    if !visited_doc.insert((cur_scope, raw.id.clone())) {
                        continue;
                    }
                    if !effective_visible_with_overrides(
                        raw,
                        &rel_prefix,
                        &rel_id_prefix,
                        &rel_name_prefix,
                        &overrides,
                    ) {
                        continue;
                    }
                    if self.remaining_truncation_budget == 0 {
                        self.truncation_count_capped = true;
                        break;
                    }
                    counted += 1;
                    self.remaining_truncation_budget -= 1;
                    if !is_container_kind(raw.kind) {
                        continue;
                    }

                    let (rel_path, rel_id_path, rel_name_path) =
                        compute_rel_paths(raw, &rel_prefix, &rel_id_prefix, &rel_name_prefix);

                    if raw.kind == NodeKind::Instance && raw.component_id.is_some() {
                        let mut eff_stub = raw.clone();
                        let (child_source, trailing_slots, started_inst) = self
                            .build_doc_child_source(
                                &mut eff_stub,
                                false,
                                &rel_path,
                                &rel_id_path,
                                &rel_name_path,
                                &overrides,
                                instance_depth,
                                &component_stack,
                                slot_ctx.as_ref(),
                                false,
                            );
                        let next_scope = if started_inst {
                            let s = self.next_drop_scope_id;
                            self.next_drop_scope_id = self.next_drop_scope_id.saturating_add(1);
                            s
                        } else {
                            cur_scope
                        };
                        if !child_source.is_empty() || trailing_slots.is_some() {
                            stack.push(DropCursorFrame {
                                cursor: ChildCursor::new(child_source, trailing_slots),
                                parent_occ: canonical_occ,
                                scope_id: next_scope,
                            });
                        }
                    } else if !raw.children.is_empty() {
                        stack.push(DropCursorFrame {
                            cursor: ChildCursor::new(
                                ChildSource::Doc {
                                    child_ids: raw.children.clone(),
                                    rel_prefix: rel_path,
                                    rel_id_prefix: rel_id_path,
                                    rel_name_prefix: rel_name_path,
                                    overrides: Rc::clone(&overrides),
                                    instance_depth,
                                    component_stack: Rc::clone(&component_stack),
                                    slot_ctx,
                                },
                                None,
                            ),
                            parent_occ: canonical_occ,
                            scope_id: cur_scope,
                        });
                    }
                }
            }
        }

        counted
    }
}

struct ArtboardScanFrame<'a> {
    children: &'a [NodeId],
    next_index: usize,
    pushed_segment: bool,
}

fn canonical_occ_from_parents(doc: &AkDesignDocument, node_id: &NodeId) -> OccurrenceId {
    let mut segments: Vec<&str> = Vec::new();
    let mut visited: HashSet<&NodeId> = HashSet::new();
    let mut current = Some(node_id);
    while let Some(cid) = current {
        if segments.len() >= MAX_TRAVERSAL_STEPS || !visited.insert(cid) {
            break;
        }
        let Some(node) = doc.nodes.get(cid) else {
            break;
        };
        segments.push(node.id.as_str());
        current = node.parent.as_ref();
    }
    segments.reverse();
    OccurrenceId::new(segments.join("/"))
}

fn collect_artboard_ids(doc: &AkDesignDocument) -> Vec<(NodeId, OccurrenceId)> {
    let mut artboards = Vec::new();
    let mut seen = HashSet::new();
    let mut visited: HashSet<&NodeId> = HashSet::new();
    let mut path_segments: Vec<&str> = Vec::new();
    let mut remaining_steps = MAX_TRAVERSAL_STEPS;

    for page in &doc.pages {
        if remaining_steps == 0 {
            break;
        }
        path_segments.clear();
        let mut stack = vec![ArtboardScanFrame {
            children: page.root_children.as_slice(),
            next_index: 0,
            pushed_segment: false,
        }];
        loop {
            let next = {
                let Some(top) = stack.last_mut() else {
                    break;
                };
                if remaining_steps == 0 || top.next_index >= top.children.len() {
                    None
                } else {
                    let slice = top.children;
                    let child_id = &slice[top.next_index];
                    top.next_index += 1;
                    remaining_steps -= 1;
                    Some(child_id)
                }
            };
            let Some(node_id) = next else {
                if let Some(popped) = stack.pop()
                    && popped.pushed_segment
                {
                    path_segments.pop();
                }
                continue;
            };
            if !visited.insert(node_id) {
                continue;
            }
            let Some(node) = doc.nodes.get(node_id) else {
                continue;
            };
            if !node.visible {
                continue;
            }
            if node.is_artboard {
                if seen.insert(node.id.clone()) {
                    let occ = if path_segments.is_empty() {
                        OccurrenceId::new(node.id.as_str())
                    } else {
                        let mut joined = path_segments.join("/");
                        joined.push('/');
                        joined.push_str(node.id.as_str());
                        OccurrenceId::new(joined)
                    };
                    artboards.push((node.id.clone(), occ));
                }
                continue;
            }
            if !node.children.is_empty() {
                path_segments.push(node.id.as_str());
                stack.push(ArtboardScanFrame {
                    children: node.children.as_slice(),
                    next_index: 0,
                    pushed_segment: true,
                });
            }
        }
    }
    if !artboards.is_empty() {
        return artboards;
    }

    for node in doc.nodes.values() {
        if node.visible && node.is_artboard && seen.insert(node.id.clone()) {
            let occ = canonical_occ_from_parents(doc, &node.id);
            artboards.push((node.id.clone(), occ));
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
            let root_occ = OccurrenceId::new(node.id.as_str());
            if matches!(node.kind, NodeKind::Document | NodeKind::Canvas) {
                for nested_id in &node.children {
                    if let Some(nested) = doc.nodes.get(nested_id)
                        && nested.visible
                        && seen.insert(nested.id.clone())
                    {
                        artboards.push((nested.id.clone(), root_occ.child(nested.id.as_str())));
                    }
                }
            } else if seen.insert(node.id.clone()) {
                artboards.push((node.id.clone(), root_occ));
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
            artboards.push((node.id.clone(), OccurrenceId::new(node.id.as_str())));
        }
    }
    artboards
}

fn extract_tokens(
    doc: &AkDesignDocument,
    active_mode: Option<&str>,
    warnings: &mut Vec<String>,
) -> TokenTable {
    let mut table = TokenTable {
        tokens: TokensJson::default(),
        color_ref_to_key: BTreeMap::new(),
        color_key_to_alpha: BTreeMap::new(),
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
                resolve_variable_value(doc, raw_value, active_mode, &mut visited, warnings)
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
                    table
                        .color_key_to_alpha
                        .insert(emitted_key.clone(), color.a);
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
    mut current: &'a VariableValue,
    active_mode: Option<&str>,
    visited: &mut HashSet<(String, String)>,
    warnings: &mut Vec<String>,
) -> Option<&'a VariableValue> {
    let mut depth = 0usize;
    loop {
        let VariableValue::Alias { collection, name } = current else {
            return Some(current);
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
        current = var_def
            .values_by_mode
            .get(&mode_key)
            .or_else(|| var_def.values_by_mode.values().next())?;
        depth += 1;
    }
}

fn flatten_fills(fills: &[Paint], tokens: &TokenTable) -> Option<String> {
    // Figma and IR store fills bottom-to-top, so the last visible solid fill wins.
    for paint in fills.iter().rev() {
        if !paint.visible || !paint.opacity.is_finite() || paint.opacity <= 0.0 {
            continue;
        }
        if let PaintKind::Solid { color, token_ref } = &paint.kind {
            if let Some(tok) = token_ref.as_deref()
                && let Some((key, resolved_alpha)) = tokens.lookup_color_with_alpha(tok)
            {
                let effective_a = resolved_alpha.clamp(0.0, 1.0) * paint.opacity.clamp(0.0, 1.0);
                if !resolved_alpha.is_finite() || effective_a <= 0.0 {
                    continue;
                }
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
            if combined_a <= 0.0 {
                continue;
            }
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

fn uniform_padding_strict(p: &Padding) -> Option<f64> {
    let t = f64::from(p.top);
    let r = f64::from(p.right);
    let b = f64::from(p.bottom);
    let l = f64::from(p.left);
    if !t.is_finite() || !r.is_finite() || !b.is_finite() || !l.is_finite() {
        return None;
    }
    if t < 0.0 || r < 0.0 || b < 0.0 || l < 0.0 {
        return None;
    }
    if (t - r).abs() < 1e-4 && (t - b).abs() < 1e-4 && (t - l).abs() < 1e-4 {
        Some(clamp_extent(t))
    } else {
        None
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

struct ValidateCursor<'a> {
    items: &'a [Value],
    next_index: usize,
    stacked: bool,
    depth: usize,
    parent_at: String,
}

fn push_validate_cursor<'a>(
    stack: &mut Vec<ValidateCursor<'a>>,
    obj: &'a Map<String, Value>,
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
    if !array.is_empty() && depth > MAX_INSPECTOR_DEPTH {
        return Err(validation_err(format!(
            "invalid design at {at}: depth exceeds {MAX_INSPECTOR_DEPTH}"
        )));
    }
    if !array.is_empty() {
        stack.push(ValidateCursor {
            items: array.as_slice(),
            next_index: 0,
            stacked,
            depth,
            parent_at: at.to_owned(),
        });
    }
    Ok(())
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
        let mut stack: Vec<ValidateCursor<'_>> = Vec::new();
        let mut remaining_steps = MAX_TRAVERSAL_STEPS;
        push_validate_cursor(&mut stack, obj, stacked, 1, &at)?;
        loop {
            let next = {
                let Some(top) = stack.last_mut() else {
                    break;
                };
                if top.next_index >= top.items.len() {
                    None
                } else {
                    if remaining_steps == 0 {
                        return Err(validation_err(format!(
                            "invalid design at {}: traversal exceeded {MAX_TRAVERSAL_STEPS} steps",
                            top.parent_at
                        )));
                    }
                    remaining_steps -= 1;
                    let slice = top.items;
                    let idx = top.next_index;
                    top.next_index += 1;
                    Some((
                        &slice[idx],
                        top.stacked,
                        top.depth,
                        format!("{}.children[{idx}]", top.parent_at),
                    ))
                }
            };
            let Some((item, item_stacked, item_depth, item_at)) = next else {
                stack.pop();
                continue;
            };
            self.validate_layer_iterative(item, item_stacked, item_depth, &item_at, &mut stack)?;
        }
        Ok(())
    }

    fn validate_layer_iterative<'v>(
        &mut self,
        value: &'v Value,
        stacked: bool,
        depth: usize,
        at: &str,
        stack: &mut Vec<ValidateCursor<'v>>,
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
                push_validate_cursor(stack, obj, child_stacked, depth + 1, id)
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
