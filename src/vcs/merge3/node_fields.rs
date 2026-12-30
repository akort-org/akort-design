use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{
    AkDesignDocument, InstanceOverride, LinkOverride, LinkTarget, NodeId, NodeKind, NodeRecord,
    OverrideValue, TextData, VariableBindings, normalize_f32, split_scoped_id,
};
use crate::vcs::MergeEntityKey;
use crate::vcs::scoped::{remap_component_props, remap_visual_slot_content};

use super::conflict_values::{MergeState, opt_diff_value, parent_ref_diff_value};
use super::index::{EntityOrigin, MergeDocIndex, MergedNodeEntry};
use super::node_values::{has_pattern, in_map, merged_matrix, renamed_paints, renamed_strokes};
use super::variants::{
    PROP_TARGET_PREFIX, component_named_by_target, is_valid_component_property_target,
    resolve_instance_target_component, scope_overrides_for_child, split_prop_override_target,
};

fn f32_eq(a: f32, b: f32) -> bool {
    normalize_f32(a).to_bits() == normalize_f32(b).to_bits()
}

fn override_semantically_equal(
    a_idx: &MergeDocIndex<'_>,
    a_node: &NodeRecord,
    a: &InstanceOverride,
    b_idx: &MergeDocIndex<'_>,
    b_node: &NodeRecord,
    b: &InstanceOverride,
) -> bool {
    let same_target = a.target_path == b.target_path
        || (is_root_fill(a_idx.doc, a_node, a) && is_root_fill(b_idx.doc, b_node, b));
    same_target
        && match (&a.value, &b.value) {
            (OverrideValue::ComponentSwap(aid), OverrideValue::ComponentSwap(bid)) => {
                a_idx.resolve_node_key(aid) == b_idx.resolve_node_key(bid)
            }
            (OverrideValue::Opacity(ao), OverrideValue::Opacity(bo)) => f32_eq(*ao, *bo),
            (
                OverrideValue::Size {
                    width: aw,
                    height: ah,
                },
                OverrideValue::Size {
                    width: bw,
                    height: bh,
                },
            ) => f32_eq(*aw, *bw) && f32_eq(*ah, *bh),
            _ => a.value == b.value,
        }
}

pub(super) fn node_semantically_equal(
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
        && a.matrix == b.matrix
        && a.constraints == b.constraints
        && a.corner_radii == b.corner_radii
        && a.stated_look == b.stated_look
        && f32_eq(a.corner_smoothing, b.corner_smoothing)
        && has_same_paints((a_idx, a), (b_idx, b))
        && a.stroke_weights == b.stroke_weights
        && a.unpainted_stroke_style == b.unpainted_stroke_style
        && a.effects == b.effects
        && a.export_presets == b.export_presets
        && a.stroke_look == b.stroke_look
        && a.auto_layout == b.auto_layout
        && a.layout_sizing_h == b.layout_sizing_h
        && a.layout_sizing_v == b.layout_sizing_v
        && f32_eq(a.layout_grow, b.layout_grow)
        && a.align_self == b.align_self
        && a.layout_positioning_absolute == b.layout_positioning_absolute
        && a.min_width == b.min_width
        && a.proportions == b.proportions
        && a.documentation == b.documentation
        && a.guides == b.guides
        && a.max_width == b.max_width
        && a.min_height == b.min_height
        && a.max_height == b.max_height
        && a.grid_placement == b.grid_placement
        && text_with_link_keys(a_idx, a) == text_with_link_keys(b_idx, b)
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
        && a.component_prop_refs == b.component_prop_refs
        && a.instance_overrides.len() == b.instance_overrides.len()
        && a.instance_overrides
            .iter()
            .zip(&b.instance_overrides)
            .all(|(ao, bo)| override_semantically_equal(a_idx, a, ao, b_idx, b, bo))
        && a.slot_name == b.slot_name
        && a.variable_bindings == b.variable_bindings
        && a.pinned_modes == b.pinned_modes
        && a.style_refs == b.style_refs
}

pub(super) fn remap_id_str(raw: &str, remap: &BTreeMap<NodeId, NodeId>) -> String {
    if remap.is_empty() {
        return raw.to_owned();
    }
    remap
        .get(&NodeId::new(raw))
        .map_or_else(|| raw.to_owned(), |id| id.as_str().to_owned())
}

enum SegmentMatch<'a> {
    Missing,
    ByAlias,
    ById(&'a NodeId),
}

fn find_segment_in_subtree<'a>(
    doc: &'a AkDesignDocument,
    comp: &'a NodeRecord,
    seg: &str,
    outer_overrides: &[InstanceOverride],
) -> SegmentMatch<'a> {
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
            return SegmentMatch::ByAlias;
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

    matched_id.map_or(SegmentMatch::Missing, SegmentMatch::ById)
}

/// The instance's own component when `target_path` names it and no descendant answers to the same path.
fn root_component_target<'a>(
    doc: &'a AkDesignDocument,
    comp_node: &'a NodeRecord,
    selected_comp: &'a NodeRecord,
    inst_overrides: &[InstanceOverride],
    target_path: &str,
) -> Option<&'a NodeRecord> {
    let root = component_named_by_target(comp_node, selected_comp, target_path)?;
    matches!(
        find_segment_in_subtree(doc, selected_comp, target_path, inst_overrides),
        SegmentMatch::Missing
    )
    .then_some(root)
}

fn is_root_fill(doc: &AkDesignDocument, inst: &NodeRecord, ov: &InstanceOverride) -> bool {
    if inst.kind != NodeKind::Instance || !matches!(ov.value, OverrideValue::Fills(_)) {
        return false;
    }
    let Some(comp_node) = inst.component_id.as_ref().and_then(|id| doc.nodes.get(id)) else {
        return false;
    };
    resolve_instance_target_component(doc, inst, &[])
        .and_then(|selected_comp| {
            root_component_target(
                doc,
                comp_node,
                selected_comp,
                &inst.instance_overrides,
                &ov.target_path,
            )
        })
        .is_some()
}

fn remap_override_value(value: &OverrideValue, remap: &BTreeMap<NodeId, NodeId>) -> OverrideValue {
    match value {
        OverrideValue::ComponentSwap(id) => {
            OverrideValue::ComponentSwap(remap.get(id).cloned().unwrap_or_else(|| id.clone()))
        }
        OverrideValue::Text(_)
        | OverrideValue::Icon(_)
        | OverrideValue::ImageAsset(_)
        | OverrideValue::Visible(_)
        | OverrideValue::Property(_)
        | OverrideValue::Opacity(_)
        | OverrideValue::Size { .. } => value.clone(),
        OverrideValue::Fills(paints) => OverrideValue::Fills(renamed_paints(paints, in_map(remap))),
        OverrideValue::StrokePaints(paints) => {
            OverrideValue::StrokePaints(renamed_paints(paints, in_map(remap)))
        }
        OverrideValue::Layer(layer) => {
            let mut layer = layer.clone();
            if let Some(LinkOverride::To(link)) = &mut layer.link
                && let LinkTarget::Node(id) = &mut link.target
                && let Some(mapped) = remap.get(id)
            {
                id.clone_from(mapped);
            }
            if let Some(visual) = &mut layer.visual {
                remap_visual_slot_content(visual, remap);
            }
            OverrideValue::Layer(layer)
        }
    }
}

fn remap_target_path_in_component(
    doc: &AkDesignDocument,
    selected_comp: &NodeRecord,
    inst_overrides: &[InstanceOverride],
    target_path: &str,
    remap: &BTreeMap<NodeId, NodeId>,
) -> String {
    let segments: Vec<&str> = target_path.split('/').collect();
    if segments.iter().any(|s| s.is_empty()) {
        return target_path.to_owned();
    }
    if segments.len() == 1 {
        return match find_segment_in_subtree(doc, selected_comp, target_path, inst_overrides) {
            SegmentMatch::ById(id) => remap_id_str(id.as_str(), remap),
            SegmentMatch::ByAlias => remap
                .get(&NodeId::new(target_path))
                .filter(|mapped| split_scoped_id(mapped.as_str()).is_some())
                .map_or_else(|| target_path.to_owned(), |id| id.as_str().to_owned()),
            SegmentMatch::Missing => target_path.to_owned(),
        };
    }

    let mut remapped_segments: Vec<String> = Vec::with_capacity(segments.len());
    let mut candidates: Vec<(&NodeId, Vec<InstanceOverride>)> = selected_comp
        .children
        .iter()
        .map(|cid| (cid, inst_overrides.to_vec()))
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

        let out_seg = if matched_by_id {
            remap
                .get(&NodeId::new(*seg))
                .filter(|mapped| !matched_non_id || split_scoped_id(mapped.as_str()).is_some())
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
                && let Some(sub_comp) = resolve_instance_target_component(doc, node, &child_outer)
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

    remapped_segments.join("/")
}

fn remap_instance_overrides_for_instance(
    doc: &AkDesignDocument,
    inst: &NodeRecord,
    remap: &BTreeMap<NodeId, NodeId>,
) -> Vec<InstanceOverride> {
    if remap.is_empty() || inst.instance_overrides.is_empty() || inst.kind != NodeKind::Instance {
        return inst.instance_overrides.clone();
    }
    let target_and_selected = inst
        .component_id
        .as_ref()
        .and_then(|comp_id| doc.nodes.get(comp_id))
        .and_then(|target_comp_or_set| {
            resolve_instance_target_component(doc, inst, &[])
                .map(|selected_comp| (target_comp_or_set, selected_comp))
        });

    inst.instance_overrides
        .iter()
        .map(|ov| {
            let value = remap_override_value(&ov.value, remap);
            let Some((target_comp_or_set, selected_comp)) = target_and_selected else {
                return InstanceOverride {
                    target_path: ov.target_path.clone(),
                    value,
                };
            };
            if ov.target_path.is_empty() {
                return InstanceOverride {
                    target_path: ov.target_path.clone(),
                    value,
                };
            }
            if let Some((prefix, def_id)) = split_prop_override_target(&ov.target_path) {
                let Some(parent_path) = prefix else {
                    return InstanceOverride {
                        target_path: ov.target_path.clone(),
                        value,
                    };
                };
                let remapped_prefix = remap_target_path_in_component(
                    doc,
                    selected_comp,
                    &inst.instance_overrides,
                    parent_path,
                    remap,
                );
                return InstanceOverride {
                    target_path: format!("{remapped_prefix}/{PROP_TARGET_PREFIX}{def_id}"),
                    value,
                };
            }
            if matches!(ov.value, OverrideValue::Property(_))
                && is_valid_component_property_target(doc, target_comp_or_set, &ov.target_path)
            {
                return InstanceOverride {
                    target_path: ov.target_path.clone(),
                    value,
                };
            }
            let root = root_component_target(
                doc,
                target_comp_or_set,
                selected_comp,
                &inst.instance_overrides,
                &ov.target_path,
            );
            let target_path = match root {
                Some(comp) if comp.id.as_str() == ov.target_path => {
                    remap_id_str(&ov.target_path, remap)
                }
                Some(_) => ov.target_path.clone(),
                None => remap_target_path_in_component(
                    doc,
                    selected_comp,
                    &inst.instance_overrides,
                    &ov.target_path,
                    remap,
                ),
            };
            InstanceOverride { target_path, value }
        })
        .collect()
}

/// Whether the paints are the same, with sources of patterns that are the same node in both documents.
fn has_same_paints(
    (a_idx, a): (&MergeDocIndex<'_>, &NodeRecord),
    (b_idx, b): (&MergeDocIndex<'_>, &NodeRecord),
) -> bool {
    if !has_pattern(a) || !has_pattern(b) {
        return a.fills == b.fills && a.strokes == b.strokes;
    }
    let key_in = |idx: &MergeDocIndex<'_>, id: &NodeId| {
        Some(NodeId::new(idx.resolve_node_key(id).to_string()))
    };
    let (in_a, in_b) = (
        |id: &NodeId| key_in(a_idx, id),
        |id: &NodeId| key_in(b_idx, id),
    );
    renamed_paints(&a.fills, in_a) == renamed_paints(&b.fills, in_b)
        && renamed_strokes(&a.strokes, in_a) == renamed_strokes(&b.strokes, in_b)
}

/// The text of `node`, whose links lead to the ids that the merged document has.
fn text_with_links(node: &NodeRecord, remap: &BTreeMap<NodeId, NodeId>) -> Option<TextData> {
    if node.link_nodes().next().is_none() {
        return node.text.clone();
    }
    let mut own = node.clone();
    for target in own.link_nodes_mut() {
        if let Some(id) = remap.get(target) {
            target.clone_from(id);
        }
    }
    own.text
}

/// The text of `node`, whose links name their targets alike in all versions of the document.
fn text_with_link_keys<'a>(
    idx: &MergeDocIndex<'_>,
    node: &'a NodeRecord,
) -> Cow<'a, Option<TextData>> {
    if node.link_nodes().next().is_none() {
        return Cow::Borrowed(&node.text);
    }
    let mut own = node.clone();
    for target in own.link_nodes_mut() {
        *target = NodeId::new(idx.resolve_node_key(target).to_string());
    }
    Cow::Owned(own.text)
}

pub(super) fn clone_node_for_output(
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
    rec.component_props = remap_component_props(&node.component_props, src_remap);
    rec.text = text_with_links(node, src_remap);
    rec.fills = renamed_paints(&node.fills, in_map(src_remap));
    rec.strokes = renamed_strokes(&node.strokes, in_map(src_remap));
    rec
}

struct BranchOverrides<'a> {
    doc: &'a AkDesignDocument,
    inst: &'a NodeRecord,
    component: &'a Option<MergeEntityKey>,
    /// `inst.instance_overrides` with ids remapped, in the same order.
    remapped: Vec<InstanceOverride>,
}

impl BranchOverrides<'_> {
    fn with_root_fills_at(&self, component_id: &NodeId) -> Vec<InstanceOverride> {
        self.inst
            .instance_overrides
            .iter()
            .zip(&self.remapped)
            .map(|(source, remapped)| {
                let mut out = remapped.clone();
                if is_root_fill(self.doc, self.inst, source) {
                    out.target_path = component_id.as_str().to_owned();
                }
                out
            })
            .collect()
    }
}

/// Merges overrides with every root fill aimed at the merged component, so a component swap cannot strand one.
fn merge_instance_overrides(
    state: &mut MergeState,
    key: &str,
    merged_component: &Option<MergeEntityKey>,
    component_id: Option<&NodeId>,
    base: &BranchOverrides<'_>,
    ours: &BranchOverrides<'_>,
    theirs: &BranchOverrides<'_>,
) -> Vec<InstanceOverride> {
    let unchanged = ours.remapped == base.remapped && theirs.remapped == base.remapped;
    let Some(component_id) = component_id.filter(|_| !unchanged) else {
        return state.merge_field(
            key,
            "instance_overrides",
            &base.remapped,
            &ours.remapped,
            &theirs.remapped,
        );
    };
    let ours_aimed = ours.with_root_fills_at(component_id);
    let theirs_aimed = theirs.with_root_fills_at(component_id);
    let merged = state.merge_field(
        key,
        "instance_overrides",
        &base.with_root_fills_at(component_id),
        &ours_aimed,
        &theirs_aimed,
    );
    // A branch that already points at the merged component keeps its own spelling of the target.
    for (branch, aimed) in [(ours, &ours_aimed), (theirs, &theirs_aimed)] {
        if branch.component == merged_component && *aimed == merged {
            return branch.remapped.clone();
        }
    }
    merged
}

#[allow(clippy::too_many_arguments)]
pub(super) fn merge_three_nodes(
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
        state.push_conflict(
            key,
            "parent",
            parent_ref_diff_value(&bp),
            parent_ref_diff_value(&op),
            parent_ref_diff_value(&tp),
        );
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
        &o_comp
    } else if o_comp == b_comp {
        state.auto_merged_count += 1;
        &t_comp
    } else if t_comp == b_comp {
        state.auto_merged_count += 1;
        &o_comp
    } else {
        state.push_conflict(
            key,
            "component_id",
            opt_diff_value(b_comp.as_ref().map(ToString::to_string).as_ref()),
            opt_diff_value(o_comp.as_ref().map(ToString::to_string).as_ref()),
            opt_diff_value(t_comp.as_ref().map(ToString::to_string).as_ref()),
        );
        &o_comp
    };
    let component_id = merged_comp_key.as_ref().map(|ck| {
        key_to_output_id
            .get(ck)
            .cloned()
            .unwrap_or_else(|| NodeId::new(ck.as_str()))
    });

    let instance_overrides = merge_instance_overrides(
        state,
        key,
        merged_comp_key,
        component_id.as_ref(),
        &BranchOverrides {
            doc: base_idx.doc,
            inst: b,
            component: &b_comp,
            remapped: remap_instance_overrides_for_instance(base_idx.doc, b, base_remap),
        },
        &BranchOverrides {
            doc: ours_idx.doc,
            inst: o,
            component: &o_comp,
            remapped: remap_instance_overrides_for_instance(ours_idx.doc, o, ours_remap),
        },
        &BranchOverrides {
            doc: theirs_idx.doc,
            inst: t,
            component: &t_comp,
            remapped: remap_instance_overrides_for_instance(theirs_idx.doc, t, theirs_remap),
        },
    );

    let [base, ours, theirs] = [b, o, t].map(NodeRecord::shown_opacity);
    let opacity = state.merge_field(key, "opacity", &base, &ours, &theirs);
    let [base, ours, theirs] = [b, o, t].map(NodeRecord::shown_radii);
    let radii = state.merge_field(key, "corner_radii", &base, &ours, &theirs);
    let mut record = NodeRecord {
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
        matrix: None,
        constraints: state.merge_field(
            key,
            "constraints",
            &b.constraints,
            &o.constraints,
            &t.constraints,
        ),
        corner_smoothing: state.merge_field(
            key,
            "corner_smoothing",
            &b.corner_smoothing,
            &o.corner_smoothing,
            &t.corner_smoothing,
        ),
        fills: state.merge_field(
            key,
            "fills",
            &renamed_paints(&b.fills, in_map(base_remap)),
            &renamed_paints(&o.fills, in_map(ours_remap)),
            &renamed_paints(&t.fills, in_map(theirs_remap)),
        ),
        strokes: state.merge_field(
            key,
            "strokes",
            &renamed_strokes(&b.strokes, in_map(base_remap)),
            &renamed_strokes(&o.strokes, in_map(ours_remap)),
            &renamed_strokes(&t.strokes, in_map(theirs_remap)),
        ),
        stroke_weights: state.merge_field(
            key,
            "stroke_weights",
            &b.stroke_weights,
            &o.stroke_weights,
            &t.stroke_weights,
        ),
        unpainted_stroke_style: state.merge_field(
            key,
            "unpainted_stroke_style",
            &b.unpainted_stroke_style,
            &o.unpainted_stroke_style,
            &t.unpainted_stroke_style,
        ),
        effects: state.merge_field(key, "effects", &b.effects, &o.effects, &t.effects),
        stroke_look: state.merge_field(
            key,
            "stroke_look",
            &b.stroke_look,
            &o.stroke_look,
            &t.stroke_look,
        ),
        export_presets: state.merge_field(
            key,
            "export_presets",
            &b.export_presets,
            &o.export_presets,
            &t.export_presets,
        ),
        auto_layout: state.merge_field(
            key,
            "auto_layout",
            &b.auto_layout,
            &o.auto_layout,
            &t.auto_layout,
        ),
        explicit_layout: if o.explicit_layout == t.explicit_layout {
            o.explicit_layout
        } else if o.explicit_layout == b.explicit_layout {
            t.explicit_layout
        } else {
            o.explicit_layout
        },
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
        proportions: state.merge_field(
            key,
            "proportions",
            &b.proportions,
            &o.proportions,
            &t.proportions,
        ),
        guides: state.merge_field(key, "guides", &b.guides, &o.guides, &t.guides),
        documentation: state.merge_field(
            key,
            "documentation",
            &b.documentation,
            &o.documentation,
            &t.documentation,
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
        text: state.merge_field(
            key,
            "text",
            &text_with_links(b, base_remap),
            &text_with_links(o, ours_remap),
            &text_with_links(t, theirs_remap),
        ),
        text_style_overrides: None,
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
            &remap_component_props(&b.component_props, base_remap),
            &remap_component_props(&o.component_props, ours_remap),
            &remap_component_props(&t.component_props, theirs_remap),
        ),
        component_prop_refs: state.merge_btree_map(
            key,
            "component_prop_refs",
            &b.component_prop_refs,
            &o.component_prop_refs,
            &t.component_prop_refs,
        ),
        instance_overrides,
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
        ..NodeRecord::default()
    };
    record.matrix = merged_matrix(&record, [o, t, b]);
    record.set_shown_look(opacity, radii);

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
