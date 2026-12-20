use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;

use serde::{Deserialize, Serialize};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CodeConnectEntry, DocumentColorProfile, InstanceOverride, NodeId, NodeKind,
    NodeRecord, OverrideValue, PageMeta, PaintKind, PluginDataRecord, PreservedFigData,
    ProjectProvenance, SharedStyle, VariableBindings, VariableCollection, VariableDef,
    VariableMode, VariableValue, WireGuid, normalize_f32, normalize_json_value,
};
use crate::limits::{MAX_EXPANDED_INSTANCES, MAX_INSTANCE_DEPTH};
use crate::scene::tree::SLOT_ANCHOR_OVERRIDE_PREFIX;
use crate::scene::{generate_order_keys, is_valid_order_key, mint_wire_guid, order_key_between};
use crate::vcs::semantic_diff::{collect_ambiguous_source_ids, disambiguated_node_key};
use crate::vcs::{MergeEntityKey, node_summary_json, to_normalized_json};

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
    Node(MergeEntityKey),
    Page {
        page_id: NodeId,
        explicit_parent: bool,
    },
    None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LogicalParent {
    Node(MergeEntityKey),
    Page(NodeId),
    None,
}

impl ParentRef {
    fn logical(&self) -> LogicalParent {
        match self {
            Self::Node(k) => LogicalParent::Node(k.clone()),
            Self::Page { page_id, .. } => LogicalParent::Page(page_id.clone()),
            Self::None => LogicalParent::None,
        }
    }

    fn as_json(&self) -> serde_json::Value {
        match self {
            Self::Node(k) => serde_json::Value::String(k.to_string()),
            Self::Page { page_id, .. } => {
                serde_json::Value::String(format!("page:{}", page_id.as_str()))
            }
            Self::None => serde_json::Value::Null,
        }
    }
}

struct MergeDocIndex<'a> {
    doc: &'a AkDesignDocument,
    by_key: BTreeMap<MergeEntityKey, &'a NodeRecord>,
    key_of_id: BTreeMap<&'a NodeId, MergeEntityKey>,
    page_ids: BTreeSet<&'a NodeId>,
    page_of_root: BTreeMap<&'a NodeId, NodeId>,
}

impl<'a> MergeDocIndex<'a> {
    fn build(doc: &'a AkDesignDocument, ambiguous_source_ids: &BTreeSet<&str>) -> Self {
        let mut by_key = BTreeMap::new();
        let mut key_of_id = BTreeMap::new();
        for (id, node) in &doc.nodes {
            let key = disambiguated_node_key(id, node, ambiguous_source_ids);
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

    fn resolve_node_key(&self, id: &NodeId) -> MergeEntityKey {
        self.key_of_id
            .get(id)
            .cloned()
            .unwrap_or_else(|| MergeEntityKey::RawNode(id.clone()))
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
                ParentRef::Node(MergeEntityKey::RawNode(pid.clone()))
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

    fn resolved_children_keys(&self, node: &NodeRecord) -> Vec<MergeEntityKey> {
        node.children
            .iter()
            .map(|c| self.resolve_node_key(c))
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntityOrigin {
    Ours,
    Theirs,
    Base,
    Merged,
}

struct MergedNodeEntry {
    record: NodeRecord,
    parent: ParentRef,
    parent_from_theirs: bool,
    base_parent: Option<ParentRef>,
    ours_parent: Option<ParentRef>,
    theirs_parent: Option<ParentRef>,
    origin: EntityOrigin,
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
    fn merge_ordered_ids<K: Clone + Ord + Display>(
        &mut self,
        owner_label: &str,
        property: &str,
        base: &[K],
        ours: &[K],
        theirs: &[K],
        surviving: &BTreeSet<K>,
        order_keys: &BTreeMap<K, String>,
    ) -> Vec<K> {
        let b_filt = filter_dedup(base, surviving);
        let o_filt = filter_dedup(ours, surviving);
        let t_filt = filter_dedup(theirs, surviving);

        let b_set: BTreeSet<&K> = b_filt.iter().collect();
        let o_common: Vec<K> = o_filt
            .iter()
            .filter(|id| b_set.contains(id))
            .cloned()
            .collect();
        let t_common: Vec<K> = t_filt
            .iter()
            .filter(|id| b_set.contains(id))
            .cloned()
            .collect();

        let backbone: Vec<K> = if o_common == t_common {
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
        } else if let Some(merged_common) = merge_common_order(&b_filt, &o_common, &t_common) {
            self.auto_merged_count += 1;
            merged_common
        } else {
            let b_labels: Vec<String> = b_filt.iter().map(ToString::to_string).collect();
            let o_labels: Vec<String> = o_common.iter().map(ToString::to_string).collect();
            let t_labels: Vec<String> = t_common.iter().map(ToString::to_string).collect();
            self.push_conflict(
                owner_label,
                property,
                to_normalized_json(&b_labels),
                to_normalized_json(&o_labels),
                to_normalized_json(&t_labels),
            );
            o_common
        };

        let backbone_set: BTreeSet<&K> = backbone.iter().collect();
        let mut ours_slots: BTreeMap<Option<K>, Vec<K>> = BTreeMap::new();
        let mut theirs_slots: BTreeMap<Option<K>, Vec<K>> = BTreeMap::new();
        let mut ours_inserted: BTreeSet<K> = BTreeSet::new();

        let mut anchor: Option<K> = None;
        for item in &o_filt {
            if backbone_set.contains(&item) {
                anchor = Some(item.clone());
            } else if ours_inserted.insert(item.clone()) {
                ours_slots
                    .entry(anchor.clone())
                    .or_default()
                    .push(item.clone());
            }
        }

        let mut anchor: Option<K> = None;
        for item in &t_filt {
            if backbone_set.contains(&item) {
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

        let mut remaining: Vec<K> = surviving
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

const MAX_CONSTRAINT_ORDER_MERGE_LEN: usize = 8_192;

fn merge_common_order<K: Clone + Ord>(base: &[K], ours: &[K], theirs: &[K]) -> Option<Vec<K>> {
    let n = base.len();
    if !(2..=MAX_CONSTRAINT_ORDER_MERGE_LEN).contains(&n) || ours.len() != n || theirs.len() != n {
        return None;
    }

    let base_pos: BTreeMap<&K, usize> = base.iter().enumerate().map(|(i, k)| (k, i)).collect();
    if base_pos.len() != n {
        return None;
    }

    let mut pos_o = vec![usize::MAX; n];
    for (idx, item) in ours.iter().enumerate() {
        let &b_idx = base_pos.get(item)?;
        if pos_o[b_idx] != usize::MAX {
            return None;
        }
        pos_o[b_idx] = idx;
    }

    let mut pos_t = vec![usize::MAX; n];
    for (idx, item) in theirs.iter().enumerate() {
        let &b_idx = base_pos.get(item)?;
        if pos_t[b_idx] != usize::MAX {
            return None;
        }
        pos_t[b_idx] = idx;
    }

    // Complete tournament over base pairs: an edge flips iff either branch inverted it.
    let mut in_deg = vec![0usize; n];
    for i in 0..n {
        let oi = pos_o[i];
        let ti = pos_t[i];
        for j in (i + 1)..n {
            if oi < pos_o[j] && ti < pos_t[j] {
                in_deg[j] += 1;
            } else {
                in_deg[i] += 1;
            }
        }
    }

    // A tournament is acyclic iff its in-degrees form a permutation of 0..n.
    let mut ordered = vec![usize::MAX; n];
    for (b_idx, &deg) in in_deg.iter().enumerate() {
        if deg >= n || ordered[deg] != usize::MAX {
            return None;
        }
        ordered[deg] = b_idx;
    }

    Some(
        ordered
            .into_iter()
            .map(|b_idx| base[b_idx].clone())
            .collect(),
    )
}

fn filter_dedup<K: Clone + Ord>(items: &[K], allowed: &BTreeSet<K>) -> Vec<K> {
    let mut seen: BTreeSet<&K> = BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        if allowed.contains(item) && seen.insert(item) {
            out.push(item.clone());
        }
    }
    out
}

fn sort_key_for<'a, K: Ord>(id: &'a K, order_keys: &'a BTreeMap<K, String>) -> (&'a str, &'a K) {
    let ok = order_keys.get(id).map_or("", String::as_str);
    (ok, id)
}

// Two-pointer merge preserves intra-side insertion order while keeping cross-side interleaving symmetric and deterministic.
fn emit_merged_slot<K: Clone + Ord>(
    ours: Vec<K>,
    theirs: Vec<K>,
    order_keys: &BTreeMap<K, String>,
    result: &mut Vec<K>,
    emitted: &mut BTreeSet<K>,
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
        && a.source_id == b.source_id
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

fn remap_id_str(raw: &str, remap: &BTreeMap<NodeId, NodeId>) -> String {
    if remap.is_empty() {
        return raw.to_owned();
    }
    remap
        .get(&NodeId::new(raw))
        .map_or_else(|| raw.to_owned(), |id| id.as_str().to_owned())
}

fn remap_single_segment_in_subtree(
    doc: &AkDesignDocument,
    comp: &NodeRecord,
    seg: &str,
    outer_overrides: &[InstanceOverride],
    remap: &BTreeMap<NodeId, NodeId>,
) -> Option<String> {
    let mut stack: Vec<(&NodeId, Vec<InstanceOverride>)> = comp
        .children
        .iter()
        .map(|cid| (cid, outer_overrides.to_vec()))
        .collect();
    let mut visited: BTreeSet<&NodeId> = BTreeSet::new();
    let mut matched_id: Option<&NodeId> = None;

    while let Some((nid, cur_outer)) = stack.pop() {
        if !visited.insert(nid) {
            continue;
        }
        let Some(node) = doc.nodes.get(nid) else {
            continue;
        };
        let matches_non_id = node.source_id.as_ref().is_some_and(|s| s.as_str() == seg)
            || (!node.name.is_empty() && node.name == seg);
        if matches_non_id {
            return None;
        }
        if node.id.as_str() == seg {
            matched_id = Some(&node.id);
        }
        let child_outer = scope_overrides_for_child(node, &cur_outer);
        for child_id in &node.children {
            stack.push((child_id, child_outer.clone()));
        }
        if node.kind == NodeKind::Instance
            && let Some(sub_comp) = resolve_instance_target_component(doc, node, &child_outer)
        {
            let mut combined = node.instance_overrides.clone();
            combined.extend(child_outer);
            for child_id in &sub_comp.children {
                stack.push((child_id, combined.clone()));
            }
        }
    }

    matched_id.and_then(|id| remap.get(id).map(|m| m.as_str().to_owned()))
}

fn remap_instance_overrides_for_instance(
    doc: &AkDesignDocument,
    inst: &NodeRecord,
    remap: &BTreeMap<NodeId, NodeId>,
) -> Vec<InstanceOverride> {
    if remap.is_empty() || inst.instance_overrides.is_empty() || inst.kind != NodeKind::Instance {
        return inst.instance_overrides.clone();
    }
    let Some(comp_id) = &inst.component_id else {
        return inst.instance_overrides.clone();
    };
    let Some(target_comp_or_set) = doc.nodes.get(comp_id) else {
        return inst.instance_overrides.clone();
    };
    let Some(selected_comp) = resolve_instance_target_component(doc, inst, &[]) else {
        return inst.instance_overrides.clone();
    };

    inst.instance_overrides
        .iter()
        .map(|ov| {
            if ov.target_path.is_empty() {
                return ov.clone();
            }
            if matches!(ov.value, OverrideValue::Property(_))
                && is_valid_component_property_target(doc, target_comp_or_set, &ov.target_path)
            {
                return ov.clone();
            }
            let segments: Vec<&str> = ov.target_path.split('/').collect();
            if segments.iter().any(|s| s.is_empty()) {
                return ov.clone();
            }
            if segments.len() == 1 {
                let target_path = remap_single_segment_in_subtree(
                    doc,
                    selected_comp,
                    segments[0],
                    &inst.instance_overrides,
                    remap,
                )
                .unwrap_or_else(|| ov.target_path.clone());
                return InstanceOverride {
                    target_path,
                    value: ov.value.clone(),
                };
            }

            let mut remapped_segments: Vec<String> = Vec::with_capacity(segments.len());
            let mut candidates: Vec<(&NodeId, Vec<InstanceOverride>)> = selected_comp
                .children
                .iter()
                .map(|cid| (cid, inst.instance_overrides.clone()))
                .collect();

            for (idx, seg) in segments.iter().enumerate() {
                let mut matched_non_id = false;
                let mut matched_by_id = false;
                let mut matched_nodes: Vec<(&NodeRecord, Vec<InstanceOverride>)> = Vec::new();
                let mut seen: BTreeSet<&NodeId> = BTreeSet::new();

                for (cid, cur_outer) in &candidates {
                    if !seen.insert(*cid) {
                        continue;
                    }
                    let Some(node) = doc.nodes.get(*cid) else {
                        continue;
                    };
                    let non_id = node.source_id.as_ref().is_some_and(|s| s.as_str() == *seg)
                        || (!node.name.is_empty() && node.name == *seg);
                    let by_id = node.id.as_str() == *seg;
                    if non_id || by_id {
                        if non_id {
                            matched_non_id = true;
                        }
                        if by_id {
                            matched_by_id = true;
                        }
                        matched_nodes.push((node, cur_outer.clone()));
                    }
                }

                if matched_nodes.is_empty() {
                    for rest in &segments[idx..] {
                        remapped_segments.push((*rest).to_owned());
                    }
                    break;
                }

                let out_seg = if !matched_non_id && matched_by_id {
                    remap
                        .get(&NodeId::new(*seg))
                        .map_or_else(|| (*seg).to_owned(), |id| id.as_str().to_owned())
                } else {
                    (*seg).to_owned()
                };
                remapped_segments.push(out_seg);

                let mut next_candidates = Vec::new();
                for (node, cur_outer) in matched_nodes {
                    let child_outer = scope_overrides_for_child(node, &cur_outer);
                    for child_id in &node.children {
                        next_candidates.push((child_id, child_outer.clone()));
                    }
                    if node.kind == NodeKind::Instance
                        && let Some(sub_comp) =
                            resolve_instance_target_component(doc, node, &child_outer)
                    {
                        let mut combined = node.instance_overrides.clone();
                        combined.extend(child_outer);
                        for child_id in &sub_comp.children {
                            next_candidates.push((child_id, combined.clone()));
                        }
                    }
                }
                candidates = next_candidates;
            }

            InstanceOverride {
                target_path: remapped_segments.join("/"),
                value: ov.value.clone(),
            }
        })
        .collect()
}

fn clone_node_for_output(
    src_idx: &MergeDocIndex<'_>,
    node: &NodeRecord,
    output_id: NodeId,
    key_to_output_id: &BTreeMap<MergeEntityKey, NodeId>,
    src_remap: &BTreeMap<NodeId, NodeId>,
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
    rec.instance_overrides = remap_instance_overrides_for_instance(src_idx.doc, node, src_remap);
    rec
}

#[allow(clippy::too_many_arguments)]
fn merge_three_nodes(
    entity_key: &MergeEntityKey,
    b: &NodeRecord,
    o: &NodeRecord,
    t: &NodeRecord,
    base_idx: &MergeDocIndex<'_>,
    ours_idx: &MergeDocIndex<'_>,
    theirs_idx: &MergeDocIndex<'_>,
    key_to_output_id: &BTreeMap<MergeEntityKey, NodeId>,
    base_remap: &BTreeMap<NodeId, NodeId>,
    ours_remap: &BTreeMap<NodeId, NodeId>,
    theirs_remap: &BTreeMap<NodeId, NodeId>,
    state: &mut MergeState,
) -> MergedNodeEntry {
    let key_owned = entity_key.to_string();
    let key = key_owned.as_str();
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
    let merged_comp_key = if o_comp == t_comp {
        if o_comp != b_comp {
            state.auto_merged_count += 1;
        }
        o_comp
    } else if o_comp == b_comp {
        state.auto_merged_count += 1;
        t_comp
    } else if t_comp == b_comp {
        state.auto_merged_count += 1;
        o_comp
    } else {
        state.push_conflict(
            key,
            "component_id",
            opt_json(b_comp.as_ref().map(ToString::to_string).as_ref()),
            opt_json(o_comp.as_ref().map(ToString::to_string).as_ref()),
            opt_json(t_comp.as_ref().map(ToString::to_string).as_ref()),
        );
        o_comp
    };
    let component_id = merged_comp_key.map(|ck| {
        key_to_output_id
            .get(&ck)
            .cloned()
            .unwrap_or_else(|| NodeId::new(ck.as_str()))
    });

    let b_overrides = remap_instance_overrides_for_instance(base_idx.doc, b, base_remap);
    let o_overrides = remap_instance_overrides_for_instance(ours_idx.doc, o, ours_remap);
    let t_overrides = remap_instance_overrides_for_instance(theirs_idx.doc, t, theirs_remap);

    let record = NodeRecord {
        id: key_to_output_id
            .get(entity_key)
            .cloned()
            .unwrap_or_else(|| o.id.clone()),
        source_id: state.merge_field(key, "source_id", &b.source_id, &o.source_id, &t.source_id),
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
            &b_overrides,
            &o_overrides,
            &t_overrides,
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
        origin: EntityOrigin::Merged,
    }
}

fn find_parent_cycle(
    merged_nodes: &BTreeMap<MergeEntityKey, MergedNodeEntry>,
) -> Option<Vec<MergeEntityKey>> {
    let mut visited: BTreeMap<&MergeEntityKey, u8> = BTreeMap::new();
    for start in merged_nodes.keys() {
        if visited.get(&start).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut chain: Vec<&MergeEntityKey> = Vec::new();
        let mut cur: Option<&MergeEntityKey> = Some(start);
        while let Some(key) = cur {
            match visited.get(&key).copied().unwrap_or(0) {
                1 => {
                    let cycle_start = chain.iter().position(|&k| k == key).unwrap_or(0);
                    return Some(chain[cycle_start..].iter().map(|&k| k.clone()).collect());
                }
                2 => break,
                _ => {
                    visited.insert(key, 1);
                    chain.push(key);
                    cur = match merged_nodes.get(key).map(|e| &e.parent) {
                        Some(ParentRef::Node(p)) if merged_nodes.contains_key(p) => Some(p),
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
    merged_nodes: &mut BTreeMap<MergeEntityKey, MergedNodeEntry>,
    state: &mut MergeState,
) {
    let mut reported_parent_conflicts: BTreeSet<MergeEntityKey> = BTreeSet::new();
    while let Some(mut cycle) = find_parent_cycle(merged_nodes) {
        cycle.sort();
        let revert_targets: Vec<MergeEntityKey> = cycle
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
                    state.push_conflict(
                        key.to_string(),
                        "parent",
                        base_json,
                        ours_json,
                        theirs_json,
                    );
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

fn remap_code_connect_map(
    src: &BTreeMap<String, CodeConnectEntry>,
    remap: &BTreeMap<NodeId, NodeId>,
) -> BTreeMap<String, CodeConnectEntry> {
    let mut out = BTreeMap::new();
    for (key, entry) in src {
        let new_key = remap_id_str(key, remap);
        let mut cloned = entry.clone();
        cloned.node_id = remap_id_str(&entry.node_id, remap);
        out.insert(new_key, cloned);
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn merge_code_connect(
    base: &BTreeMap<String, CodeConnectEntry>,
    ours: &BTreeMap<String, CodeConnectEntry>,
    theirs: &BTreeMap<String, CodeConnectEntry>,
    base_remap: &BTreeMap<NodeId, NodeId>,
    ours_remap: &BTreeMap<NodeId, NodeId>,
    theirs_remap: &BTreeMap<NodeId, NodeId>,
    state: &mut MergeState,
) -> BTreeMap<String, CodeConnectEntry> {
    let base_cc = remap_code_connect_map(base, base_remap);
    let ours_cc = remap_code_connect_map(ours, ours_remap);
    let theirs_cc = remap_code_connect_map(theirs, theirs_remap);
    let keys: BTreeSet<&String> = base_cc
        .keys()
        .chain(ours_cc.keys())
        .chain(theirs_cc.keys())
        .collect();
    let mut out = BTreeMap::new();
    for key in keys {
        let target = format!("code_connect:{key}");
        match (base_cc.get(key), ours_cc.get(key), theirs_cc.get(key)) {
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

fn remap_provenance(
    prov: &ProjectProvenance,
    remap: &BTreeMap<NodeId, NodeId>,
    surviving_node_ids: &BTreeSet<NodeId>,
) -> ProjectProvenance {
    let mut node_sources = BTreeMap::new();
    for (id, span) in &prov.node_sources {
        let mapped = remap.get(id).cloned().unwrap_or_else(|| id.clone());
        if surviving_node_ids.contains(&mapped) {
            node_sources.insert(mapped, span.clone());
        }
    }
    ProjectProvenance {
        root_manifest: prov.root_manifest.clone(),
        module_files: prov.module_files.clone(),
        node_sources,
    }
}

fn merge_provenance(
    base: &Option<ProjectProvenance>,
    ours: &Option<ProjectProvenance>,
    theirs: &Option<ProjectProvenance>,
    ours_remap: &BTreeMap<NodeId, NodeId>,
    theirs_remap: &BTreeMap<NodeId, NodeId>,
    surviving_node_ids: &BTreeSet<NodeId>,
) -> Option<ProjectProvenance> {
    if ours == theirs {
        return ours
            .as_ref()
            .map(|p| remap_provenance(p, ours_remap, surviving_node_ids));
    }
    if ours == base {
        return theirs
            .as_ref()
            .map(|p| remap_provenance(p, theirs_remap, surviving_node_ids));
    }
    if theirs == base {
        return ours
            .as_ref()
            .map(|p| remap_provenance(p, ours_remap, surviving_node_ids));
    }
    match (ours, theirs) {
        (Some(o), Some(t)) => {
            let mut module_files = t.module_files.clone();
            for (k, v) in &o.module_files {
                module_files.insert(k.clone(), v.clone());
            }
            let mut node_sources = BTreeMap::new();
            for (id, span) in &t.node_sources {
                let mapped = theirs_remap.get(id).cloned().unwrap_or_else(|| id.clone());
                if surviving_node_ids.contains(&mapped) {
                    node_sources.insert(mapped, span.clone());
                }
            }
            for (id, span) in &o.node_sources {
                let mapped = ours_remap.get(id).cloned().unwrap_or_else(|| id.clone());
                if surviving_node_ids.contains(&mapped) {
                    node_sources.insert(mapped, span.clone());
                }
            }
            Some(ProjectProvenance {
                root_manifest: o.root_manifest.clone().or_else(|| t.root_manifest.clone()),
                module_files,
                node_sources,
            })
        }
        (Some(o), None) => Some(remap_provenance(o, ours_remap, surviving_node_ids)),
        (None, Some(t)) => Some(remap_provenance(t, theirs_remap, surviving_node_ids)),
        (None, None) => None,
    }
}

fn merge_preserved_map<K: Clone + Ord, V: Clone + PartialEq>(
    base: Option<&BTreeMap<K, V>>,
    ours: &BTreeMap<K, V>,
    theirs: &BTreeMap<K, V>,
) -> BTreeMap<K, V> {
    let mut keys: BTreeSet<&K> = ours.keys().chain(theirs.keys()).collect();
    if let Some(b) = base {
        keys.extend(b.keys());
    }
    let mut out = BTreeMap::new();
    for key in keys {
        let b_val = base.and_then(|m| m.get(key));
        let o_val = ours.get(key);
        let t_val = theirs.get(key);
        let chosen = if o_val == t_val {
            o_val
        } else if o_val == b_val {
            t_val
        } else if t_val == b_val {
            o_val
        } else {
            o_val.or(t_val)
        };
        if let Some(v) = chosen {
            out.insert(key.clone(), v.clone());
        }
    }
    out
}

fn merge_preserved_nested_map<K1: Clone + Ord, K2: Clone + Ord, V: Clone + PartialEq>(
    base: Option<&BTreeMap<K1, BTreeMap<K2, V>>>,
    ours: &BTreeMap<K1, BTreeMap<K2, V>>,
    theirs: &BTreeMap<K1, BTreeMap<K2, V>>,
) -> BTreeMap<K1, BTreeMap<K2, V>> {
    let mut keys: BTreeSet<&K1> = ours.keys().chain(theirs.keys()).collect();
    if let Some(b) = base {
        keys.extend(b.keys());
    }
    let mut out = BTreeMap::new();
    for key in keys {
        let b_inner = base.and_then(|m| m.get(key));
        let o_inner = ours.get(key);
        let t_inner = theirs.get(key);
        let merged = match (o_inner, t_inner) {
            (Some(o), Some(t)) => merge_preserved_map(b_inner, o, t),
            (Some(o), None) => {
                if b_inner == Some(o) {
                    continue;
                }
                o.clone()
            }
            (None, Some(t)) => {
                if b_inner == Some(t) {
                    continue;
                }
                t.clone()
            }
            (None, None) => continue,
        };
        if !merged.is_empty() {
            out.insert(key.clone(), merged);
        }
    }
    out
}

struct SurvivingEntityMeta {
    origin: EntityOrigin,
    wire_guid: Option<WireGuid>,
    ours_old_id: Option<NodeId>,
    theirs_old_id: Option<NodeId>,
    base_old_id: Option<NodeId>,
}

struct WireGuidReconcilePlan {
    base_guid_remap: BTreeMap<WireGuid, WireGuid>,
    ours_guid_remap: BTreeMap<WireGuid, WireGuid>,
    theirs_guid_remap: BTreeMap<WireGuid, WireGuid>,
    reminted_guids: BTreeSet<WireGuid>,
    surviving_ours_only_guids: BTreeSet<WireGuid>,
    surviving_theirs_only_guids: BTreeSet<WireGuid>,
    page_guids: BTreeMap<NodeId, WireGuid>,
}

fn json_object_as_wire_guid(map: &serde_json::Map<String, serde_json::Value>) -> Option<WireGuid> {
    let session_id = map
        .get("sessionID")
        .or_else(|| map.get("session_id"))
        .and_then(serde_json::Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())?;
    let local_id = map
        .get("localID")
        .or_else(|| map.get("local_id"))
        .and_then(serde_json::Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())?;
    Some(WireGuid::new(session_id, local_id))
}

fn json_references_any_guid(value: &serde_json::Value, guids: &BTreeSet<WireGuid>) -> bool {
    if guids.is_empty() {
        return false;
    }
    match value {
        serde_json::Value::Object(map) => {
            if let Some(g) = json_object_as_wire_guid(map)
                && guids.contains(&g)
            {
                return true;
            }
            map.values().any(|v| json_references_any_guid(v, guids))
        }
        serde_json::Value::Array(items) => items
            .iter()
            .any(|item| json_references_any_guid(item, guids)),
        _ => false,
    }
}

fn remap_wire_guid_raw_changes(
    map: &BTreeMap<WireGuid, serde_json::Value>,
    remap: &BTreeMap<WireGuid, WireGuid>,
) -> BTreeMap<WireGuid, serde_json::Value> {
    if remap.is_empty() {
        return map.clone();
    }
    let remapped_old_guids: BTreeSet<WireGuid> = remap.keys().copied().collect();
    let mut out = BTreeMap::new();
    for (&guid, val) in map {
        if remap.contains_key(&guid) || json_references_any_guid(val, &remapped_old_guids) {
            continue;
        }
        out.insert(guid, val.clone());
    }
    out
}

fn remap_wire_guid_map<V: Clone>(
    map: &BTreeMap<WireGuid, V>,
    remap: &BTreeMap<WireGuid, WireGuid>,
) -> BTreeMap<WireGuid, V> {
    if remap.is_empty() {
        return map.clone();
    }
    let mut out = BTreeMap::new();
    for (guid, val) in map {
        let target = remap.get(guid).copied().unwrap_or(*guid);
        out.insert(target, val.clone());
    }
    out
}

fn merge_preserved_guid_map<V: Clone + PartialEq>(
    base: Option<&BTreeMap<WireGuid, V>>,
    ours: &BTreeMap<WireGuid, V>,
    theirs: &BTreeMap<WireGuid, V>,
    ours_only: &BTreeSet<WireGuid>,
    theirs_only: &BTreeSet<WireGuid>,
) -> (BTreeMap<WireGuid, V>, BTreeSet<WireGuid>) {
    let mut keys: BTreeSet<&WireGuid> = ours.keys().chain(theirs.keys()).collect();
    if let Some(b) = base {
        keys.extend(b.keys());
    }
    let mut out = BTreeMap::new();
    let mut from_theirs = BTreeSet::new();
    for &key in keys {
        let b_val = base.and_then(|m| m.get(&key));
        let o_val = ours.get(&key);
        let t_val = theirs.get(&key);
        let (chosen, took_theirs) = if ours_only.contains(&key) {
            (o_val, false)
        } else if theirs_only.contains(&key) {
            (t_val, t_val.is_some())
        } else if o_val == t_val {
            (o_val, false)
        } else if o_val == b_val {
            (t_val, t_val.is_some())
        } else if t_val == b_val || o_val.is_some() {
            (o_val, false)
        } else {
            (t_val, t_val.is_some())
        };
        if let Some(v) = chosen {
            out.insert(key, v.clone());
            if took_theirs {
                from_theirs.insert(key);
            }
        }
    }
    (out, from_theirs)
}

fn merge_preserved_guid_nested_map<K2: Clone + Ord, V: Clone + PartialEq>(
    base: Option<&BTreeMap<WireGuid, BTreeMap<K2, V>>>,
    ours: &BTreeMap<WireGuid, BTreeMap<K2, V>>,
    theirs: &BTreeMap<WireGuid, BTreeMap<K2, V>>,
    ours_only: &BTreeSet<WireGuid>,
    theirs_only: &BTreeSet<WireGuid>,
) -> (BTreeMap<WireGuid, BTreeMap<K2, V>>, BTreeSet<WireGuid>) {
    let mut keys: BTreeSet<&WireGuid> = ours.keys().chain(theirs.keys()).collect();
    if let Some(b) = base {
        keys.extend(b.keys());
    }
    let mut out = BTreeMap::new();
    let mut from_theirs = BTreeSet::new();
    for &key in keys {
        let b_inner = base.and_then(|m| m.get(&key));
        let o_inner = ours.get(&key);
        let t_inner = theirs.get(&key);
        let (merged, took_theirs) = if ours_only.contains(&key) {
            match o_inner {
                Some(m) => (m.clone(), false),
                None => continue,
            }
        } else if theirs_only.contains(&key) {
            match t_inner {
                Some(m) => (m.clone(), true),
                None => continue,
            }
        } else {
            match (o_inner, t_inner) {
                (Some(o), Some(t)) => {
                    let merged_inner = merge_preserved_map(b_inner, o, t);
                    let took = t
                        .iter()
                        .any(|(k, v)| merged_inner.get(k) == Some(v) && o.get(k) != Some(v));
                    (merged_inner, took)
                }
                (Some(o), None) => {
                    if b_inner == Some(o) {
                        continue;
                    }
                    (o.clone(), false)
                }
                (None, Some(t)) => {
                    if b_inner == Some(t) {
                        continue;
                    }
                    (t.clone(), true)
                }
                (None, None) => continue,
            }
        };
        if !merged.is_empty() {
            out.insert(key, merged);
            if took_theirs {
                from_theirs.insert(key);
            }
        }
    }
    (out, from_theirs)
}

type Nested2GuidMap<K2, K3, V> = BTreeMap<WireGuid, BTreeMap<K2, BTreeMap<K3, V>>>;

fn merge_preserved_guid_nested2_map<K2: Clone + Ord, K3: Clone + Ord, V: Clone + PartialEq>(
    base: Option<&Nested2GuidMap<K2, K3, V>>,
    ours: &Nested2GuidMap<K2, K3, V>,
    theirs: &Nested2GuidMap<K2, K3, V>,
    ours_only: &BTreeSet<WireGuid>,
    theirs_only: &BTreeSet<WireGuid>,
) -> Nested2GuidMap<K2, K3, V> {
    let mut keys: BTreeSet<&WireGuid> = ours.keys().chain(theirs.keys()).collect();
    if let Some(b) = base {
        keys.extend(b.keys());
    }
    let mut out = BTreeMap::new();
    for &key in keys {
        let b_inner = base.and_then(|m| m.get(&key));
        let o_inner = ours.get(&key);
        let t_inner = theirs.get(&key);
        let merged = if ours_only.contains(&key) {
            match o_inner {
                Some(m) => m.clone(),
                None => continue,
            }
        } else if theirs_only.contains(&key) {
            match t_inner {
                Some(m) => m.clone(),
                None => continue,
            }
        } else {
            match (o_inner, t_inner) {
                (Some(o), Some(t)) => merge_preserved_nested_map(b_inner, o, t),
                (Some(o), None) => {
                    if b_inner == Some(o) {
                        continue;
                    }
                    o.clone()
                }
                (None, Some(t)) => {
                    if b_inner == Some(t) {
                        continue;
                    }
                    t.clone()
                }
                (None, None) => continue,
            }
        };
        if !merged.is_empty() {
            out.insert(key, merged);
        }
    }
    out
}

fn has_duplicate_plugin_keys(records: &[PluginDataRecord]) -> bool {
    let mut seen: BTreeSet<(&str, &str)> = BTreeSet::new();
    records
        .iter()
        .any(|r| !seen.insert((r.plugin_id.as_str(), r.key.as_str())))
}

fn count_plugin_records(records: &[PluginDataRecord]) -> BTreeMap<(&str, &str, &str), usize> {
    let mut counts = BTreeMap::new();
    for r in records {
        *counts
            .entry((r.plugin_id.as_str(), r.key.as_str(), r.value.as_str()))
            .or_insert(0) += 1;
    }
    counts
}

fn merge_plugin_data_records<'a>(
    base: Option<&'a [PluginDataRecord]>,
    ours: &'a [PluginDataRecord],
    theirs: &'a [PluginDataRecord],
) -> Vec<PluginDataRecord> {
    if ours == theirs {
        return ours.to_vec();
    }
    if base.is_some_and(|b| ours == b) {
        return theirs.to_vec();
    }
    if base.is_some_and(|b| theirs == b) {
        return ours.to_vec();
    }

    let dup_keys = base.is_some_and(has_duplicate_plugin_keys)
        || has_duplicate_plugin_keys(ours)
        || has_duplicate_plugin_keys(theirs);

    if dup_keys {
        let b_counts = base.map(count_plugin_records).unwrap_or_default();
        let o_counts = count_plugin_records(ours);
        let t_counts = count_plugin_records(theirs);

        let mut out = Vec::new();
        let mut emitted: BTreeMap<(&'a str, &'a str, &'a str), usize> = BTreeMap::new();
        for rec in ours.iter().chain(theirs.iter()) {
            let k = (rec.plugin_id.as_str(), rec.key.as_str(), rec.value.as_str());
            let bc = b_counts.get(&k).copied().unwrap_or(0);
            let oc = o_counts.get(&k).copied().unwrap_or(0);
            let tc = t_counts.get(&k).copied().unwrap_or(0);
            let limit = if oc == bc {
                tc
            } else if tc == bc {
                oc
            } else {
                oc.max(tc)
            };
            let cur = emitted.entry(k).or_insert(0);
            if *cur < limit {
                *cur += 1;
                out.push(rec.clone());
            }
        }
        return out;
    }

    let to_map = |records: &[PluginDataRecord]| -> BTreeMap<(String, String), String> {
        records
            .iter()
            .map(|r| ((r.plugin_id.clone(), r.key.clone()), r.value.clone()))
            .collect()
    };
    let b_map = base.map(to_map);
    let o_map = to_map(ours);
    let t_map = to_map(theirs);
    let mut merged = merge_preserved_map(b_map.as_ref(), &o_map, &t_map);

    let mut out = Vec::with_capacity(merged.len());
    for rec in ours {
        let k = (rec.plugin_id.clone(), rec.key.clone());
        if let Some(value) = merged.remove(&k) {
            out.push(PluginDataRecord {
                plugin_id: k.0,
                key: k.1,
                value,
            });
        }
    }
    for rec in theirs {
        let k = (rec.plugin_id.clone(), rec.key.clone());
        if let Some(value) = merged.remove(&k) {
            out.push(PluginDataRecord {
                plugin_id: k.0,
                key: k.1,
                value,
            });
        }
    }
    for ((plugin_id, key), value) in merged {
        out.push(PluginDataRecord {
            plugin_id,
            key,
            value,
        });
    }
    out
}

fn merge_preserved_plugin_data(
    base: Option<&BTreeMap<WireGuid, Vec<PluginDataRecord>>>,
    ours: &BTreeMap<WireGuid, Vec<PluginDataRecord>>,
    theirs: &BTreeMap<WireGuid, Vec<PluginDataRecord>>,
    ours_only: &BTreeSet<WireGuid>,
    theirs_only: &BTreeSet<WireGuid>,
) -> BTreeMap<WireGuid, Vec<PluginDataRecord>> {
    let mut keys: BTreeSet<&WireGuid> = ours.keys().chain(theirs.keys()).collect();
    if let Some(b) = base {
        keys.extend(b.keys());
    }
    let mut out = BTreeMap::new();
    for &key in keys {
        let b_recs = base.and_then(|m| m.get(&key)).map(Vec::as_slice);
        let o_recs = ours.get(&key).map(Vec::as_slice);
        let t_recs = theirs.get(&key).map(Vec::as_slice);
        let merged = if ours_only.contains(&key) {
            match o_recs {
                Some(r) => r.to_vec(),
                None => continue,
            }
        } else if theirs_only.contains(&key) {
            match t_recs {
                Some(r) => r.to_vec(),
                None => continue,
            }
        } else {
            merge_plugin_data_records(b_recs, o_recs.unwrap_or(&[]), t_recs.unwrap_or(&[]))
        };
        if !merged.is_empty() {
            out.insert(key, merged);
        }
    }
    out
}

fn rewrite_json_known_blob_refs(value: &mut serde_json::Value, remap: &BTreeMap<u32, u32>) -> bool {
    let mut has_unknown_collision = false;
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if k == "commandsBlob" || k == "vectorNetworkBlob" {
                    if let Some(raw_idx) = v.as_u64().and_then(|n| u32::try_from(n).ok())
                        && let Some(&mapped) = remap.get(&raw_idx)
                    {
                        *v = serde_json::Value::from(mapped);
                    }
                } else {
                    if k.to_ascii_lowercase().contains("blob")
                        && let Some(raw_idx) = v.as_u64().and_then(|n| u32::try_from(n).ok())
                        && remap.contains_key(&raw_idx)
                    {
                        has_unknown_collision = true;
                    }
                    if rewrite_json_known_blob_refs(v, remap) {
                        has_unknown_collision = true;
                    }
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                if rewrite_json_known_blob_refs(item, remap) {
                    has_unknown_collision = true;
                }
            }
        }
        _ => {}
    }
    has_unknown_collision
}

fn allocate_fresh_blob_index(used_indices: &mut BTreeSet<u32>) -> DesignResult<u32> {
    if let Some(candidate) = used_indices
        .last()
        .copied()
        .map_or(Some(0u32), |m| m.checked_add(1))
    {
        used_indices.insert(candidate);
        return Ok(candidate);
    }
    let mut expected = 0u32;
    let mut gap = None;
    for &existing in used_indices.iter() {
        if existing > expected {
            gap = Some(expected);
            break;
        }
        expected = existing.checked_add(1).ok_or_else(|| {
            DesignError::Merge(
                "blob index space exhausted while reconciling colliding blobs".to_owned(),
            )
        })?;
    }
    if let Some(found) = gap {
        used_indices.insert(found);
        return Ok(found);
    }
    Err(DesignError::Merge(
        "blob index space exhausted while reconciling colliding blobs".to_owned(),
    ))
}

fn merge_preserved_blobs_with_remap(
    base: Option<&BTreeMap<u32, crate::ir::RawBlobRef>>,
    ours: &BTreeMap<u32, crate::ir::RawBlobRef>,
    theirs: &BTreeMap<u32, crate::ir::RawBlobRef>,
) -> DesignResult<(BTreeMap<u32, crate::ir::RawBlobRef>, BTreeMap<u32, u32>)> {
    let mut used_indices: BTreeSet<u32> = ours.keys().chain(theirs.keys()).copied().collect();
    if let Some(b) = base {
        used_indices.extend(b.keys().copied());
    }
    let all_keys: Vec<u32> = used_indices.iter().copied().collect();
    let mut out = BTreeMap::new();
    let mut theirs_blob_remap = BTreeMap::new();

    for idx in all_keys {
        let b_val = base.and_then(|m| m.get(&idx));
        let o_val = ours.get(&idx);
        let t_val = theirs.get(&idx);
        if o_val == t_val {
            if let Some(v) = o_val {
                out.insert(idx, v.clone());
            }
        } else if o_val == b_val {
            if let Some(v) = t_val {
                out.insert(idx, v.clone());
            }
        } else if t_val == b_val {
            if let Some(v) = o_val {
                out.insert(idx, v.clone());
            }
        } else {
            match (o_val, t_val) {
                (Some(ov), Some(tv)) => {
                    out.insert(idx, ov.clone());
                    if ov.sha256 != tv.sha256 || ov.bytes_b64 != tv.bytes_b64 {
                        let fresh = allocate_fresh_blob_index(&mut used_indices)?;
                        let mut remapped_blob = tv.clone();
                        remapped_blob.index = fresh;
                        out.insert(fresh, remapped_blob);
                        theirs_blob_remap.insert(idx, fresh);
                    }
                }
                (Some(ov), None) => {
                    out.insert(idx, ov.clone());
                }
                (None, Some(tv)) => {
                    out.insert(idx, tv.clone());
                }
                (None, None) => {}
            }
        }
    }

    Ok((out, theirs_blob_remap))
}

fn remap_theirs_branch_blobs(
    theirs: &mut AkDesignDocument,
    theirs_blob_remap: &BTreeMap<u32, u32>,
) -> BTreeMap<(WireGuid, String), serde_json::Value> {
    let mut opaque_unmodeled_conflicts = BTreeMap::new();
    if theirs_blob_remap.is_empty() {
        return opaque_unmodeled_conflicts;
    }

    for node in theirs.nodes.values_mut() {
        if let Some(vec_data) = &mut node.vector {
            if let Some(idx) = &mut vec_data.network_blob_index
                && let Some(&mapped) = theirs_blob_remap.get(idx)
            {
                *idx = mapped;
            }
            for idx in &mut vec_data.fill_geometry_blobs {
                if let Some(&mapped) = theirs_blob_remap.get(idx) {
                    *idx = mapped;
                }
            }
            for idx in &mut vec_data.stroke_geometry_blobs {
                if let Some(&mapped) = theirs_blob_remap.get(idx) {
                    *idx = mapped;
                }
            }
        }
    }

    if let Some(preserved) = &mut theirs.preserved {
        for dt in preserved.derived_text.values_mut() {
            for idx in &mut dt.glyph_blobs {
                if let Some(&mapped) = theirs_blob_remap.get(idx) {
                    *idx = mapped;
                }
            }
            let _ = rewrite_json_known_blob_refs(&mut dt.raw_json, theirs_blob_remap);
        }

        let mut drop_raw_guids = Vec::new();
        for (&guid, raw_val) in &mut preserved.raw_node_changes {
            if rewrite_json_known_blob_refs(raw_val, theirs_blob_remap) {
                drop_raw_guids.push(guid);
            }
        }
        for guid in drop_raw_guids {
            preserved.raw_node_changes.remove(&guid);
        }

        for (&guid, fields) in &mut preserved.node_unmodeled_fields {
            for (field_name, field_val) in fields.iter_mut() {
                if rewrite_json_known_blob_refs(field_val, theirs_blob_remap) {
                    opaque_unmodeled_conflicts
                        .insert((guid, field_name.clone()), field_val.clone());
                }
            }
        }
    }

    opaque_unmodeled_conflicts
}

fn remap_node_id_map<V: Clone>(
    map: &BTreeMap<NodeId, V>,
    remap: &BTreeMap<NodeId, NodeId>,
) -> BTreeMap<NodeId, V> {
    map.iter()
        .map(|(id, v)| {
            let mapped = remap.get(id).cloned().unwrap_or_else(|| id.clone());
            (mapped, v.clone())
        })
        .collect()
}

fn ensure_required_blobs_or_conflict(
    blobs: &mut BTreeMap<u32, crate::ir::RawBlobRef>,
    nodes: &BTreeMap<NodeId, NodeRecord>,
    derived_text: &BTreeMap<WireGuid, crate::ir::DerivedTextSnapshot>,
    base: Option<&PreservedFigData>,
    ours: Option<&PreservedFigData>,
    theirs: Option<&PreservedFigData>,
    state: &mut MergeState,
) {
    let mut required_blobs: BTreeSet<u32> = BTreeSet::new();
    for node in nodes.values() {
        if let Some(vec_data) = &node.vector {
            if let Some(idx) = vec_data.network_blob_index {
                required_blobs.insert(idx);
            }
            required_blobs.extend(vec_data.fill_geometry_blobs.iter().copied());
            required_blobs.extend(vec_data.stroke_geometry_blobs.iter().copied());
        }
    }
    for dt in derived_text.values() {
        required_blobs.extend(dt.glyph_blobs.iter().copied());
    }
    for blob_idx in required_blobs {
        if blobs.contains_key(&blob_idx) {
            continue;
        }
        if let Some(raw_blob) = ours
            .and_then(|o| o.blobs.get(&blob_idx))
            .or_else(|| theirs.and_then(|t| t.blobs.get(&blob_idx)))
            .or_else(|| base.and_then(|b| b.blobs.get(&blob_idx)))
        {
            blobs.insert(blob_idx, raw_blob.clone());
        } else {
            state.push_conflict(
                format!("blob:{blob_idx}"),
                "existence",
                opt_json(base.and_then(|b| b.blobs.get(&blob_idx))),
                opt_json(ours.and_then(|o| o.blobs.get(&blob_idx))),
                opt_json(theirs.and_then(|t| t.blobs.get(&blob_idx))),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn remap_single_preserved(
    src: &PreservedFigData,
    remap: &BTreeMap<NodeId, NodeId>,
    guid_remap: &BTreeMap<WireGuid, WireGuid>,
    page_guids: &BTreeMap<NodeId, WireGuid>,
    surviving_ids: &BTreeSet<NodeId>,
    surviving_collections: &BTreeSet<String>,
    surviving_styles: &BTreeSet<String>,
    surviving_meta: &BTreeMap<NodeId, SurvivingEntityMeta>,
) -> PreservedFigData {
    let mut out = src.clone();
    out.node_unmodeled_fields = remap_wire_guid_map(&src.node_unmodeled_fields, guid_remap);
    out.node_field_presence = remap_wire_guid_map(&src.node_field_presence, guid_remap);
    out.derived_text = remap_wire_guid_map(&src.derived_text, guid_remap);
    out.saved_geometry = remap_wire_guid_map(&src.saved_geometry, guid_remap);
    out.plugin_data = remap_wire_guid_map(&src.plugin_data, guid_remap);
    out.shared_plugin_data = remap_wire_guid_map(&src.shared_plugin_data, guid_remap);
    out.raw_node_changes = remap_wire_guid_raw_changes(&src.raw_node_changes, guid_remap);

    out.source_to_wire = remap_node_id_map(&src.source_to_wire, remap);
    for g in out.source_to_wire.values_mut() {
        if let Some(&mapped) = guid_remap.get(g) {
            *g = mapped;
        }
    }
    for (page_id, &wg) in page_guids {
        out.source_to_wire.insert(page_id.clone(), wg);
    }
    for (id, meta) in surviving_meta {
        if let Some(wg) = meta.wire_guid {
            out.source_to_wire.insert(id.clone(), wg);
        }
    }
    out.source_to_wire
        .retain(|id, _| surviving_ids.contains(id));

    out.baseline_node_digests = remap_node_id_map(&src.baseline_node_digests, remap);
    out.baseline_node_digests
        .retain(|id, _| surviving_ids.contains(id));
    out.baseline_collection_digests
        .retain(|k, _| surviving_collections.contains(k));
    out.baseline_style_digests
        .retain(|k, _| surviving_styles.contains(k));
    out
}

struct PreservedMergeContext<'a> {
    base_remap: &'a BTreeMap<NodeId, NodeId>,
    ours_remap: &'a BTreeMap<NodeId, NodeId>,
    theirs_remap: &'a BTreeMap<NodeId, NodeId>,
    guid_plan: &'a WireGuidReconcilePlan,
    merged_color_profile: DocumentColorProfile,
    premerged_blobs: Option<BTreeMap<u32, crate::ir::RawBlobRef>>,
    theirs_opaque_blob_conflicts: &'a BTreeMap<(WireGuid, String), serde_json::Value>,
    surviving_ids: &'a BTreeSet<NodeId>,
    surviving_collections: &'a BTreeSet<String>,
    surviving_styles: &'a BTreeSet<String>,
    surviving_meta: &'a BTreeMap<NodeId, SurvivingEntityMeta>,
}

fn merge_preserved(
    base: Option<&PreservedFigData>,
    ours: Option<&PreservedFigData>,
    theirs: Option<&PreservedFigData>,
    ctx: PreservedMergeContext<'_>,
    nodes: &BTreeMap<NodeId, NodeRecord>,
    state: &mut MergeState,
) -> Option<PreservedFigData> {
    let mut merged_out = match (base, ours, theirs) {
        (None, None, None) | (Some(_), None, None) => None,
        (None, Some(o), None) => Some(remap_single_preserved(
            o,
            ctx.ours_remap,
            &ctx.guid_plan.ours_guid_remap,
            &ctx.guid_plan.page_guids,
            ctx.surviving_ids,
            ctx.surviving_collections,
            ctx.surviving_styles,
            ctx.surviving_meta,
        )),
        (None, None, Some(t)) => Some(remap_single_preserved(
            t,
            ctx.theirs_remap,
            &ctx.guid_plan.theirs_guid_remap,
            &ctx.guid_plan.page_guids,
            ctx.surviving_ids,
            ctx.surviving_collections,
            ctx.surviving_styles,
            ctx.surviving_meta,
        )),
        (Some(b), Some(o), None) => {
            if o == b && ctx.guid_plan.surviving_ours_only_guids.is_empty() {
                None
            } else {
                Some(remap_single_preserved(
                    o,
                    ctx.ours_remap,
                    &ctx.guid_plan.ours_guid_remap,
                    &ctx.guid_plan.page_guids,
                    ctx.surviving_ids,
                    ctx.surviving_collections,
                    ctx.surviving_styles,
                    ctx.surviving_meta,
                ))
            }
        }
        (Some(b), None, Some(t)) => {
            if t == b && ctx.guid_plan.surviving_theirs_only_guids.is_empty() {
                None
            } else {
                Some(remap_single_preserved(
                    t,
                    ctx.theirs_remap,
                    &ctx.guid_plan.theirs_guid_remap,
                    &ctx.guid_plan.page_guids,
                    ctx.surviving_ids,
                    ctx.surviving_collections,
                    ctx.surviving_styles,
                    ctx.surviving_meta,
                ))
            }
        }
        (b_opt, Some(o), Some(t)) => {
            let schema_blob = if o.schema_blob == t.schema_blob {
                Some(o.schema_blob.clone())
            } else if b_opt.is_some_and(|b| o.schema_blob == b.schema_blob) {
                Some(t.schema_blob.clone())
            } else if b_opt.is_some_and(|b| t.schema_blob == b.schema_blob) {
                Some(o.schema_blob.clone())
            } else if o.schema_blob.is_empty() {
                Some(t.schema_blob.clone())
            } else if t.schema_blob.is_empty() {
                Some(o.schema_blob.clone())
            } else {
                None
            };

            let container_version = if o.container_version == t.container_version {
                Some(o.container_version)
            } else if b_opt.is_some_and(|b| o.container_version == b.container_version) {
                Some(t.container_version)
            } else if b_opt.is_some_and(|b| t.container_version == b.container_version) {
                Some(o.container_version)
            } else if o.container_version == 0 {
                Some(t.container_version)
            } else if t.container_version == 0 {
                Some(o.container_version)
            } else {
                None
            };

            // Keep ours remapped if binary schemas/versions diverged incompatibly, while retaining premerged blobs.
            let (Some(schema_blob), Some(container_version)) = (schema_blob, container_version)
            else {
                let mut fallback = remap_single_preserved(
                    o,
                    ctx.ours_remap,
                    &ctx.guid_plan.ours_guid_remap,
                    &ctx.guid_plan.page_guids,
                    ctx.surviving_ids,
                    ctx.surviving_collections,
                    ctx.surviving_styles,
                    ctx.surviving_meta,
                );
                if let Some(merged_blobs) = ctx.premerged_blobs {
                    fallback.blobs = merged_blobs;
                }
                ensure_required_blobs_or_conflict(
                    &mut fallback.blobs,
                    nodes,
                    &fallback.derived_text,
                    b_opt,
                    Some(o),
                    Some(t),
                    state,
                );
                return Some(fallback);
            };

            let color_profile = if o.color_profile == t.color_profile {
                o.color_profile
            } else if b_opt.is_some_and(|b| o.color_profile == b.color_profile) {
                t.color_profile
            } else if b_opt.is_some_and(|b| t.color_profile == b.color_profile) {
                o.color_profile
            } else {
                ctx.merged_color_profile
            };

            let blobs = ctx.premerged_blobs.unwrap_or_else(|| {
                merge_preserved_map(b_opt.map(|b| &b.blobs), &o.blobs, &t.blobs)
            });

            let b_unmodeled = b_opt.map(|b| {
                remap_wire_guid_map(&b.node_unmodeled_fields, &ctx.guid_plan.base_guid_remap)
            });
            let o_unmodeled =
                remap_wire_guid_map(&o.node_unmodeled_fields, &ctx.guid_plan.ours_guid_remap);
            let t_unmodeled =
                remap_wire_guid_map(&t.node_unmodeled_fields, &ctx.guid_plan.theirs_guid_remap);
            let (node_unmodeled_fields, _) = merge_preserved_guid_nested_map(
                b_unmodeled.as_ref(),
                &o_unmodeled,
                &t_unmodeled,
                &ctx.guid_plan.surviving_ours_only_guids,
                &ctx.guid_plan.surviving_theirs_only_guids,
            );

            for ((raw_guid, field_name), conflict_val) in ctx.theirs_opaque_blob_conflicts {
                let mapped_guid = ctx
                    .guid_plan
                    .theirs_guid_remap
                    .get(raw_guid)
                    .copied()
                    .unwrap_or(*raw_guid);
                if node_unmodeled_fields
                    .get(&mapped_guid)
                    .and_then(|fields| fields.get(field_name))
                    == Some(conflict_val)
                {
                    state.push_conflict(
                        format!("preserved:{mapped_guid}"),
                        format!("node_unmodeled_fields.{field_name}"),
                        serde_json::Value::Null,
                        serde_json::Value::Null,
                        to_normalized_json(conflict_val),
                    );
                }
            }

            let b_presence = b_opt.map(|b| {
                remap_wire_guid_map(&b.node_field_presence, &ctx.guid_plan.base_guid_remap)
            });
            let o_presence =
                remap_wire_guid_map(&o.node_field_presence, &ctx.guid_plan.ours_guid_remap);
            let t_presence =
                remap_wire_guid_map(&t.node_field_presence, &ctx.guid_plan.theirs_guid_remap);
            let (node_field_presence, _) = merge_preserved_guid_map(
                b_presence.as_ref(),
                &o_presence,
                &t_presence,
                &ctx.guid_plan.surviving_ours_only_guids,
                &ctx.guid_plan.surviving_theirs_only_guids,
            );

            let b_dt =
                b_opt.map(|b| remap_wire_guid_map(&b.derived_text, &ctx.guid_plan.base_guid_remap));
            let o_dt = remap_wire_guid_map(&o.derived_text, &ctx.guid_plan.ours_guid_remap);
            let t_dt = remap_wire_guid_map(&t.derived_text, &ctx.guid_plan.theirs_guid_remap);
            let (derived_text, _) = merge_preserved_guid_map(
                b_dt.as_ref(),
                &o_dt,
                &t_dt,
                &ctx.guid_plan.surviving_ours_only_guids,
                &ctx.guid_plan.surviving_theirs_only_guids,
            );

            let b_geom = b_opt
                .map(|b| remap_wire_guid_map(&b.saved_geometry, &ctx.guid_plan.base_guid_remap));
            let o_geom = remap_wire_guid_map(&o.saved_geometry, &ctx.guid_plan.ours_guid_remap);
            let t_geom = remap_wire_guid_map(&t.saved_geometry, &ctx.guid_plan.theirs_guid_remap);
            let (saved_geometry, _) = merge_preserved_guid_map(
                b_geom.as_ref(),
                &o_geom,
                &t_geom,
                &ctx.guid_plan.surviving_ours_only_guids,
                &ctx.guid_plan.surviving_theirs_only_guids,
            );

            let b_plugin =
                b_opt.map(|b| remap_wire_guid_map(&b.plugin_data, &ctx.guid_plan.base_guid_remap));
            let o_plugin = remap_wire_guid_map(&o.plugin_data, &ctx.guid_plan.ours_guid_remap);
            let t_plugin = remap_wire_guid_map(&t.plugin_data, &ctx.guid_plan.theirs_guid_remap);
            let plugin_data = merge_preserved_plugin_data(
                b_plugin.as_ref(),
                &o_plugin,
                &t_plugin,
                &ctx.guid_plan.surviving_ours_only_guids,
                &ctx.guid_plan.surviving_theirs_only_guids,
            );

            let b_shared_plugin = b_opt.map(|b| {
                remap_wire_guid_map(&b.shared_plugin_data, &ctx.guid_plan.base_guid_remap)
            });
            let o_shared_plugin =
                remap_wire_guid_map(&o.shared_plugin_data, &ctx.guid_plan.ours_guid_remap);
            let t_shared_plugin =
                remap_wire_guid_map(&t.shared_plugin_data, &ctx.guid_plan.theirs_guid_remap);
            let shared_plugin_data = merge_preserved_guid_nested2_map(
                b_shared_plugin.as_ref(),
                &o_shared_plugin,
                &t_shared_plugin,
                &ctx.guid_plan.surviving_ours_only_guids,
                &ctx.guid_plan.surviving_theirs_only_guids,
            );

            let b_raw = b_opt.map(|b| {
                remap_wire_guid_raw_changes(&b.raw_node_changes, &ctx.guid_plan.base_guid_remap)
            });
            let o_raw =
                remap_wire_guid_raw_changes(&o.raw_node_changes, &ctx.guid_plan.ours_guid_remap);
            let t_raw =
                remap_wire_guid_raw_changes(&t.raw_node_changes, &ctx.guid_plan.theirs_guid_remap);
            let (mut raw_node_changes, raw_from_theirs) = merge_preserved_guid_map(
                b_raw.as_ref(),
                &o_raw,
                &t_raw,
                &ctx.guid_plan.surviving_ours_only_guids,
                &ctx.guid_plan.surviving_theirs_only_guids,
            );
            for reminted in &ctx.guid_plan.reminted_guids {
                raw_node_changes.remove(reminted);
            }

            // Drop stale raw_node_changes whenever merged sidecars diverge from the kept raw side.
            let stale_raw_guids: Vec<WireGuid> = raw_node_changes
                .keys()
                .copied()
                .filter(|guid| {
                    if raw_from_theirs.contains(guid) {
                        plugin_data.get(guid) != t_plugin.get(guid)
                            || shared_plugin_data.get(guid) != t_shared_plugin.get(guid)
                            || derived_text.get(guid) != t_dt.get(guid)
                            || node_unmodeled_fields.get(guid) != t_unmodeled.get(guid)
                    } else {
                        plugin_data.get(guid) != o_plugin.get(guid)
                            || shared_plugin_data.get(guid) != o_shared_plugin.get(guid)
                            || derived_text.get(guid) != o_dt.get(guid)
                            || node_unmodeled_fields.get(guid) != o_unmodeled.get(guid)
                    }
                })
                .collect();
            for guid in stale_raw_guids {
                raw_node_changes.remove(&guid);
            }

            let b_s2w = b_opt.map(|b| {
                let mut m = remap_node_id_map(&b.source_to_wire, ctx.base_remap);
                for g in m.values_mut() {
                    if let Some(&mapped) = ctx.guid_plan.base_guid_remap.get(g) {
                        *g = mapped;
                    }
                }
                m
            });
            let mut o_s2w = remap_node_id_map(&o.source_to_wire, ctx.ours_remap);
            for g in o_s2w.values_mut() {
                if let Some(&mapped) = ctx.guid_plan.ours_guid_remap.get(g) {
                    *g = mapped;
                }
            }
            let mut t_s2w = remap_node_id_map(&t.source_to_wire, ctx.theirs_remap);
            for g in t_s2w.values_mut() {
                if let Some(&mapped) = ctx.guid_plan.theirs_guid_remap.get(g) {
                    *g = mapped;
                }
            }
            let mut source_to_wire = merge_preserved_map(b_s2w.as_ref(), &o_s2w, &t_s2w);
            for (page_id, &wg) in &ctx.guid_plan.page_guids {
                source_to_wire.insert(page_id.clone(), wg);
            }
            for (id, meta) in ctx.surviving_meta {
                if let Some(wg) = meta.wire_guid {
                    source_to_wire.insert(id.clone(), wg);
                }
            }
            source_to_wire.retain(|id, _| ctx.surviving_ids.contains(id));

            let b_nd = b_opt.map(|b| remap_node_id_map(&b.baseline_node_digests, ctx.base_remap));
            let o_nd = remap_node_id_map(&o.baseline_node_digests, ctx.ours_remap);
            let t_nd = remap_node_id_map(&t.baseline_node_digests, ctx.theirs_remap);
            let mut baseline_node_digests = merge_preserved_map(b_nd.as_ref(), &o_nd, &t_nd);
            for (id, meta) in ctx.surviving_meta {
                let chosen_digest = match meta.origin {
                    EntityOrigin::Ours => meta
                        .ours_old_id
                        .as_ref()
                        .and_then(|old| o.baseline_node_digests.get(old))
                        .or_else(|| {
                            meta.base_old_id.as_ref().and_then(|old| {
                                b_opt.and_then(|b| b.baseline_node_digests.get(old))
                            })
                        })
                        .cloned(),
                    EntityOrigin::Theirs => meta
                        .theirs_old_id
                        .as_ref()
                        .and_then(|old| t.baseline_node_digests.get(old))
                        .or_else(|| {
                            meta.base_old_id.as_ref().and_then(|old| {
                                b_opt.and_then(|b| b.baseline_node_digests.get(old))
                            })
                        })
                        .cloned(),
                    EntityOrigin::Base => meta
                        .base_old_id
                        .as_ref()
                        .and_then(|old| b_opt.and_then(|b| b.baseline_node_digests.get(old)))
                        .cloned(),
                    EntityOrigin::Merged => baseline_node_digests.get(id).cloned().or_else(|| {
                        o_nd.get(id)
                            .or_else(|| t_nd.get(id))
                            .or_else(|| b_nd.as_ref().and_then(|m| m.get(id)))
                            .cloned()
                    }),
                };
                if let Some(digest) = chosen_digest {
                    baseline_node_digests.insert(id.clone(), digest);
                }
            }
            baseline_node_digests.retain(|id, _| ctx.surviving_ids.contains(id));

            let mut baseline_collection_digests = merge_preserved_map(
                b_opt.map(|b| &b.baseline_collection_digests),
                &o.baseline_collection_digests,
                &t.baseline_collection_digests,
            );
            baseline_collection_digests.retain(|k, _| ctx.surviving_collections.contains(k));

            let baseline_variable_digests = merge_preserved_map(
                b_opt.map(|b| &b.baseline_variable_digests),
                &o.baseline_variable_digests,
                &t.baseline_variable_digests,
            );

            let mut baseline_style_digests = merge_preserved_map(
                b_opt.map(|b| &b.baseline_style_digests),
                &o.baseline_style_digests,
                &t.baseline_style_digests,
            );
            baseline_style_digests.retain(|k, _| ctx.surviving_styles.contains(k));

            Some(PreservedFigData {
                schema_blob,
                container_version,
                color_profile,
                node_unmodeled_fields,
                node_field_presence,
                derived_text,
                saved_geometry,
                blobs,
                resource_guids: merge_preserved_map(
                    b_opt.map(|b| &b.resource_guids),
                    &o.resource_guids,
                    &t.resource_guids,
                ),
                mode_order: merge_preserved_map(
                    b_opt.map(|b| &b.mode_order),
                    &o.mode_order,
                    &t.mode_order,
                ),
                plugin_data,
                shared_plugin_data,
                raw_node_changes,
                preserved_videos: merge_preserved_map(
                    b_opt.map(|b| &b.preserved_videos),
                    &o.preserved_videos,
                    &t.preserved_videos,
                ),
                asset_wire_to_sha256: merge_preserved_map(
                    b_opt.map(|b| &b.asset_wire_to_sha256),
                    &o.asset_wire_to_sha256,
                    &t.asset_wire_to_sha256,
                ),
                source_to_wire,
                baseline_node_digests,
                baseline_collection_digests,
                baseline_variable_digests,
                baseline_style_digests,
            })
        }
    };
    if let Some(p) = &mut merged_out {
        ensure_required_blobs_or_conflict(
            &mut p.blobs,
            nodes,
            &p.derived_text,
            base,
            ours,
            theirs,
            state,
        );
    }
    merged_out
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

fn find_collection_in<'a>(
    collections: &'a BTreeMap<String, VariableCollection>,
    name: &str,
) -> Option<(&'a str, &'a VariableCollection)> {
    if let Some((k, v)) = collections.get_key_value(name) {
        return Some((k.as_str(), v));
    }
    collections
        .iter()
        .find(|(_, c)| c.name == name)
        .map(|(k, c)| (k.as_str(), c))
}

fn find_style_in<'a>(
    styles: &'a BTreeMap<String, SharedStyle>,
    name: &str,
) -> Option<(&'a str, &'a SharedStyle)> {
    if let Some((k, v)) = styles.get_key_value(name) {
        return Some((k.as_str(), v));
    }
    styles
        .iter()
        .find(|(_, s)| s.name == name)
        .map(|(k, s)| (k.as_str(), s))
}

fn find_bare_variable_in<'a>(
    collections: &'a BTreeMap<String, VariableCollection>,
    name: &str,
) -> Option<(&'a str, &'a VariableCollection, &'a VariableDef)> {
    for (col_key, col) in collections {
        if let Some(var) = col.variables.get(name) {
            return Some((col_key.as_str(), col, var));
        }
    }
    None
}

fn collection_mode_matches(col: &VariableCollection, requested: &str) -> Option<String> {
    if let Some(m) = col.modes.iter().find(|m| m.id == requested) {
        return Some(if !m.id.is_empty() {
            m.id.clone()
        } else {
            m.name.clone()
        });
    }
    if let Some(m) = col.modes.iter().find(|m| m.name == requested) {
        return Some(if !m.id.is_empty() {
            m.id.clone()
        } else {
            m.name.clone()
        });
    }
    if let Some(m) = col
        .modes
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(requested) || m.name.eq_ignore_ascii_case(requested))
    {
        return Some(if !m.id.is_empty() {
            m.id.clone()
        } else {
            m.name.clone()
        });
    }
    if col.default_mode == requested
        || col
            .variables
            .values()
            .any(|v| v.values_by_mode.contains_key(requested))
        || (col.modes.is_empty() && col.variables.is_empty())
    {
        return Some(requested.to_owned());
    }
    None
}

fn collection_canonical_modes(col: &VariableCollection) -> Vec<String> {
    let mut modes = BTreeSet::new();
    for mode in &col.modes {
        let id = if !mode.id.is_empty() {
            mode.id.clone()
        } else {
            mode.name.clone()
        };
        if !id.is_empty() {
            modes.insert(id);
        }
    }
    for var in col.variables.values() {
        for raw_mode in var.values_by_mode.keys() {
            if raw_mode.is_empty() {
                continue;
            }
            let canonical =
                collection_mode_matches(col, raw_mode).unwrap_or_else(|| raw_mode.clone());
            modes.insert(canonical);
        }
    }
    if modes.is_empty() && !col.default_mode.is_empty() {
        modes.insert(col.default_mode.clone());
    }
    modes.into_iter().collect()
}

fn find_value_in_mode_resolved<'a>(
    col: &VariableCollection,
    var_def: &'a VariableDef,
    mode_key: &str,
) -> Option<&'a VariableValue> {
    if let Some(v) = var_def.values_by_mode.get(mode_key) {
        return Some(v);
    }
    if let Some(mode) = col.modes.iter().find(|m| {
        m.id == mode_key
            || m.name == mode_key
            || m.id.eq_ignore_ascii_case(mode_key)
            || m.name.eq_ignore_ascii_case(mode_key)
    }) {
        if let Some(v) = var_def.values_by_mode.get(&mode.id) {
            return Some(v);
        }
        if let Some(v) = var_def.values_by_mode.get(&mode.name) {
            return Some(v);
        }
    }
    None
}

fn lookup_mode_value_resolved<'a>(
    col: &VariableCollection,
    var_def: &'a VariableDef,
    mode_key: &str,
) -> Option<&'a VariableValue> {
    if let Some(v) = find_value_in_mode_resolved(col, var_def, mode_key) {
        return Some(v);
    }
    if !col.default_mode.is_empty()
        && col.default_mode != mode_key
        && let Some(v) = find_value_in_mode_resolved(col, var_def, &col.default_mode)
    {
        return Some(v);
    }
    if col.default_mode.is_empty()
        && let Some(first) = col.modes.first()
    {
        let first_key = if !first.id.is_empty() {
            first.id.as_str()
        } else {
            first.name.as_str()
        };
        if let Some(v) = find_value_in_mode_resolved(col, var_def, first_key) {
            return Some(v);
        }
    }
    None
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
            && let Some((_, collection)) = find_collection_in(collections, col)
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
            && let Some((col_key, col)) = find_collection_in(collections, col_name)
            && let Some(var) = col.variables.get(var_key)
        {
            return Some((
                col_key.to_owned(),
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

fn preserve_referenced_deleted_styles(
    merged_nodes: &BTreeMap<MergeEntityKey, MergedNodeEntry>,
    merged_styles: &mut BTreeMap<String, SharedStyle>,
    base_styles: &BTreeMap<String, SharedStyle>,
    ours_styles: &BTreeMap<String, SharedStyle>,
    theirs_styles: &BTreeMap<String, SharedStyle>,
    state: &mut MergeState,
) {
    let mut resurrected = BTreeSet::new();
    for entry in merged_nodes.values() {
        for style_name in entry.record.style_refs.values() {
            if find_style_in(merged_styles, style_name).is_some() {
                continue;
            }
            let found = find_style_in(ours_styles, style_name)
                .or_else(|| find_style_in(theirs_styles, style_name))
                .or_else(|| find_style_in(base_styles, style_name));
            if let Some((style_key, style)) = found {
                let style_key = style_key.to_owned();
                merged_styles.insert(style_key.clone(), style.clone());
                let target = format!("style:{style_key}");
                if resurrected.insert(target.clone()) {
                    state.push_conflict(
                        target,
                        "existence",
                        opt_json(base_styles.get(&style_key)),
                        opt_json(ours_styles.get(&style_key)),
                        opt_json(theirs_styles.get(&style_key)),
                    );
                }
            }
        }
    }
}

fn preserve_referenced_deleted_pinned_modes(
    merged_nodes: &BTreeMap<MergeEntityKey, MergedNodeEntry>,
    merged_collections: &mut BTreeMap<String, VariableCollection>,
    base_cols: &BTreeMap<String, VariableCollection>,
    ours_cols: &BTreeMap<String, VariableCollection>,
    theirs_cols: &BTreeMap<String, VariableCollection>,
    state: &mut MergeState,
) {
    let mut resurrected_cols = BTreeSet::new();
    let mut resurrected_modes = BTreeSet::new();
    for entry in merged_nodes.values() {
        for (col_ref, mode_ref) in &entry.record.pinned_modes {
            let resolved_col_key =
                if let Some((k, _)) = find_collection_in(merged_collections, col_ref) {
                    Some(k.to_owned())
                } else {
                    let found_col = find_collection_in(ours_cols, col_ref)
                        .or_else(|| find_collection_in(theirs_cols, col_ref))
                        .or_else(|| find_collection_in(base_cols, col_ref));
                    if let Some((col_key, col)) = found_col {
                        let col_key = col_key.to_owned();
                        merged_collections.insert(col_key.clone(), col.clone());
                        let target = format!("collection:{col_key}");
                        if resurrected_cols.insert(target.clone()) {
                            state.push_conflict(
                                target,
                                "existence",
                                opt_json(base_cols.get(&col_key)),
                                opt_json(ours_cols.get(&col_key)),
                                opt_json(theirs_cols.get(&col_key)),
                            );
                        }
                        Some(col_key)
                    } else {
                        None
                    }
                };

            let Some(col_key) = resolved_col_key else {
                continue;
            };
            if let Some(col) = merged_collections.get_mut(&col_key)
                && collection_mode_matches(col, mode_ref).is_none()
            {
                let find_mode = |cols: &BTreeMap<String, VariableCollection>| {
                    cols.get(&col_key).and_then(|c| {
                        c.modes
                            .iter()
                            .find(|m| {
                                m.name == *mode_ref
                                    || m.id == *mode_ref
                                    || m.name.eq_ignore_ascii_case(mode_ref)
                                    || m.id.eq_ignore_ascii_case(mode_ref)
                            })
                            .cloned()
                    })
                };
                if let Some(mode) = find_mode(ours_cols)
                    .or_else(|| find_mode(theirs_cols))
                    .or_else(|| find_mode(base_cols))
                {
                    let mode_id = mode.id.clone();
                    col.modes.push(mode);
                    let dedup_key = (col_key.clone(), mode_id.clone());
                    if resurrected_modes.insert(dedup_key) {
                        state.push_conflict(
                            format!("collection:{col_key}"),
                            format!("modes.{mode_id}"),
                            opt_json(find_mode(base_cols).as_ref()),
                            opt_json(find_mode(ours_cols).as_ref()),
                            opt_json(find_mode(theirs_cols).as_ref()),
                        );
                    }
                }
            }
        }
    }
}

fn preserve_referenced_deleted_tokens(
    merged_nodes: &BTreeMap<MergeEntityKey, MergedNodeEntry>,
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

fn allocate_fresh_node_id(
    key: &MergeEntityKey,
    used_output_ids: &mut BTreeSet<NodeId>,
    reserved_ids: &mut BTreeSet<NodeId>,
) -> NodeId {
    let base_name = match key {
        MergeEntityKey::Source(sid) => format!("source-{}", sid.as_str()),
        MergeEntityKey::RawNode(nid) => format!("node-{}", nid.as_str()),
    };
    let first = NodeId::new(base_name.clone());
    if !used_output_ids.contains(&first) && !reserved_ids.contains(&first) {
        used_output_ids.insert(first.clone());
        reserved_ids.insert(first.clone());
        return first;
    }
    let mut suffix = 2u64;
    loop {
        let candidate = NodeId::new(format!("{base_name}-{suffix}"));
        if !used_output_ids.contains(&candidate) && !reserved_ids.contains(&candidate) {
            used_output_ids.insert(candidate.clone());
            reserved_ids.insert(candidate.clone());
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}

fn build_id_remap(
    idx: &MergeDocIndex<'_>,
    key_to_output_id: &BTreeMap<MergeEntityKey, NodeId>,
) -> BTreeMap<NodeId, NodeId> {
    let mut remap = BTreeMap::new();
    for (old_id, key) in &idx.key_of_id {
        if let Some(new_id) = key_to_output_id.get(key)
            && *old_id != new_id
        {
            remap.insert((*old_id).clone(), new_id.clone());
        }
    }
    remap
}

fn reconcile_sibling_order_keys(sibling_ids: &[NodeId], nodes: &mut BTreeMap<NodeId, NodeRecord>) {
    if sibling_ids.is_empty() {
        return;
    }

    let final_keys = {
        let current: Vec<&str> = sibling_ids
            .iter()
            .map(|id| nodes.get(id).map_or("", |n| n.order_key.as_str()))
            .collect();

        if current.iter().all(|k| is_valid_order_key(k)) && current.windows(2).all(|w| w[0] < w[1])
        {
            return;
        }

        let mut repaired: Vec<String> = Vec::with_capacity(sibling_ids.len());
        let mut idx = 0usize;
        let mut repaired_ok = true;
        while idx < sibling_ids.len() {
            let prev = repaired.last().map(String::as_str);
            let cur = current[idx];
            if is_valid_order_key(cur) && prev.is_none_or(|p| p < cur) {
                repaired.push(cur.to_owned());
                idx += 1;
                continue;
            }

            let next_anchor_idx = ((idx + 1)..sibling_ids.len()).find(|&j| {
                let cand = current[j];
                is_valid_order_key(cand) && prev.is_none_or(|p| p < cand)
            });
            let upper = next_anchor_idx.map(|j| current[j]);
            let run_end = next_anchor_idx.unwrap_or(sibling_ids.len());
            let mut lo: Option<String> = prev.map(str::to_owned);
            for _ in idx..run_end {
                match order_key_between(lo.as_deref(), upper) {
                    Ok(next_key) => {
                        repaired.push(next_key.clone());
                        lo = Some(next_key);
                    }
                    Err(_) => {
                        repaired_ok = false;
                        break;
                    }
                }
            }
            if !repaired_ok {
                break;
            }
            idx = run_end;
        }

        if repaired_ok
            && repaired.len() == sibling_ids.len()
            && repaired.iter().all(|k| is_valid_order_key(k))
            && repaired.windows(2).all(|w| w[0] < w[1])
        {
            repaired
        } else {
            generate_order_keys(sibling_ids.len())
        }
    };

    for (id, key) in sibling_ids.iter().zip(final_keys) {
        if let Some(node) = nodes.get_mut(id) {
            node.order_key = key;
        }
    }
}

fn collect_all_known_wire_guids(docs: [&AkDesignDocument; 3]) -> BTreeSet<WireGuid> {
    let mut guids = BTreeSet::new();
    for doc in docs {
        for node in doc.nodes.values() {
            if let Some(g) = node.wire_guid {
                guids.insert(g);
            }
        }
        if let Some(p) = &doc.preserved {
            guids.extend(p.node_unmodeled_fields.keys().copied());
            guids.extend(p.node_field_presence.keys().copied());
            guids.extend(p.derived_text.keys().copied());
            guids.extend(p.saved_geometry.keys().copied());
            guids.extend(p.resource_guids.values().copied());
            guids.extend(p.plugin_data.keys().copied());
            guids.extend(p.shared_plugin_data.keys().copied());
            guids.extend(p.raw_node_changes.keys().copied());
            guids.extend(p.source_to_wire.values().copied());
        }
    }
    guids
}

fn lookup_branch_wire_guid(doc: &AkDesignDocument, node: Option<&NodeRecord>) -> Option<WireGuid> {
    let n = node?;
    n.wire_guid.or_else(|| {
        doc.preserved
            .as_deref()
            .and_then(|p| p.source_to_wire.get(&n.id).copied())
    })
}

#[allow(clippy::too_many_arguments)]
fn reconcile_wire_guids(
    merged_nodes: &mut BTreeMap<MergeEntityKey, MergedNodeEntry>,
    pages: &[PageMeta],
    base_n: &AkDesignDocument,
    ours_n: &AkDesignDocument,
    theirs_n: &AkDesignDocument,
    base_idx: &MergeDocIndex<'_>,
    ours_idx: &MergeDocIndex<'_>,
    theirs_idx: &MergeDocIndex<'_>,
) -> (WireGuidReconcilePlan, BTreeMap<NodeId, SurvivingEntityMeta>) {
    let mut all_known_guids = collect_all_known_wire_guids([base_n, ours_n, theirs_n]);
    let mut used_guids: BTreeSet<WireGuid> = BTreeSet::new();

    let mut plan = WireGuidReconcilePlan {
        base_guid_remap: BTreeMap::new(),
        ours_guid_remap: BTreeMap::new(),
        theirs_guid_remap: BTreeMap::new(),
        reminted_guids: BTreeSet::new(),
        surviving_ours_only_guids: BTreeSet::new(),
        surviving_theirs_only_guids: BTreeSet::new(),
        page_guids: BTreeMap::new(),
    };

    let ours_page_ids: BTreeSet<&NodeId> = ours_n.pages.iter().map(|p| &p.id).collect();
    let theirs_page_ids: BTreeSet<&NodeId> = theirs_n.pages.iter().map(|p| &p.id).collect();

    // Reconcile PageMeta GUIDs (non-theirs-only pages first so colliding theirs pages take fresh GUIDs).
    let ordered_pages: Vec<&PageMeta> = pages
        .iter()
        .filter(|p| ours_page_ids.contains(&p.id) || !theirs_page_ids.contains(&p.id))
        .chain(
            pages
                .iter()
                .filter(|p| !ours_page_ids.contains(&p.id) && theirs_page_ids.contains(&p.id)),
        )
        .collect();

    for page in ordered_pages {
        let in_ours = ours_page_ids.contains(&page.id);
        let in_theirs = theirs_page_ids.contains(&page.id);
        let b_pg = base_n
            .preserved
            .as_deref()
            .and_then(|p| p.source_to_wire.get(&page.id).copied());
        let o_pg = ours_n
            .preserved
            .as_deref()
            .and_then(|p| p.source_to_wire.get(&page.id).copied());
        let t_pg = theirs_n
            .preserved
            .as_deref()
            .and_then(|p| p.source_to_wire.get(&page.id).copied());

        let candidate_guid = if in_ours {
            o_pg.or(t_pg).or(b_pg)
        } else if in_theirs {
            t_pg.or(b_pg)
        } else {
            b_pg
        };

        if let Some(cand) = candidate_guid {
            let final_guid = if used_guids.insert(cand) {
                cand
            } else {
                let fresh = mint_wire_guid(
                    &format!("vcs-merge:page:{}", page.id.as_str()),
                    &all_known_guids,
                );
                used_guids.insert(fresh);
                all_known_guids.insert(fresh);
                plan.reminted_guids.insert(fresh);
                fresh
            };

            if let Some(bg) = b_pg
                && bg != final_guid
            {
                plan.base_guid_remap.insert(bg, final_guid);
            }
            if let Some(og) = o_pg
                && og != final_guid
            {
                plan.ours_guid_remap.insert(og, final_guid);
            }
            if let Some(tg) = t_pg
                && tg != final_guid
            {
                plan.theirs_guid_remap.insert(tg, final_guid);
            }
            if in_ours && !in_theirs {
                plan.surviving_ours_only_guids.insert(final_guid);
            } else if in_theirs && !in_ours {
                plan.surviving_theirs_only_guids.insert(final_guid);
            }
            plan.page_guids.insert(page.id.clone(), final_guid);
        }
    }

    let mut surviving_meta: BTreeMap<NodeId, SurvivingEntityMeta> = BTreeMap::new();

    // Process Merged/Ours/Base nodes first so newly added colliding Theirs nodes take fresh GUIDs.
    let ordered_keys: Vec<MergeEntityKey> = merged_nodes
        .iter()
        .filter(|(_, e)| e.origin != EntityOrigin::Theirs)
        .map(|(k, _)| k.clone())
        .chain(
            merged_nodes
                .iter()
                .filter(|(_, e)| e.origin == EntityOrigin::Theirs)
                .map(|(k, _)| k.clone()),
        )
        .collect();

    for key in ordered_keys {
        let Some(entry) = merged_nodes.get_mut(&key) else {
            continue;
        };
        let b_node = base_idx.by_key.get(&key).copied();
        let o_node = ours_idx.by_key.get(&key).copied();
        let t_node = theirs_idx.by_key.get(&key).copied();
        let b_guid = lookup_branch_wire_guid(base_n, b_node);
        let o_guid = lookup_branch_wire_guid(ours_n, o_node);
        let t_guid = lookup_branch_wire_guid(theirs_n, t_node);

        let final_guid = if entry.record.kind == NodeKind::Canvas
            && let Some(&page_guid) = plan.page_guids.get(&entry.record.id)
        {
            Some(page_guid)
        } else {
            let candidate_guid = match entry.origin {
                EntityOrigin::Ours => o_guid.or(b_guid),
                EntityOrigin::Theirs => t_guid.or(b_guid),
                EntityOrigin::Base => b_guid,
                EntityOrigin::Merged => o_guid.or(t_guid).or(b_guid),
            };
            candidate_guid.map(|cand| {
                if used_guids.insert(cand) {
                    cand
                } else {
                    let fresh = mint_wire_guid(
                        &format!("vcs-merge:{}", entry.record.id.as_str()),
                        &all_known_guids,
                    );
                    used_guids.insert(fresh);
                    all_known_guids.insert(fresh);
                    plan.reminted_guids.insert(fresh);
                    fresh
                }
            })
        };

        if let Some(fg) = final_guid {
            entry.record.wire_guid = Some(fg);
            if let Some(bg) = b_guid
                && bg != fg
            {
                plan.base_guid_remap.insert(bg, fg);
            }
            if let Some(og) = o_guid
                && og != fg
            {
                plan.ours_guid_remap.insert(og, fg);
            }
            if let Some(tg) = t_guid
                && tg != fg
            {
                plan.theirs_guid_remap.insert(tg, fg);
            }
            if entry.origin == EntityOrigin::Ours && t_node.is_none() {
                plan.surviving_ours_only_guids.insert(fg);
            } else if entry.origin == EntityOrigin::Theirs && o_node.is_none() {
                plan.surviving_theirs_only_guids.insert(fg);
            }
        }

        surviving_meta.insert(
            entry.record.id.clone(),
            SurvivingEntityMeta {
                origin: entry.origin,
                wire_guid: final_guid,
                ours_old_id: o_node.map(|n| n.id.clone()),
                theirs_old_id: t_node.map(|n| n.id.clone()),
                base_old_id: b_node.map(|n| n.id.clone()),
            },
        );
    }

    (plan, surviving_meta)
}

struct SurvivingNodeDep<'a> {
    parent: ParentRef,
    component: Option<MergeEntityKey>,
    kind: NodeKind,
    prefer_theirs: bool,
    overrides: &'a [InstanceOverride],
}

fn lookup_resurrection_source<'a, 'b>(
    key: &MergeEntityKey,
    base_idx: &'b MergeDocIndex<'a>,
    ours_idx: &'b MergeDocIndex<'a>,
    theirs_idx: &'b MergeDocIndex<'a>,
) -> Option<(&'b MergeDocIndex<'a>, &'a NodeRecord, EntityOrigin)> {
    if let Some(&n) = ours_idx.by_key.get(key) {
        Some((ours_idx, n, EntityOrigin::Ours))
    } else if let Some(&n) = theirs_idx.by_key.get(key) {
        Some((theirs_idx, n, EntityOrigin::Theirs))
    } else if let Some(&n) = base_idx.by_key.get(key) {
        Some((base_idx, n, EntityOrigin::Base))
    } else {
        None
    }
}

fn find_resurrectable_variant_key<'a>(
    comp_set_key: &MergeEntityKey,
    inst_overrides: &[InstanceOverride],
    prefer_theirs: bool,
    base_idx: &MergeDocIndex<'a>,
    ours_idx: &MergeDocIndex<'a>,
    theirs_idx: &MergeDocIndex<'a>,
    is_present: impl Fn(&MergeEntityKey) -> bool,
) -> Option<MergeEntityKey> {
    let expected_parent = LogicalParent::Node(comp_set_key.clone());
    let is_valid_candidate = |v_key: &MergeEntityKey| -> bool {
        if is_present(v_key) {
            return false;
        }
        lookup_resurrection_source(v_key, base_idx, ours_idx, theirs_idx).is_some_and(
            |(res_idx, res_node, _)| {
                res_node.kind == NodeKind::Component
                    && res_idx.parent_ref(res_node).logical() == expected_parent
            },
        )
    };

    let branch_order = if prefer_theirs {
        [theirs_idx, ours_idx, base_idx]
    } else {
        [ours_idx, theirs_idx, base_idx]
    };

    for idx in branch_order {
        let Some(&set_node) = idx.by_key.get(comp_set_key) else {
            continue;
        };
        if set_node.kind != NodeKind::ComponentSet {
            continue;
        }
        if let Some(variant) = select_component_variant(idx.doc, set_node, inst_overrides) {
            let v_key = idx.resolve_node_key(&variant.id);
            if is_valid_candidate(&v_key) {
                return Some(v_key);
            }
        }
        for child_id in &set_node.children {
            if let Some(child) = idx.doc.nodes.get(child_id)
                && child.kind == NodeKind::Component
            {
                let v_key = idx.resolve_node_key(child_id);
                if is_valid_candidate(&v_key) {
                    return Some(v_key);
                }
            }
        }
    }
    None
}

fn compute_surviving_keys<'a>(
    all_node_keys: &BTreeSet<MergeEntityKey>,
    base_idx: &MergeDocIndex<'a>,
    ours_idx: &MergeDocIndex<'a>,
    theirs_idx: &MergeDocIndex<'a>,
) -> BTreeSet<MergeEntityKey> {
    let mut deps: BTreeMap<MergeEntityKey, SurvivingNodeDep<'a>> = BTreeMap::new();

    for key in all_node_keys {
        let b = base_idx.by_key.get(key).copied();
        let o = ours_idx.by_key.get(key).copied();
        let t = theirs_idx.by_key.get(key).copied();
        match (b, o, t) {
            (None, Some(on), None) | (None, Some(on), Some(_)) => {
                let comp = (on.kind == NodeKind::Instance)
                    .then(|| {
                        on.component_id
                            .as_ref()
                            .map(|id| ours_idx.resolve_node_key(id))
                    })
                    .flatten();
                deps.insert(
                    key.clone(),
                    SurvivingNodeDep {
                        parent: ours_idx.parent_ref(on),
                        component: comp,
                        kind: on.kind,
                        prefer_theirs: false,
                        overrides: &on.instance_overrides,
                    },
                );
            }
            (None, None, Some(tn)) => {
                let comp = (tn.kind == NodeKind::Instance)
                    .then(|| {
                        tn.component_id
                            .as_ref()
                            .map(|id| theirs_idx.resolve_node_key(id))
                    })
                    .flatten();
                deps.insert(
                    key.clone(),
                    SurvivingNodeDep {
                        parent: theirs_idx.parent_ref(tn),
                        component: comp,
                        kind: tn.kind,
                        prefer_theirs: true,
                        overrides: &tn.instance_overrides,
                    },
                );
            }
            (Some(bn), Some(on), None) => {
                if !node_semantically_equal(base_idx, bn, ours_idx, on) {
                    let comp = (on.kind == NodeKind::Instance)
                        .then(|| {
                            on.component_id
                                .as_ref()
                                .map(|id| ours_idx.resolve_node_key(id))
                        })
                        .flatten();
                    deps.insert(
                        key.clone(),
                        SurvivingNodeDep {
                            parent: ours_idx.parent_ref(on),
                            component: comp,
                            kind: on.kind,
                            prefer_theirs: false,
                            overrides: &on.instance_overrides,
                        },
                    );
                }
            }
            (Some(bn), Some(on), Some(tn)) => {
                let bp = base_idx.parent_ref(bn);
                let op = ours_idx.parent_ref(on);
                let tp = theirs_idx.parent_ref(tn);
                let parent = if op.logical() == tp.logical() {
                    op
                } else if op.logical() == bp.logical() {
                    tp
                } else {
                    op
                };
                let kind = if on.kind == tn.kind {
                    on.kind
                } else if on.kind == bn.kind {
                    tn.kind
                } else {
                    on.kind
                };
                let comp = if kind == NodeKind::Instance {
                    let bc = bn
                        .component_id
                        .as_ref()
                        .map(|id| base_idx.resolve_node_key(id));
                    let oc = on
                        .component_id
                        .as_ref()
                        .map(|id| ours_idx.resolve_node_key(id));
                    let tc = tn
                        .component_id
                        .as_ref()
                        .map(|id| theirs_idx.resolve_node_key(id));
                    if oc == tc {
                        oc
                    } else if oc == bc {
                        tc
                    } else {
                        oc
                    }
                } else {
                    None
                };
                let overrides = if on.instance_overrides == bn.instance_overrides {
                    &tn.instance_overrides
                } else {
                    &on.instance_overrides
                };
                deps.insert(
                    key.clone(),
                    SurvivingNodeDep {
                        parent,
                        component: comp,
                        kind,
                        prefer_theirs: false,
                        overrides,
                    },
                );
            }
            _ => {}
        }
    }

    // Close surviving set over resurrected parent, component, and ComponentSet variant dependencies before ID allocation.
    loop {
        let mut sets_with_variant: BTreeSet<MergeEntityKey> = BTreeSet::new();
        for dep in deps.values() {
            if dep.kind == NodeKind::Component
                && let LogicalParent::Node(p_key) = dep.parent.logical()
            {
                sets_with_variant.insert(p_key);
            }
        }
        let mut newly_needed: BTreeSet<MergeEntityKey> = BTreeSet::new();
        for dep in deps.values() {
            if let ParentRef::Node(p_key) = &dep.parent
                && !deps.contains_key(p_key)
                && (ours_idx.by_key.contains_key(p_key)
                    || theirs_idx.by_key.contains_key(p_key)
                    || base_idx.by_key.contains_key(p_key))
            {
                newly_needed.insert(p_key.clone());
            }
            if let Some(comp_key) = &dep.component {
                if !deps.contains_key(comp_key)
                    && (ours_idx.by_key.contains_key(comp_key)
                        || theirs_idx.by_key.contains_key(comp_key)
                        || base_idx.by_key.contains_key(comp_key))
                {
                    newly_needed.insert(comp_key.clone());
                } else if dep.kind == NodeKind::Instance
                    && deps
                        .get(comp_key)
                        .is_some_and(|target| target.kind == NodeKind::ComponentSet)
                    && !sets_with_variant.contains(comp_key)
                    && let Some(variant_key) = find_resurrectable_variant_key(
                        comp_key,
                        dep.overrides,
                        dep.prefer_theirs,
                        base_idx,
                        ours_idx,
                        theirs_idx,
                        |k| deps.contains_key(k),
                    )
                {
                    newly_needed.insert(variant_key);
                }
            }
        }
        if newly_needed.is_empty() {
            break;
        }
        for dep_key in newly_needed {
            let Some((src_idx, src_node, origin)) =
                lookup_resurrection_source(&dep_key, base_idx, ours_idx, theirs_idx)
            else {
                continue;
            };
            let comp = (src_node.kind == NodeKind::Instance)
                .then(|| {
                    src_node
                        .component_id
                        .as_ref()
                        .map(|id| src_idx.resolve_node_key(id))
                })
                .flatten();
            deps.insert(
                dep_key,
                SurvivingNodeDep {
                    parent: src_idx.parent_ref(src_node),
                    component: comp,
                    kind: src_node.kind,
                    prefer_theirs: origin == EntityOrigin::Theirs,
                    overrides: &src_node.instance_overrides,
                },
            );
        }
    }

    deps.into_keys().collect()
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

    // Reconcile colliding blob indices on `theirs` BEFORE comparing/merging vectors and sidecars.
    let (premerged_blobs, theirs_blob_remap) = if let (Some(o_p), Some(t_p)) =
        (ours_n.preserved.as_deref(), theirs_n.preserved.as_deref())
    {
        let (blobs, remap) = merge_preserved_blobs_with_remap(
            base_n.preserved.as_deref().map(|b| &b.blobs),
            &o_p.blobs,
            &t_p.blobs,
        )?;
        (Some(blobs), remap)
    } else {
        (None, BTreeMap::new())
    };
    let theirs_opaque_blob_conflicts = remap_theirs_branch_blobs(&mut theirs_n, &theirs_blob_remap);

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

    let ambiguous_source_ids = collect_ambiguous_source_ids(&[&base_n, &ours_n, &theirs_n]);
    let base_idx = MergeDocIndex::build(&base_n, &ambiguous_source_ids);
    let ours_idx = MergeDocIndex::build(&ours_n, &ambiguous_source_ids);
    let theirs_idx = MergeDocIndex::build(&theirs_n, &ambiguous_source_ids);

    let all_node_keys: BTreeSet<MergeEntityKey> = base_idx
        .by_key
        .keys()
        .chain(ours_idx.by_key.keys())
        .chain(theirs_idx.by_key.keys())
        .cloned()
        .collect();

    let mut used_output_ids: BTreeSet<NodeId> = BTreeSet::new();
    let mut reserved_ids: BTreeSet<NodeId> = BTreeSet::new();
    for doc in [&base_n, &ours_n, &theirs_n] {
        for page in &doc.pages {
            reserved_ids.insert(page.id.clone());
            let is_canvas_node = doc
                .nodes
                .get(&page.id)
                .is_some_and(|n| n.kind == NodeKind::Canvas);
            if !is_canvas_node {
                used_output_ids.insert(page.id.clone());
            }
        }
        for id in doc.nodes.keys() {
            reserved_ids.insert(id.clone());
        }
        if let Some(preserved) = &doc.preserved {
            for id in preserved.source_to_wire.keys() {
                reserved_ids.insert(id.clone());
            }
            for id in preserved.baseline_node_digests.keys() {
                reserved_ids.insert(id.clone());
            }
        }
    }

    // Reserve surviving (including resurrected) RawNode IDs first so raw nodes keep their identity.
    let surviving_keys = compute_surviving_keys(&all_node_keys, &base_idx, &ours_idx, &theirs_idx);
    let mut allocation_order: Vec<&MergeEntityKey> = Vec::with_capacity(all_node_keys.len());
    allocation_order.extend(
        all_node_keys
            .iter()
            .filter(|k| matches!(k, MergeEntityKey::RawNode(_)) && surviving_keys.contains(*k)),
    );
    allocation_order.extend(
        all_node_keys
            .iter()
            .filter(|k| matches!(k, MergeEntityKey::Source(_)) && surviving_keys.contains(*k)),
    );
    allocation_order.extend(
        all_node_keys
            .iter()
            .filter(|k| !surviving_keys.contains(*k)),
    );

    let mut key_to_output_id: BTreeMap<MergeEntityKey, NodeId> = BTreeMap::new();
    for key in allocation_order {
        let preferred = ours_idx
            .by_key
            .get(key)
            .or_else(|| theirs_idx.by_key.get(key))
            .or_else(|| base_idx.by_key.get(key))
            .map(|n| n.id.clone())
            .unwrap_or_else(|| NodeId::new(key.as_str()));
        let chosen = if !preferred.as_str().is_empty() && used_output_ids.insert(preferred.clone())
        {
            reserved_ids.insert(preferred.clone());
            preferred
        } else {
            allocate_fresh_node_id(key, &mut used_output_ids, &mut reserved_ids)
        };
        key_to_output_id.insert(key.clone(), chosen);
    }

    let base_remap = build_id_remap(&base_idx, &key_to_output_id);
    let ours_remap = build_id_remap(&ours_idx, &key_to_output_id);
    let theirs_remap = build_id_remap(&theirs_idx, &key_to_output_id);

    let mut merged_nodes: BTreeMap<MergeEntityKey, MergedNodeEntry> = BTreeMap::new();
    let mut existence_conflicts: BTreeSet<MergeEntityKey> = BTreeSet::new();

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
                        record: clone_node_for_output(
                            &ours_idx,
                            on,
                            out_id,
                            &key_to_output_id,
                            &ours_remap,
                        ),
                        parent: op.clone(),
                        parent_from_theirs: false,
                        base_parent: None,
                        ours_parent: Some(op),
                        theirs_parent: None,
                        origin: EntityOrigin::Ours,
                    },
                );
            }
            (None, None, Some(tn)) => {
                state.auto_merged_count += 1;
                let tp = theirs_idx.parent_ref(tn);
                merged_nodes.insert(
                    key.clone(),
                    MergedNodeEntry {
                        record: clone_node_for_output(
                            &theirs_idx,
                            tn,
                            out_id,
                            &key_to_output_id,
                            &theirs_remap,
                        ),
                        parent: tp.clone(),
                        parent_from_theirs: true,
                        base_parent: None,
                        ours_parent: None,
                        theirs_parent: Some(tp),
                        origin: EntityOrigin::Theirs,
                    },
                );
            }
            (None, Some(on), Some(tn)) => {
                if node_semantically_equal(&ours_idx, on, &theirs_idx, tn) {
                    state.auto_merged_count += 1;
                } else {
                    existence_conflicts.insert(key.clone());
                    state.push_conflict(
                        key.to_string(),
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
                        record: clone_node_for_output(
                            &ours_idx,
                            on,
                            out_id,
                            &key_to_output_id,
                            &ours_remap,
                        ),
                        parent: op.clone(),
                        parent_from_theirs: false,
                        base_parent: None,
                        ours_parent: Some(op),
                        theirs_parent: Some(tp),
                        origin: EntityOrigin::Ours,
                    },
                );
            }
            (Some(bn), Some(on), None) => {
                if node_semantically_equal(&base_idx, bn, &ours_idx, on) {
                    state.auto_merged_count += 1;
                } else {
                    existence_conflicts.insert(key.clone());
                    state.push_conflict(
                        key.to_string(),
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
                            record: clone_node_for_output(
                                &ours_idx,
                                on,
                                out_id,
                                &key_to_output_id,
                                &ours_remap,
                            ),
                            parent: op.clone(),
                            parent_from_theirs: false,
                            base_parent: Some(bp),
                            ours_parent: Some(op),
                            theirs_parent: None,
                            origin: EntityOrigin::Ours,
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
                        key.to_string(),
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
                    &base_remap,
                    &ours_remap,
                    &theirs_remap,
                    &mut state,
                );
                merged_nodes.insert(key.clone(), entry);
            }
            _ => {}
        }
    }

    // Resurrect deleted ancestor, component, or ComponentSet variant nodes required by surviving nodes.
    let output_id_to_key: BTreeMap<&NodeId, &MergeEntityKey> =
        key_to_output_id.iter().map(|(key, id)| (id, key)).collect();
    loop {
        let mut sets_with_variant: BTreeSet<MergeEntityKey> = BTreeSet::new();
        for entry in merged_nodes.values() {
            if entry.record.kind == NodeKind::Component
                && let LogicalParent::Node(p_key) = entry.parent.logical()
            {
                sets_with_variant.insert(p_key);
            }
        }
        let mut needed: BTreeSet<MergeEntityKey> = BTreeSet::new();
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
                && let Some(&comp_key) = output_id_to_key.get(cid)
            {
                if !merged_nodes.contains_key(comp_key)
                    && (ours_idx.by_key.contains_key(comp_key)
                        || theirs_idx.by_key.contains_key(comp_key)
                        || base_idx.by_key.contains_key(comp_key))
                {
                    needed.insert(comp_key.clone());
                } else if merged_nodes
                    .get(comp_key)
                    .is_some_and(|target| target.record.kind == NodeKind::ComponentSet)
                    && !sets_with_variant.contains(comp_key)
                    && let Some(variant_key) = find_resurrectable_variant_key(
                        comp_key,
                        &entry.record.instance_overrides,
                        entry.origin == EntityOrigin::Theirs,
                        &base_idx,
                        &ours_idx,
                        &theirs_idx,
                        |k| merged_nodes.contains_key(k),
                    )
                {
                    needed.insert(variant_key);
                }
            }
        }
        if needed.is_empty() {
            break;
        }
        for dep_key in needed {
            let Some((src_idx, src_node, origin)) =
                lookup_resurrection_source(&dep_key, &base_idx, &ours_idx, &theirs_idx)
            else {
                continue;
            };
            let src_remap = match origin {
                EntityOrigin::Ours => &ours_remap,
                EntityOrigin::Theirs => &theirs_remap,
                EntityOrigin::Base | EntityOrigin::Merged => &base_remap,
            };
            let out_id = key_to_output_id[&dep_key].clone();
            let p_ref = src_idx.parent_ref(src_node);
            merged_nodes.insert(
                dep_key.clone(),
                MergedNodeEntry {
                    record: clone_node_for_output(
                        src_idx,
                        src_node,
                        out_id,
                        &key_to_output_id,
                        src_remap,
                    ),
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
                    origin,
                },
            );
            if existence_conflicts.insert(dep_key.clone()) {
                state.push_conflict(
                    dep_key.to_string(),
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

    let order_keys: BTreeMap<MergeEntityKey, String> = merged_nodes
        .iter()
        .map(|(k, e)| (k.clone(), e.record.order_key.clone()))
        .collect();

    let mut roots_by_page: BTreeMap<String, BTreeSet<MergeEntityKey>> = BTreeMap::new();
    let mut children_by_parent: BTreeMap<MergeEntityKey, BTreeSet<MergeEntityKey>> =
        BTreeMap::new();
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
            let b_roots: Vec<MergeEntityKey> = bp
                .map(|p| {
                    p.root_children
                        .iter()
                        .map(|id| base_idx.resolve_node_key(id))
                        .collect()
                })
                .unwrap_or_default();
            let o_roots: Vec<MergeEntityKey> = op
                .map(|p| {
                    p.root_children
                        .iter()
                        .map(|id| ours_idx.resolve_node_key(id))
                        .collect()
                })
                .unwrap_or_default();
            let t_roots: Vec<MergeEntityKey> = tp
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

    let empty_children: BTreeSet<MergeEntityKey> = BTreeSet::new();
    for (key, entry) in &mut merged_nodes {
        entry.record.parent = match &entry.parent {
            ParentRef::Node(p_key) => Some(
                key_to_output_id
                    .get(p_key)
                    .cloned()
                    .unwrap_or_else(|| NodeId::new(p_key.as_str())),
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
        let key_label = key.to_string();
        let ordered_children = state.merge_ordered_ids(
            &key_label,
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
    let mut styles = merge_styles(&base_n.styles, &ours_n.styles, &theirs_n.styles, &mut state);
    let code_connect = merge_code_connect(
        &base_n.code_connect,
        &ours_n.code_connect,
        &theirs_n.code_connect,
        &base_remap,
        &ours_remap,
        &theirs_remap,
        &mut state,
    );

    preserve_referenced_deleted_styles(
        &merged_nodes,
        &mut styles,
        &base_n.styles,
        &ours_n.styles,
        &theirs_n.styles,
        &mut state,
    );
    preserve_referenced_deleted_pinned_modes(
        &merged_nodes,
        &mut collections,
        &base_n.collections,
        &ours_n.collections,
        &theirs_n.collections,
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

    let (guid_plan, surviving_meta) = reconcile_wire_guids(
        &mut merged_nodes,
        &pages,
        &base_n,
        &ours_n,
        &theirs_n,
        &base_idx,
        &ours_idx,
        &theirs_idx,
    );

    let mut nodes: BTreeMap<NodeId, NodeRecord> = merged_nodes
        .into_values()
        .map(|entry| (entry.record.id.clone(), entry.record))
        .collect();

    for page in &pages {
        reconcile_sibling_order_keys(&page.root_children, &mut nodes);
    }
    let parent_child_lists: Vec<Vec<NodeId>> = nodes
        .values()
        .filter(|n| !n.children.is_empty())
        .map(|n| n.children.clone())
        .collect();
    for children in &parent_child_lists {
        reconcile_sibling_order_keys(children, &mut nodes);
    }

    let surviving_node_ids: BTreeSet<NodeId> = nodes.keys().cloned().collect();
    let surviving_ids_with_pages: BTreeSet<NodeId> = surviving_node_ids
        .iter()
        .cloned()
        .chain(pages.iter().map(|p| p.id.clone()))
        .collect();
    let surviving_collections: BTreeSet<String> = collections.keys().cloned().collect();
    let surviving_styles: BTreeSet<String> = styles.keys().cloned().collect();

    let preserved_ctx = PreservedMergeContext {
        base_remap: &base_remap,
        ours_remap: &ours_remap,
        theirs_remap: &theirs_remap,
        guid_plan: &guid_plan,
        merged_color_profile: doc_color_profile,
        premerged_blobs,
        theirs_opaque_blob_conflicts: &theirs_opaque_blob_conflicts,
        surviving_ids: &surviving_ids_with_pages,
        surviving_collections: &surviving_collections,
        surviving_styles: &surviving_styles,
        surviving_meta: &surviving_meta,
    };
    let preserved = merge_preserved(
        base_n.preserved.as_deref(),
        ours_n.preserved.as_deref(),
        theirs_n.preserved.as_deref(),
        preserved_ctx,
        &nodes,
        &mut state,
    )
    .map(Into::into);

    let provenance = merge_provenance(
        &base_n.provenance,
        &ours_n.provenance,
        &theirs_n.provenance,
        &ours_remap,
        &theirs_remap,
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

const EMPTY_SLOT_OVERRIDE_PREFIX: &str = "__akort_empty_slot__:";

fn is_internal_slot_override(target_path: &str, value: &OverrideValue) -> bool {
    if let Some(slot_name) = target_path.strip_prefix(EMPTY_SLOT_OVERRIDE_PREFIX)
        && !slot_name.is_empty()
        && matches!(value, OverrideValue::Property(serde_json::Value::Array(arr)) if arr.is_empty())
    {
        return true;
    }
    if let Some(slot_name) = target_path.strip_prefix(SLOT_ANCHOR_OVERRIDE_PREFIX)
        && !slot_name.is_empty()
        && matches!(value, OverrideValue::Property(serde_json::Value::String(_)))
    {
        return true;
    }
    false
}

fn select_component_variant<'a>(
    doc: &'a AkDesignDocument,
    set_node: &'a NodeRecord,
    overrides: &[InstanceOverride],
) -> Option<&'a NodeRecord> {
    let mut requested: BTreeMap<String, String> = BTreeMap::new();
    for ov in overrides {
        if is_internal_slot_override(&ov.target_path, &ov.value) {
            continue;
        }
        if let OverrideValue::Property(val) = &ov.value {
            match val {
                serde_json::Value::Object(obj) => {
                    for (k, v) in obj {
                        let s = match v {
                            serde_json::Value::String(st) => st.clone(),
                            other => other.to_string(),
                        };
                        requested.insert(k.clone(), s);
                    }
                }
                serde_json::Value::String(st) if !ov.target_path.is_empty() => {
                    requested.insert(ov.target_path.clone(), st.clone());
                }
                other if !ov.target_path.is_empty() => {
                    requested.insert(ov.target_path.clone(), other.to_string());
                }
                _ => {}
            }
        }
    }

    let variants: Vec<&NodeRecord> = set_node
        .children
        .iter()
        .filter_map(|cid| doc.nodes.get(cid))
        .filter(|n| n.kind == NodeKind::Component)
        .collect();
    if variants.is_empty() {
        return None;
    }

    if !requested.is_empty() {
        let mut best: Option<(usize, &NodeRecord)> = None;
        for variant in &variants {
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
            if !mismatch && matched_count > 0 {
                let replace = match best {
                    None => true,
                    Some((prev_score, _)) => matched_count > prev_score,
                };
                if replace {
                    best = Some((matched_count, *variant));
                }
            }
        }
        if let Some((_, chosen)) = best {
            return Some(chosen);
        }
    }

    Some(variants[0])
}

fn scope_overrides_for_child(
    child: &NodeRecord,
    outer_overrides: &[InstanceOverride],
) -> Vec<InstanceOverride> {
    if outer_overrides.is_empty() {
        return Vec::new();
    }
    let mut scoped = Vec::new();
    for ov in outer_overrides {
        if let Some((first, rest)) = ov.target_path.split_once('/') {
            if node_matches_override_segment(child, first) {
                scoped.push(InstanceOverride {
                    target_path: rest.to_owned(),
                    value: ov.value.clone(),
                });
            }
        } else if node_matches_override_segment(child, &ov.target_path)
            && matches!(ov.value, OverrideValue::Property(_))
        {
            scoped.push(InstanceOverride {
                target_path: String::new(),
                value: ov.value.clone(),
            });
        }
    }
    scoped
}

fn resolve_instance_target_component<'a>(
    doc: &'a AkDesignDocument,
    inst: &NodeRecord,
    outer_overrides: &[InstanceOverride],
) -> Option<&'a NodeRecord> {
    let comp_id = inst.component_id.as_ref()?;
    let target = doc.nodes.get(comp_id)?;
    match target.kind {
        NodeKind::Component => Some(target),
        NodeKind::ComponentSet => {
            if outer_overrides.is_empty() {
                select_component_variant(doc, target, &inst.instance_overrides)
            } else {
                let mut combined = inst.instance_overrides.clone();
                combined.extend(outer_overrides.iter().cloned());
                select_component_variant(doc, target, &combined)
            }
        }
        _ => None,
    }
}

#[derive(Clone)]
struct CompBitSet {
    words: Vec<u64>,
}

impl CompBitSet {
    fn new(num_comps: usize) -> Self {
        Self {
            words: vec![0; num_comps.div_ceil(64)],
        }
    }

    fn insert(&mut self, idx: usize) {
        self.words[idx / 64] |= 1u64 << (idx % 64);
    }

    fn contains(&self, idx: usize) -> bool {
        (self.words[idx / 64] & (1u64 << (idx % 64))) != 0
    }

    fn union_with(&mut self, other: &Self) {
        for (dst, src) in self.words.iter_mut().zip(&other.words) {
            *dst |= *src;
        }
    }
}

fn collect_relevant_property_overrides(
    doc: &AkDesignDocument,
    comp: &NodeRecord,
    local_overrides: &[InstanceOverride],
    outer_overrides: &[InstanceOverride],
) -> Vec<InstanceOverride> {
    if local_overrides.is_empty() && outer_overrides.is_empty() {
        return Vec::new();
    }
    let direct_children: Vec<&NodeRecord> = comp
        .children
        .iter()
        .filter_map(|cid| doc.nodes.get(cid))
        .collect();
    if direct_children.is_empty() {
        return Vec::new();
    }
    let mut relevant = Vec::new();
    for ov in local_overrides.iter().chain(outer_overrides.iter()) {
        if !matches!(ov.value, OverrideValue::Property(_))
            || is_internal_slot_override(&ov.target_path, &ov.value)
            || ov.target_path.is_empty()
        {
            continue;
        }
        let first_seg = ov
            .target_path
            .split_once('/')
            .map_or(ov.target_path.as_str(), |(first, _)| first);
        if direct_children
            .iter()
            .any(|child| node_matches_override_segment(child, first_seg))
        {
            relevant.push(ov.clone());
        }
    }
    relevant
}

fn canonical_property_override_key(overrides: &[InstanceOverride]) -> Vec<(String, String)> {
    if overrides.is_empty() {
        return Vec::new();
    }
    overrides
        .iter()
        .filter_map(|ov| match &ov.value {
            OverrideValue::Property(val) => {
                let norm = to_normalized_json(val);
                let serialized = serde_json::to_string(&norm).unwrap_or_default();
                Some((ov.target_path.clone(), serialized))
            }
            _ => None,
        })
        .collect()
}

type InstanceStateKey = (usize, Vec<(String, String)>);

struct MemoizedInstanceState {
    max_depth: usize,
    reachable: CompBitSet,
}

struct InstanceCycleCheckCtx<'a> {
    doc: &'a AkDesignDocument,
    comp_to_idx: BTreeMap<&'a NodeId, usize>,
    comp_ids: Vec<&'a NodeId>,
    memo: BTreeMap<InstanceStateKey, MemoizedInstanceState>,
    steps_remaining: usize,
}

impl<'a> InstanceCycleCheckCtx<'a> {
    fn new(doc: &'a AkDesignDocument) -> Self {
        let mut comp_to_idx = BTreeMap::new();
        let mut comp_ids = Vec::new();
        for (id, node) in &doc.nodes {
            if node.kind == NodeKind::Component {
                comp_to_idx.insert(id, comp_ids.len());
                comp_ids.push(id);
            }
        }
        Self {
            doc,
            comp_to_idx,
            comp_ids,
            memo: BTreeMap::new(),
            steps_remaining: MAX_EXPANDED_INSTANCES,
        }
    }

    fn consume_step(&mut self) -> DesignResult<()> {
        if self.steps_remaining == 0 {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_EXPANDED_INSTANCES",
                actual: (MAX_EXPANDED_INSTANCES + 1) as u64,
                max: MAX_EXPANDED_INSTANCES as u64,
            });
        }
        self.steps_remaining -= 1;
        Ok(())
    }

    fn check_instance(
        &mut self,
        inst: &NodeRecord,
        outer_overrides: &[InstanceOverride],
        current_depth: usize,
        component_stack: &mut Vec<usize>,
    ) -> DesignResult<Option<(usize, CompBitSet)>> {
        let Some(resolved_comp) =
            resolve_instance_target_component(self.doc, inst, outer_overrides)
        else {
            return Ok(None);
        };
        let Some(&comp_idx) = self.comp_to_idx.get(&resolved_comp.id) else {
            return Ok(None);
        };
        if component_stack.contains(&comp_idx) {
            return Err(DesignError::Validation(format!(
                "component instancing cycle detected involving `{}`",
                resolved_comp.id
            )));
        }
        if current_depth > MAX_INSTANCE_DEPTH {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_INSTANCE_DEPTH",
                actual: current_depth as u64,
                max: MAX_INSTANCE_DEPTH as u64,
            });
        }

        let scoped_props = collect_relevant_property_overrides(
            self.doc,
            resolved_comp,
            &inst.instance_overrides,
            outer_overrides,
        );
        let state_key = (comp_idx, canonical_property_override_key(&scoped_props));

        // Reuse verified acyclic state after checking caller stack cycles and combined depth.
        if let Some(cached) = self.memo.get(&state_key) {
            for &anc_idx in &*component_stack {
                if cached.reachable.contains(anc_idx) {
                    return Err(DesignError::Validation(format!(
                        "component instancing cycle detected involving `{}`",
                        self.comp_ids[anc_idx]
                    )));
                }
            }
            let total_depth = current_depth.saturating_add(cached.max_depth);
            if total_depth > MAX_INSTANCE_DEPTH {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_INSTANCE_DEPTH",
                    actual: total_depth as u64,
                    max: MAX_INSTANCE_DEPTH as u64,
                });
            }
            return Ok(Some((cached.max_depth, cached.reachable.clone())));
        }

        self.consume_step()?;

        component_stack.push(comp_idx);
        let mut max_subtree_depth = 0usize;
        let mut reachable = CompBitSet::new(self.comp_ids.len());
        reachable.insert(comp_idx);

        let mut stack: Vec<(&NodeId, Vec<InstanceOverride>)> = resolved_comp
            .children
            .iter()
            .map(|cid| (cid, scoped_props.clone()))
            .collect();
        let mut seen: BTreeSet<&NodeId> = BTreeSet::new();
        while let Some((nid, cur_outer)) = stack.pop() {
            if !seen.insert(nid) {
                continue;
            }
            if let Err(err) = self.consume_step() {
                component_stack.pop();
                return Err(err);
            }
            let Some(node) = self.doc.nodes.get(nid) else {
                continue;
            };
            let child_outer = scope_overrides_for_child(node, &cur_outer);
            if node.kind == NodeKind::Instance {
                match self.check_instance(node, &child_outer, current_depth + 1, component_stack) {
                    Ok(Some((child_depth, child_reachable))) => {
                        max_subtree_depth = max_subtree_depth.max(1 + child_depth);
                        reachable.union_with(&child_reachable);
                    }
                    Ok(None) => {}
                    Err(err) => {
                        component_stack.pop();
                        return Err(err);
                    }
                }
            }
            for child_id in &node.children {
                stack.push((child_id, child_outer.clone()));
            }
        }
        component_stack.pop();

        self.memo.insert(
            state_key,
            MemoizedInstanceState {
                max_depth: max_subtree_depth,
                reachable: reachable.clone(),
            },
        );
        Ok(Some((max_subtree_depth, reachable)))
    }
}

fn check_component_instancing_cycles(doc: &AkDesignDocument) -> DesignResult<()> {
    let mut edges: BTreeMap<&NodeId, Vec<&NodeId>> = BTreeMap::new();
    for (comp_id, comp_node) in &doc.nodes {
        if comp_node.kind != NodeKind::Component {
            continue;
        }
        let mut comp_edges: BTreeSet<&NodeId> = BTreeSet::new();
        let mut stack: Vec<&NodeId> = comp_node.children.iter().collect();
        let mut seen: BTreeSet<&NodeId> = BTreeSet::new();
        while let Some(nid) = stack.pop() {
            if !seen.insert(nid) {
                continue;
            }
            let Some(node) = doc.nodes.get(nid) else {
                continue;
            };
            if node.kind == NodeKind::Instance
                && let Some(resolved) = resolve_instance_target_component(doc, node, &[])
            {
                comp_edges.insert(&resolved.id);
            }
            if node.kind == NodeKind::Component {
                comp_edges.insert(nid);
            } else {
                stack.extend(node.children.iter());
            }
        }
        edges.insert(comp_id, comp_edges.into_iter().collect());
    }

    let mut visited: BTreeMap<&NodeId, u8> = BTreeMap::new();
    for &start in edges.keys() {
        if visited.get(&start).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut stack: Vec<(&NodeId, usize)> = vec![(start, 0)];
        visited.insert(start, 1);
        while let Some(&(node_id, next_idx)) = stack.last() {
            let neighbors = edges.get(&node_id).map_or(&[][..], Vec::as_slice);
            if next_idx >= neighbors.len() {
                visited.insert(node_id, 2);
                stack.pop();
                continue;
            }
            if let Some(top) = stack.last_mut() {
                top.1 += 1;
            }
            let next = neighbors[next_idx];
            match visited.get(&next).copied().unwrap_or(0) {
                1 => {
                    return Err(DesignError::Validation(format!(
                        "component instancing cycle detected involving `{next}`"
                    )));
                }
                0 => {
                    visited.insert(next, 1);
                    stack.push((next, 0));
                }
                _ => {}
            }
        }
    }

    // Check runtime expansion depth and override-induced cycles across all instances with memoization.
    let mut ctx = InstanceCycleCheckCtx::new(doc);
    for node in doc.nodes.values() {
        if node.kind == NodeKind::Instance {
            let mut component_stack = Vec::new();
            ctx.check_instance(node, &[], 1, &mut component_stack)?;
        }
    }

    Ok(())
}

fn node_matches_override_segment(node: &NodeRecord, seg: &str) -> bool {
    node.id.as_str() == seg
        || node.source_id.as_ref().is_some_and(|s| s.as_str() == seg)
        || (!node.name.is_empty() && node.name == seg)
}

fn is_valid_component_property_target(
    doc: &AkDesignDocument,
    comp: &NodeRecord,
    prop_name: &str,
) -> bool {
    if comp.component_props.contains_key(prop_name) {
        return true;
    }
    if comp.kind == NodeKind::ComponentSet {
        for child_id in &comp.children {
            if let Some(variant) = doc.nodes.get(child_id)
                && variant.kind == NodeKind::Component
            {
                if variant.component_props.contains_key(prop_name) {
                    return true;
                }
                for part in variant.name.split(',') {
                    if let Some((k, _)) = part.split_once('=')
                        && k.trim() == prop_name
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn override_target_exists_in_component(
    doc: &AkDesignDocument,
    selected_comp: &NodeRecord,
    inst_overrides: &[InstanceOverride],
    target_path: &str,
    is_property_override: bool,
) -> bool {
    let segments: Vec<&str> = target_path.split('/').collect();
    if segments.is_empty() || segments.iter().any(|s| s.is_empty()) {
        return false;
    }

    let initial_props =
        collect_relevant_property_overrides(doc, selected_comp, inst_overrides, &[]);
    let mut steps_remaining = MAX_EXPANDED_INSTANCES;

    if segments.len() == 1 {
        let seg = segments[0];
        let mut stack: Vec<(&NodeId, Vec<InstanceOverride>, usize)> = selected_comp
            .children
            .iter()
            .map(|cid| (cid, initial_props.clone(), 1usize))
            .collect();
        let mut visited: BTreeSet<&NodeId> = BTreeSet::new();
        while let Some((nid, cur_outer, depth)) = stack.pop() {
            if !visited.insert(nid) {
                continue;
            }
            if steps_remaining == 0 {
                return false;
            }
            steps_remaining -= 1;
            let Some(node) = doc.nodes.get(nid) else {
                continue;
            };
            if node_matches_override_segment(node, seg) {
                return true;
            }
            let child_outer = scope_overrides_for_child(node, &cur_outer);
            for child_id in &node.children {
                stack.push((child_id, child_outer.clone(), depth));
            }
            if node.kind == NodeKind::Instance
                && depth < MAX_INSTANCE_DEPTH
                && let Some(sub_comp) = resolve_instance_target_component(doc, node, &child_outer)
            {
                let combined = collect_relevant_property_overrides(
                    doc,
                    sub_comp,
                    &node.instance_overrides,
                    &child_outer,
                );
                for child_id in &sub_comp.children {
                    stack.push((child_id, combined.clone(), depth + 1));
                }
            }
        }
        return false;
    }

    let mut candidates: Vec<(&NodeId, Vec<InstanceOverride>, usize)> = selected_comp
        .children
        .iter()
        .map(|cid| (cid, initial_props.clone(), 1usize))
        .collect();
    for (idx, seg) in segments.iter().enumerate() {
        let mut matched: Vec<(&NodeRecord, Vec<InstanceOverride>, usize)> = Vec::new();
        let mut seen: BTreeSet<&NodeId> = BTreeSet::new();
        for (cid, cur_outer, depth) in candidates {
            if !seen.insert(cid) {
                continue;
            }
            if steps_remaining == 0 {
                return false;
            }
            steps_remaining -= 1;
            if let Some(node) = doc.nodes.get(cid)
                && node_matches_override_segment(node, seg)
            {
                matched.push((node, cur_outer, depth));
            }
        }
        if matched.is_empty() {
            return false;
        }
        if idx + 1 == segments.len() {
            return true;
        }
        if is_property_override && idx + 2 == segments.len() {
            let prop_seg = segments[idx + 1];
            for (node, _, _) in &matched {
                if node.kind == NodeKind::Instance
                    && let Some(sub_cid) = &node.component_id
                    && let Some(sub_target) = doc.nodes.get(sub_cid)
                    && is_valid_component_property_target(doc, sub_target, prop_seg)
                {
                    return true;
                }
            }
        }
        let mut next_candidates = Vec::new();
        for (node, cur_outer, depth) in matched {
            let child_outer = scope_overrides_for_child(node, &cur_outer);
            for child_id in &node.children {
                next_candidates.push((child_id, child_outer.clone(), depth));
            }
            if node.kind == NodeKind::Instance
                && depth < MAX_INSTANCE_DEPTH
                && let Some(sub_comp) = resolve_instance_target_component(doc, node, &child_outer)
            {
                let combined = collect_relevant_property_overrides(
                    doc,
                    sub_comp,
                    &node.instance_overrides,
                    &child_outer,
                );
                for child_id in &sub_comp.children {
                    next_candidates.push((child_id, combined.clone(), depth + 1));
                }
            }
        }
        candidates = next_candidates;
    }
    false
}

fn validate_instance_overrides(doc: &AkDesignDocument) -> DesignResult<()> {
    for node in doc.nodes.values() {
        if node.instance_overrides.is_empty() {
            continue;
        }
        if node.kind != NodeKind::Instance {
            return Err(DesignError::Validation(format!(
                "non-instance node `{}` of kind `{:?}` cannot carry instance_overrides",
                node.id, node.kind
            )));
        }
        let Some(comp_id) = &node.component_id else {
            return Err(DesignError::Validation(format!(
                "instance `{}` carries instance_overrides without a component_id",
                node.id
            )));
        };
        let Some(comp_node) = doc.nodes.get(comp_id) else {
            return Err(DesignError::Validation(format!(
                "instance `{}` references missing component_id `{comp_id}`",
                node.id
            )));
        };
        let Some(selected_comp) = resolve_instance_target_component(doc, node, &[]) else {
            return Err(DesignError::Validation(format!(
                "instance `{}` component set `{comp_id}` contains no Component variants",
                node.id
            )));
        };
        for (ov_idx, ov) in node.instance_overrides.iter().enumerate() {
            let is_prop = matches!(ov.value, OverrideValue::Property(_));
            if ov.target_path.is_empty() {
                if matches!(
                    ov.value,
                    OverrideValue::Property(serde_json::Value::Object(_))
                ) {
                    continue;
                }
                return Err(DesignError::Validation(format!(
                    "instance `{}` instance_overrides[{ov_idx}] has an empty target_path",
                    node.id
                )));
            }
            if is_prop && is_valid_component_property_target(doc, comp_node, &ov.target_path) {
                continue;
            }
            if !override_target_exists_in_component(
                doc,
                selected_comp,
                &node.instance_overrides,
                &ov.target_path,
                is_prop,
            ) {
                return Err(DesignError::Validation(format!(
                    "instance `{}` instance_overrides[{ov_idx}] target_path `{}` does not resolve inside component `{}`",
                    node.id, ov.target_path, selected_comp.id
                )));
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn check_alias_chain_consistent<'a>(
    doc: &'a AkDesignDocument,
    col_key: &'a str,
    var_key: &'a str,
    assigned_modes: &mut BTreeMap<&'a str, String>,
    chain: &mut Vec<(&'a str, &'a str)>,
    canonical_modes_by_col: &BTreeMap<&'a str, Vec<String>>,
    verified_acyclic: &BTreeSet<(&'a str, &'a str, String)>,
    steps_remaining: &mut usize,
) -> DesignResult<()> {
    if *steps_remaining == 0 {
        return Err(DesignError::Validation(format!(
            "variable alias cycle validation exceeded traversal budget at `{col_key}.{var_key}`"
        )));
    }
    *steps_remaining -= 1;

    let Some(col) = doc.collections.get(col_key) else {
        return Ok(());
    };
    let Some(var_def) = col.variables.get(var_key) else {
        return Ok(());
    };
    let Some(cur_mode) = assigned_modes.get(col_key).cloned() else {
        return Ok(());
    };
    if verified_acyclic.contains(&(col_key, var_key, cur_mode.clone())) {
        return Ok(());
    }
    let Some(VariableValue::Alias { collection, name }) =
        lookup_mode_value_resolved(col, var_def, &cur_mode)
    else {
        return Ok(());
    };

    let (next_col_key, next_col, next_var) = if collection.is_empty() {
        let Some((ck, nc, nv)) = find_bare_variable_in(&doc.collections, name) else {
            return Ok(());
        };
        (ck, nc, nv)
    } else {
        let Some((ck, nc)) = find_collection_in(&doc.collections, collection) else {
            return Ok(());
        };
        let Some(nv) = nc.variables.get(name) else {
            return Ok(());
        };
        (ck, nc, nv)
    };

    if chain
        .iter()
        .any(|&(c, v)| c == next_col_key && v == name.as_str())
    {
        return Err(DesignError::Validation(format!(
            "variable alias cycle detected involving `{next_col_key}.{name}` (mode `{cur_mode}`)"
        )));
    }

    if assigned_modes.contains_key(next_col_key) {
        chain.push((next_col_key, name.as_str()));
        let res = check_alias_chain_consistent(
            doc,
            next_col_key,
            name.as_str(),
            assigned_modes,
            chain,
            canonical_modes_by_col,
            verified_acyclic,
            steps_remaining,
        );
        chain.pop();
        return res;
    }

    let modes = canonical_modes_by_col
        .get(next_col_key)
        .map_or(&[][..], Vec::as_slice);
    for next_mode in modes {
        // Concrete values terminate immediately without branching.
        if !matches!(
            lookup_mode_value_resolved(next_col, next_var, next_mode),
            Some(VariableValue::Alias { .. })
        ) {
            continue;
        }
        assigned_modes.insert(next_col_key, next_mode.clone());
        chain.push((next_col_key, name.as_str()));
        let res = check_alias_chain_consistent(
            doc,
            next_col_key,
            name.as_str(),
            assigned_modes,
            chain,
            canonical_modes_by_col,
            verified_acyclic,
            steps_remaining,
        );
        chain.pop();
        assigned_modes.remove(next_col_key);
        res?;
    }

    Ok(())
}

fn check_variable_alias_cycles(doc: &AkDesignDocument) -> DesignResult<()> {
    for (col_name, col) in &doc.collections {
        for (var_key, var_def) in &col.variables {
            for (mode, val) in &var_def.values_by_mode {
                let VariableValue::Alias { collection, name } = val else {
                    continue;
                };
                let exists = if collection.is_empty() {
                    find_bare_variable_in(&doc.collections, name).is_some()
                } else {
                    find_collection_in(&doc.collections, collection)
                        .is_some_and(|(_, target_col)| target_col.variables.contains_key(name))
                };
                if !exists {
                    return Err(DesignError::Validation(format!(
                        "token `{col_name}.{var_key}` mode `{mode}` aliases missing token `{collection}.{name}`"
                    )));
                }
            }
        }
    }

    let canonical_modes_by_col: BTreeMap<&str, Vec<String>> = doc
        .collections
        .iter()
        .map(|(col_key, col)| (col_key.as_str(), collection_canonical_modes(col)))
        .collect();

    const MAX_ALIAS_STEPS_PER_ROOT: usize = 50_000;
    let mut verified_acyclic: BTreeSet<(&str, &str, String)> = BTreeSet::new();
    for (col_key, col) in &doc.collections {
        let modes = canonical_modes_by_col
            .get(col_key.as_str())
            .map_or(&[][..], Vec::as_slice);
        for (var_key, var_def) in &col.variables {
            for start_mode in modes {
                if !matches!(
                    lookup_mode_value_resolved(col, var_def, start_mode),
                    Some(VariableValue::Alias { .. })
                ) {
                    continue;
                }
                let mut assigned_modes: BTreeMap<&str, String> = BTreeMap::new();
                assigned_modes.insert(col_key.as_str(), start_mode.clone());
                let mut chain = vec![(col_key.as_str(), var_key.as_str())];
                let mut steps_remaining = MAX_ALIAS_STEPS_PER_ROOT;
                check_alias_chain_consistent(
                    doc,
                    col_key.as_str(),
                    var_key.as_str(),
                    &mut assigned_modes,
                    &mut chain,
                    &canonical_modes_by_col,
                    &verified_acyclic,
                    &mut steps_remaining,
                )?;
                verified_acyclic.insert((col_key.as_str(), var_key.as_str(), start_mode.clone()));
            }
        }
    }

    Ok(())
}

fn validate_sibling_order_keys(
    doc: &AkDesignDocument,
    owner_label: &str,
    sibling_ids: &[NodeId],
) -> DesignResult<()> {
    let mut prev: Option<(&NodeId, &str)> = None;
    for sibling_id in sibling_ids {
        let Some(node) = doc.nodes.get(sibling_id) else {
            continue;
        };
        if node.order_key.is_empty() {
            continue;
        }
        if !is_valid_order_key(&node.order_key) {
            return Err(DesignError::Validation(format!(
                "{owner_label} has invalid sibling order_key `{}` on `{}`",
                node.order_key, node.id
            )));
        }
        if let Some((prev_id, prev_key)) = prev {
            if node.order_key.as_str() == prev_key {
                return Err(DesignError::Validation(format!(
                    "{owner_label} contains duplicate sibling order_key `{}` on `{prev_id}` and `{}`",
                    node.order_key, node.id
                )));
            }
            if node.order_key.as_str() < prev_key {
                return Err(DesignError::Validation(format!(
                    "{owner_label} has out-of-order sibling order_key `{}` on `{}` after `{prev_key}` on `{prev_id}`",
                    node.order_key, node.id
                )));
            }
        }
        prev = Some((&node.id, node.order_key.as_str()));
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
            if node.kind == NodeKind::Instance {
                if !matches!(target.kind, NodeKind::Component | NodeKind::ComponentSet) {
                    return Err(DesignError::Validation(format!(
                        "instance `{}` references node `{comp_id}` of kind `{:?}` instead of Component or ComponentSet",
                        node.id, target.kind
                    )));
                }
                if resolve_instance_target_component(doc, node, &[]).is_none() {
                    return Err(DesignError::Validation(format!(
                        "instance `{}` component set `{comp_id}` contains no Component variants",
                        node.id
                    )));
                }
            }
        }
    }

    check_component_instancing_cycles(doc)?;
    validate_instance_overrides(doc)?;

    for node in doc.nodes.values() {
        for (slot, style_name) in &node.style_refs {
            if find_style_in(&doc.styles, style_name).is_none() {
                return Err(DesignError::Validation(format!(
                    "node `{}` style_refs.{slot} references missing style `{style_name}`",
                    node.id
                )));
            }
        }

        for (col_name, mode_ref) in &node.pinned_modes {
            let Some((_, col)) = find_collection_in(&doc.collections, col_name) else {
                return Err(DesignError::Validation(format!(
                    "node `{}` pinned_modes references missing collection `{col_name}`",
                    node.id
                )));
            };
            if collection_mode_matches(col, mode_ref).is_none() {
                return Err(DesignError::Validation(format!(
                    "node `{}` pinned_modes references unknown mode `{mode_ref}` in collection `{col_name}`",
                    node.id
                )));
            }
        }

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

    check_variable_alias_cycles(doc)?;

    for node in doc.nodes.values() {
        if node.order_key.chars().any(char::is_control) {
            return Err(DesignError::Validation(format!(
                "node `{}` has invalid control characters in order_key",
                node.id
            )));
        }
        validate_sibling_order_keys(doc, &format!("node `{}`", node.id), &node.children)?;
    }

    for page in &doc.pages {
        validate_sibling_order_keys(doc, &format!("page `{}`", page.id), &page.root_children)?;
    }

    Ok(())
}
