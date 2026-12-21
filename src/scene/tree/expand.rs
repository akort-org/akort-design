use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, ExpandedInstance, NodeId, NodeKind, NodeRecord, OccurrenceId, SourceId,
};
use crate::limits::DesignLimits;

use super::inherit_component_properties;
use super::query::{
    ScopedOverride, apply_matching_overrides, build_nested_overrides, empty_slot_override_name,
    select_component_variant, slot_anchor_override_info,
};

#[derive(Clone, Copy)]
struct ExpandScope<'a> {
    parent_occ: Option<&'a OccurrenceId>,
    rel_prefix: &'a str,
    source_rel_prefix: &'a str,
    overrides: &'a [ScopedOverride],
    instance_depth: usize,
    tree_depth: usize,
    origin_component: Option<&'a NodeId>,
    slot_fills: Option<&'a BTreeMap<String, Vec<NodeId>>>,
    outer_overrides: &'a [ScopedOverride],
    outer_origin_component: Option<&'a NodeId>,
    outer_rel_prefix: &'a str,
    outer_source_rel_prefix: &'a str,
}

impl ExpandScope<'static> {
    fn root() -> Self {
        Self {
            parent_occ: None,
            rel_prefix: "",
            source_rel_prefix: "",
            overrides: &[],
            instance_depth: 0,
            tree_depth: 0,
            origin_component: None,
            slot_fills: None,
            outer_overrides: &[],
            outer_origin_component: None,
            outer_rel_prefix: "",
            outer_source_rel_prefix: "",
        }
    }
}

struct InstanceExpandInput<'a> {
    inst_node: &'a NodeRecord,
    effective_inst: NodeRecord,
    fills_overridden: bool,
    occ_id: OccurrenceId,
    rel_path: &'a str,
    source_rel_path: &'a str,
    comp_ref: &'a NodeId,
}

struct ExpandCtx<'a> {
    doc: &'a AkDesignDocument,
    limits: DesignLimits,
    out: BTreeMap<OccurrenceId, ExpandedInstance>,
    total_visits: usize,
    component_stack: Vec<NodeId>,
    node_stack: BTreeSet<NodeId>,
}

impl<'a> ExpandCtx<'a> {
    fn new(doc: &'a AkDesignDocument, limits: &DesignLimits) -> Self {
        Self {
            doc,
            limits: limits.clamped_to_hard_ceilings(),
            out: BTreeMap::new(),
            total_visits: 0,
            component_stack: Vec::new(),
            node_stack: BTreeSet::new(),
        }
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

    fn expand_node(
        &mut self,
        node_id: &NodeId,
        scope: &ExpandScope<'_>,
        consumed_slots: &mut BTreeSet<String>,
    ) -> DesignResult<OccurrenceId> {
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
        let occ_id = self.allocate_unique_occ(scope.parent_occ, segment);
        let rel_path = if scope.rel_prefix.is_empty() {
            segment.to_owned()
        } else {
            format!("{}/{segment}", scope.rel_prefix)
        };
        let source_rel_path = if scope.source_rel_prefix.is_empty() {
            source_segment.to_owned()
        } else {
            format!("{}/{source_segment}", scope.source_rel_prefix)
        };

        let mut effective = node.clone();
        let fills_overridden = apply_matching_overrides(
            &mut effective,
            &rel_path,
            &source_rel_path,
            segment,
            scope.overrides,
        );

        if node.kind == NodeKind::Instance
            && let Some(comp_ref) = &node.component_id
        {
            return self.expand_instance_node(
                InstanceExpandInput {
                    inst_node: node,
                    effective_inst: effective,
                    fills_overridden,
                    occ_id,
                    rel_path: &rel_path,
                    source_rel_path: &source_rel_path,
                    comp_ref,
                },
                scope,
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
                component_id: scope.origin_component.cloned(),
                parent: scope.parent_occ.cloned(),
                children: Vec::new(),
                effective_node: effective,
            },
        );

        let child_scope = ExpandScope {
            parent_occ: Some(&occ_id),
            rel_prefix: &rel_path,
            source_rel_prefix: &source_rel_path,
            tree_depth: scope.tree_depth + 1,
            ..*scope
        };
        let child_res = self.expand_children(&occ_id, node, &child_scope, consumed_slots);
        self.node_stack.remove(node_id);
        let child_occs = child_res?;

        if let Some(entry) = self.out.get_mut(&occ_id) {
            entry.children = child_occs;
        }
        Ok(occ_id)
    }

    fn expand_slot_fill_children(
        &mut self,
        parent_occ: &OccurrenceId,
        filled_ids: &[NodeId],
        child_scope: &ExpandScope<'_>,
        child_occs: &mut Vec<OccurrenceId>,
    ) -> DesignResult<()> {
        if filled_ids.is_empty() {
            return Ok(());
        }
        let fill_scope = ExpandScope {
            parent_occ: Some(parent_occ),
            rel_prefix: child_scope.outer_rel_prefix,
            source_rel_prefix: child_scope.outer_source_rel_prefix,
            overrides: child_scope.outer_overrides,
            origin_component: child_scope.outer_origin_component,
            slot_fills: None,
            ..*child_scope
        };
        let mut empty_consumed = BTreeSet::new();
        // Restore call-site component stack while expanding call-site slot fill nodes.
        let popped_comp = self.component_stack.pop();
        let expand_res = filled_ids.iter().try_for_each(|fill_child_id| {
            self.expand_node(fill_child_id, &fill_scope, &mut empty_consumed)
                .map(|fill_occ| child_occs.push(fill_occ))
        });
        if let Some(comp) = popped_comp {
            self.component_stack.push(comp);
        }
        expand_res
    }

    fn try_fill_slot(
        &mut self,
        parent_occ: &OccurrenceId,
        slot_name: &str,
        child_scope: &ExpandScope<'_>,
        replaced_slots_here: &mut BTreeSet<String>,
        consumed_slots: &mut BTreeSet<String>,
        child_occs: &mut Vec<OccurrenceId>,
    ) -> DesignResult<bool> {
        let Some(filled_ids) = child_scope
            .slot_fills
            .and_then(|fills| fills.get(slot_name))
        else {
            return Ok(false);
        };
        if replaced_slots_here.insert(slot_name.to_owned())
            && consumed_slots.insert(slot_name.to_owned())
            && !filled_ids.is_empty()
        {
            self.expand_slot_fill_children(parent_occ, filled_ids, child_scope, child_occs)?;
        }
        Ok(true)
    }

    fn expand_children(
        &mut self,
        parent_occ: &OccurrenceId,
        container_node: &NodeRecord,
        child_scope: &ExpandScope<'_>,
        consumed_slots: &mut BTreeSet<String>,
    ) -> DesignResult<Vec<OccurrenceId>> {
        let mut child_occs = Vec::with_capacity(container_node.children.len());
        let mut replaced_slots_here: BTreeSet<String> = BTreeSet::new();
        let doc = self.doc;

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
        let mut anchor_idx = 0usize;

        for child_id in &container_node.children {
            let child_order_key = doc.nodes.get(child_id).map_or("", |n| n.order_key.as_str());
            if !child_order_key.is_empty() {
                while anchor_idx < slot_anchors.len() {
                    let (anchor_slot, anchor_key, _) = slot_anchors[anchor_idx];
                    if !anchor_key.is_empty() && anchor_key <= child_order_key {
                        anchor_idx += 1;
                        self.try_fill_slot(
                            parent_occ,
                            anchor_slot,
                            child_scope,
                            &mut replaced_slots_here,
                            consumed_slots,
                            &mut child_occs,
                        )?;
                    } else {
                        break;
                    }
                }
            }

            let slot_name = doc.nodes.get(child_id).and_then(|n| n.slot_name.as_deref());
            let filled = if let Some(slot_name) = slot_name {
                self.try_fill_slot(
                    parent_occ,
                    slot_name,
                    child_scope,
                    &mut replaced_slots_here,
                    consumed_slots,
                    &mut child_occs,
                )?
            } else {
                false
            };
            if !filled {
                let child_occ = self.expand_node(child_id, child_scope, consumed_slots)?;
                child_occs.push(child_occ);
            }
        }

        while anchor_idx < slot_anchors.len() {
            let (anchor_slot, _, _) = slot_anchors[anchor_idx];
            anchor_idx += 1;
            self.try_fill_slot(
                parent_occ,
                anchor_slot,
                child_scope,
                &mut replaced_slots_here,
                consumed_slots,
                &mut child_occs,
            )?;
        }

        Ok(child_occs)
    }

    fn expand_instance_node(
        &mut self,
        input: InstanceExpandInput<'_>,
        scope: &ExpandScope<'_>,
    ) -> DesignResult<OccurrenceId> {
        let inst_id = input.inst_node.id.clone();
        let next_depth = scope.instance_depth + 1;
        if next_depth > self.limits.max_instance_depth {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_INSTANCE_DEPTH",
                actual: next_depth as u64,
                max: self.limits.max_instance_depth as u64,
            });
        }

        let target_node = self.doc.nodes.get(input.comp_ref).ok_or_else(|| {
            DesignError::NotFound(format!(
                "instance `{inst_id}` references missing component `{}`",
                input.comp_ref
            ))
        })?;

        let combined_overrides = build_nested_overrides(
            &input.inst_node.instance_overrides,
            scope.overrides,
            input.rel_path,
            input.source_rel_path,
        );

        let resolved_comp = match target_node.kind {
            NodeKind::Component => target_node,
            NodeKind::ComponentSet => {
                select_component_variant(self.doc, target_node, &combined_overrides)?
            }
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
        inherit_component_properties(&mut effective_inst, resolved_comp, input.fills_overridden);

        let mut inst_slot_fills: BTreeMap<String, Vec<NodeId>> = BTreeMap::new();
        for ov in &combined_overrides {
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
                source_node_id: inst_id.clone(),
                component_id: Some(resolved_comp.id.clone()),
                parent: scope.parent_occ.cloned(),
                children: Vec::new(),
                effective_node: effective_inst,
            },
        );

        let children_res = (|| -> DesignResult<Vec<OccurrenceId>> {
            self.component_stack.push(resolved_comp.id.clone());
            let mut consumed_slots: BTreeSet<String> = BTreeSet::new();
            let child_scope = ExpandScope {
                parent_occ: Some(&occ_id),
                rel_prefix: "",
                source_rel_prefix: "",
                overrides: &combined_overrides,
                instance_depth: next_depth,
                tree_depth: scope.tree_depth + 1,
                origin_component: Some(&resolved_comp.id),
                slot_fills: (!inst_slot_fills.is_empty()).then_some(&inst_slot_fills),
                outer_overrides: scope.overrides,
                outer_origin_component: scope.origin_component,
                outer_rel_prefix: input.rel_path,
                outer_source_rel_prefix: input.source_rel_path,
            };
            let comp_res =
                self.expand_children(&occ_id, resolved_comp, &child_scope, &mut consumed_slots);
            self.component_stack.pop();
            let mut child_occs = comp_res?;
            if !input.inst_node.children.is_empty() {
                let mut empty_consumed = BTreeSet::new();
                let fill_scope = ExpandScope {
                    parent_occ: Some(&occ_id),
                    rel_prefix: input.rel_path,
                    source_rel_prefix: input.source_rel_path,
                    instance_depth: next_depth,
                    tree_depth: scope.tree_depth + 1,
                    slot_fills: None,
                    outer_overrides: scope.overrides,
                    outer_origin_component: scope.origin_component,
                    outer_rel_prefix: input.rel_path,
                    outer_source_rel_prefix: input.source_rel_path,
                    ..*scope
                };
                for child_id in &input.inst_node.children {
                    if self
                        .doc
                        .nodes
                        .get(child_id)
                        .and_then(|n| n.slot_name.as_ref())
                        .is_some_and(|s| consumed_slots.contains(s))
                    {
                        continue;
                    }
                    child_occs.push(self.expand_node(
                        child_id,
                        &fill_scope,
                        &mut empty_consumed,
                    )?);
                }
            }
            Ok(child_occs)
        })();
        self.node_stack.remove(&inst_id);
        let child_occs = children_res?;

        if let Some(entry) = self.out.get_mut(&occ_id) {
            entry.children = child_occs;
        }
        Ok(occ_id)
    }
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
    let page = doc
        .pages
        .iter()
        .find(|p| &p.id == page_id)
        .ok_or_else(|| DesignError::NotFound(format!("page `{page_id}` not found")))?;

    let mut ctx = ExpandCtx::new(doc, limits);
    let root_scope = ExpandScope::root();
    let mut consumed_slots = BTreeSet::new();
    for root_id in &page.root_children {
        ctx.expand_node(root_id, &root_scope, &mut consumed_slots)?;
    }
    Ok(ctx.out)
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
    let mut consumed_slots = BTreeSet::new();
    ctx.expand_node(root_id, &root_scope, &mut consumed_slots)?;
    Ok(ctx.out)
}
