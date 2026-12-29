//! Placement verification and exact bounds updates for live `MoveNode` patches.

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{
    AkDesignDocument, BindingField, ConstraintAxis, Constraints, LayoutMode, NodeKind, NodeRecord,
    OccurrenceId, PaintKind, ResolvedView, SizingMode, Transform2D, binding_covers_field,
    effective_binding, normalize_f32,
};
use crate::layout::{
    ResolvedOccurrence, compose_transform2d, compute_transformed_render_bounds, resolve_occurrence,
    transformed_rect_aabb,
};
use crate::raster::drawn_bounds::drawn_bounds;
use crate::raster::shadow_box::{Extent, path_box};
use crate::raster::transforms::subtree_has_unbounded_ink;

use super::super::record_fills::is_visible_paint;
use super::super::record_scene::has_round_outline;
use super::super::{DisplayList, NodeProvenance, PaintCmd, ProvenanceId, ResolvedPaint};
use super::{
    PatchPlan, RebuildReason, VerifiedTarget, check_subtree_range, check_visible_plain_node,
    is_or_inside_instance, list_crop_rect, pad_and_clamp_dirty, union_bounds_f64,
};

const GRID_STEP: f32 = 256.0;
const GRID_LIMIT: f32 = 32_768.0;

struct MovedRowState {
    old_ts: Transform2D,
    new_ts: Transform2D,
    old_page_ts: Transform2D,
    new_page_ts: Transform2D,
    old_scene_bounds: [f32; 4],
    new_scene_bounds: [f32; 4],
    old_render: (f32, f32, f32, f32),
    new_render: (f32, f32, f32, f32),
    old_drawn: (f32, f32, f32, f32),
    new_drawn: (f32, f32, f32, f32),
    has_layout: bool,
    unbounded_ink: bool,
}

pub(super) fn plan_move(
    list: &DisplayList,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    ctx: &VerifiedTarget<'_>,
    x: f32,
    y: f32,
) -> Result<PatchPlan, RebuildReason> {
    if ctx.target_idx == ctx.root_idx || resolved.viewport.is_some() {
        return Err(RebuildReason::PlacedByLayout);
    }
    // Without a clip the crop of the picture follows what the root holds; no other edit moves that.
    let root_row = &list.nodes()[ctx.root_idx];
    let root_occ = resolve_occurrence(doc, resolved, &root_row.occurrence_id, &root_row.node_id)
        .ok_or(RebuildReason::UnprovenScene)?;
    if !root_occ.node.clips_content {
        return Err(RebuildReason::UnprovenScene);
    }
    let target_row = &list.nodes()[ctx.target_idx];
    check_move_target_placement(ctx.raw_target, &ctx.target_occ.node, target_row, resolved)?;

    for &anc_idx in &ctx.ancestors {
        let anc_row = &list.nodes()[anc_idx];
        let anc_raw = doc
            .nodes
            .get(&anc_row.node_id)
            .ok_or(RebuildReason::UnprovenNode)?;
        let anc_occ = resolve_occurrence(doc, resolved, &anc_row.occurrence_id, &anc_row.node_id)
            .ok_or(RebuildReason::UnprovenNode)?;
        check_move_ancestor(anc_raw, &anc_occ.node, anc_row, resolved)?;
    }

    let parent_row = &list.nodes()[ctx.ancestors[0]];
    let expected_tx = normalize_f32(parent_row.transform.m02 + ctx.raw_target.transform.m02);
    let expected_ty = normalize_f32(parent_row.transform.m12 + ctx.raw_target.transform.m12);
    if expected_tx.to_bits() != target_row.transform.m02.to_bits()
        || expected_ty.to_bits() != target_row.transform.m12.to_bits()
    {
        return Err(RebuildReason::PlacedByLayout);
    }

    let moved_rows = collect_moved_rows(list, ctx.target_idx)?;
    let mut moved_occs: Vec<ResolvedOccurrence<'_>> = Vec::with_capacity(moved_rows.len());
    for &row_idx in &moved_rows {
        let row = &list.nodes()[row_idx];
        if resolved.stored_geometry.contains(&row.occurrence_id) {
            return Err(RebuildReason::PlacedByLayout);
        }
        if row.is_inlined || is_or_inside_instance(&row.occurrence_id, resolved) {
            return Err(RebuildReason::UnprovenNode);
        }
        if !is_identity_linear(row.transform) {
            return Err(RebuildReason::PlacedByLayout);
        }
        let occ = resolve_occurrence(doc, resolved, &row.occurrence_id, &row.node_id)
            .ok_or(RebuildReason::UnprovenNode)?;
        check_move_subtree_node(&occ.node)?;
        moved_occs.push(occ);
    }

    // Reject if a visible opacity-0 child exists inside the moved subtree (affects layout bounds without a row).
    let moved_occ_set: BTreeSet<&OccurrenceId> = moved_rows
        .iter()
        .map(|&idx| &list.nodes()[idx].occurrence_id)
        .collect();
    for occ in &moved_occs {
        for (c_occ, c_src) in &occ.children {
            if let Some(child) = resolve_occurrence(doc, resolved, c_occ, c_src)
                && child.node.visible
                && !moved_occ_set.contains(&child.occ_id)
            {
                return Err(RebuildReason::UnprovenNode);
            }
        }
    }

    let new_x = normalize_f32(x);
    let new_y = normalize_f32(y);
    let origin = list.page_origin.unwrap_or([0.0, 0.0]);
    if !is_exact_grid(new_x)
        || !is_exact_grid(new_y)
        || !is_exact_grid(ctx.raw_target.transform.m02)
        || !is_exact_grid(ctx.raw_target.transform.m12)
        || !is_exact_grid(parent_row.transform.m02)
        || !is_exact_grid(parent_row.transform.m12)
        || !is_exact_grid(origin[0])
        || !is_exact_grid(origin[1])
    {
        return Err(RebuildReason::InexactPosition);
    }
    let dx = f64::from(new_x) - f64::from(ctx.raw_target.transform.m02);
    let dy = f64::from(new_y) - f64::from(ctx.raw_target.transform.m12);

    let moved_states = build_moved_states(
        list,
        doc,
        resolved,
        &moved_rows,
        &moved_occs,
        (dx, dy),
        origin,
    )?;

    let mut updates = MoveUpdates::default();
    verify_and_plan_moved_commands(
        list,
        ctx.target_idx,
        &moved_rows,
        &moved_states,
        origin,
        &mut updates,
    )?;

    check_enclosing_layers(list, target_row.commands.start as usize)?;
    plan_ancestor_cull_updates(
        list,
        doc,
        resolved,
        ctx,
        &moved_states[&ctx.target_idx],
        origin,
        &mut updates.cull,
    )?;

    let crop = list_crop_rect(list);
    let mut dirty_ink = updates.dirty_ink;
    let mut row_updates = Vec::with_capacity(moved_rows.len());
    for &row_idx in &moved_rows {
        let st = &moved_states[&row_idx];
        if !updates.dirty_unknown {
            dirty_ink = Some(union_bounds_f64(
                dirty_ink,
                st.old_scene_bounds.map(f64::from),
            ));
            dirty_ink = Some(union_bounds_f64(
                dirty_ink,
                st.new_scene_bounds.map(f64::from),
            ));
        }
        row_updates.push((row_idx, st.new_ts, st.new_scene_bounds));
    }
    let dirty = if updates.dirty_unknown {
        crop
    } else if let Some(ink) = dirty_ink {
        pad_and_clamp_dirty(ink, crop)
    } else {
        [crop[0], crop[1], crop[0], crop[1]]
    };

    Ok(PatchPlan::Move {
        row_updates,
        transform_updates: updates.transforms,
        cull_updates: updates.cull,
        roi_updates: updates.roi,
        dirty,
    })
}

#[derive(Default)]
struct MoveUpdates {
    transforms: Vec<(usize, Transform2D)>,
    cull: Vec<(usize, Option<[f32; 4]>)>,
    roi: Vec<(usize, Option<[f32; 4]>)>,
    dirty_ink: Option<[f64; 4]>,
    dirty_unknown: bool,
}

fn build_moved_states(
    list: &DisplayList,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    moved_rows: &[usize],
    moved_occs: &[ResolvedOccurrence<'_>],
    (dx, dy): (f64, f64),
    origin: [f32; 2],
) -> Result<BTreeMap<usize, MovedRowState>, RebuildReason> {
    let mut states: BTreeMap<usize, MovedRowState> = BTreeMap::new();
    for (&row_idx, occ) in moved_rows.iter().zip(moved_occs.iter()) {
        let row = &list.nodes()[row_idx];
        let old_ts = row.transform;
        let new_ts = shifted_grid_transform(old_ts, dx, dy, origin)?;
        let old_bounds: [f32; 4] =
            transformed_rect_aabb(old_ts, 0.0, 0.0, row.size[0], row.size[1]).into();
        if !bounds_bits_eq(old_bounds, row.scene_bounds) {
            return Err(RebuildReason::UnprovenNode);
        }
        let new_bounds: [f32; 4] =
            transformed_rect_aabb(new_ts, 0.0, 0.0, row.size[0], row.size[1]).into();
        states.insert(
            row_idx,
            MovedRowState {
                old_ts,
                new_ts,
                old_page_ts: to_page_transform(old_ts, origin),
                new_page_ts: to_page_transform(new_ts, origin),
                old_scene_bounds: old_bounds,
                new_scene_bounds: new_bounds,
                old_render: (0.0, 0.0, 0.0, 0.0),
                new_render: (0.0, 0.0, 0.0, 0.0),
                old_drawn: (0.0, 0.0, 0.0, 0.0),
                new_drawn: (0.0, 0.0, 0.0, 0.0),
                has_layout: resolved.layout.contains_key(&occ.occ_id),
                unbounded_ink: subtree_has_unbounded_ink(doc, resolved, occ, &mut BTreeSet::new()),
            },
        );
    }

    for (&row_idx, occ) in moved_rows.iter().zip(moved_occs.iter()).rev() {
        let row = &list.nodes()[row_idx];
        let mut old_child_renders = Vec::new();
        let mut new_child_renders = Vec::new();
        let mut old_child_drawns = Vec::new();
        let mut new_child_drawns = Vec::new();
        for &child_idx in moved_rows {
            if list.nodes()[child_idx].parent == Some(ProvenanceId(row_idx as u32)) {
                let st = &states[&child_idx];
                old_child_renders.push(st.old_render);
                new_child_renders.push(st.new_render);
                old_child_drawns.push(st.old_drawn);
                new_child_drawns.push(st.new_drawn);
            }
        }
        let st = &states[&row_idx];
        let old_render = normalize_box4(compute_transformed_render_bounds(
            &occ.node,
            st.old_page_ts,
            row.size[0],
            row.size[1],
            &old_child_renders,
        ));
        let new_render = normalize_box4(compute_transformed_render_bounds(
            &occ.node,
            st.new_page_ts,
            row.size[0],
            row.size[1],
            &new_child_renders,
        ));
        let ink = [0.0, 0.0, row.size[0], row.size[1]];
        let old_drawn = drawn_bounds(&occ.node, st.old_page_ts, ink, &old_child_drawns);
        let new_drawn = drawn_bounds(&occ.node, st.new_page_ts, ink, &new_child_drawns);
        let entry = states
            .get_mut(&row_idx)
            .ok_or(RebuildReason::UnprovenNode)?;
        entry.old_render = old_render;
        entry.new_render = new_render;
        entry.old_drawn = old_drawn;
        entry.new_drawn = new_drawn;
    }

    Ok(states)
}

fn check_move_target_placement(
    raw: &NodeRecord,
    eff: &NodeRecord,
    row: &NodeProvenance,
    resolved: &ResolvedView,
) -> Result<(), RebuildReason> {
    if resolved.stored_geometry.contains(&row.occurrence_id) {
        return Err(RebuildReason::PlacedByLayout);
    }
    let min_constraints = Constraints {
        horizontal: ConstraintAxis::Min,
        vertical: ConstraintAxis::Min,
    };
    if raw.constraints != min_constraints
        || eff.constraints != min_constraints
        || raw.matrix.is_some()
        || eff.matrix.is_some()
        || raw.rotation != 0.0
        || eff.rotation != 0.0
        || raw.flip_x
        || raw.flip_y
        || eff.flip_x
        || eff.flip_y
        || !is_identity_linear(raw.transform)
        || !is_identity_linear(eff.transform)
        || !is_identity_linear(row.transform)
        || !raw.transform.m02.is_finite()
        || !raw.transform.m12.is_finite()
        || raw.transform.m02.to_bits() != eff.transform.m02.to_bits()
        || raw.transform.m12.to_bits() != eff.transform.m12.to_bits()
        || has_size_binding(raw, eff, &row.occurrence_id, resolved)
    {
        return Err(RebuildReason::PlacedByLayout);
    }
    Ok(())
}

fn check_move_ancestor(
    raw: &NodeRecord,
    eff: &NodeRecord,
    row: &NodeProvenance,
    resolved: &ResolvedView,
) -> Result<(), RebuildReason> {
    let has_al = |n: &NodeRecord| {
        n.auto_layout
            .as_ref()
            .is_some_and(|al| al.mode != LayoutMode::None)
    };
    if resolved.stored_geometry.contains(&row.occurrence_id)
        || has_al(raw)
        || has_al(eff)
        || raw.layout_sizing_h != SizingMode::Fixed
        || raw.layout_sizing_v != SizingMode::Fixed
        || eff.layout_sizing_h != SizingMode::Fixed
        || eff.layout_sizing_v != SizingMode::Fixed
        || has_size_binding(raw, eff, &row.occurrence_id, resolved)
        || !raw.width.is_finite()
        || !raw.height.is_finite()
        || raw.width < 0.0
        || raw.height < 0.0
        || row.size[0].to_bits() != raw.width.to_bits()
        || row.size[1].to_bits() != raw.height.to_bits()
        || eff.width.to_bits() != raw.width.to_bits()
        || eff.height.to_bits() != raw.height.to_bits()
        || !is_identity_linear(row.transform)
    {
        return Err(RebuildReason::PlacedByLayout);
    }
    if eff.kind != NodeKind::Frame || has_round_outline(eff) || eff.opacity != 1.0 {
        return Err(RebuildReason::UnprovenNode);
    }
    Ok(())
}

fn check_move_subtree_node(node: &NodeRecord) -> Result<(), RebuildReason> {
    check_visible_plain_node(node)?;
    if !matches!(
        node.kind,
        NodeKind::Rectangle | NodeKind::RoundedRectangle | NodeKind::Ellipse | NodeKind::Frame
    ) {
        return Err(RebuildReason::UnprovenNode);
    }
    if node.kind == NodeKind::Frame && node.clips_content && has_round_outline(node) {
        return Err(RebuildReason::UnprovenNode);
    }
    if node
        .strokes
        .iter()
        .any(|s| s.paint.visible && s.paint.opacity > 0.0)
    {
        return Err(RebuildReason::UnprovenNode);
    }
    if node.fills.iter().any(|f| {
        (is_visible_paint(f) || (f.visible && f.opacity > 0.0))
            && !matches!(f.kind, PaintKind::Solid { .. })
    }) {
        return Err(RebuildReason::UnprovenNode);
    }
    Ok(())
}

fn collect_moved_rows(list: &DisplayList, target_idx: usize) -> Result<Vec<usize>, RebuildReason> {
    let target_end = list.nodes()[target_idx].commands.end;
    let mut rows = vec![target_idx];
    for (idx, row) in list.nodes().iter().enumerate().skip(target_idx + 1) {
        if row.commands.start >= target_end {
            break;
        }
        if row.commands.end > target_end {
            return Err(RebuildReason::UnprovenScene);
        }
        check_subtree_range(list, idx).map_err(|_| RebuildReason::UnprovenScene)?;
        rows.push(idx);
    }
    Ok(rows)
}

fn verify_and_plan_moved_commands(
    list: &DisplayList,
    target_idx: usize,
    moved_rows: &[usize],
    states: &BTreeMap<usize, MovedRowState>,
    origin: [f32; 2],
    updates: &mut MoveUpdates,
) -> Result<(), RebuildReason> {
    let mut begin_to_row: BTreeMap<usize, usize> = BTreeMap::new();
    for &row_idx in moved_rows {
        let start = list.nodes()[row_idx].commands.start as usize;
        if begin_to_row.insert(start, row_idx).is_some() {
            return Err(RebuildReason::UnprovenNode);
        }
    }
    let range = &list.nodes()[target_idx].commands;
    let (start, end) = (range.start as usize, range.end as usize);
    let mut stack: Vec<usize> = Vec::new();

    for (offset, cmd) in list.commands[start..end].iter().enumerate() {
        let cmd_idx = start + offset;
        match cmd {
            PaintCmd::BeginSubtree { cull_bounds, .. } => {
                let Some(&row_idx) = begin_to_row.get(&cmd_idx) else {
                    return Err(RebuildReason::UnprovenNode);
                };
                let st = &states[&row_idx];
                let expected_old =
                    expected_cull_bounds(st.has_layout, st.unbounded_ink, st.old_render, origin);
                if !opt_bounds_bits_eq(*cull_bounds, expected_old) {
                    return Err(RebuildReason::UnprovenNode);
                }
                let expected_new =
                    expected_cull_bounds(st.has_layout, st.unbounded_ink, st.new_render, origin);
                if !opt_bounds_bits_eq(expected_old, expected_new) {
                    updates.cull.push((cmd_idx, expected_new));
                }
                stack.push(row_idx);
            }
            PaintCmd::EndSubtree => {
                if stack.pop().is_none() {
                    return Err(RebuildReason::UnprovenScene);
                }
            }
            PaintCmd::FillPath {
                path,
                transform,
                paint,
                ..
            } => {
                if !matches!(paint, ResolvedPaint::Solid(_) | ResolvedPaint::Constant(_)) {
                    return Err(RebuildReason::UnprovenNode);
                }
                let &owner_idx = stack.last().ok_or(RebuildReason::UnprovenScene)?;
                let st = &states[&owner_idx];
                if !transform_bits_eq(*transform, st.old_ts) {
                    return Err(RebuildReason::UnprovenNode);
                }
                for ts in [&st.old_ts, &st.new_ts] {
                    match path_box(list, *path, ts) {
                        Extent::Known(b) => {
                            updates.dirty_ink = Some(union_bounds_f64(updates.dirty_ink, b));
                        }
                        Extent::Empty => {}
                        Extent::Unknown => updates.dirty_unknown = true,
                    }
                }
                updates.transforms.push((cmd_idx, st.new_ts));
            }
            PaintCmd::PushClip {
                transform,
                inverted: false,
                ..
            } => {
                let &owner_idx = stack.last().ok_or(RebuildReason::UnprovenScene)?;
                let st = &states[&owner_idx];
                if !transform_bits_eq(*transform, st.old_ts) {
                    return Err(RebuildReason::UnprovenNode);
                }
                updates.transforms.push((cmd_idx, st.new_ts));
            }
            PaintCmd::PopClip | PaintCmd::PopIsolatedLayer | PaintCmd::PopPassThroughLayer => {}
            PaintCmd::PushIsolatedLayer {
                layer_blur_radius: None,
                bg_blurs,
                bounds_hint: None,
                ..
            } if bg_blurs.is_empty() => {}
            PaintCmd::PushPassThroughLayer {
                roi_scene_bounds, ..
            } => {
                let &owner_idx = stack.last().ok_or(RebuildReason::UnprovenScene)?;
                let st = &states[&owner_idx];
                let expected_old = expected_roi_bounds(st.unbounded_ink, st.old_drawn, origin);
                if !opt_bounds_bits_eq(*roi_scene_bounds, expected_old) {
                    return Err(RebuildReason::UnprovenNode);
                }
                let expected_new = expected_roi_bounds(st.unbounded_ink, st.new_drawn, origin);
                if !opt_bounds_bits_eq(expected_old, expected_new) {
                    updates.roi.push((cmd_idx, expected_new));
                }
            }
            _ => return Err(RebuildReason::UnprovenNode),
        }
    }
    if !stack.is_empty() {
        return Err(RebuildReason::UnprovenScene);
    }
    Ok(())
}

fn check_enclosing_layers(list: &DisplayList, target_start: usize) -> Result<(), RebuildReason> {
    let mut open_bad: Vec<bool> = Vec::new();
    for cmd in &list.commands[..target_start] {
        match cmd {
            PaintCmd::PushIsolatedLayer { bounds_hint, .. } => {
                open_bad.push(bounds_hint.is_some());
            }
            PaintCmd::PushPassThroughLayer { .. } => open_bad.push(true),
            PaintCmd::PopIsolatedLayer | PaintCmd::PopPassThroughLayer
                if open_bad.pop().is_none() =>
            {
                return Err(RebuildReason::UnprovenScene);
            }
            _ => {}
        }
    }
    if open_bad.into_iter().any(|bad| bad) {
        return Err(RebuildReason::UnprovenScene);
    }
    Ok(())
}

fn plan_ancestor_cull_updates(
    list: &DisplayList,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    ctx: &VerifiedTarget<'_>,
    target_state: &MovedRowState,
    origin: [f32; 2],
    cull_updates: &mut Vec<(usize, Option<[f32; 4]>)>,
) -> Result<(), RebuildReason> {
    let mut child_occ_id = list.nodes()[ctx.target_idx].occurrence_id.clone();
    let mut prev_old_render = target_state.old_render;
    let mut prev_new_render = target_state.new_render;

    for &anc_idx in &ctx.ancestors {
        let anc_row = &list.nodes()[anc_idx];
        let anc_occ = resolve_occurrence(doc, resolved, &anc_row.occurrence_id, &anc_row.node_id)
            .ok_or(RebuildReason::UnprovenScene)?;
        if anc_occ.node.clips_content {
            break;
        }
        let begin_idx = anc_row.commands.start as usize;
        let PaintCmd::BeginSubtree { cull_bounds, .. } = list.commands[begin_idx] else {
            return Err(RebuildReason::UnprovenScene);
        };
        let has_layout = resolved.layout.contains_key(&anc_occ.occ_id);
        let unbounded = subtree_has_unbounded_ink(doc, resolved, &anc_occ, &mut BTreeSet::new());

        let mut old_children = Vec::new();
        let mut new_children = Vec::new();
        let mut saw_branch = false;
        for (c_occ, c_src) in &anc_occ.children {
            let Some(child) = resolve_occurrence(doc, resolved, c_occ, c_src) else {
                continue;
            };
            if !child.node.visible {
                continue;
            }
            if child.occ_id == child_occ_id {
                saw_branch = true;
                old_children.push(prev_old_render);
                new_children.push(prev_new_render);
            } else if has_layout {
                let bx = resolved
                    .layout
                    .get(&child.occ_id)
                    .ok_or(RebuildReason::UnprovenScene)?;
                let rb = (bx.render_x, bx.render_y, bx.render_width, bx.render_height);
                old_children.push(rb);
                new_children.push(rb);
            }
        }
        if !saw_branch {
            return Err(RebuildReason::UnprovenScene);
        }
        let anc_page_ts = to_page_transform(anc_row.transform, origin);
        let anc_old_render = normalize_box4(compute_transformed_render_bounds(
            &anc_occ.node,
            anc_page_ts,
            anc_row.size[0],
            anc_row.size[1],
            &old_children,
        ));
        let anc_new_render = normalize_box4(compute_transformed_render_bounds(
            &anc_occ.node,
            anc_page_ts,
            anc_row.size[0],
            anc_row.size[1],
            &new_children,
        ));
        let expected_old = expected_cull_bounds(has_layout, unbounded, anc_old_render, origin);
        if !opt_bounds_bits_eq(cull_bounds, expected_old) {
            return Err(RebuildReason::UnprovenScene);
        }
        let expected_new = expected_cull_bounds(has_layout, unbounded, anc_new_render, origin);
        if !opt_bounds_bits_eq(expected_old, expected_new) {
            cull_updates.push((begin_idx, expected_new));
        }
        child_occ_id = anc_row.occurrence_id.clone();
        prev_old_render = anc_old_render;
        prev_new_render = anc_new_render;
    }
    Ok(())
}

fn has_size_binding(
    raw: &NodeRecord,
    eff: &NodeRecord,
    occ_id: &OccurrenceId,
    resolved: &ResolvedView,
) -> bool {
    let bound = |fields: &BTreeMap<String, String>| {
        effective_binding(fields, BindingField::Width).is_some()
            || effective_binding(fields, BindingField::Height).is_some()
    };
    if bound(&raw.variable_bindings.fields) || bound(&eff.variable_bindings.fields) {
        return true;
    }
    resolved
        .bindings
        .node_values
        .get(occ_id)
        .is_some_and(|props| {
            props.keys().any(|k| {
                binding_covers_field(k, BindingField::Width)
                    || binding_covers_field(k, BindingField::Height)
            })
        })
}

fn is_identity_linear(t: Transform2D) -> bool {
    t.m00 == 1.0 && t.m01 == 0.0 && t.m10 == 0.0 && t.m11 == 1.0
}

fn is_exact_grid(v: f32) -> bool {
    v.is_finite() && v.abs() < GRID_LIMIT && (v * GRID_STEP).fract() == 0.0
}

fn shifted_grid_transform(
    old: Transform2D,
    dx: f64,
    dy: f64,
    origin: [f32; 2],
) -> Result<Transform2D, RebuildReason> {
    if !is_exact_grid(old.m02) || !is_exact_grid(old.m12) {
        return Err(RebuildReason::InexactPosition);
    }
    let next_x = normalize_f32((f64::from(old.m02) + dx) as f32);
    let next_y = normalize_f32((f64::from(old.m12) + dy) as f32);
    if !is_exact_grid(next_x) || !is_exact_grid(next_y) {
        return Err(RebuildReason::InexactPosition);
    }
    let old_px = normalize_f32((f64::from(old.m02) + f64::from(origin[0])) as f32);
    let old_py = normalize_f32((f64::from(old.m12) + f64::from(origin[1])) as f32);
    let new_px = normalize_f32((f64::from(next_x) + f64::from(origin[0])) as f32);
    let new_py = normalize_f32((f64::from(next_y) + f64::from(origin[1])) as f32);
    if !is_exact_grid(old_px)
        || !is_exact_grid(old_py)
        || !is_exact_grid(new_px)
        || !is_exact_grid(new_py)
    {
        return Err(RebuildReason::InexactPosition);
    }
    Ok(Transform2D {
        m02: next_x,
        m12: next_y,
        ..old
    })
}

fn to_page_transform(scene_ts: Transform2D, origin: [f32; 2]) -> Transform2D {
    if origin == [0.0, 0.0] {
        return scene_ts;
    }
    compose_transform2d(
        Transform2D {
            m02: origin[0],
            m12: origin[1],
            ..Transform2D::identity()
        },
        scene_ts,
    )
}

fn normalize_box4((x, y, w, h): (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
    (
        normalize_f32(x),
        normalize_f32(y),
        normalize_f32(w),
        normalize_f32(h),
    )
}

fn expected_cull_bounds(
    has_layout: bool,
    unbounded_ink: bool,
    (x, y, w, h): (f32, f32, f32, f32),
    [ox, oy]: [f32; 2],
) -> Option<[f32; 4]> {
    if !has_layout || unbounded_ink {
        return None;
    }
    if ![x, y, w, h].into_iter().all(f32::is_finite) || (w <= 0.0 && h <= 0.0) {
        return None;
    }
    Some([x - ox, y - oy, (x + w) - ox, (y + h) - oy])
}

fn expected_roi_bounds(
    unbounded_ink: bool,
    (x, y, w, h): (f32, f32, f32, f32),
    [ox, oy]: [f32; 2],
) -> Option<[f32; 4]> {
    if unbounded_ink || ![x, y, w, h].into_iter().all(f32::is_finite) {
        return None;
    }
    Some([x - ox, y - oy, (x + w) - ox, (y + h) - oy])
}

fn transform_bits_eq(a: Transform2D, b: Transform2D) -> bool {
    a.m00.to_bits() == b.m00.to_bits()
        && a.m01.to_bits() == b.m01.to_bits()
        && a.m02.to_bits() == b.m02.to_bits()
        && a.m10.to_bits() == b.m10.to_bits()
        && a.m11.to_bits() == b.m11.to_bits()
        && a.m12.to_bits() == b.m12.to_bits()
}

fn bounds_bits_eq(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0].to_bits() == b[0].to_bits()
        && a[1].to_bits() == b[1].to_bits()
        && a[2].to_bits() == b[2].to_bits()
        && a[3].to_bits() == b[3].to_bits()
}

fn opt_bounds_bits_eq(a: Option<[f32; 4]>, b: Option<[f32; 4]>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => bounds_bits_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}
