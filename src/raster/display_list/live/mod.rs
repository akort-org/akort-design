//! Edits applied to a recorded display list without layout or re-recording.

mod move_node;
mod paint_opacity;

use std::collections::BTreeSet;
use std::ops::Range;

use crate::edit::{EditOp, FillValue};
use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, ColorRgba, Effect, EffectKind, NodeId, NodeKind, NodeRecord, OccurrenceId,
    ProgressiveBlur, ResolvedView, Transform2D,
};
use crate::layout::{ResolvedOccurrence, resolve_occurrence};
use crate::raster::shadow_box::{Extent, path_box};
use crate::variables::resolve::shadow_token;

use super::record_scene::blurred_rect_outline;
use super::{ClipKind, DisplayList, PaintCmd, ProvenanceId, ResolvedPaint};

use move_node::plan_move;
use paint_opacity::{plan_fill, plan_opacity};

#[derive(Debug, Clone, Copy, PartialEq)]
#[must_use]
pub enum LivePatch {
    Applied {
        /// In the scene.
        dirty: [f32; 4],
    },
    NeedsFullRebuild(RebuildReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RebuildReason {
    UnsupportedEdit,
    NoNodeTable,
    NodeNotRecorded,
    SeveralOccurrences,
    UnprovenScene,
    UnprovenNode,
    PlacedByLayout,
    InexactPosition,
    StructureChanges,
    BoundToToken,
}

pub(super) enum PatchPlan {
    Move {
        row_updates: Vec<(usize, Transform2D, [f32; 4])>,
        transform_updates: Vec<(usize, Transform2D)>,
        cull_updates: Vec<(usize, Option<[f32; 4]>)>,
        roi_updates: Vec<(usize, Option<[f32; 4]>)>,
        dirty: [f32; 4],
    },
    Opacity {
        row_index: usize,
        layer_cmd: usize,
        new_opacity: f32,
        detail_opacity: f32,
        dirty: [f32; 4],
    },
    Fill {
        row_index: usize,
        fill_index: usize,
        fill_cmd: usize,
        new_color: ColorRgba,
        dirty: [f32; 4],
    },
}

pub(super) struct VerifiedTarget<'a> {
    pub(super) root_idx: usize,
    pub(super) target_idx: usize,
    pub(super) ancestors: Vec<usize>,
    pub(super) raw_target: &'a NodeRecord,
    pub(super) target_occ: ResolvedOccurrence<'a>,
}

/// `doc` and `resolved` are what `list` was recorded from, before the edit.
/// A list that needs a rebuild is left as it was.
pub fn patch_display_list(
    list: &mut DisplayList,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    op: &EditOp,
) -> DesignResult<LivePatch> {
    let plan = match plan_patch(list, doc, resolved, op) {
        Ok(plan) => plan,
        Err(reason) => return Ok(LivePatch::NeedsFullRebuild(reason)),
    };
    Ok(apply_plan(list, plan))
}

fn plan_patch(
    list: &DisplayList,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    op: &EditOp,
) -> Result<PatchPlan, RebuildReason> {
    match op {
        EditOp::MoveNode { node, x, y } => {
            let ctx = verify_common(list, doc, resolved, node)?;
            plan_move(list, doc, resolved, &ctx, *x, *y)
        }
        EditOp::SetOpacity { node, opacity } => {
            if !opacity.is_finite() || !(0.0..=1.0).contains(opacity) {
                return Err(RebuildReason::UnsupportedEdit);
            }
            let ctx = verify_common(list, doc, resolved, node)?;
            plan_opacity(list, resolved, &ctx, *opacity)
        }
        EditOp::SetFill {
            node,
            index,
            value: FillValue::Color(color),
        } => {
            if ![color.r, color.g, color.b, color.a]
                .into_iter()
                .all(f32::is_finite)
            {
                return Err(RebuildReason::UnsupportedEdit);
            }
            let ctx = verify_common(list, doc, resolved, node)?;
            plan_fill(list, doc, resolved, &ctx, *index, *color)
        }
        EditOp::SetFill {
            value: FillValue::Token(_),
            ..
        }
        | EditOp::ResizeNode { .. }
        | EditOp::SetText { .. }
        | EditOp::SetOverride { .. }
        | EditOp::SetToken { .. } => Err(RebuildReason::UnsupportedEdit),
    }
}

fn apply_plan(list: &mut DisplayList, plan: PatchPlan) -> LivePatch {
    match plan {
        PatchPlan::Move {
            row_updates,
            transform_updates,
            cull_updates,
            roi_updates,
            dirty,
        } => {
            for (cmd_idx, ts) in transform_updates {
                match &mut list.commands[cmd_idx] {
                    PaintCmd::FillPath { transform, .. } | PaintCmd::PushClip { transform, .. } => {
                        *transform = ts;
                    }
                    _ => {}
                }
            }
            for (cmd_idx, bounds) in cull_updates {
                if let PaintCmd::BeginSubtree { cull_bounds, .. } = &mut list.commands[cmd_idx] {
                    *cull_bounds = bounds;
                }
            }
            for (cmd_idx, bounds) in roi_updates {
                if let PaintCmd::PushPassThroughLayer {
                    roi_scene_bounds, ..
                } = &mut list.commands[cmd_idx]
                {
                    *roi_scene_bounds = bounds;
                }
            }
            for (row_idx, ts, bounds) in row_updates {
                list.set_node_placement(row_idx, ts, bounds);
            }
            LivePatch::Applied { dirty }
        }
        PatchPlan::Opacity {
            row_index,
            layer_cmd,
            new_opacity,
            detail_opacity,
            dirty,
        } => {
            match &mut list.commands[layer_cmd] {
                PaintCmd::PushIsolatedLayer { opacity, .. }
                | PaintCmd::PushPassThroughLayer { opacity, .. } => *opacity = new_opacity,
                _ => {}
            }
            list.set_detail_opacity(row_index, detail_opacity);
            LivePatch::Applied { dirty }
        }
        PatchPlan::Fill {
            row_index,
            fill_index,
            fill_cmd,
            new_color,
            dirty,
        } => {
            if let PaintCmd::FillPath {
                paint: ResolvedPaint::Solid(color),
                ..
            } = &mut list.commands[fill_cmd]
            {
                *color = new_color;
            }
            list.set_detail_solid_fill_color(row_index, fill_index, new_color);
            LivePatch::Applied { dirty }
        }
    }
}

fn verify_common<'a>(
    list: &DisplayList,
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    node_id: &NodeId,
) -> Result<VerifiedTarget<'a>, RebuildReason> {
    if list.nodes_lost().is_some() || list.nodes().is_empty() {
        return Err(RebuildReason::NoNodeTable);
    }
    if !list.node_details().is_empty() && list.node_details().len() != list.nodes().len() {
        return Err(RebuildReason::NoNodeTable);
    }

    let mut target_idx = None;
    for (idx, row) in list.nodes().iter().enumerate() {
        if row.node_id == *node_id {
            if target_idx.is_some() {
                return Err(RebuildReason::SeveralOccurrences);
            }
            target_idx = Some(idx);
        }
    }
    let target_idx = target_idx.ok_or(RebuildReason::NodeNotRecorded)?;
    let target_row = &list.nodes()[target_idx];
    if target_row.is_inlined {
        return Err(RebuildReason::UnprovenNode);
    }

    let root_idx = check_scene(list, doc, resolved)?;
    check_subtree_range(list, target_idx).map_err(|_| RebuildReason::UnprovenScene)?;

    let ancestors = collect_ancestors(list, root_idx, target_idx)?;
    let raw_target = doc.nodes.get(node_id).ok_or(RebuildReason::UnprovenNode)?;
    let target_occ = resolve_occurrence(doc, resolved, &target_row.occurrence_id, node_id)
        .ok_or(RebuildReason::UnprovenNode)?;

    // Reject if any ancestor in `resolved.instances`, the list, or above the list root in `doc` is an instance.
    if has_instance_ancestor(&target_row.occurrence_id, resolved)
        || has_instance_ancestor_in_doc(doc, &list.nodes()[root_idx].node_id)
    {
        return Err(RebuildReason::UnprovenNode);
    }

    check_visible_plain_node(&target_occ.node)?;
    for &anc_idx in &ancestors {
        let anc_row = &list.nodes()[anc_idx];
        if anc_row.is_inlined || is_or_inside_instance(&anc_row.occurrence_id, resolved) {
            return Err(RebuildReason::UnprovenNode);
        }
        let anc_occ = resolve_occurrence(doc, resolved, &anc_row.occurrence_id, &anc_row.node_id)
            .ok_or(RebuildReason::UnprovenNode)?;
        if anc_occ.node.kind == NodeKind::Instance {
            return Err(RebuildReason::UnprovenNode);
        }
        check_visible_plain_node(&anc_occ.node)?;
    }

    if is_inside_mask(list, target_idx) {
        return Err(RebuildReason::UnprovenNode);
    }

    Ok(VerifiedTarget {
        root_idx,
        target_idx,
        ancestors,
        raw_target,
        target_occ,
    })
}

fn check_scene(
    list: &DisplayList,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
) -> Result<usize, RebuildReason> {
    let mut root_idx = None;
    for (idx, row) in list.nodes().iter().enumerate() {
        if row.parent.is_none() {
            if root_idx.is_some() {
                return Err(RebuildReason::UnprovenScene);
            }
            root_idx = Some(idx);
        }
    }
    let root_idx = root_idx.ok_or(RebuildReason::UnprovenScene)?;
    let root_row = &list.nodes()[root_idx];
    if root_row.is_inlined {
        return Err(RebuildReason::UnprovenScene);
    }
    check_subtree_range(list, root_idx).map_err(|_| RebuildReason::UnprovenScene)?;

    let root_occ = resolve_occurrence(doc, resolved, &root_row.occurrence_id, &root_row.node_id)
        .ok_or(RebuildReason::UnprovenScene)?;
    if root_occ.node.kind != NodeKind::Frame {
        return Err(RebuildReason::UnprovenScene);
    }

    if list.underlay.is_some()
        || !list.progressive_layer_blurs.is_empty()
        || !list.progressive_bg_blurs.is_empty()
        || !list.texture_layers.is_empty()
    {
        return Err(RebuildReason::UnprovenScene);
    }

    for (idx, cmd) in list.commands.iter().enumerate() {
        match cmd {
            PaintCmd::BackgroundBlur { .. }
            | PaintCmd::Glass { .. }
            | PaintCmd::ApplyNoise { .. } => return Err(RebuildReason::UnprovenScene),
            PaintCmd::PushIsolatedLayer {
                layer_blur_radius,
                bg_blurs,
                ..
            } if layer_blur_radius.is_some() || !bg_blurs.is_empty() => {
                return Err(RebuildReason::UnprovenScene);
            }
            PaintCmd::FillPath {
                paint: ResolvedPaint::Pattern { .. },
                ..
            }
            | PaintCmd::StrokePath {
                paint: ResolvedPaint::Pattern { .. },
                ..
            }
            | PaintCmd::FillBoolean {
                paint: ResolvedPaint::Pattern { .. },
                ..
            }
            | PaintCmd::StrokeBoolean {
                paint: ResolvedPaint::Pattern { .. },
                ..
            } => return Err(RebuildReason::UnprovenScene),
            PaintCmd::DropShadow { .. } if blurred_rect_outline(&list.commands, idx).is_some() => {
                return Err(RebuildReason::UnprovenScene);
            }
            _ => {}
        }
    }

    // Closed-form layer blurs record a DropShadow rather than PushIsolatedLayer; check recorded nodes directly.
    for row in list.nodes() {
        if let Some(occ) = resolve_occurrence(doc, resolved, &row.occurrence_id, &row.node_id)
            && occ.node.effects.iter().any(|e| {
                e.visible
                    && (matches!(e.kind, EffectKind::LayerBlur { .. })
                        || ProgressiveBlur::of(&e.kind).is_some_and(|p| !p.is_background))
            })
        {
            return Err(RebuildReason::UnprovenScene);
        }
    }

    Ok(root_idx)
}

pub(super) fn check_subtree_range(
    list: &DisplayList,
    row_idx: usize,
) -> Result<(usize, usize), ()> {
    let row = list.nodes().get(row_idx).ok_or(())?;
    let start = usize::try_from(row.commands.start).map_err(|_| ())?;
    let end = usize::try_from(row.commands.end).map_err(|_| ())?;
    if start + 1 >= end || end > list.commands.len() {
        return Err(());
    }
    let expected_end = u32::try_from(end - 1).map_err(|_| ())?;
    match (&list.commands[start], &list.commands[end - 1]) {
        (PaintCmd::BeginSubtree { end_index, .. }, PaintCmd::EndSubtree)
            if *end_index == expected_end =>
        {
            Ok((start, end))
        }
        _ => Err(()),
    }
}

fn collect_ancestors(
    list: &DisplayList,
    root_idx: usize,
    target_idx: usize,
) -> Result<Vec<usize>, RebuildReason> {
    let mut ancestors = Vec::new();
    let mut cur = list.nodes()[target_idx].parent;
    let limit = list.nodes().len();
    while let Some(ProvenanceId(raw)) = cur {
        let idx = usize::try_from(raw).map_err(|_| RebuildReason::UnprovenScene)?;
        if idx >= limit || ancestors.len() >= limit {
            return Err(RebuildReason::UnprovenScene);
        }
        ancestors.push(idx);
        cur = list.nodes()[idx].parent;
    }
    let top = ancestors.last().copied().unwrap_or(target_idx);
    if top != root_idx {
        return Err(RebuildReason::UnprovenScene);
    }
    Ok(ancestors)
}

pub(super) fn is_or_inside_instance(occ_id: &OccurrenceId, resolved: &ResolvedView) -> bool {
    if let Some(inst) = resolved.instances.get(occ_id)
        && (inst.effective_node.kind == NodeKind::Instance || inst.component_id.is_some())
    {
        return true;
    }
    has_instance_ancestor(occ_id, resolved)
}

fn has_instance_ancestor(occ_id: &OccurrenceId, resolved: &ResolvedView) -> bool {
    if let Some(inst) = resolved.instances.get(occ_id)
        && inst.component_id.is_some()
        && inst.effective_node.kind != NodeKind::Instance
    {
        return true;
    }
    let mut cur = resolved
        .instances
        .get(occ_id)
        .and_then(|inst| inst.parent.as_ref());
    let mut steps = 0;
    while let Some(parent_occ) = cur {
        let Some(parent) = resolved.instances.get(parent_occ) else {
            break;
        };
        if parent.effective_node.kind == NodeKind::Instance || parent.component_id.is_some() {
            return true;
        }
        cur = parent.parent.as_ref();
        steps += 1;
        if steps > resolved.instances.len() {
            return true;
        }
    }
    false
}

fn has_instance_ancestor_in_doc(doc: &AkDesignDocument, start_id: &NodeId) -> bool {
    let mut visited = BTreeSet::new();
    visited.insert(start_id.clone());
    let mut cur = start_id.clone();
    for _ in 0..doc.nodes.len() {
        let parent_id = doc
            .nodes
            .get(&cur)
            .and_then(|n| n.parent.clone())
            .filter(|pid| doc.nodes.contains_key(pid))
            .or_else(|| {
                doc.nodes
                    .values()
                    .find(|p| p.children.contains(&cur))
                    .map(|p| p.id.clone())
            });
        let Some(pid) = parent_id else {
            return false;
        };
        if !visited.insert(pid.clone()) {
            return true;
        }
        if let Some(parent) = doc.nodes.get(&pid) {
            if parent.kind == NodeKind::Instance {
                return true;
            }
            if matches!(parent.kind, NodeKind::Document | NodeKind::Canvas) {
                return false;
            }
        }
        cur = pid;
    }
    false
}

pub(super) fn check_visible_plain_node(node: &NodeRecord) -> Result<(), RebuildReason> {
    let is_bound = |effect: &Effect| effect.visible && shadow_token(effect).is_some();
    if node.effects.iter().any(is_bound) {
        return Err(RebuildReason::BoundToToken);
    }
    if !node.visible
        || !node.opacity.is_finite()
        || node.opacity <= 0.0
        || node.is_mask
        || node.effects.iter().any(|e| e.visible)
    {
        return Err(RebuildReason::UnprovenNode);
    }
    Ok(())
}

fn is_inside_mask(list: &DisplayList, target_idx: usize) -> bool {
    let target_row = &list.nodes()[target_idx];
    let mut clip = target_row.clip;
    let mut steps = 0;
    while let Some(scope_id) = clip {
        let Some(scope) = list.clip_scopes().get(scope_id.0 as usize) else {
            return true;
        };
        if matches!(scope.kind, ClipKind::Mask(_)) {
            return true;
        }
        clip = scope.parent;
        steps += 1;
        if steps > list.clip_scopes().len() {
            return true;
        }
    }
    let start = target_row.commands.start as usize;
    let mut mask_depth: usize = 0;
    for cmd in &list.commands[..start] {
        match cmd {
            PaintCmd::PushMaskGroup { .. } => mask_depth += 1,
            PaintCmd::PopMaskGroup => {
                if mask_depth == 0 {
                    return true;
                }
                mask_depth -= 1;
            }
            _ => {}
        }
    }
    mask_depth != 0
}

pub(super) fn fallback_binding_keys(node: &NodeRecord, occ_id: &OccurrenceId) -> Vec<OccurrenceId> {
    let mut keys = Vec::with_capacity(4);
    let mut push = |candidate: OccurrenceId| {
        if candidate != *occ_id && !keys.contains(&candidate) {
            keys.push(candidate);
        }
    };
    let allow_source_fallback = crate::ir::split_scoped_id(node.id.as_str()).is_none();
    push(OccurrenceId::new(node.id.as_str()));
    if allow_source_fallback && let Some(src) = &node.source_id {
        push(OccurrenceId::from_source(src));
    }
    if let Some((prefix, _)) = occ_id.as_str().rsplit_once('/') {
        push(OccurrenceId::new(format!("{prefix}/{}", node.id.as_str())));
        if allow_source_fallback && let Some(src) = &node.source_id {
            push(OccurrenceId::new(format!("{prefix}/{}", src.as_str())));
        }
    }
    keys
}

const DIRTY_AA_PAD: f64 = 1.0;

pub(super) fn list_crop_rect(list: &DisplayList) -> [f32; 4] {
    let [x, y, w, h] = list.crop_bounds;
    [x, y, x + w.max(0.0), y + h.max(0.0)]
}

pub(super) fn union_bounds_f64(a: Option<[f64; 4]>, b: [f64; 4]) -> [f64; 4] {
    match a {
        Some(prev) => [
            prev[0].min(b[0]),
            prev[1].min(b[1]),
            prev[2].max(b[2]),
            prev[3].max(b[3]),
        ],
        None => b,
    }
}

/// Expands a proven ink box by 1 scene unit for antialiased edges and clamps it to the list crop.
pub(super) fn pad_and_clamp_dirty(bounds: [f64; 4], crop: [f32; 4]) -> [f32; 4] {
    if !bounds.iter().all(|v| v.is_finite()) || !crop.iter().all(|v| v.is_finite()) {
        return crop;
    }
    let x0 = ((bounds[0] - DIRTY_AA_PAD).floor() as f32).max(crop[0]);
    let y0 = ((bounds[1] - DIRTY_AA_PAD).floor() as f32).max(crop[1]);
    let x1 = ((bounds[2] + DIRTY_AA_PAD).ceil() as f32).min(crop[2]);
    let y1 = ((bounds[3] + DIRTY_AA_PAD).ceil() as f32).min(crop[3]);
    if x0 > x1 || y0 > y1 {
        return [crop[0], crop[1], crop[0], crop[1]];
    }
    [x0, y0, x1, y1]
}

/// Returns `Some(ink)` only when every draw command in `range` is a `FillPath` with finite bounds; otherwise `None` so callers fall back to the full crop.
pub(super) fn proven_fill_only_bounds(
    list: &DisplayList,
    range: Range<usize>,
) -> Option<Option<[f64; 4]>> {
    let mut acc: Option<[f64; 4]> = None;
    for cmd in list.commands.get(range)? {
        match cmd {
            PaintCmd::BeginSubtree { .. }
            | PaintCmd::EndSubtree
            | PaintCmd::PushPassThroughLayer { .. }
            | PaintCmd::PopPassThroughLayer
            | PaintCmd::PushIsolatedLayer { .. }
            | PaintCmd::PopIsolatedLayer
            | PaintCmd::PushClip { .. }
            | PaintCmd::PopClip => {}
            PaintCmd::FillPath {
                path, transform, ..
            } => match path_box(list, *path, transform) {
                Extent::Known(b) => acc = Some(union_bounds_f64(acc, b)),
                Extent::Empty => {}
                Extent::Unknown => return None,
            },
            _ => return None,
        }
    }
    Some(acc)
}

#[cfg(test)]
mod fuzz_tests;
#[cfg(test)]
mod reasons_tests;
#[cfg(test)]
mod tests;
