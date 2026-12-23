use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, ExpandedInstance, InstanceOverride, NodeId, NodeKind,
    NodeRecord, OccurrenceId, OverrideValue, SourceId,
};
use crate::limits::DesignLimits;

use super::inherit::{ComponentChange, adopt_stroke_geometry};
use super::inherit_component_properties;
use super::query::{
    OverrideFlags, ScopedOverride, apply_matching_overrides, build_nested_overrides,
    empty_slot_override_name, select_component_variant, slot_anchor_override_info,
};

mod root_overrides;
#[cfg(test)]
mod root_overrides_tests;

use root_overrides::{
    OverrideTarget, apply_all_but_layers, apply_from_first_layer, apply_root_fills,
};

#[derive(Clone)]
struct ExpandScope {
    parent_occ: Option<OccurrenceId>,
    rel_prefix: Rc<str>,
    source_rel_prefix: Rc<str>,
    overrides: Rc<[ScopedOverride]>,
    instance_depth: usize,
    tree_depth: usize,
    origin_component: Option<NodeId>,
    slot_fills: Option<Rc<BTreeMap<String, Vec<NodeId>>>>,
    consumed_idx: usize,
    outer_overrides: Rc<[ScopedOverride]>,
    outer_origin_component: Option<NodeId>,
    outer_rel_prefix: Rc<str>,
    outer_source_rel_prefix: Rc<str>,
}

impl ExpandScope {
    fn root() -> Self {
        let empty_str: Rc<str> = Rc::from("");
        let empty_overrides: Rc<[ScopedOverride]> = Rc::from(Vec::new());
        Self {
            parent_occ: None,
            rel_prefix: Rc::clone(&empty_str),
            source_rel_prefix: Rc::clone(&empty_str),
            overrides: Rc::clone(&empty_overrides),
            instance_depth: 0,
            tree_depth: 0,
            origin_component: None,
            slot_fills: None,
            consumed_idx: 0,
            outer_overrides: empty_overrides,
            outer_origin_component: None,
            outer_rel_prefix: Rc::clone(&empty_str),
            outer_source_rel_prefix: empty_str,
        }
    }
}

struct InstanceExpandInput<'a> {
    inst_node: &'a NodeRecord,
    effective_inst: NodeRecord,
    comp_swapped: bool,
    override_flags: OverrideFlags,
    occ_id: OccurrenceId,
    rel_path: Rc<str>,
    source_rel_path: Rc<str>,
    comp_ref: NodeId,
}

enum ChildrenStep {
    ChildAnchors,
    ChildNode,
    TrailingAnchors,
}

enum ContainerKind<'a> {
    Node {
        node_id: NodeId,
    },
    InstanceBody {
        inst_node: &'a NodeRecord,
        fill_scope: ExpandScope,
    },
}

struct ContainerFrame<'a> {
    occ_id: OccurrenceId,
    container: &'a NodeRecord,
    child_scope: ExpandScope,
    child_occs: Vec<OccurrenceId>,
    replaced_slots_here: BTreeSet<String>,
    slot_anchors: Vec<(&'a str, &'a str, usize)>,
    child_idx: usize,
    anchor_idx: usize,
    step: ChildrenStep,
    kind: ContainerKind<'a>,
}

struct SlotFillFrame {
    fills: Rc<BTreeMap<String, Vec<NodeId>>>,
    slot_name: String,
    next_idx: usize,
    fill_scope: ExpandScope,
    popped_comp: Option<NodeId>,
    collected: Vec<OccurrenceId>,
}

struct InstanceFallbackFrame<'a> {
    occ_id: OccurrenceId,
    inst_node: &'a NodeRecord,
    fill_scope: ExpandScope,
    consumed_slots: BTreeSet<String>,
    child_occs: Vec<OccurrenceId>,
    next_idx: usize,
}

#[allow(clippy::large_enum_variant)]
enum ActiveFrame<'a> {
    Container(ContainerFrame<'a>),
    SlotFill(SlotFillFrame),
    InstanceFallback(InstanceFallbackFrame<'a>),
}

enum StepAction {
    ExpandNode { node_id: NodeId, scope: ExpandScope },
    PushSlotFill(SlotFillFrame),
    FinishContainer,
    FinishSlotFill,
    FinishFallback,
}

fn build_slot_anchors(container_node: &NodeRecord) -> Vec<(&str, &str, usize)> {
    let mut slot_anchors: Vec<(&str, &str, usize)> = container_node
        .instance_overrides
        .iter()
        .enumerate()
        .filter_map(|(orig_idx, ov)| {
            slot_anchor_override_info(&ov.target_path, &ov.value)
                .map(|(slot_name, order_key)| (slot_name, order_key, orig_idx))
        })
        .collect();
    slot_anchors.sort_by(|a, b| {
        a.1.is_empty()
            .cmp(&b.1.is_empty())
            .then_with(|| a.1.cmp(b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    slot_anchors
}

fn try_fill_slot(
    slot_name: &str,
    child_scope: &ExpandScope,
    replaced_slots_here: &mut BTreeSet<String>,
    consumed_slots_stack: &mut [BTreeSet<String>],
    component_stack: &mut Vec<NodeId>,
) -> (bool, Option<SlotFillFrame>) {
    let Some(fills_rc) = &child_scope.slot_fills else {
        return (false, None);
    };
    let Some(filled_ids) = fills_rc.get(slot_name) else {
        return (false, None);
    };
    let should_fill = replaced_slots_here.insert(slot_name.to_owned())
        && consumed_slots_stack[child_scope.consumed_idx].insert(slot_name.to_owned())
        && !filled_ids.is_empty();
    if !should_fill {
        return (true, None);
    }
    let fill_scope = ExpandScope {
        parent_occ: child_scope.parent_occ.clone(),
        rel_prefix: Rc::clone(&child_scope.outer_rel_prefix),
        source_rel_prefix: Rc::clone(&child_scope.outer_source_rel_prefix),
        overrides: Rc::clone(&child_scope.outer_overrides),
        instance_depth: child_scope.instance_depth,
        tree_depth: child_scope.tree_depth,
        origin_component: child_scope.outer_origin_component.clone(),
        slot_fills: None,
        consumed_idx: 0,
        outer_overrides: Rc::clone(&child_scope.outer_overrides),
        outer_origin_component: child_scope.outer_origin_component.clone(),
        outer_rel_prefix: Rc::clone(&child_scope.outer_rel_prefix),
        outer_source_rel_prefix: Rc::clone(&child_scope.outer_source_rel_prefix),
    };
    // Restore call-site component stack while expanding call-site slot fill nodes.
    let popped_comp = component_stack.pop();
    (
        true,
        Some(SlotFillFrame {
            fills: Rc::clone(fills_rc),
            slot_name: slot_name.to_owned(),
            next_idx: 0,
            fill_scope,
            popped_comp,
            collected: Vec::with_capacity(filled_ids.len()),
        }),
    )
}

fn step_container(
    doc: &AkDesignDocument,
    frame: &mut ContainerFrame<'_>,
    consumed_slots_stack: &mut [BTreeSet<String>],
    component_stack: &mut Vec<NodeId>,
) -> StepAction {
    loop {
        match frame.step {
            ChildrenStep::ChildAnchors => {
                if frame.child_idx >= frame.container.children.len() {
                    frame.step = ChildrenStep::TrailingAnchors;
                    continue;
                }
                let child_id = &frame.container.children[frame.child_idx];
                let child_order_key = doc.nodes.get(child_id).map_or("", |n| n.order_key.as_str());
                if !child_order_key.is_empty() && frame.anchor_idx < frame.slot_anchors.len() {
                    let (anchor_slot, anchor_key, _) = frame.slot_anchors[frame.anchor_idx];
                    if !anchor_key.is_empty() && anchor_key <= child_order_key {
                        frame.anchor_idx += 1;
                        let (_, maybe_fill) = try_fill_slot(
                            anchor_slot,
                            &frame.child_scope,
                            &mut frame.replaced_slots_here,
                            consumed_slots_stack,
                            component_stack,
                        );
                        if let Some(fill_frame) = maybe_fill {
                            return StepAction::PushSlotFill(fill_frame);
                        }
                        continue;
                    }
                }
                frame.step = ChildrenStep::ChildNode;
            }
            ChildrenStep::ChildNode => {
                let child_id = &frame.container.children[frame.child_idx];
                frame.child_idx += 1;
                frame.step = ChildrenStep::ChildAnchors;
                let slot_name = doc.nodes.get(child_id).and_then(|n| n.slot_name.as_deref());
                if let Some(slot_name) = slot_name {
                    let (filled, maybe_fill) = try_fill_slot(
                        slot_name,
                        &frame.child_scope,
                        &mut frame.replaced_slots_here,
                        consumed_slots_stack,
                        component_stack,
                    );
                    if let Some(fill_frame) = maybe_fill {
                        return StepAction::PushSlotFill(fill_frame);
                    }
                    if filled {
                        continue;
                    }
                }
                return StepAction::ExpandNode {
                    node_id: child_id.clone(),
                    scope: frame.child_scope.clone(),
                };
            }
            ChildrenStep::TrailingAnchors => {
                if frame.anchor_idx < frame.slot_anchors.len() {
                    let (anchor_slot, _, _) = frame.slot_anchors[frame.anchor_idx];
                    frame.anchor_idx += 1;
                    let (_, maybe_fill) = try_fill_slot(
                        anchor_slot,
                        &frame.child_scope,
                        &mut frame.replaced_slots_here,
                        consumed_slots_stack,
                        component_stack,
                    );
                    if let Some(fill_frame) = maybe_fill {
                        return StepAction::PushSlotFill(fill_frame);
                    }
                    continue;
                }
                return StepAction::FinishContainer;
            }
        }
    }
}

fn step_slot_fill(frame: &mut SlotFillFrame) -> StepAction {
    let Some(fill_child_id) = frame
        .fills
        .get(&frame.slot_name)
        .and_then(|ids| ids.get(frame.next_idx))
    else {
        return StepAction::FinishSlotFill;
    };
    frame.next_idx += 1;
    StepAction::ExpandNode {
        node_id: fill_child_id.clone(),
        scope: frame.fill_scope.clone(),
    }
}

fn step_instance_fallback(
    doc: &AkDesignDocument,
    frame: &mut InstanceFallbackFrame<'_>,
) -> StepAction {
    while frame.next_idx < frame.inst_node.children.len() {
        let child_id = &frame.inst_node.children[frame.next_idx];
        frame.next_idx += 1;
        if doc
            .nodes
            .get(child_id)
            .and_then(|n| n.slot_name.as_ref())
            .is_some_and(|s| frame.consumed_slots.contains(s))
        {
            continue;
        }
        return StepAction::ExpandNode {
            node_id: child_id.clone(),
            scope: frame.fill_scope.clone(),
        };
    }
    StepAction::FinishFallback
}

fn deliver_child_occ(stack: &mut [ActiveFrame<'_>], child_occ: OccurrenceId) {
    if let Some(parent) = stack.last_mut() {
        match parent {
            ActiveFrame::Container(frame) => frame.child_occs.push(child_occ),
            ActiveFrame::SlotFill(frame) => frame.collected.push(child_occ),
            ActiveFrame::InstanceFallback(frame) => frame.child_occs.push(child_occ),
        }
    }
}

struct ExpandCtx<'a> {
    doc: &'a AkDesignDocument,
    limits: DesignLimits,
    render_only: bool,
    out: BTreeMap<OccurrenceId, ExpandedInstance>,
    diagnostics: Vec<CapabilityDiagnostic>,
    total_visits: usize,
    component_stack: Vec<NodeId>,
    node_stack: BTreeSet<NodeId>,
    consumed_slots_stack: Vec<BTreeSet<String>>,
}

impl<'a> ExpandCtx<'a> {
    fn new(doc: &'a AkDesignDocument, limits: &DesignLimits) -> Self {
        Self {
            doc,
            limits: limits.clamped_to_hard_ceilings(),
            render_only: doc
                .preserved
                .as_ref()
                .is_some_and(|p| p.wire_store.is_render_only()),
            out: BTreeMap::new(),
            diagnostics: Vec::new(),
            total_visits: 0,
            component_stack: Vec::new(),
            node_stack: BTreeSet::new(),
            consumed_slots_stack: vec![BTreeSet::new()],
        }
    }

    /// Figma's records are complete; Akort's exporter writes only what the source states, always with a `source_id`.
    fn is_complete_record(&self, inst: &NodeRecord) -> bool {
        self.render_only && inst.wire_guid.is_some() && inst.source_id.is_none()
    }

    fn reserve_occurrence(&mut self) -> DesignResult<()> {
        self.total_visits = self.total_visits.saturating_add(1);
        if self.total_visits > self.limits.max_expanded_instances {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_EXPANDED_INSTANCES",
                actual: self.total_visits as u64,
                max: self.limits.max_expanded_instances as u64,
            });
        }
        Ok(())
    }

    fn allocate_unique_occ(
        &self,
        parent_occ: Option<&OccurrenceId>,
        segment: &str,
    ) -> OccurrenceId {
        let base = match parent_occ {
            Some(parent) => parent.child(segment),
            None => OccurrenceId::new(segment),
        };
        if !self.out.contains_key(&base) {
            return base;
        }
        let mut suffix = 2u64;
        loop {
            let candidate_seg = format!("{segment}#{suffix}");
            let candidate = match parent_occ {
                Some(parent) => parent.child(&candidate_seg),
                None => OccurrenceId::new(candidate_seg),
            };
            if !self.out.contains_key(&candidate) {
                return candidate;
            }
            suffix = suffix.saturating_add(1);
        }
    }

    fn start_node(
        &mut self,
        node_id: &NodeId,
        scope: &ExpandScope,
        stack: &mut Vec<ActiveFrame<'a>>,
    ) -> DesignResult<()> {
        if scope.tree_depth > self.limits.max_ast_depth {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: scope.tree_depth as u64,
                max: self.limits.max_ast_depth as u64,
            });
        }
        self.reserve_occurrence()?;
        let node = self
            .doc
            .nodes
            .get(node_id)
            .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}` not found")))?;

        let segment = node.id.as_str();
        let source_segment = node.source_id.as_ref().map_or(segment, SourceId::as_str);
        let occ_id = self.allocate_unique_occ(scope.parent_occ.as_ref(), segment);
        let rel_path: Rc<str> = if scope.rel_prefix.is_empty() {
            Rc::from(segment)
        } else {
            Rc::from(format!("{}/{segment}", scope.rel_prefix))
        };
        let source_rel_path: Rc<str> = if scope.source_rel_prefix.is_empty() {
            Rc::from(source_segment)
        } else {
            Rc::from(format!("{}/{source_segment}", scope.source_rel_prefix))
        };

        let mut effective = node.clone();
        let at = OverrideTarget {
            rel_path: &rel_path,
            source_rel_path: &source_rel_path,
            segment,
        };
        if node.kind == NodeKind::Instance {
            let override_flags = apply_all_but_layers(&mut effective, at, &scope.overrides);
            if let Some(comp_ref) = effective.component_id.clone() {
                // Figma also writes swaps to the component the record already describes.
                let comp_swapped = effective.component_id != node.component_id
                    || (override_flags.component_swapped && !self.is_complete_record(node));
                return self.start_instance_node(
                    InstanceExpandInput {
                        inst_node: node,
                        effective_inst: effective,
                        comp_swapped,
                        override_flags,
                        occ_id,
                        rel_path,
                        source_rel_path,
                        comp_ref,
                    },
                    scope,
                    stack,
                );
            }
            apply_from_first_layer(&mut effective, at, &scope.overrides);
        } else {
            apply_matching_overrides(
                &mut effective,
                at.rel_path,
                at.source_rel_path,
                at.segment,
                &scope.overrides,
            );
        }

        if !self.node_stack.insert(node_id.clone()) {
            return Err(DesignError::Validation(format!(
                "cycle detected while expanding scene at node `{node_id}`"
            )));
        }

        self.out.insert(
            occ_id.clone(),
            ExpandedInstance {
                occurrence_id: occ_id.clone(),
                source_node_id: node.id.clone(),
                component_id: scope.origin_component.clone(),
                parent: scope.parent_occ.clone(),
                children: Vec::new(),
                effective_node: effective,
            },
        );

        let child_scope = ExpandScope {
            parent_occ: Some(occ_id.clone()),
            rel_prefix: rel_path,
            source_rel_prefix: source_rel_path,
            tree_depth: scope.tree_depth + 1,
            ..scope.clone()
        };
        let slot_anchors = build_slot_anchors(node);
        stack.push(ActiveFrame::Container(ContainerFrame {
            occ_id,
            container: node,
            child_scope,
            child_occs: Vec::with_capacity(node.children.len()),
            replaced_slots_here: BTreeSet::new(),
            slot_anchors,
            child_idx: 0,
            anchor_idx: 0,
            step: ChildrenStep::ChildAnchors,
            kind: ContainerKind::Node {
                node_id: node_id.clone(),
            },
        }));
        Ok(())
    }

    /// The component `inst` shows where it is defined, before any outer swap.
    fn definition_component(&mut self, inst: &NodeRecord) -> DesignResult<Option<&'a NodeRecord>> {
        let Some(comp_ref) = &inst.component_id else {
            return Ok(None);
        };
        let Some(target) = self.doc.nodes.get(comp_ref) else {
            self.diagnostics.push(CapabilityDiagnostic {
                code: "SwappedComponentMissing".to_owned(),
                node_id: Some(inst.id.as_str().to_owned()),
                message: format!(
                    "instance `{}` replaces missing component `{comp_ref}`, so its fixed size is kept as an explicit resize",
                    inst.id
                ),
            });
            return Ok(None);
        };
        if target.kind != NodeKind::ComponentSet {
            return Ok(Some(target));
        }
        let own = build_nested_overrides(&inst.instance_overrides, &[], "", "", "", "");
        select_component_variant(self.doc, target, &own, Some(&inst.id), None).map(Some)
    }

    fn start_instance_node(
        &mut self,
        input: InstanceExpandInput<'a>,
        scope: &ExpandScope,
        stack: &mut Vec<ActiveFrame<'a>>,
    ) -> DesignResult<()> {
        let inst_id = input.inst_node.id.clone();
        let next_depth = scope.instance_depth + 1;
        if next_depth > self.limits.max_instance_depth {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_INSTANCE_DEPTH",
                actual: next_depth as u64,
                max: self.limits.max_instance_depth as u64,
            });
        }

        let target_node = self.doc.nodes.get(&input.comp_ref).ok_or_else(|| {
            DesignError::NotFound(format!(
                "instance `{inst_id}` references missing component `{}`",
                input.comp_ref
            ))
        })?;

        let segment = input.inst_node.id.as_str();
        let source_segment = input
            .inst_node
            .source_id
            .as_ref()
            .map_or(segment, SourceId::as_str);
        let filtered_local_overrides: Vec<InstanceOverride>;
        let local_overrides_slice: &[InstanceOverride] = if input.comp_swapped {
            filtered_local_overrides = input
                .inst_node
                .instance_overrides
                .iter()
                .filter(|ov| {
                    ov.target_path.starts_with("@prop:")
                        || ov.target_path.contains("/@prop:")
                        || matches!(ov.value, OverrideValue::Property(_))
                })
                .cloned()
                .collect();
            &filtered_local_overrides
        } else {
            &input.inst_node.instance_overrides
        };
        let combined_overrides: Rc<[ScopedOverride]> = Rc::from(build_nested_overrides(
            local_overrides_slice,
            scope.overrides.as_ref(),
            input.rel_path.as_ref(),
            input.source_rel_path.as_ref(),
            segment,
            source_segment,
        ));

        let resolved_comp = match target_node.kind {
            NodeKind::Component => target_node,
            NodeKind::ComponentSet => select_component_variant(
                self.doc,
                target_node,
                combined_overrides.as_ref(),
                Some(&inst_id),
                Some(&mut self.diagnostics),
            )?,
            other => {
                return Err(DesignError::Validation(format!(
                    "instance `{inst_id}` target `{}` has kind `{other:?}`, expected Component or ComponentSet",
                    input.comp_ref
                )));
            }
        };

        if self.component_stack.iter().any(|c| c == &resolved_comp.id) {
            return Err(DesignError::Validation(format!(
                "cyclic component instancing detected involving `{}`",
                resolved_comp.id
            )));
        }

        if !self.node_stack.insert(inst_id.clone()) {
            return Err(DesignError::Validation(format!(
                "cycle detected while expanding scene at node `{inst_id}`"
            )));
        }

        let mut effective_inst = input.effective_inst;
        let mut override_flags = input.override_flags;
        override_flags.render_only = self.is_complete_record(input.inst_node);
        if override_flags.strokes_overridden
            && input.inst_node.strokes.is_empty()
            && !effective_inst.strokes.is_empty()
            && !resolved_comp.strokes.is_empty()
        {
            adopt_stroke_geometry(&mut effective_inst.strokes, &resolved_comp.strokes);
        }
        let change = if input.comp_swapped {
            ComponentChange::Swapped(self.definition_component(input.inst_node)?)
        } else if target_node.kind == NodeKind::ComponentSet
            && combined_overrides.len() > local_overrides_slice.len()
        {
            // Only an override from outside the instance can select another variant.
            self.definition_component(input.inst_node)?
                .filter(|own| own.id != resolved_comp.id)
                .map_or(ComponentChange::None, ComponentChange::Variant)
        } else {
            ComponentChange::None
        };
        let at = OverrideTarget {
            rel_path: &input.rel_path,
            source_rel_path: &input.source_rel_path,
            segment,
        };
        if !override_flags.fills_overridden {
            let defined_with = match change {
                ComponentChange::Variant(own) => own,
                ComponentChange::None | ComponentChange::Swapped(_) => resolved_comp,
            };
            override_flags.fills_overridden = apply_root_fills(
                &mut effective_inst,
                at,
                &combined_overrides,
                &[target_node, resolved_comp, defined_with],
            );
        }
        inherit_component_properties(&mut effective_inst, resolved_comp, change, override_flags);
        apply_from_first_layer(&mut effective_inst, at, &scope.overrides);

        let mut inst_slot_fills: BTreeMap<String, Vec<NodeId>> = BTreeMap::new();
        for ov in combined_overrides.iter() {
            if let Some(slot_name) = empty_slot_override_name(&ov.target_path, &ov.value) {
                inst_slot_fills.entry(slot_name.to_owned()).or_default();
            }
        }
        for child_id in &input.inst_node.children {
            if let Some(child_node) = self.doc.nodes.get(child_id)
                && let Some(slot_name) = &child_node.slot_name
            {
                inst_slot_fills
                    .entry(slot_name.clone())
                    .or_default()
                    .push(child_id.clone());
            }
        }

        let occ_id = input.occ_id;
        self.out.insert(
            occ_id.clone(),
            ExpandedInstance {
                occurrence_id: occ_id.clone(),
                source_node_id: inst_id,
                component_id: Some(resolved_comp.id.clone()),
                parent: scope.parent_occ.clone(),
                children: Vec::new(),
                effective_node: effective_inst,
            },
        );

        let body_consumed_idx = self.consumed_slots_stack.len();
        self.consumed_slots_stack.push(BTreeSet::new());
        self.component_stack.push(resolved_comp.id.clone());

        let child_scope = ExpandScope {
            parent_occ: Some(occ_id.clone()),
            rel_prefix: Rc::from(""),
            source_rel_prefix: Rc::from(""),
            overrides: combined_overrides,
            instance_depth: next_depth,
            tree_depth: scope.tree_depth + 1,
            origin_component: Some(resolved_comp.id.clone()),
            slot_fills: (!inst_slot_fills.is_empty()).then(|| Rc::new(inst_slot_fills)),
            consumed_idx: body_consumed_idx,
            outer_overrides: Rc::clone(&scope.overrides),
            outer_origin_component: scope.origin_component.clone(),
            outer_rel_prefix: Rc::clone(&input.rel_path),
            outer_source_rel_prefix: Rc::clone(&input.source_rel_path),
        };
        let fill_scope = ExpandScope {
            parent_occ: Some(occ_id.clone()),
            rel_prefix: Rc::clone(&input.rel_path),
            source_rel_prefix: Rc::clone(&input.source_rel_path),
            overrides: Rc::clone(&scope.overrides),
            instance_depth: next_depth,
            tree_depth: scope.tree_depth + 1,
            origin_component: scope.origin_component.clone(),
            slot_fills: None,
            consumed_idx: 0,
            outer_overrides: Rc::clone(&scope.overrides),
            outer_origin_component: scope.origin_component.clone(),
            outer_rel_prefix: input.rel_path,
            outer_source_rel_prefix: input.source_rel_path,
        };
        let slot_anchors = build_slot_anchors(resolved_comp);
        stack.push(ActiveFrame::Container(ContainerFrame {
            occ_id,
            container: resolved_comp,
            child_scope,
            child_occs: Vec::with_capacity(resolved_comp.children.len()),
            replaced_slots_here: BTreeSet::new(),
            slot_anchors,
            child_idx: 0,
            anchor_idx: 0,
            step: ChildrenStep::ChildAnchors,
            kind: ContainerKind::InstanceBody {
                inst_node: input.inst_node,
                fill_scope,
            },
        }));
        Ok(())
    }

    fn finish_node(
        &mut self,
        stack: &mut [ActiveFrame<'_>],
        node_id: &NodeId,
        occ_id: OccurrenceId,
        child_occs: Vec<OccurrenceId>,
    ) {
        self.node_stack.remove(node_id);
        if let Some(entry) = self.out.get_mut(&occ_id) {
            entry.children = child_occs;
        }
        deliver_child_occ(stack, occ_id);
    }

    fn drain_stack(&mut self, stack: &mut Vec<ActiveFrame<'a>>) -> DesignResult<()> {
        while let Some(top) = stack.last_mut() {
            let action = match top {
                ActiveFrame::Container(frame) => step_container(
                    self.doc,
                    frame,
                    &mut self.consumed_slots_stack,
                    &mut self.component_stack,
                ),
                ActiveFrame::SlotFill(frame) => step_slot_fill(frame),
                ActiveFrame::InstanceFallback(frame) => step_instance_fallback(self.doc, frame),
            };
            match action {
                StepAction::ExpandNode { node_id, scope } => {
                    self.start_node(&node_id, &scope, stack)?;
                }
                StepAction::PushSlotFill(fill_frame) => {
                    stack.push(ActiveFrame::SlotFill(fill_frame));
                }
                StepAction::FinishContainer => {
                    let Some(ActiveFrame::Container(frame)) = stack.pop() else {
                        unreachable!("top frame must be Container");
                    };
                    match frame.kind {
                        ContainerKind::Node { node_id } => {
                            self.finish_node(stack, &node_id, frame.occ_id, frame.child_occs);
                        }
                        ContainerKind::InstanceBody {
                            inst_node,
                            fill_scope,
                        } => {
                            self.component_stack.pop();
                            let consumed_slots =
                                self.consumed_slots_stack.pop().unwrap_or_default();
                            if inst_node.children.is_empty() {
                                self.finish_node(
                                    stack,
                                    &inst_node.id,
                                    frame.occ_id,
                                    frame.child_occs,
                                );
                            } else {
                                stack.push(ActiveFrame::InstanceFallback(InstanceFallbackFrame {
                                    occ_id: frame.occ_id,
                                    inst_node,
                                    fill_scope,
                                    consumed_slots,
                                    child_occs: frame.child_occs,
                                    next_idx: 0,
                                }));
                            }
                        }
                    }
                }
                StepAction::FinishSlotFill => {
                    let Some(ActiveFrame::SlotFill(slot_fill)) = stack.pop() else {
                        unreachable!("top frame must be SlotFill");
                    };
                    if let Some(comp) = slot_fill.popped_comp {
                        self.component_stack.push(comp);
                    }
                    if let Some(ActiveFrame::Container(parent)) = stack.last_mut() {
                        parent.child_occs.extend(slot_fill.collected);
                    }
                }
                StepAction::FinishFallback => {
                    let Some(ActiveFrame::InstanceFallback(fallback)) = stack.pop() else {
                        unreachable!("top frame must be InstanceFallback");
                    };
                    self.finish_node(
                        stack,
                        &fallback.inst_node.id,
                        fallback.occ_id,
                        fallback.child_occs,
                    );
                }
            }
        }
        Ok(())
    }
}

fn dedup_diagnostics(diagnostics: Vec<CapabilityDiagnostic>) -> Vec<CapabilityDiagnostic> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(diagnostics.len());
    for diag in diagnostics {
        if seen.insert((
            diag.code.clone(),
            diag.node_id.clone(),
            diag.message.clone(),
        )) {
            out.push(diag);
        }
    }
    out
}

pub fn expand_scene(
    doc: &AkDesignDocument,
    page_id: &NodeId,
) -> DesignResult<BTreeMap<OccurrenceId, ExpandedInstance>> {
    expand_scene_with_limits(doc, page_id, &DesignLimits::default())
}

pub fn expand_scene_with_limits(
    doc: &AkDesignDocument,
    page_id: &NodeId,
    limits: &DesignLimits,
) -> DesignResult<BTreeMap<OccurrenceId, ExpandedInstance>> {
    let (instances, _diagnostics) = expand_scene_with_limits_and_diagnostics(doc, page_id, limits)?;
    Ok(instances)
}

pub fn expand_scene_with_limits_and_diagnostics(
    doc: &AkDesignDocument,
    page_id: &NodeId,
    limits: &DesignLimits,
) -> DesignResult<(
    BTreeMap<OccurrenceId, ExpandedInstance>,
    Vec<CapabilityDiagnostic>,
)> {
    expand_page_roots(doc, page_id, None, limits)
}

/// Expands only `roots` of the page, or all of them; other page roots never affect the result.
pub(crate) fn expand_page_roots(
    doc: &AkDesignDocument,
    page_id: &NodeId,
    roots: Option<&BTreeSet<NodeId>>,
    limits: &DesignLimits,
) -> DesignResult<(
    BTreeMap<OccurrenceId, ExpandedInstance>,
    Vec<CapabilityDiagnostic>,
)> {
    let page = doc
        .pages
        .iter()
        .find(|p| &p.id == page_id)
        .ok_or_else(|| DesignError::NotFound(format!("page `{page_id}` not found")))?;

    let mut ctx = ExpandCtx::new(doc, limits);
    let root_scope = ExpandScope::root();
    let mut stack = Vec::new();
    let wanted = |id: &&NodeId| roots.is_none_or(|roots| roots.contains(*id));
    for root_id in page.root_children.iter().filter(wanted) {
        ctx.start_node(root_id, &root_scope, &mut stack)?;
        ctx.drain_stack(&mut stack)?;
    }
    Ok((ctx.out, dedup_diagnostics(ctx.diagnostics)))
}

pub fn expand_subtree(
    doc: &AkDesignDocument,
    root_id: &NodeId,
) -> DesignResult<BTreeMap<OccurrenceId, ExpandedInstance>> {
    expand_subtree_with_limits(doc, root_id, &DesignLimits::default())
}

pub fn expand_subtree_with_limits(
    doc: &AkDesignDocument,
    root_id: &NodeId,
    limits: &DesignLimits,
) -> DesignResult<BTreeMap<OccurrenceId, ExpandedInstance>> {
    let mut ctx = ExpandCtx::new(doc, limits);
    let root_scope = ExpandScope::root();
    let mut stack = Vec::new();
    ctx.start_node(root_id, &root_scope, &mut stack)?;
    ctx.drain_stack(&mut stack)?;
    Ok(ctx.out)
}
