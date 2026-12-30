use std::rc::Rc;

use crate::ir::{NodeId, NodeKind, OccurrenceId};
use crate::limits::MAX_INSPECTOR_DEPTH;

use super::Projector;
use super::instances::apply_matching_overrides;
use super::model::{
    ArtboardJson, ChildCursor, ChildInput, ChildSource, CycleKey, LayerJson, OpenContainerKind,
    OpenFrame, PreparedNode, compute_rel_paths, node_segment,
};
use super::styles::{
    clamp_coord, clamp_extent, clamp_positive_extent, extract_radius, flatten_fills,
    is_container_kind, sanitize_name,
};

impl<'a> Projector<'a> {
    pub(super) fn project_artboard(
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
            let src_occ = if occ.as_str() == eff.id.as_str()
                && crate::ir::split_scoped_id(eff.id.as_str()).is_none()
            {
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
            let src_occ = if canonical_occ.as_str() == raw_node.id.as_str()
                && crate::ir::split_scoped_id(raw_node.id.as_str()).is_none()
            {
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

    pub(super) fn prepare_child(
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
}
