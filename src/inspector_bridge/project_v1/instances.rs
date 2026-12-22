use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::rc::Rc;

use crate::ir::{
    AkDesignDocument, CornerRadii, ExpandedInstance, InstanceOverride, NodeId, NodeKind,
    NodeRecord, OccurrenceId, OverrideValue, PropertyValue, TextData,
};
use crate::limits::MAX_INSTANCE_DEPTH;

use super::Projector;
use super::model::{
    ChildSource, ScopedOverride, SlotContext, SlotFillScope, TrailingSlots, compute_rel_paths,
    node_segment, override_matches_node,
};
use super::styles::is_container_kind;

pub(super) fn effective_visible_with_overrides(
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

pub(super) fn apply_matching_overrides(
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
            OverrideValue::ComponentSwap(comp_id) => {
                node.component_id = Some(comp_id.clone());
            }
            OverrideValue::StrokePaints(paints) => {
                if paints.is_empty() {
                    node.strokes.clear();
                } else {
                    let template = node.strokes.first().cloned().unwrap_or_default();
                    node.strokes = paints
                        .iter()
                        .enumerate()
                        .map(|(i, paint)| {
                            let mut stroke = node
                                .strokes
                                .get(i)
                                .cloned()
                                .unwrap_or_else(|| template.clone());
                            stroke.paint = paint.clone();
                            stroke
                        })
                        .collect();
                }
            }
            OverrideValue::Opacity(opacity) => {
                node.opacity = *opacity;
            }
            OverrideValue::Size { width, height } => {
                node.width = *width;
                node.height = *height;
            }
            OverrideValue::Layer(layer) => layer.apply_to(node),
            OverrideValue::Property(_) => {}
        }
    }
    fills_overridden
}

pub(super) fn inherit_component_properties(
    effective_inst: &mut NodeRecord,
    resolved_comp: &NodeRecord,
    fills_overridden: bool,
    stroke_paints_overridden: bool,
) {
    if effective_inst.auto_layout.is_none() {
        effective_inst.auto_layout = resolved_comp.auto_layout.clone();
    }
    if effective_inst.fills.is_empty() && !fills_overridden {
        effective_inst.fills = resolved_comp.fills.clone();
    }
    if effective_inst.strokes.is_empty() && !stroke_paints_overridden {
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

pub(super) fn build_nested_overrides(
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

pub(super) fn select_component_variant<'a>(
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
                PropertyValue::Object(obj) => {
                    for (k, v) in obj {
                        let s = match v {
                            PropertyValue::String(st) => st.clone(),
                            other => serde_json::to_string(other).unwrap_or_default(),
                        };
                        requested.insert(k.clone(), s);
                    }
                }
                PropertyValue::String(st) if !ov.target_path.is_empty() => {
                    requested.insert(ov.target_path.clone(), st.clone());
                }
                other if !ov.target_path.is_empty() => {
                    requested.insert(
                        ov.target_path.clone(),
                        serde_json::to_string(other).unwrap_or_default(),
                    );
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

impl<'a> Projector<'a> {
    pub(super) fn lookup_resolved_instance(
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
    pub(super) fn build_doc_child_source(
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

            let segment = node_segment(effective);
            let stroke_paints_overridden = overrides.iter().any(|ov| {
                matches!(ov.value, OverrideValue::StrokePaints(_))
                    && override_matches_node(
                        &ov.target_path,
                        effective,
                        segment,
                        rel_path,
                        rel_id_path,
                        rel_name_path,
                    )
            });
            inherit_component_properties(
                effective,
                comp,
                fills_overridden,
                stroke_paints_overridden,
            );

            let mut inst_slot_fills: BTreeMap<String, Vec<NodeId>> = BTreeMap::new();
            for ov in &combined {
                if let Some(slot_name) = ov.target_path.strip_prefix("slot:")
                    && !slot_name.is_empty()
                    && matches!(
                        &ov.value,
                        OverrideValue::Property(PropertyValue::Array(arr)) if arr.is_empty()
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

    pub(super) fn collect_descendant_slot_names(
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
}
