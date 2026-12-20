use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CodeConnectEntry, NodeId, NodeKind, NodeRecord, OverrideValue, PageMeta,
    PaintKind, ProjectProvenance, SharedStyle, VariableBindings, VariableCollection, VariableDef,
    VariableMode, VariableValue, normalize_f32, normalize_json_value,
};
use crate::vcs::{node_summary_json, stable_node_key, to_normalized_json};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergeConflict {
    pub node_id: String,
    pub property: String,
    pub base: serde_json::Value,
    pub ours: serde_json::Value,
    pub theirs: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergeResult {
    pub document: AkDesignDocument,
    pub conflicts: Vec<MergeConflict>,
    pub auto_merged_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParentRef {
    Node(String),
    Page {
        page_id: NodeId,
        explicit_parent: bool,
    },
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
enum LogicalParent {
    Node(String),
    Page(String),
    None,
}

impl ParentRef {
    fn logical(&self) -> LogicalParent {
        match self {
            Self::Node(k) => LogicalParent::Node(k.clone()),
            Self::Page { page_id, .. } => LogicalParent::Page(page_id.as_str().to_owned()),
            Self::None => LogicalParent::None,
        }
    }

    fn as_json(&self) -> serde_json::Value {
        match self {
            Self::Node(k) => serde_json::Value::String(k.clone()),
            Self::Page { page_id, .. } => {
                serde_json::Value::String(format!("page:{}", page_id.as_str()))
            }
            Self::None => serde_json::Value::Null,
        }
    }
}

struct MergeDocIndex<'a> {
    doc: &'a AkDesignDocument,
    by_key: BTreeMap<String, &'a NodeRecord>,
    key_of_id: BTreeMap<&'a NodeId, String>,
    page_ids: BTreeSet<&'a NodeId>,
    page_of_root: BTreeMap<&'a NodeId, NodeId>,
}

impl<'a> MergeDocIndex<'a> {
    fn build(doc: &'a AkDesignDocument) -> Self {
        let mut by_key = BTreeMap::new();
        let mut key_of_id = BTreeMap::new();
        for (id, node) in &doc.nodes {
            let key = stable_node_key(node).to_owned();
            key_of_id.insert(id, key.clone());
            by_key.insert(key, node);
        }
        let mut page_ids = BTreeSet::new();
        let mut page_of_root = BTreeMap::new();
        for page in &doc.pages {
            page_ids.insert(&page.id);
            for root_id in &page.root_children {
                page_of_root
                    .entry(root_id)
                    .or_insert_with(|| page.id.clone());
            }
        }
        Self {
            doc,
            by_key,
            key_of_id,
            page_ids,
            page_of_root,
        }
    }

    fn resolve_node_key(&self, id: &NodeId) -> String {
        self.key_of_id
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.as_str().to_owned())
    }

    fn parent_ref(&self, node: &NodeRecord) -> ParentRef {
        if let Some(pid) = &node.parent {
            if self.doc.nodes.contains_key(pid) {
                ParentRef::Node(self.resolve_node_key(pid))
            } else if self.page_ids.contains(pid) {
                ParentRef::Page {
                    page_id: pid.clone(),
                    explicit_parent: true,
                }
            } else {
                ParentRef::Node(pid.as_str().to_owned())
            }
        } else if let Some(page_id) = self.page_of_root.get(&node.id) {
            ParentRef::Page {
                page_id: page_id.clone(),
                explicit_parent: false,
            }
        } else {
            ParentRef::None
        }
    }

    fn resolved_children_keys(&self, node: &NodeRecord) -> Vec<String> {
        node.children
            .iter()
            .map(|c| self.resolve_node_key(c))
            .collect()
    }
}

struct MergedNodeEntry {
    record: NodeRecord,
    parent: ParentRef,
    parent_from_theirs: bool,
    base_parent: Option<ParentRef>,
    ours_parent: Option<ParentRef>,
    theirs_parent: Option<ParentRef>,
}

#[derive(Default)]
struct MergeState {
    conflicts: Vec<MergeConflict>,
    auto_merged_count: usize,
}

impl MergeState {
    fn push_conflict(
        &mut self,
        node_id: impl Into<String>,
        property: impl Into<String>,
        mut base: serde_json::Value,
        mut ours: serde_json::Value,
        mut theirs: serde_json::Value,
    ) {
        normalize_json_value(&mut base);
        normalize_json_value(&mut ours);
        normalize_json_value(&mut theirs);
        self.conflicts.push(MergeConflict {
            node_id: node_id.into(),
            property: property.into(),
            base,
            ours,
            theirs,
        });
    }

    fn merge_field<T: Clone + PartialEq + Serialize>(
        &mut self,
        node_id: &str,
        property: &str,
        base: &T,
        ours: &T,
        theirs: &T,
    ) -> T {
        if ours == theirs {
            if ours != base {
                self.auto_merged_count += 1;
            }
            ours.clone()
        } else if ours == base {
            self.auto_merged_count += 1;
            theirs.clone()
        } else if theirs == base {
            self.auto_merged_count += 1;
            ours.clone()
        } else {
            self.push_conflict(
                node_id,
                property,
                to_normalized_json(base),
                to_normalized_json(ours),
                to_normalized_json(theirs),
            );
            ours.clone()
        }
    }

    fn merge_btree_map<V: Clone + PartialEq + Serialize>(
        &mut self,
        node_id: &str,
        prop_prefix: &str,
        base: &BTreeMap<String, V>,
        ours: &BTreeMap<String, V>,
        theirs: &BTreeMap<String, V>,
    ) -> BTreeMap<String, V> {
        let keys: BTreeSet<&String> = base
            .keys()
            .chain(ours.keys())
            .chain(theirs.keys())
            .collect();
        let mut out = BTreeMap::new();
        for key in keys {
            let b = base.get(key);
            let o = ours.get(key);
            let t = theirs.get(key);
            if o == t {
                if o != b {
                    self.auto_merged_count += 1;
                }
                if let Some(v) = o {
                    out.insert(key.clone(), v.clone());
                }
            } else if o == b {
                self.auto_merged_count += 1;
                if let Some(v) = t {
                    out.insert(key.clone(), v.clone());
                }
            } else if t == b {
                self.auto_merged_count += 1;
                if let Some(v) = o {
                    out.insert(key.clone(), v.clone());
                }
            } else {
                self.push_conflict(
                    node_id,
                    format!("{prop_prefix}.{key}"),
                    opt_json(b),
                    opt_json(o),
                    opt_json(t),
                );
                if let Some(v) = o {
                    out.insert(key.clone(), v.clone());
                }
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn merge_ordered_ids(
        &mut self,
        owner_label: &str,
        property: &str,
        base: &[String],
        ours: &[String],
        theirs: &[String],
        surviving: &BTreeSet<String>,
        order_keys: &BTreeMap<String, String>,
    ) -> Vec<String> {
        let b_filt = filter_dedup(base, surviving);
        let o_filt = filter_dedup(ours, surviving);
        let t_filt = filter_dedup(theirs, surviving);

        let b_set: BTreeSet<&str> = b_filt.iter().map(String::as_str).collect();
        let o_common: Vec<String> = o_filt
            .iter()
            .filter(|id| b_set.contains(id.as_str()))
            .cloned()
            .collect();
        let t_common: Vec<String> = t_filt
            .iter()
            .filter(|id| b_set.contains(id.as_str()))
            .cloned()
            .collect();

        let backbone: Vec<String> = if o_common == t_common {
            if o_common != b_filt {
                self.auto_merged_count += 1;
            }
            o_common
        } else if o_common == b_filt {
            self.auto_merged_count += 1;
            t_common
        } else if t_common == b_filt {
            self.auto_merged_count += 1;
            o_common
        } else {
            self.push_conflict(
                owner_label,
                property,
                to_normalized_json(&b_filt),
                to_normalized_json(&o_common),
                to_normalized_json(&t_common),
            );
            o_common
        };

        let backbone_set: BTreeSet<&str> = backbone.iter().map(String::as_str).collect();
        let mut ours_slots: BTreeMap<Option<String>, Vec<String>> = BTreeMap::new();
        let mut theirs_slots: BTreeMap<Option<String>, Vec<String>> = BTreeMap::new();
        let mut ours_inserted = BTreeSet::new();

        let mut anchor: Option<String> = None;
        for item in &o_filt {
            if backbone_set.contains(item.as_str()) {
                anchor = Some(item.clone());
            } else if ours_inserted.insert(item.clone()) {
                ours_slots
                    .entry(anchor.clone())
                    .or_default()
                    .push(item.clone());
            }
        }

        let mut anchor: Option<String> = None;
        for item in &t_filt {
            if backbone_set.contains(item.as_str()) {
                anchor = Some(item.clone());
            } else if !ours_inserted.contains(item) {
                theirs_slots
                    .entry(anchor.clone())
                    .or_default()
                    .push(item.clone());
            }
        }

        let mut result = Vec::with_capacity(surviving.len());
        let mut emitted = BTreeSet::new();

        emit_merged_slot(
            ours_slots.remove(&None).unwrap_or_default(),
            theirs_slots.remove(&None).unwrap_or_default(),
            order_keys,
            &mut result,
            &mut emitted,
        );
        for item in &backbone {
            if emitted.insert(item.clone()) {
                result.push(item.clone());
            }
            let slot_key = Some(item.clone());
            emit_merged_slot(
                ours_slots.remove(&slot_key).unwrap_or_default(),
                theirs_slots.remove(&slot_key).unwrap_or_default(),
                order_keys,
                &mut result,
                &mut emitted,
            );
        }

        let mut remaining: Vec<String> = surviving
            .iter()
            .filter(|id| !emitted.contains(*id))
            .cloned()
            .collect();
        remaining.sort_by(|a, b| sort_key_for(a, order_keys).cmp(&sort_key_for(b, order_keys)));
        for item in remaining {
            if emitted.insert(item.clone()) {
                result.push(item);
            }
        }

        result
    }
}

fn opt_json<T: Serialize>(val: Option<&T>) -> serde_json::Value {
    val.map_or(serde_json::Value::Null, to_normalized_json)
}

fn filter_dedup(items: &[String], allowed: &BTreeSet<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        if allowed.contains(item) && seen.insert(item.as_str()) {
            out.push(item.clone());
        }
    }
    out
}

fn sort_key_for<'a>(id: &'a str, order_keys: &'a BTreeMap<String, String>) -> (&'a str, &'a str) {
    let ok = order_keys.get(id).map_or("", String::as_str);
    (ok, id)
}

// Two-pointer merge preserves intra-side insertion order while keeping cross-side interleaving symmetric and deterministic.
fn emit_merged_slot(
    ours: Vec<String>,
    theirs: Vec<String>,
    order_keys: &BTreeMap<String, String>,
    result: &mut Vec<String>,
    emitted: &mut BTreeSet<String>,
) {
    let mut oi = 0;
    let mut ti = 0;
    while oi < ours.len() && ti < theirs.len() {
        let pick_ours =
            sort_key_for(&ours[oi], order_keys) <= sort_key_for(&theirs[ti], order_keys);
        let item = if pick_ours {
            let v = ours[oi].clone();
            oi += 1;
            v
        } else {
            let v = theirs[ti].clone();
            ti += 1;
            v
        };
        if emitted.insert(item.clone()) {
            result.push(item);
        }
    }
    for item in ours.into_iter().skip(oi) {
        if emitted.insert(item.clone()) {
            result.push(item);
        }
    }
    for item in theirs.into_iter().skip(ti) {
        if emitted.insert(item.clone()) {
            result.push(item);
        }
    }
}

fn f32_eq(a: f32, b: f32) -> bool {
    normalize_f32(a).to_bits() == normalize_f32(b).to_bits()
}

fn node_semantically_equal(
    a_idx: &MergeDocIndex<'_>,
    a: &NodeRecord,
    b_idx: &MergeDocIndex<'_>,
    b: &NodeRecord,
) -> bool {
    a_idx.parent_ref(a).logical() == b_idx.parent_ref(b).logical()
        && a.order_key == b.order_key
        && a_idx.resolved_children_keys(a) == b_idx.resolved_children_keys(b)
        && a.kind == b.kind
        && a.is_artboard == b.is_artboard
        && a.name == b.name
        && a.visible == b.visible
        && a.locked == b.locked
        && f32_eq(a.opacity, b.opacity)
        && a.blend_mode == b.blend_mode
        && a.clips_content == b.clips_content
        && a.is_mask == b.is_mask
        && a.mask_kind == b.mask_kind
        && a.transform == b.transform
        && f32_eq(a.width, b.width)
        && f32_eq(a.height, b.height)
        && f32_eq(a.rotation, b.rotation)
        && a.flip_x == b.flip_x
        && a.flip_y == b.flip_y
        && a.constraints == b.constraints
        && a.corner_radii == b.corner_radii
        && f32_eq(a.corner_smoothing, b.corner_smoothing)
        && a.fills == b.fills
        && a.strokes == b.strokes
        && a.stroke_weights == b.stroke_weights
        && a.effects == b.effects
        && a.auto_layout == b.auto_layout
        && a.layout_sizing_h == b.layout_sizing_h
        && a.layout_sizing_v == b.layout_sizing_v
        && f32_eq(a.layout_grow, b.layout_grow)
        && a.align_self == b.align_self
        && a.layout_positioning_absolute == b.layout_positioning_absolute
        && a.min_width == b.min_width
        && a.max_width == b.max_width
        && a.min_height == b.min_height
        && a.max_height == b.max_height
        && a.grid_placement == b.grid_placement
        && a.text == b.text
        && a.vector == b.vector
        && a.boolean_op == b.boolean_op
        && a.ellipse_arc == b.ellipse_arc
        && a.polygon_sides == b.polygon_sides
        && a.star_inner_radius == b.star_inner_radius
        && a.icon_name == b.icon_name
        && a.image_asset == b.image_asset
        && a.component_id.as_ref().map(|id| a_idx.resolve_node_key(id))
            == b.component_id.as_ref().map(|id| b_idx.resolve_node_key(id))
        && a.component_props == b.component_props
        && a.instance_overrides == b.instance_overrides
        && a.slot_name == b.slot_name
        && a.variable_bindings == b.variable_bindings
        && a.pinned_modes == b.pinned_modes
        && a.style_refs == b.style_refs
}

fn clone_node_for_output(
    src_idx: &MergeDocIndex<'_>,
    node: &NodeRecord,
    output_id: NodeId,
    key_to_output_id: &BTreeMap<String, NodeId>,
) -> NodeRecord {
    let mut rec = node.clone();
    rec.id = output_id;
    rec.children.clear();
    rec.component_id = node.component_id.as_ref().map(|cid| {
        let k = src_idx.resolve_node_key(cid);
        key_to_output_id
            .get(&k)
            .cloned()
            .unwrap_or_else(|| cid.clone())
    });
    rec
}

#[allow(clippy::too_many_arguments)]
fn merge_three_nodes(
    key: &str,
    b: &NodeRecord,
    o: &NodeRecord,
    t: &NodeRecord,
    base_idx: &MergeDocIndex<'_>,
    ours_idx: &MergeDocIndex<'_>,
    theirs_idx: &MergeDocIndex<'_>,
    key_to_output_id: &BTreeMap<String, NodeId>,
    state: &mut MergeState,
) -> MergedNodeEntry {
    let bp = base_idx.parent_ref(b);
    let op = ours_idx.parent_ref(o);
    let tp = theirs_idx.parent_ref(t);

    let (parent, parent_from_theirs) = if op.logical() == tp.logical() {
        if op.logical() != bp.logical() {
            state.auto_merged_count += 1;
        }
        (op.clone(), false)
    } else if op.logical() == bp.logical() {
        state.auto_merged_count += 1;
        (tp.clone(), true)
    } else if tp.logical() == bp.logical() {
        state.auto_merged_count += 1;
        (op.clone(), false)
    } else {
        state.push_conflict(key, "parent", bp.as_json(), op.as_json(), tp.as_json());
        (op.clone(), false)
    };

    let b_comp = b
        .component_id
        .as_ref()
        .map(|id| base_idx.resolve_node_key(id));
    let o_comp = o
        .component_id
        .as_ref()
        .map(|id| ours_idx.resolve_node_key(id));
    let t_comp = t
        .component_id
        .as_ref()
        .map(|id| theirs_idx.resolve_node_key(id));
    let merged_comp_key = state.merge_field(key, "component_id", &b_comp, &o_comp, &t_comp);
    let component_id = merged_comp_key.map(|ck| {
        key_to_output_id
            .get(&ck)
            .cloned()
            .unwrap_or_else(|| NodeId::new(ck))
    });

    let record = NodeRecord {
        id: key_to_output_id
            .get(key)
            .cloned()
            .unwrap_or_else(|| o.id.clone()),
        source_id: o
            .source_id
            .clone()
            .or_else(|| t.source_id.clone())
            .or_else(|| b.source_id.clone()),
        wire_guid: o.wire_guid.or(t.wire_guid).or(b.wire_guid),
        parent: None,
        order_key: state.merge_field(key, "order_key", &b.order_key, &o.order_key, &t.order_key),
        children: Vec::new(),
        kind: state.merge_field(key, "kind", &b.kind, &o.kind, &t.kind),
        is_artboard: state.merge_field(
            key,
            "is_artboard",
            &b.is_artboard,
            &o.is_artboard,
            &t.is_artboard,
        ),
        name: state.merge_field(key, "name", &b.name, &o.name, &t.name),
        visible: state.merge_field(key, "visible", &b.visible, &o.visible, &t.visible),
        locked: state.merge_field(key, "locked", &b.locked, &o.locked, &t.locked),
        opacity: state.merge_field(key, "opacity", &b.opacity, &o.opacity, &t.opacity),
        blend_mode: state.merge_field(
            key,
            "blend_mode",
            &b.blend_mode,
            &o.blend_mode,
            &t.blend_mode,
        ),
        clips_content: state.merge_field(
            key,
            "clips_content",
            &b.clips_content,
            &o.clips_content,
            &t.clips_content,
        ),
        is_mask: state.merge_field(key, "is_mask", &b.is_mask, &o.is_mask, &t.is_mask),
        mask_kind: state.merge_field(key, "mask_kind", &b.mask_kind, &o.mask_kind, &t.mask_kind),
        transform: state.merge_field(key, "transform", &b.transform, &o.transform, &t.transform),
        width: state.merge_field(key, "width", &b.width, &o.width, &t.width),
        height: state.merge_field(key, "height", &b.height, &o.height, &t.height),
        rotation: state.merge_field(key, "rotation", &b.rotation, &o.rotation, &t.rotation),
        flip_x: state.merge_field(key, "flip_x", &b.flip_x, &o.flip_x, &t.flip_x),
        flip_y: state.merge_field(key, "flip_y", &b.flip_y, &o.flip_y, &t.flip_y),
        constraints: state.merge_field(
            key,
            "constraints",
            &b.constraints,
            &o.constraints,
            &t.constraints,
        ),
        corner_radii: state.merge_field(
            key,
            "corner_radii",
            &b.corner_radii,
            &o.corner_radii,
            &t.corner_radii,
        ),
        corner_smoothing: state.merge_field(
            key,
            "corner_smoothing",
            &b.corner_smoothing,
            &o.corner_smoothing,
            &t.corner_smoothing,
        ),
        fills: state.merge_field(key, "fills", &b.fills, &o.fills, &t.fills),
        strokes: state.merge_field(key, "strokes", &b.strokes, &o.strokes, &t.strokes),
        stroke_weights: state.merge_field(
            key,
            "stroke_weights",
            &b.stroke_weights,
            &o.stroke_weights,
            &t.stroke_weights,
        ),
        effects: state.merge_field(key, "effects", &b.effects, &o.effects, &t.effects),
        auto_layout: state.merge_field(
            key,
            "auto_layout",
            &b.auto_layout,
            &o.auto_layout,
            &t.auto_layout,
        ),
        layout_sizing_h: state.merge_field(
            key,
            "layout_sizing_h",
            &b.layout_sizing_h,
            &o.layout_sizing_h,
            &t.layout_sizing_h,
        ),
        layout_sizing_v: state.merge_field(
            key,
            "layout_sizing_v",
            &b.layout_sizing_v,
            &o.layout_sizing_v,
            &t.layout_sizing_v,
        ),
        layout_grow: state.merge_field(
            key,
            "layout_grow",
            &b.layout_grow,
            &o.layout_grow,
            &t.layout_grow,
        ),
        align_self: state.merge_field(
            key,
            "align_self",
            &b.align_self,
            &o.align_self,
            &t.align_self,
        ),
        layout_positioning_absolute: state.merge_field(
            key,
            "layout_positioning_absolute",
            &b.layout_positioning_absolute,
            &o.layout_positioning_absolute,
            &t.layout_positioning_absolute,
        ),
        min_width: state.merge_field(key, "min_width", &b.min_width, &o.min_width, &t.min_width),
        max_width: state.merge_field(key, "max_width", &b.max_width, &o.max_width, &t.max_width),
        min_height: state.merge_field(
            key,
            "min_height",
            &b.min_height,
            &o.min_height,
            &t.min_height,
        ),
        max_height: state.merge_field(
            key,
            "max_height",
            &b.max_height,
            &o.max_height,
            &t.max_height,
        ),
        grid_placement: state.merge_field(
            key,
            "grid_placement",
            &b.grid_placement,
            &o.grid_placement,
            &t.grid_placement,
        ),
        text: state.merge_field(key, "text", &b.text, &o.text, &t.text),
        vector: state.merge_field(key, "vector", &b.vector, &o.vector, &t.vector),
        boolean_op: state.merge_field(
            key,
            "boolean_op",
            &b.boolean_op,
            &o.boolean_op,
            &t.boolean_op,
        ),
        ellipse_arc: state.merge_field(
            key,
            "ellipse_arc",
            &b.ellipse_arc,
            &o.ellipse_arc,
            &t.ellipse_arc,
        ),
        polygon_sides: state.merge_field(
            key,
            "polygon_sides",
            &b.polygon_sides,
            &o.polygon_sides,
            &t.polygon_sides,
        ),
        star_inner_radius: state.merge_field(
            key,
            "star_inner_radius",
            &b.star_inner_radius,
            &o.star_inner_radius,
            &t.star_inner_radius,
        ),
        icon_name: state.merge_field(key, "icon_name", &b.icon_name, &o.icon_name, &t.icon_name),
        image_asset: state.merge_field(
            key,
            "image_asset",
            &b.image_asset,
            &o.image_asset,
            &t.image_asset,
        ),
        component_id,
        component_props: state.merge_btree_map(
            key,
            "component_props",
            &b.component_props,
            &o.component_props,
            &t.component_props,
        ),
        instance_overrides: state.merge_field(
            key,
            "instance_overrides",
            &b.instance_overrides,
            &o.instance_overrides,
            &t.instance_overrides,
        ),
        slot_name: state.merge_field(key, "slot_name", &b.slot_name, &o.slot_name, &t.slot_name),
        variable_bindings: VariableBindings {
            fields: state.merge_btree_map(
                key,
                "variable_bindings",
                &b.variable_bindings.fields,
                &o.variable_bindings.fields,
                &t.variable_bindings.fields,
            ),
        },
        pinned_modes: state.merge_btree_map(
            key,
            "pinned_modes",
            &b.pinned_modes,
            &o.pinned_modes,
            &t.pinned_modes,
        ),
        style_refs: state.merge_btree_map(
            key,
            "style_refs",
            &b.style_refs,
            &o.style_refs,
            &t.style_refs,
        ),
    };

    MergedNodeEntry {
        record,
        parent,
        parent_from_theirs,
        base_parent: Some(bp),
        ours_parent: Some(op),
        theirs_parent: Some(tp),
    }
}

fn find_parent_cycle(merged_nodes: &BTreeMap<String, MergedNodeEntry>) -> Option<Vec<String>> {
    let mut visited: BTreeMap<&str, u8> = BTreeMap::new();
    for start in merged_nodes.keys() {
        if visited.get(start.as_str()).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut chain: Vec<&str> = Vec::new();
        let mut cur: Option<&str> = Some(start.as_str());
        while let Some(key) = cur {
            match visited.get(key).copied().unwrap_or(0) {
                1 => {
                    let cycle_start = chain.iter().position(|&k| k == key).unwrap_or(0);
                    return Some(chain[cycle_start..].iter().map(|&s| s.to_owned()).collect());
                }
                2 => break,
                _ => {
                    visited.insert(key, 1);
                    chain.push(key);
                    cur = match merged_nodes.get(key).map(|e| &e.parent) {
                        Some(ParentRef::Node(p)) if merged_nodes.contains_key(p) => {
                            Some(p.as_str())
                        }
                        _ => None,
                    };
                }
            }
        }
        for key in chain {
            visited.insert(key, 2);
        }
    }
    None
}

fn break_reparent_cycles(
    merged_nodes: &mut BTreeMap<String, MergedNodeEntry>,
    state: &mut MergeState,
) {
    let mut reported_parent_conflicts = BTreeSet::new();
    while let Some(mut cycle) = find_parent_cycle(merged_nodes) {
        cycle.sort();
        let revert_targets: Vec<String> = cycle
            .iter()
            .filter(|k| {
                merged_nodes
                    .get(*k)
                    .is_some_and(|e| e.parent_from_theirs && e.ours_parent.is_some())
            })
            .cloned()
            .collect();
        if revert_targets.is_empty() {
            break;
        }
        for key in revert_targets {
            if let Some(entry) = merged_nodes.get_mut(&key)
                && let Some(ours_parent) = entry.ours_parent.clone()
            {
                let base_json = entry
                    .base_parent
                    .as_ref()
                    .map_or(serde_json::Value::Null, ParentRef::as_json);
                let ours_json = ours_parent.as_json();
                let theirs_json = entry
                    .theirs_parent
                    .as_ref()
                    .map_or(serde_json::Value::Null, ParentRef::as_json);
                entry.parent = ours_parent;
                entry.parent_from_theirs = false;
                state.auto_merged_count = state.auto_merged_count.saturating_sub(1);
                if reported_parent_conflicts.insert(key.clone()) {
                    state.push_conflict(key, "parent", base_json, ours_json, theirs_json);
                }
            }
        }
    }
}

fn merge_variable_modes(
    col_target: &str,
    base: &[VariableMode],
    ours: &[VariableMode],
    theirs: &[VariableMode],
    state: &mut MergeState,
) -> Vec<VariableMode> {
    let b_map: BTreeMap<&str, &VariableMode> = base.iter().map(|m| (m.id.as_str(), m)).collect();
    let o_map: BTreeMap<&str, &VariableMode> = ours.iter().map(|m| (m.id.as_str(), m)).collect();
    let t_map: BTreeMap<&str, &VariableMode> = theirs.iter().map(|m| (m.id.as_str(), m)).collect();

    let all_ids: BTreeSet<&str> = b_map
        .keys()
        .chain(o_map.keys())
        .chain(t_map.keys())
        .copied()
        .collect();
    let mut merged_map: BTreeMap<String, VariableMode> = BTreeMap::new();
    for id in all_ids {
        match (b_map.get(id), o_map.get(id), t_map.get(id)) {
            (None, Some(o), None) => {
                state.auto_merged_count += 1;
                merged_map.insert(id.to_owned(), (*o).clone());
            }
            (None, None, Some(t)) => {
                state.auto_merged_count += 1;
                merged_map.insert(id.to_owned(), (*t).clone());
            }
            (None, Some(o), Some(t)) => {
                if o == t {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        col_target,
                        format!("modes.{id}"),
                        serde_json::Value::Null,
                        to_normalized_json(o),
                        to_normalized_json(t),
                    );
                }
                merged_map.insert(id.to_owned(), (*o).clone());
            }
            (Some(b), Some(o), None) => {
                if o == b {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        col_target,
                        format!("modes.{id}"),
                        to_normalized_json(b),
                        to_normalized_json(o),
                        serde_json::Value::Null,
                    );
                    merged_map.insert(id.to_owned(), (*o).clone());
                }
            }
            (Some(b), None, Some(t)) => {
                if t == b {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        col_target,
                        format!("modes.{id}"),
                        to_normalized_json(b),
                        serde_json::Value::Null,
                        to_normalized_json(t),
                    );
                }
            }
            (Some(b), Some(o), Some(t)) => {
                let name = state.merge_field(
                    col_target,
                    &format!("modes.{id}.name"),
                    &b.name,
                    &o.name,
                    &t.name,
                );
                merged_map.insert(
                    id.to_owned(),
                    VariableMode {
                        id: id.to_owned(),
                        name,
                    },
                );
            }
            _ => {}
        }
    }

    let surviving: BTreeSet<String> = merged_map.keys().cloned().collect();
    let b_order: Vec<String> = base.iter().map(|m| m.id.clone()).collect();
    let o_order: Vec<String> = ours.iter().map(|m| m.id.clone()).collect();
    let t_order: Vec<String> = theirs.iter().map(|m| m.id.clone()).collect();
    let empty_keys = BTreeMap::new();
    let ordered = state.merge_ordered_ids(
        col_target,
        "modes",
        &b_order,
        &o_order,
        &t_order,
        &surviving,
        &empty_keys,
    );
    ordered
        .into_iter()
        .filter_map(|id| merged_map.remove(&id))
        .collect()
}

fn merge_variable_def(
    token_target: &str,
    b: &VariableDef,
    o: &VariableDef,
    t: &VariableDef,
    state: &mut MergeState,
) -> VariableDef {
    VariableDef {
        name: state.merge_field(token_target, "name", &b.name, &o.name, &t.name),
        var_type: state.merge_field(
            token_target,
            "var_type",
            &b.var_type,
            &o.var_type,
            &t.var_type,
        ),
        values_by_mode: state.merge_btree_map(
            token_target,
            "mode",
            &b.values_by_mode,
            &o.values_by_mode,
            &t.values_by_mode,
        ),
        description: state.merge_field(
            token_target,
            "description",
            &b.description,
            &o.description,
            &t.description,
        ),
    }
}

fn merge_collections(
    base: &BTreeMap<String, VariableCollection>,
    ours: &BTreeMap<String, VariableCollection>,
    theirs: &BTreeMap<String, VariableCollection>,
    state: &mut MergeState,
) -> BTreeMap<String, VariableCollection> {
    let col_names: BTreeSet<&String> = base
        .keys()
        .chain(ours.keys())
        .chain(theirs.keys())
        .collect();
    let mut out = BTreeMap::new();

    for col_name in col_names {
        let col_target = format!("collection:{col_name}");
        match (base.get(col_name), ours.get(col_name), theirs.get(col_name)) {
            (None, Some(o), None) => {
                state.auto_merged_count += 1;
                out.insert(col_name.clone(), o.clone());
            }
            (None, None, Some(t)) => {
                state.auto_merged_count += 1;
                out.insert(col_name.clone(), t.clone());
            }
            (None, Some(o), Some(t)) => {
                if o == t {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        &col_target,
                        "existence",
                        serde_json::Value::Null,
                        to_normalized_json(o),
                        to_normalized_json(t),
                    );
                }
                out.insert(col_name.clone(), o.clone());
            }
            (Some(b), Some(o), None) => {
                if o == b {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        &col_target,
                        "existence",
                        to_normalized_json(b),
                        to_normalized_json(o),
                        serde_json::Value::Null,
                    );
                    out.insert(col_name.clone(), o.clone());
                }
            }
            (Some(b), None, Some(t)) => {
                if t == b {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        &col_target,
                        "existence",
                        to_normalized_json(b),
                        serde_json::Value::Null,
                        to_normalized_json(t),
                    );
                }
            }
            (Some(b), Some(o), Some(t)) => {
                let name = state.merge_field(&col_target, "name", &b.name, &o.name, &t.name);
                let default_mode = state.merge_field(
                    &col_target,
                    "default_mode",
                    &b.default_mode,
                    &o.default_mode,
                    &t.default_mode,
                );
                let modes = merge_variable_modes(&col_target, &b.modes, &o.modes, &t.modes, state);
                let var_keys: BTreeSet<&String> = b
                    .variables
                    .keys()
                    .chain(o.variables.keys())
                    .chain(t.variables.keys())
                    .collect();
                let mut variables = BTreeMap::new();
                for vk in var_keys {
                    let tok_target = format!("token:{col_name}.{vk}");
                    match (
                        b.variables.get(vk),
                        o.variables.get(vk),
                        t.variables.get(vk),
                    ) {
                        (None, Some(ov), None) => {
                            state.auto_merged_count += 1;
                            variables.insert(vk.clone(), ov.clone());
                        }
                        (None, None, Some(tv)) => {
                            state.auto_merged_count += 1;
                            variables.insert(vk.clone(), tv.clone());
                        }
                        (None, Some(ov), Some(tv)) => {
                            if ov == tv {
                                state.auto_merged_count += 1;
                            } else {
                                state.push_conflict(
                                    &tok_target,
                                    "existence",
                                    serde_json::Value::Null,
                                    to_normalized_json(ov),
                                    to_normalized_json(tv),
                                );
                            }
                            variables.insert(vk.clone(), ov.clone());
                        }
                        (Some(bv), Some(ov), None) => {
                            if ov == bv {
                                state.auto_merged_count += 1;
                            } else {
                                state.push_conflict(
                                    &tok_target,
                                    "existence",
                                    to_normalized_json(bv),
                                    to_normalized_json(ov),
                                    serde_json::Value::Null,
                                );
                                variables.insert(vk.clone(), ov.clone());
                            }
                        }
                        (Some(bv), None, Some(tv)) => {
                            if tv == bv {
                                state.auto_merged_count += 1;
                            } else {
                                state.push_conflict(
                                    &tok_target,
                                    "existence",
                                    to_normalized_json(bv),
                                    serde_json::Value::Null,
                                    to_normalized_json(tv),
                                );
                            }
                        }
                        (Some(bv), Some(ov), Some(tv)) => {
                            variables.insert(
                                vk.clone(),
                                merge_variable_def(&tok_target, bv, ov, tv, state),
                            );
                        }
                        _ => {}
                    }
                }
                out.insert(
                    col_name.clone(),
                    VariableCollection {
                        name,
                        default_mode,
                        modes,
                        variables,
                    },
                );
            }
            _ => {}
        }
    }

    out
}

fn merge_styles(
    base: &BTreeMap<String, SharedStyle>,
    ours: &BTreeMap<String, SharedStyle>,
    theirs: &BTreeMap<String, SharedStyle>,
    state: &mut MergeState,
) -> BTreeMap<String, SharedStyle> {
    let names: BTreeSet<&String> = base
        .keys()
        .chain(ours.keys())
        .chain(theirs.keys())
        .collect();
    let mut out = BTreeMap::new();
    for name in names {
        let target = format!("style:{name}");
        match (base.get(name), ours.get(name), theirs.get(name)) {
            (None, Some(o), None) => {
                state.auto_merged_count += 1;
                out.insert(name.clone(), o.clone());
            }
            (None, None, Some(t)) => {
                state.auto_merged_count += 1;
                out.insert(name.clone(), t.clone());
            }
            (None, Some(o), Some(t)) => {
                if o == t {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        &target,
                        "existence",
                        serde_json::Value::Null,
                        to_normalized_json(o),
                        to_normalized_json(t),
                    );
                }
                out.insert(name.clone(), o.clone());
            }
            (Some(b), Some(o), None) => {
                if o == b {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        &target,
                        "existence",
                        to_normalized_json(b),
                        to_normalized_json(o),
                        serde_json::Value::Null,
                    );
                    out.insert(name.clone(), o.clone());
                }
            }
            (Some(b), None, Some(t)) => {
                if t == b {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        &target,
                        "existence",
                        to_normalized_json(b),
                        serde_json::Value::Null,
                        to_normalized_json(t),
                    );
                }
            }
            (Some(b), Some(o), Some(t)) => {
                out.insert(
                    name.clone(),
                    SharedStyle {
                        name: state.merge_field(&target, "name", &b.name, &o.name, &t.name),
                        kind: state.merge_field(&target, "kind", &b.kind, &o.kind, &t.kind),
                        paints: state
                            .merge_field(&target, "paints", &b.paints, &o.paints, &t.paints),
                        text_style: state.merge_field(
                            &target,
                            "text_style",
                            &b.text_style,
                            &o.text_style,
                            &t.text_style,
                        ),
                        effects: state
                            .merge_field(&target, "effects", &b.effects, &o.effects, &t.effects),
                    },
                );
            }
            _ => {}
        }
    }
    out
}

fn merge_code_connect(
    base: &BTreeMap<String, CodeConnectEntry>,
    ours: &BTreeMap<String, CodeConnectEntry>,
    theirs: &BTreeMap<String, CodeConnectEntry>,
    state: &mut MergeState,
) -> BTreeMap<String, CodeConnectEntry> {
    let keys: BTreeSet<&String> = base
        .keys()
        .chain(ours.keys())
        .chain(theirs.keys())
        .collect();
    let mut out = BTreeMap::new();
    for key in keys {
        let target = format!("code_connect:{key}");
        match (base.get(key), ours.get(key), theirs.get(key)) {
            (None, Some(o), None) => {
                state.auto_merged_count += 1;
                out.insert(key.clone(), o.clone());
            }
            (None, None, Some(t)) => {
                state.auto_merged_count += 1;
                out.insert(key.clone(), t.clone());
            }
            (None, Some(o), Some(t)) => {
                if o == t {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        &target,
                        "existence",
                        serde_json::Value::Null,
                        to_normalized_json(o),
                        to_normalized_json(t),
                    );
                }
                out.insert(key.clone(), o.clone());
            }
            (Some(b), Some(o), None) => {
                if o == b {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        &target,
                        "existence",
                        to_normalized_json(b),
                        to_normalized_json(o),
                        serde_json::Value::Null,
                    );
                    out.insert(key.clone(), o.clone());
                }
            }
            (Some(b), None, Some(t)) => {
                if t == b {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        &target,
                        "existence",
                        to_normalized_json(b),
                        serde_json::Value::Null,
                        to_normalized_json(t),
                    );
                }
            }
            (Some(b), Some(o), Some(t)) => {
                out.insert(
                    key.clone(),
                    CodeConnectEntry {
                        node_id: state
                            .merge_field(&target, "node_id", &b.node_id, &o.node_id, &t.node_id),
                        source: state
                            .merge_field(&target, "source", &b.source, &o.source, &t.source),
                        component_name: state.merge_field(
                            &target,
                            "component_name",
                            &b.component_name,
                            &o.component_name,
                            &t.component_name,
                        ),
                        label: state.merge_field(&target, "label", &b.label, &o.label, &t.label),
                        prop_map: state.merge_btree_map(
                            &target,
                            "prop_map",
                            &b.prop_map,
                            &o.prop_map,
                            &t.prop_map,
                        ),
                    },
                );
            }
            _ => {}
        }
    }
    out
}

fn merge_provenance(
    base: &Option<ProjectProvenance>,
    ours: &Option<ProjectProvenance>,
    theirs: &Option<ProjectProvenance>,
    surviving_node_ids: &BTreeSet<NodeId>,
) -> Option<ProjectProvenance> {
    if ours == theirs {
        return ours.clone();
    }
    if ours == base {
        return theirs.clone();
    }
    if theirs == base {
        return ours.clone();
    }
    match (ours, theirs) {
        (Some(o), Some(t)) => {
            let mut module_files = t.module_files.clone();
            for (k, v) in &o.module_files {
                module_files.insert(k.clone(), v.clone());
            }
            let mut node_sources = BTreeMap::new();
            for (id, span) in &t.node_sources {
                if surviving_node_ids.contains(id) {
                    node_sources.insert(id.clone(), span.clone());
                }
            }
            for (id, span) in &o.node_sources {
                if surviving_node_ids.contains(id) {
                    node_sources.insert(id.clone(), span.clone());
                }
            }
            Some(ProjectProvenance {
                root_manifest: o.root_manifest.clone().or_else(|| t.root_manifest.clone()),
                module_files,
                node_sources,
            })
        }
        (Some(o), None) => Some(o.clone()),
        (None, Some(t)) => Some(t.clone()),
        (None, None) => None,
    }
}

fn collect_paint_token_refs(kind: &PaintKind, prefix: &str, out: &mut Vec<(String, String)>) {
    match kind {
        PaintKind::Solid {
            token_ref: Some(tok),
            ..
        } => {
            out.push((format!("{prefix}.token_ref"), tok.clone()));
        }
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for (idx, stop) in stops.iter().enumerate() {
                if let Some(tok) = &stop.token_ref {
                    out.push((format!("{prefix}.stops[{idx}].token_ref"), tok.clone()));
                }
            }
        }
        _ => {}
    }
}

fn collect_node_token_refs(node: &NodeRecord, out: &mut Vec<(String, String)>) {
    for (field, tok) in &node.variable_bindings.fields {
        out.push((format!("variable_bindings.{field}"), tok.clone()));
    }
    for (idx, fill) in node.fills.iter().enumerate() {
        collect_paint_token_refs(&fill.kind, &format!("fills[{idx}]"), out);
    }
    for (idx, stroke) in node.strokes.iter().enumerate() {
        collect_paint_token_refs(&stroke.paint.kind, &format!("strokes[{idx}]"), out);
    }
    if let Some(text) = &node.text {
        if let Some(tok) = &text.default_style.color_token {
            out.push(("text.default_style.color_token".to_owned(), tok.clone()));
        }
        for (idx, run) in text.runs.iter().enumerate() {
            if let Some(tok) = &run.style.color_token {
                out.push((format!("text.runs[{idx}].style.color_token"), tok.clone()));
            }
        }
    }
    for (idx, ov) in node.instance_overrides.iter().enumerate() {
        if let OverrideValue::Fills(paints) = &ov.value {
            for (pidx, paint) in paints.iter().enumerate() {
                collect_paint_token_refs(
                    &paint.kind,
                    &format!("instance_overrides[{idx}].fills[{pidx}]"),
                    out,
                );
            }
        }
    }
}

fn token_ref_exists_in(collections: &BTreeMap<String, VariableCollection>, raw_ref: &str) -> bool {
    let trimmed = raw_ref.trim();
    if trimmed.is_empty() {
        return false;
    }
    let normalized = trimmed.strip_prefix('$').unwrap_or(trimmed);
    if normalized.is_empty() {
        return false;
    }
    for sep in ['.', '/'] {
        if let Some((col, var)) = normalized.split_once(sep)
            && let Some(collection) = collections.get(col)
            && collection.variables.contains_key(var)
        {
            return true;
        }
    }
    collections
        .values()
        .any(|collection| collection.variables.contains_key(normalized))
}

fn find_token_in_collections(
    collections: &BTreeMap<String, VariableCollection>,
    raw_ref: &str,
) -> Option<(String, String, VariableCollection, VariableDef)> {
    let normalized = raw_ref.trim().strip_prefix('$').unwrap_or(raw_ref.trim());
    for sep in ['.', '/'] {
        if let Some((col_name, var_key)) = normalized.split_once(sep)
            && let Some(col) = collections.get(col_name)
            && let Some(var) = col.variables.get(var_key)
        {
            return Some((
                col_name.to_owned(),
                var_key.to_owned(),
                col.clone(),
                var.clone(),
            ));
        }
    }
    for (col_name, col) in collections {
        if let Some(var) = col.variables.get(normalized) {
            return Some((
                col_name.clone(),
                normalized.to_owned(),
                col.clone(),
                var.clone(),
            ));
        }
    }
    None
}

fn preserve_referenced_deleted_tokens(
    merged_nodes: &BTreeMap<String, MergedNodeEntry>,
    merged_styles: &BTreeMap<String, SharedStyle>,
    merged_collections: &mut BTreeMap<String, VariableCollection>,
    base_cols: &BTreeMap<String, VariableCollection>,
    ours_cols: &BTreeMap<String, VariableCollection>,
    theirs_cols: &BTreeMap<String, VariableCollection>,
    state: &mut MergeState,
) {
    let mut refs = Vec::new();
    for entry in merged_nodes.values() {
        collect_node_token_refs(&entry.record, &mut refs);
    }
    for style in merged_styles.values() {
        for (idx, paint) in style.paints.iter().enumerate() {
            collect_paint_token_refs(&paint.kind, &format!("style.paints[{idx}]"), &mut refs);
        }
        if let Some(ts) = &style.text_style
            && let Some(tok) = &ts.color_token
        {
            refs.push(("style.text_style.color_token".to_owned(), tok.clone()));
        }
    }

    let mut resurrected = BTreeSet::new();
    for (_, raw_ref) in refs {
        if token_ref_exists_in(merged_collections, &raw_ref) {
            continue;
        }
        let found = find_token_in_collections(ours_cols, &raw_ref)
            .or_else(|| find_token_in_collections(theirs_cols, &raw_ref))
            .or_else(|| find_token_in_collections(base_cols, &raw_ref));
        if let Some((col_name, var_key, src_col, src_var)) = found {
            let entry_col = merged_collections
                .entry(col_name.clone())
                .or_insert_with(|| VariableCollection {
                    name: src_col.name.clone(),
                    default_mode: src_col.default_mode.clone(),
                    modes: src_col.modes.clone(),
                    variables: BTreeMap::new(),
                });
            entry_col.variables.insert(var_key.clone(), src_var);
            let tok_target = format!("token:{col_name}.{var_key}");
            if resurrected.insert(tok_target.clone()) {
                let b_val = base_cols
                    .get(&col_name)
                    .and_then(|c| c.variables.get(&var_key));
                let o_val = ours_cols
                    .get(&col_name)
                    .and_then(|c| c.variables.get(&var_key));
                let t_val = theirs_cols
                    .get(&col_name)
                    .and_then(|c| c.variables.get(&var_key));
                state.push_conflict(
                    tok_target,
                    "existence",
                    opt_json(b_val),
                    opt_json(o_val),
                    opt_json(t_val),
                );
            }
        }
    }
}

pub fn merge_scenes(
    base: &AkDesignDocument,
    ours: &AkDesignDocument,
    theirs: &AkDesignDocument,
) -> DesignResult<MergeResult> {
    let mut base_n = base.clone();
    base_n.normalize();
    let mut ours_n = ours.clone();
    ours_n.normalize();
    let mut theirs_n = theirs.clone();
    theirs_n.normalize();

    let mut state = MergeState::default();

    let doc_name = state.merge_field(
        "document",
        "name",
        &base_n.name,
        &ours_n.name,
        &theirs_n.name,
    );
    let doc_version = state.merge_field(
        "document",
        "version",
        &base_n.version,
        &ours_n.version,
        &theirs_n.version,
    );
    let doc_color_profile = state.merge_field(
        "document",
        "color_profile",
        &base_n.color_profile,
        &ours_n.color_profile,
        &theirs_n.color_profile,
    );

    let base_idx = MergeDocIndex::build(&base_n);
    let ours_idx = MergeDocIndex::build(&ours_n);
    let theirs_idx = MergeDocIndex::build(&theirs_n);

    let all_node_keys: BTreeSet<String> = base_idx
        .by_key
        .keys()
        .chain(ours_idx.by_key.keys())
        .chain(theirs_idx.by_key.keys())
        .cloned()
        .collect();

    let mut used_output_ids = BTreeSet::new();
    let mut key_to_output_id = BTreeMap::new();
    for key in &all_node_keys {
        let preferred = ours_idx
            .by_key
            .get(key)
            .or_else(|| theirs_idx.by_key.get(key))
            .or_else(|| base_idx.by_key.get(key))
            .map(|n| n.id.clone())
            .unwrap_or_else(|| NodeId::new(key.clone()));
        let chosen = if used_output_ids.insert(preferred.clone()) {
            preferred
        } else {
            let fallback = NodeId::new(key.clone());
            used_output_ids.insert(fallback.clone());
            fallback
        };
        key_to_output_id.insert(key.clone(), chosen);
    }

    let mut merged_nodes: BTreeMap<String, MergedNodeEntry> = BTreeMap::new();
    let mut existence_conflicts = BTreeSet::new();

    for key in &all_node_keys {
        let b = base_idx.by_key.get(key).copied();
        let o = ours_idx.by_key.get(key).copied();
        let t = theirs_idx.by_key.get(key).copied();
        let out_id = key_to_output_id[key].clone();

        match (b, o, t) {
            (None, Some(on), None) => {
                state.auto_merged_count += 1;
                let op = ours_idx.parent_ref(on);
                merged_nodes.insert(
                    key.clone(),
                    MergedNodeEntry {
                        record: clone_node_for_output(&ours_idx, on, out_id, &key_to_output_id),
                        parent: op.clone(),
                        parent_from_theirs: false,
                        base_parent: None,
                        ours_parent: Some(op),
                        theirs_parent: None,
                    },
                );
            }
            (None, None, Some(tn)) => {
                state.auto_merged_count += 1;
                let tp = theirs_idx.parent_ref(tn);
                merged_nodes.insert(
                    key.clone(),
                    MergedNodeEntry {
                        record: clone_node_for_output(&theirs_idx, tn, out_id, &key_to_output_id),
                        parent: tp.clone(),
                        parent_from_theirs: true,
                        base_parent: None,
                        ours_parent: None,
                        theirs_parent: Some(tp),
                    },
                );
            }
            (None, Some(on), Some(tn)) => {
                if node_semantically_equal(&ours_idx, on, &theirs_idx, tn) {
                    state.auto_merged_count += 1;
                } else {
                    existence_conflicts.insert(key.clone());
                    state.push_conflict(
                        key.clone(),
                        "existence",
                        serde_json::Value::Null,
                        node_summary_json(on),
                        node_summary_json(tn),
                    );
                }
                let op = ours_idx.parent_ref(on);
                let tp = theirs_idx.parent_ref(tn);
                merged_nodes.insert(
                    key.clone(),
                    MergedNodeEntry {
                        record: clone_node_for_output(&ours_idx, on, out_id, &key_to_output_id),
                        parent: op.clone(),
                        parent_from_theirs: false,
                        base_parent: None,
                        ours_parent: Some(op),
                        theirs_parent: Some(tp),
                    },
                );
            }
            (Some(bn), Some(on), None) => {
                if node_semantically_equal(&base_idx, bn, &ours_idx, on) {
                    state.auto_merged_count += 1;
                } else {
                    existence_conflicts.insert(key.clone());
                    state.push_conflict(
                        key.clone(),
                        "existence",
                        node_summary_json(bn),
                        node_summary_json(on),
                        serde_json::Value::Null,
                    );
                    let bp = base_idx.parent_ref(bn);
                    let op = ours_idx.parent_ref(on);
                    merged_nodes.insert(
                        key.clone(),
                        MergedNodeEntry {
                            record: clone_node_for_output(&ours_idx, on, out_id, &key_to_output_id),
                            parent: op.clone(),
                            parent_from_theirs: false,
                            base_parent: Some(bp),
                            ours_parent: Some(op),
                            theirs_parent: None,
                        },
                    );
                }
            }
            (Some(bn), None, Some(tn)) => {
                if node_semantically_equal(&base_idx, bn, &theirs_idx, tn) {
                    state.auto_merged_count += 1;
                } else {
                    existence_conflicts.insert(key.clone());
                    state.push_conflict(
                        key.clone(),
                        "existence",
                        node_summary_json(bn),
                        serde_json::Value::Null,
                        node_summary_json(tn),
                    );
                }
            }
            (Some(bn), Some(on), Some(tn)) => {
                let entry = merge_three_nodes(
                    key,
                    bn,
                    on,
                    tn,
                    &base_idx,
                    &ours_idx,
                    &theirs_idx,
                    &key_to_output_id,
                    &mut state,
                );
                merged_nodes.insert(key.clone(), entry);
            }
            _ => {}
        }
    }

    // Resurrect deleted ancestor/component nodes still required by surviving descendants or instances.
    loop {
        let mut needed: BTreeSet<String> = BTreeSet::new();
        for entry in merged_nodes.values() {
            if let ParentRef::Node(p_key) = &entry.parent
                && !merged_nodes.contains_key(p_key)
                && (ours_idx.by_key.contains_key(p_key)
                    || theirs_idx.by_key.contains_key(p_key)
                    || base_idx.by_key.contains_key(p_key))
            {
                needed.insert(p_key.clone());
            }
            if entry.record.kind == NodeKind::Instance
                && let Some(cid) = &entry.record.component_id
                && let Some(comp_key) = key_to_output_id
                    .iter()
                    .find_map(|(k, id)| (id == cid).then(|| k.clone()))
                && !merged_nodes.contains_key(&comp_key)
                && (ours_idx.by_key.contains_key(&comp_key)
                    || theirs_idx.by_key.contains_key(&comp_key)
                    || base_idx.by_key.contains_key(&comp_key))
            {
                needed.insert(comp_key);
            }
        }
        if needed.is_empty() {
            break;
        }
        for dep_key in needed {
            let (src_idx, src_node) = if let Some(n) = ours_idx.by_key.get(&dep_key) {
                (&ours_idx, *n)
            } else if let Some(n) = theirs_idx.by_key.get(&dep_key) {
                (&theirs_idx, *n)
            } else if let Some(n) = base_idx.by_key.get(&dep_key) {
                (&base_idx, *n)
            } else {
                continue;
            };
            let out_id = key_to_output_id[&dep_key].clone();
            let p_ref = src_idx.parent_ref(src_node);
            merged_nodes.insert(
                dep_key.clone(),
                MergedNodeEntry {
                    record: clone_node_for_output(src_idx, src_node, out_id, &key_to_output_id),
                    parent: p_ref.clone(),
                    parent_from_theirs: false,
                    base_parent: base_idx
                        .by_key
                        .get(&dep_key)
                        .map(|n| base_idx.parent_ref(n)),
                    ours_parent: ours_idx
                        .by_key
                        .get(&dep_key)
                        .map(|n| ours_idx.parent_ref(n)),
                    theirs_parent: theirs_idx
                        .by_key
                        .get(&dep_key)
                        .map(|n| theirs_idx.parent_ref(n)),
                },
            );
            if existence_conflicts.insert(dep_key.clone()) {
                state.push_conflict(
                    dep_key.clone(),
                    "existence",
                    base_idx
                        .by_key
                        .get(&dep_key)
                        .map_or(serde_json::Value::Null, |n| node_summary_json(n)),
                    ours_idx
                        .by_key
                        .get(&dep_key)
                        .map_or(serde_json::Value::Null, |n| node_summary_json(n)),
                    theirs_idx
                        .by_key
                        .get(&dep_key)
                        .map_or(serde_json::Value::Null, |n| node_summary_json(n)),
                );
            }
        }
    }

    break_reparent_cycles(&mut merged_nodes, &mut state);

    let order_keys: BTreeMap<String, String> = merged_nodes
        .iter()
        .map(|(k, e)| (k.clone(), e.record.order_key.clone()))
        .collect();

    let mut roots_by_page: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut children_by_parent: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (key, entry) in &merged_nodes {
        match &entry.parent {
            ParentRef::Node(p_key) => {
                children_by_parent
                    .entry(p_key.clone())
                    .or_default()
                    .insert(key.clone());
            }
            ParentRef::Page { page_id, .. } => {
                roots_by_page
                    .entry(page_id.as_str().to_owned())
                    .or_default()
                    .insert(key.clone());
            }
            ParentRef::None => {}
        }
    }

    let base_pages: BTreeMap<&str, &PageMeta> =
        base_n.pages.iter().map(|p| (p.id.as_str(), p)).collect();
    let ours_pages: BTreeMap<&str, &PageMeta> =
        ours_n.pages.iter().map(|p| (p.id.as_str(), p)).collect();
    let theirs_pages: BTreeMap<&str, &PageMeta> =
        theirs_n.pages.iter().map(|p| (p.id.as_str(), p)).collect();
    let all_page_ids: BTreeSet<&str> = base_pages
        .keys()
        .chain(ours_pages.keys())
        .chain(theirs_pages.keys())
        .copied()
        .collect();

    let mut merged_page_map: BTreeMap<String, PageMeta> = BTreeMap::new();
    for page_id in all_page_ids {
        let target = format!("page:{page_id}");
        let has_surviving_roots = roots_by_page
            .get(page_id)
            .is_some_and(|roots| !roots.is_empty());
        let bp = base_pages.get(page_id).copied();
        let op = ours_pages.get(page_id).copied();
        let tp = theirs_pages.get(page_id).copied();

        let page_meta = match (bp, op, tp) {
            (None, Some(o), None) => {
                state.auto_merged_count += 1;
                Some(o.clone())
            }
            (None, None, Some(t)) => {
                state.auto_merged_count += 1;
                Some(t.clone())
            }
            (None, Some(o), Some(t)) => {
                if o == t {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        &target,
                        "existence",
                        serde_json::Value::Null,
                        to_normalized_json(o),
                        to_normalized_json(t),
                    );
                }
                Some(o.clone())
            }
            (Some(b), Some(o), None) => {
                if o == b && !has_surviving_roots {
                    state.auto_merged_count += 1;
                    None
                } else {
                    state.push_conflict(
                        &target,
                        "existence",
                        to_normalized_json(b),
                        to_normalized_json(o),
                        serde_json::Value::Null,
                    );
                    Some(o.clone())
                }
            }
            (Some(b), None, Some(t)) => {
                if t == b && !has_surviving_roots {
                    state.auto_merged_count += 1;
                    None
                } else {
                    state.push_conflict(
                        &target,
                        "existence",
                        to_normalized_json(b),
                        serde_json::Value::Null,
                        to_normalized_json(t),
                    );
                    has_surviving_roots.then(|| t.clone())
                }
            }
            (Some(b), Some(o), Some(t)) => Some(PageMeta {
                id: o.id.clone(),
                name: state.merge_field(&target, "name", &b.name, &o.name, &t.name),
                background: state.merge_field(
                    &target,
                    "background",
                    &b.background,
                    &o.background,
                    &t.background,
                ),
                root_children: Vec::new(),
            }),
            _ => None,
        };

        if let Some(mut page) = page_meta {
            let surviving_roots = roots_by_page.remove(page_id).unwrap_or_default();
            let b_roots: Vec<String> = bp
                .map(|p| {
                    p.root_children
                        .iter()
                        .map(|id| base_idx.resolve_node_key(id))
                        .collect()
                })
                .unwrap_or_default();
            let o_roots: Vec<String> = op
                .map(|p| {
                    p.root_children
                        .iter()
                        .map(|id| ours_idx.resolve_node_key(id))
                        .collect()
                })
                .unwrap_or_default();
            let t_roots: Vec<String> = tp
                .map(|p| {
                    p.root_children
                        .iter()
                        .map(|id| theirs_idx.resolve_node_key(id))
                        .collect()
                })
                .unwrap_or_default();
            let ordered_roots = state.merge_ordered_ids(
                &target,
                "root_children",
                &b_roots,
                &o_roots,
                &t_roots,
                &surviving_roots,
                &order_keys,
            );
            page.root_children = ordered_roots
                .into_iter()
                .filter_map(|k| key_to_output_id.get(&k).cloned())
                .collect();
            merged_page_map.insert(page_id.to_owned(), page);
        }
    }

    let surviving_page_ids: BTreeSet<String> = merged_page_map.keys().cloned().collect();
    let b_page_order: Vec<String> = base_n
        .pages
        .iter()
        .map(|p| p.id.as_str().to_owned())
        .collect();
    let o_page_order: Vec<String> = ours_n
        .pages
        .iter()
        .map(|p| p.id.as_str().to_owned())
        .collect();
    let t_page_order: Vec<String> = theirs_n
        .pages
        .iter()
        .map(|p| p.id.as_str().to_owned())
        .collect();
    let empty_order_keys = BTreeMap::new();
    let ordered_page_ids = state.merge_ordered_ids(
        "document",
        "pages",
        &b_page_order,
        &o_page_order,
        &t_page_order,
        &surviving_page_ids,
        &empty_order_keys,
    );
    let pages: Vec<PageMeta> = ordered_page_ids
        .into_iter()
        .filter_map(|id| merged_page_map.remove(&id))
        .collect();

    let empty_children = BTreeSet::new();
    for (key, entry) in &mut merged_nodes {
        entry.record.parent = match &entry.parent {
            ParentRef::Node(p_key) => Some(
                key_to_output_id
                    .get(p_key)
                    .cloned()
                    .unwrap_or_else(|| NodeId::new(p_key.clone())),
            ),
            ParentRef::Page {
                page_id,
                explicit_parent,
            } => explicit_parent.then(|| page_id.clone()),
            ParentRef::None => None,
        };
        let surviving_children = children_by_parent.get(key).unwrap_or(&empty_children);
        let b_children = base_idx
            .by_key
            .get(key)
            .map(|n| base_idx.resolved_children_keys(n))
            .unwrap_or_default();
        let o_children = ours_idx
            .by_key
            .get(key)
            .map(|n| ours_idx.resolved_children_keys(n))
            .unwrap_or_default();
        let t_children = theirs_idx
            .by_key
            .get(key)
            .map(|n| theirs_idx.resolved_children_keys(n))
            .unwrap_or_default();
        let ordered_children = state.merge_ordered_ids(
            key,
            "children",
            &b_children,
            &o_children,
            &t_children,
            surviving_children,
            &order_keys,
        );
        entry.record.children = ordered_children
            .into_iter()
            .filter_map(|k| key_to_output_id.get(&k).cloned())
            .collect();
    }

    let mut collections = merge_collections(
        &base_n.collections,
        &ours_n.collections,
        &theirs_n.collections,
        &mut state,
    );
    let styles = merge_styles(&base_n.styles, &ours_n.styles, &theirs_n.styles, &mut state);
    let code_connect = merge_code_connect(
        &base_n.code_connect,
        &ours_n.code_connect,
        &theirs_n.code_connect,
        &mut state,
    );

    preserve_referenced_deleted_tokens(
        &merged_nodes,
        &styles,
        &mut collections,
        &base_n.collections,
        &ours_n.collections,
        &theirs_n.collections,
        &mut state,
    );

    let nodes: BTreeMap<NodeId, NodeRecord> = merged_nodes
        .into_values()
        .map(|entry| (entry.record.id.clone(), entry.record))
        .collect();
    let surviving_node_ids: BTreeSet<NodeId> = nodes.keys().cloned().collect();

    let preserved = if ours_n == base_n {
        theirs_n.preserved.clone()
    } else if theirs_n == base_n || ours_n == theirs_n {
        ours_n.preserved.clone()
    } else {
        None
    };

    let provenance = merge_provenance(
        &base_n.provenance,
        &ours_n.provenance,
        &theirs_n.provenance,
        &surviving_node_ids,
    );

    let mut document = AkDesignDocument {
        name: doc_name,
        version: doc_version,
        color_profile: doc_color_profile,
        pages,
        nodes,
        collections,
        styles,
        code_connect,
        preserved,
        provenance,
    };
    document.normalize();

    validate_document_invariants(&document)?;

    state.conflicts.sort_by(|a, b| {
        a.node_id
            .cmp(&b.node_id)
            .then_with(|| a.property.cmp(&b.property))
    });

    Ok(MergeResult {
        document,
        conflicts: state.conflicts,
        auto_merged_count: state.auto_merged_count,
    })
}

fn check_parent_cycles(doc: &AkDesignDocument) -> DesignResult<()> {
    let mut visited: BTreeMap<&NodeId, u8> = BTreeMap::new();
    for start in doc.nodes.keys() {
        if visited.get(start).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut path = Vec::new();
        let mut cur = Some(start);
        while let Some(id) = cur {
            match visited.get(id).copied().unwrap_or(0) {
                1 => {
                    return Err(DesignError::Validation(format!(
                        "cycle detected in node parentage involving `{id}`"
                    )));
                }
                2 => break,
                _ => {
                    visited.insert(id, 1);
                    path.push(id);
                    cur = doc
                        .nodes
                        .get(id)
                        .and_then(|n| n.parent.as_ref())
                        .filter(|pid| doc.nodes.contains_key(*pid));
                }
            }
        }
        for id in path {
            visited.insert(id, 2);
        }
    }
    Ok(())
}

fn check_children_cycles(doc: &AkDesignDocument) -> DesignResult<()> {
    let mut visited: BTreeMap<&NodeId, u8> = BTreeMap::new();
    for start in doc.nodes.keys() {
        if visited.get(start).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut stack: Vec<(&NodeId, usize)> = vec![(start, 0)];
        visited.insert(start, 1);
        while let Some(&(node_id, next_idx)) = stack.last() {
            let children = doc
                .nodes
                .get(node_id)
                .map_or(&[][..], |n| n.children.as_slice());
            if next_idx >= children.len() {
                visited.insert(node_id, 2);
                stack.pop();
                continue;
            }
            if let Some(top) = stack.last_mut() {
                top.1 += 1;
            }
            let child_id = &children[next_idx];
            if doc.nodes.contains_key(child_id) {
                match visited.get(child_id).copied().unwrap_or(0) {
                    1 => {
                        return Err(DesignError::Validation(format!(
                            "cycle detected in node children involving `{child_id}`"
                        )));
                    }
                    0 => {
                        visited.insert(child_id, 1);
                        stack.push((child_id, 0));
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

pub fn validate_document_invariants(doc: &AkDesignDocument) -> DesignResult<()> {
    let mut seen_source_ids: BTreeSet<&str> = BTreeSet::new();
    for (map_key, node) in &doc.nodes {
        if map_key != &node.id {
            return Err(DesignError::Validation(format!(
                "node map key `{map_key}` does not match record id `{}`",
                node.id
            )));
        }
        if node.id.as_str().is_empty() {
            return Err(DesignError::Validation(
                "node has an empty NodeId".to_owned(),
            ));
        }
        if let Some(source_id) = &node.source_id
            && !seen_source_ids.insert(source_id.as_str())
        {
            return Err(DesignError::Validation(format!(
                "duplicate SourceId `{source_id}` across multiple nodes"
            )));
        }
    }

    let mut page_by_id: BTreeMap<&NodeId, &PageMeta> = BTreeMap::new();
    for page in &doc.pages {
        if page.id.as_str().is_empty() {
            return Err(DesignError::Validation(
                "page has an empty PageMeta id".to_owned(),
            ));
        }
        if page_by_id.insert(&page.id, page).is_some() {
            return Err(DesignError::Validation(format!(
                "duplicate PageMeta id `{}`",
                page.id
            )));
        }
    }

    check_parent_cycles(doc)?;
    check_children_cycles(doc)?;

    for node in doc.nodes.values() {
        if let Some(pid) = &node.parent {
            if let Some(parent_node) = doc.nodes.get(pid) {
                if !parent_node.children.contains(&node.id) {
                    return Err(DesignError::Validation(format!(
                        "node `{}` references parent `{pid}` which does not list it in children",
                        node.id
                    )));
                }
            } else if let Some(page) = page_by_id.get(pid) {
                if !page.root_children.contains(&node.id) {
                    return Err(DesignError::Validation(format!(
                        "node `{}` references page `{pid}` which does not list it in root_children",
                        node.id
                    )));
                }
            } else {
                return Err(DesignError::Validation(format!(
                    "node `{}` references missing parent `{pid}`",
                    node.id
                )));
            }
        }

        let mut seen_children: BTreeSet<&NodeId> = BTreeSet::new();
        for child_id in &node.children {
            if !seen_children.insert(child_id) {
                return Err(DesignError::Validation(format!(
                    "node `{}` contains duplicate child `{child_id}`",
                    node.id
                )));
            }
            let Some(child) = doc.nodes.get(child_id) else {
                return Err(DesignError::Validation(format!(
                    "node `{}` lists missing child `{child_id}`",
                    node.id
                )));
            };
            if child.parent.as_ref() != Some(&node.id) {
                return Err(DesignError::Validation(format!(
                    "child `{child_id}` of `{}` has mismatched parent `{:?}`",
                    node.id, child.parent
                )));
            }
        }
    }

    let mut seen_global_roots: BTreeSet<&NodeId> = BTreeSet::new();
    for page in &doc.pages {
        let mut seen_page_roots: BTreeSet<&NodeId> = BTreeSet::new();
        for root_id in &page.root_children {
            if !seen_page_roots.insert(root_id) {
                return Err(DesignError::Validation(format!(
                    "page `{}` contains duplicate root child `{root_id}`",
                    page.id
                )));
            }
            if !seen_global_roots.insert(root_id) {
                return Err(DesignError::Validation(format!(
                    "node `{root_id}` appears in root_children of multiple pages"
                )));
            }
            let Some(root_node) = doc.nodes.get(root_id) else {
                return Err(DesignError::Validation(format!(
                    "page `{}` lists missing root child `{root_id}`",
                    page.id
                )));
            };
            if !root_node.parent.as_ref().is_none_or(|pid| pid == &page.id) {
                return Err(DesignError::Validation(format!(
                    "root child `{root_id}` of page `{}` has invalid parent `{:?}`",
                    page.id, root_node.parent
                )));
            }
        }
    }

    for node in doc.nodes.values() {
        if let Some(comp_id) = &node.component_id {
            if comp_id == &node.id {
                return Err(DesignError::Validation(format!(
                    "node `{}` cannot reference itself as component_id",
                    node.id
                )));
            }
            let Some(target) = doc.nodes.get(comp_id) else {
                return Err(DesignError::Validation(format!(
                    "node `{}` references missing component_id `{comp_id}`",
                    node.id
                )));
            };
            if node.kind == NodeKind::Instance
                && !matches!(target.kind, NodeKind::Component | NodeKind::ComponentSet)
            {
                return Err(DesignError::Validation(format!(
                    "instance `{}` references node `{comp_id}` of kind `{:?}` instead of Component or ComponentSet",
                    node.id, target.kind
                )));
            }
        }
    }

    for node in doc.nodes.values() {
        let mut token_refs = Vec::new();
        collect_node_token_refs(node, &mut token_refs);
        for (prop, raw_ref) in token_refs {
            if !token_ref_exists_in(&doc.collections, &raw_ref) {
                return Err(DesignError::Validation(format!(
                    "node `{}` property `{prop}` references missing token `{raw_ref}`",
                    node.id
                )));
            }
        }
    }

    for (style_name, style) in &doc.styles {
        let mut style_refs = Vec::new();
        for (idx, paint) in style.paints.iter().enumerate() {
            collect_paint_token_refs(&paint.kind, &format!("paints[{idx}]"), &mut style_refs);
        }
        if let Some(ts) = &style.text_style
            && let Some(tok) = &ts.color_token
        {
            style_refs.push(("text_style.color_token".to_owned(), tok.clone()));
        }
        for (prop, raw_ref) in style_refs {
            if !token_ref_exists_in(&doc.collections, &raw_ref) {
                return Err(DesignError::Validation(format!(
                    "style `{style_name}` property `{prop}` references missing token `{raw_ref}`"
                )));
            }
        }
    }

    for (col_name, col) in &doc.collections {
        for (var_key, var_def) in &col.variables {
            for (mode, val) in &var_def.values_by_mode {
                if let VariableValue::Alias { collection, name } = val {
                    let exists = doc
                        .collections
                        .get(collection)
                        .is_some_and(|target_col| target_col.variables.contains_key(name));
                    if !exists {
                        return Err(DesignError::Validation(format!(
                            "token `{col_name}.{var_key}` mode `{mode}` aliases missing token `{collection}.{name}`"
                        )));
                    }
                }
            }
        }
    }

    for node in doc.nodes.values() {
        if node.order_key.chars().any(char::is_control) {
            return Err(DesignError::Validation(format!(
                "node `{}` has invalid control characters in order_key",
                node.id
            )));
        }
    }

    Ok(())
}
