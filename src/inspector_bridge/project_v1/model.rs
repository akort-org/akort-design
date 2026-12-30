use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::rc::Rc;

use serde::{Deserialize, Serialize};

use crate::ir::{
    AkDesignDocument, ColorRgba, LayoutBox, NodeId, NodeRecord, OccurrenceId, OverrideValue,
    SourceId, split_ref,
};
use crate::limits::MAX_NODES;

use super::styles::sanitize_id_base;

pub const SCHEMA_VERSION: u32 = 1;

pub(super) const MAX_COORD: f64 = 1_000_000.0;
pub(super) const MAX_FONT_SIZE: f64 = 1_000.0;
pub(super) const MAX_TEXT_BYTES: usize = 4_096;
pub(super) const MAX_TOKENS_PER_GROUP: usize = 256;
pub(super) const MAX_ID_BYTES: usize = 64;
pub(super) const MAX_NODE_ID_BYTES: usize = 32;
pub(super) const MAX_NAME_CHARS: usize = 128;
pub(super) const MAX_ASSET_BYTES: usize = 256;
pub(super) const MAX_FIG_URL_BYTES: usize = 512;
pub(super) const MAX_ALIAS_DEPTH: usize = 32;
pub(super) const MAX_TRAVERSAL_STEPS: usize = MAX_NODES * 4;
pub(super) const DEFAULT_FONT_SIZE: f64 = 14.0;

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
pub(super) struct RootJson {
    pub(super) schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tokens: Option<TokensJson>,
    pub(super) artboards: Vec<ArtboardJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) fig: Option<InspectorFigRef>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub(super) struct TokensJson {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) colors: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) spacing: BTreeMap<String, f64>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) font_sizes: BTreeMap<String, f64>,
}

impl TokensJson {
    pub(super) fn is_empty(&self) -> bool {
        self.colors.is_empty() && self.spacing.is_empty() && self.font_sizes.is_empty()
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum StackJson {
    Row,
    Column,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct ArtboardJson {
    pub(super) id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) name: Option<String>,
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) width: f64,
    pub(super) height: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) fill: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) layout: Option<StackJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) gap: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) padding: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) children: Vec<LayerJson>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub(super) enum LayerJson {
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

pub(super) struct IdRegistry {
    used: HashSet<String>,
}

impl IdRegistry {
    pub(super) fn new() -> Self {
        Self {
            used: HashSet::new(),
        }
    }

    pub(super) fn allocate(&mut self, raw: &str) -> String {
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

pub(super) struct TokenTable {
    pub(super) tokens: TokensJson,
    pub(super) color_ref_to_key: BTreeMap<String, String>,
    pub(super) color_by_key: BTreeMap<String, ColorRgba>,
}

impl TokenTable {
    pub(super) fn lookup_color_key(&self, raw_ref: &str) -> Option<&str> {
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

    /// The fill that stands for a reference, and its alpha; v1 names whole tokens only, so a faded one becomes its colour.
    pub(super) fn lookup_fill(&self, raw_ref: &str) -> Option<(String, f32)> {
        let (base, alpha) = split_ref(raw_ref).ok()?;
        let key = self.lookup_color_key(base)?;
        let color = *self.color_by_key.get(key)?;
        Some(match alpha.map(|alpha| alpha.apply(color)) {
            Some(faded) => (faded.to_hex_string(), faded.a),
            None => (format!("${key}"), color.a),
        })
    }
}

#[derive(Clone)]
pub(super) struct ScopedOverride {
    pub(super) target_path: String,
    pub(super) value: OverrideValue,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum CycleKey {
    Occ(OccurrenceId),
    Node(NodeId),
}

pub(super) struct SlotFillScope {
    pub(super) fills: BTreeMap<String, Vec<NodeId>>,
    pub(super) outer_rel_prefix: String,
    pub(super) outer_id_prefix: String,
    pub(super) outer_name_prefix: String,
    pub(super) outer_overrides: Rc<Vec<ScopedOverride>>,
    pub(super) outer_component_stack: Rc<Vec<NodeId>>,
    pub(super) instance_depth: usize,
}

#[derive(Clone)]
pub(super) struct SlotContext {
    pub(super) scope: Rc<SlotFillScope>,
    pub(super) consumed: Rc<RefCell<BTreeSet<String>>>,
}

#[derive(Clone)]
pub(super) struct TrailingSlots {
    pub(super) scope: Rc<SlotFillScope>,
    pub(super) consumed: Rc<RefCell<BTreeSet<String>>>,
    pub(super) slot_names: Vec<String>,
    pub(super) next_slot_index: usize,
}

pub(super) struct PendingSlotFill {
    pub(super) ids: Vec<NodeId>,
    pub(super) next_index: usize,
    pub(super) scope: Rc<SlotFillScope>,
}

#[derive(Clone)]
pub(super) enum ChildSource {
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
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Resolved(occs) => occs.len(),
            Self::Doc { child_ids, .. } => child_ids.len(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(super) fn clone_dry_run(&self, fresh_consumed: &Rc<RefCell<BTreeSet<String>>>) -> Self {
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

pub(super) struct ChildCursor {
    pub(super) source: ChildSource,
    pub(super) next_index: usize,
    pub(super) pending_slot_fill: Option<PendingSlotFill>,
    pub(super) replaced_slots_here: BTreeSet<String>,
    pub(super) trailing_slots: Option<TrailingSlots>,
}

impl ChildCursor {
    pub(super) fn new(source: ChildSource, trailing_slots: Option<TrailingSlots>) -> Self {
        Self {
            source,
            next_index: 0,
            pending_slot_fill: None,
            replaced_slots_here: BTreeSet::new(),
            trailing_slots,
        }
    }

    pub(super) fn exhaust(&mut self) {
        self.next_index = self.source.len();
        self.pending_slot_fill = None;
        if let Some(trailing) = &mut self.trailing_slots {
            trailing.next_slot_index = trailing.slot_names.len();
        }
    }

    pub(super) fn take_next(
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

pub(super) enum ChildInput {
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

pub(super) struct PreparedNode {
    pub(super) effective: NodeRecord,
    pub(super) occ: OccurrenceId,
    pub(super) source_occ: OccurrenceId,
    pub(super) source_node_id: NodeId,
    pub(super) children: ChildSource,
    pub(super) trailing_slots: Option<TrailingSlots>,
    pub(super) cycle_key: CycleKey,
    pub(super) in_instance: bool,
    pub(super) starts_instance_scope: bool,
}

pub(super) enum OpenContainerKind {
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

pub(super) struct OpenFrame {
    pub(super) kind: OpenContainerKind,
    pub(super) occ: OccurrenceId,
    pub(super) source_occ: OccurrenceId,
    pub(super) source_node_id: NodeId,
    pub(super) layout_box: Option<LayoutBox>,
    pub(super) stacked: bool,
    pub(super) reverse_paint_order: bool,
    pub(super) child_depth: usize,
    pub(super) child_id_prefix: Option<String>,
    pub(super) cycle_key: CycleKey,
    pub(super) children: ChildCursor,
    pub(super) projected_children: Vec<LayerJson>,
}

pub(super) struct DropCursorFrame {
    pub(super) cursor: ChildCursor,
    pub(super) parent_occ: OccurrenceId,
    pub(super) scope_id: usize,
}

pub(super) fn node_segment(node: &NodeRecord) -> &str {
    crate::ir::scoped_id::unscoped_source_segment(node)
}

pub(super) fn join_rel(prefix: &str, part: &str) -> String {
    if part.is_empty() {
        prefix.to_owned()
    } else if prefix.is_empty() {
        part.to_owned()
    } else {
        format!("{prefix}/{part}")
    }
}

pub(super) fn compute_rel_paths(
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

pub(super) fn override_matches_node(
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
            || (crate::ir::split_scoped_id(node.id.as_str()).is_none()
                && node.source_id.as_ref().map(SourceId::as_str) == Some(target_path))
            || (!node.name.is_empty() && target_path == node.name);
    }
    false
}
