use std::collections::BTreeSet;

use tiny_skia::{Point, Transform};

use crate::ir::{
    AkDesignDocument, LayoutBox, NodeId, NodeKind, NodeRecord, OccurrenceId, PageMeta,
    ResolvedView, Transform2D,
};
use crate::layout::bounds::{compute_group_render_bounds, compute_ink_render_bounds};
use crate::layout::{
    ResolvedOccurrence, build_local_transform2d, compose_transform2d,
    compute_transformed_render_bounds, resolve_occurrence, resolve_root_occurrence,
    transformed_rect_aabb,
};

use super::display_list::record_text::ink_bounds::text_ink_bounds;
use super::geometry::build_vector_path;

pub(super) fn skia_to_transform2d(t: Transform) -> Transform2D {
    Transform2D {
        m00: t.sx,
        m01: t.kx,
        m02: t.tx,
        m10: t.ky,
        m11: t.sy,
        m12: t.ty,
    }
}

pub(super) fn derive_local_origin_2d(
    abs_x: f32,
    abs_y: f32,
    has_layout_box: bool,
    parent_world_ts: Option<Transform2D>,
    parent_origin: Option<(f32, f32)>,
) -> (f32, f32) {
    let Some((px, py)) = parent_origin else {
        return (abs_x, abs_y);
    };
    if has_layout_box
        && let Some(p_ts) = parent_world_ts
        && let Some(inv) = transform2d_to_skia(p_ts).invert()
    {
        let mut pt = Point::from_xy(abs_x, abs_y);
        inv.map_point(&mut pt);
        if pt.x.is_finite() && pt.y.is_finite() {
            return (pt.x, pt.y);
        }
    }
    (abs_x - px, abs_y - py)
}

pub(super) fn subtree_has_unbounded_ink(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    visited: &mut BTreeSet<OccurrenceId>,
) -> bool {
    if !visited.insert(occ.occ_id.clone()) {
        return false;
    }
    let node = occ.node.as_ref();
    if !node.visible || node.opacity <= 0.0 {
        visited.remove(&occ.occ_id);
        return false;
    }
    let (_, _, w, h) = resolve_occurrence_box(resolved, &occ.occ_id, node, None);
    let unbounded_self = match node.kind {
        NodeKind::Text => w <= 0.0 || h <= 0.0,
        NodeKind::TextPath => true,
        NodeKind::Vector => node
            .vector
            .as_ref()
            .and_then(|v| build_vector_path(&v.path_commands))
            .is_some_and(|p| {
                let b = p.bounds();
                b.left() < 0.0 || b.top() < 0.0 || b.right() > w || b.bottom() > h
            }),
        _ => false,
    };
    if unbounded_self {
        visited.remove(&occ.occ_id);
        return true;
    }
    if !node.clips_content {
        for (child_occ, child_src) in &occ.children {
            if let Some(child_resolved) = resolve_occurrence(doc, resolved, child_occ, child_src)
                && subtree_has_unbounded_ink(doc, resolved, &child_resolved, visited)
            {
                visited.remove(&occ.occ_id);
                return true;
            }
        }
    }
    visited.remove(&occ.occ_id);
    false
}

pub(crate) fn transform2d_to_skia(t: Transform2D) -> Transform {
    Transform::from_row(t.m00, t.m10, t.m01, t.m11, t.m02, t.m12)
}

pub(crate) fn build_node_local_transform(
    local_x: f32,
    local_y: f32,
    w: f32,
    h: f32,
    node: &NodeRecord,
) -> Transform {
    let raw = node.transform;
    let has_linear_matrix = (raw.m00 - 1.0).abs() > 1e-4
        || raw.m01.abs() > 1e-4
        || raw.m10.abs() > 1e-4
        || (raw.m11 - 1.0).abs() > 1e-4;
    let mut ts = if has_linear_matrix {
        Transform::from_row(raw.m00, raw.m10, raw.m01, raw.m11, local_x, local_y)
    } else {
        Transform::from_translate(local_x, local_y)
    };
    if node.rotation.abs() > 1e-4 {
        ts = ts.pre_rotate_at(node.rotation, w * 0.5, h * 0.5);
    }
    if node.flip_x || node.flip_y {
        let sx = if node.flip_x { -1.0 } else { 1.0 };
        let sy = if node.flip_y { -1.0 } else { 1.0 };
        let tx = if node.flip_x { w } else { 0.0 };
        let ty = if node.flip_y { h } else { 0.0 };
        ts = ts.pre_concat(Transform::from_row(sx, 0.0, 0.0, sy, tx, ty));
    }
    ts
}

fn lookup_layout_box(
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    node: &NodeRecord,
) -> Option<LayoutBox> {
    resolved
        .layout
        .get(occ_id)
        .or_else(|| resolved.layout.get(&OccurrenceId::new(node.id.as_str())))
        .or_else(|| {
            node.source_id
                .as_ref()
                .and_then(|src| resolved.layout.get(&OccurrenceId::from_source(src)))
        })
        .copied()
}

pub(crate) fn resolve_occurrence_box(
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    parent_origin: Option<(f32, f32)>,
) -> (f32, f32, f32, f32) {
    if let Some(lb) = lookup_layout_box(resolved, occ_id, node) {
        return (
            if lb.x.is_finite() { lb.x } else { 0.0 },
            if lb.y.is_finite() { lb.y } else { 0.0 },
            if lb.width.is_finite() {
                lb.width.max(0.0)
            } else {
                0.0
            },
            if lb.height.is_finite() {
                lb.height.max(0.0)
            } else {
                0.0
            },
        );
    }
    let (px, py) = parent_origin.unwrap_or((0.0, 0.0));
    (
        px + node.transform.m02,
        py + node.transform.m12,
        node.width.max(0.0),
        node.height.max(0.0),
    )
}

pub(crate) struct StandaloneTarget<'a> {
    pub occ: ResolvedOccurrence<'a>,
    pub root_world_ts: Transform2D,
    pub parent_origin: Option<(f32, f32)>,
    pub crop_bounds: (f32, f32, f32, f32),
}

fn collect_node_ancestor_path(doc: &AkDesignDocument, node_id: &NodeId) -> Vec<NodeId> {
    let mut path = vec![node_id.clone()];
    let mut visited = BTreeSet::new();
    visited.insert(node_id.clone());
    let mut cur_id = node_id.clone();
    loop {
        let explicit_parent = doc
            .nodes
            .get(&cur_id)
            .and_then(|n| n.parent.clone())
            .filter(|pid| doc.nodes.contains_key(pid));
        let parent_id = explicit_parent.or_else(|| {
            doc.nodes
                .values()
                .find(|p| p.children.contains(&cur_id))
                .map(|p| p.id.clone())
        });
        let Some(pid) = parent_id else {
            break;
        };
        if !visited.insert(pid.clone()) {
            break;
        }
        if let Some(pnode) = doc.nodes.get(&pid)
            && matches!(pnode.kind, NodeKind::Document | NodeKind::Canvas)
        {
            break;
        }
        path.push(pid.clone());
        cur_id = pid;
    }
    path.reverse();
    path
}

struct StandaloneStep<'a> {
    occ: ResolvedOccurrence<'a>,
    world_ts: Transform2D,
    abs_origin: (f32, f32),
    width: f32,
    height: f32,
}

fn step_standalone_occurrence<'a>(
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    cur_world_ts: Transform2D,
    cur_abs: (f32, f32),
    next_occ_id: &OccurrenceId,
    next_src_id: &NodeId,
) -> Option<StandaloneStep<'a>> {
    let next = resolve_occurrence(doc, resolved, next_occ_id, next_src_id)?;
    let (nx, ny, nw, nh) =
        resolve_occurrence_box(resolved, &next.occ_id, &next.node, Some(cur_abs));
    let has_layout_box = lookup_layout_box(resolved, &next.occ_id, &next.node).is_some();
    let (local_x, local_y) =
        derive_local_origin_2d(nx, ny, has_layout_box, Some(cur_world_ts), Some(cur_abs));
    let next_world_ts = resolved
        .world_transforms
        .get(&next.occ_id)
        .copied()
        .unwrap_or_else(|| {
            compose_transform2d(
                cur_world_ts,
                build_local_transform2d(local_x, local_y, nw, nh, &next.node),
            )
        });
    Some(StandaloneStep {
        occ: next,
        world_ts: next_world_ts,
        abs_origin: (nx, ny),
        width: nw,
        height: nh,
    })
}

fn resolve_standalone_from_node_path<'a>(
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    path: &[NodeId],
) -> Option<StandaloneTarget<'a>> {
    let top_id = path.first()?;
    let mut cur = resolve_root_occurrence(doc, resolved, top_id)?;
    let (mut cur_abs_x, mut cur_abs_y, mut cur_w, mut cur_h) =
        resolve_occurrence_box(resolved, &cur.occ_id, &cur.node, None);
    let mut cur_world_ts = resolved
        .world_transforms
        .get(&cur.occ_id)
        .copied()
        .unwrap_or_else(|| build_local_transform2d(cur_abs_x, cur_abs_y, cur_w, cur_h, &cur.node));
    let mut parent_origin: Option<(f32, f32)> = None;

    for step_id in &path[1..] {
        let (next_occ_id, next_src_id) = cur
            .children
            .iter()
            .find(|(_, src)| src == step_id)
            .cloned()
            .unwrap_or_else(|| (cur.occ_id.child(step_id.as_str()), step_id.clone()));
        let p_origin = (cur_abs_x, cur_abs_y);
        let step = step_standalone_occurrence(
            doc,
            resolved,
            cur_world_ts,
            p_origin,
            &next_occ_id,
            &next_src_id,
        )?;
        parent_origin = Some(p_origin);
        cur_world_ts = step.world_ts;
        cur_abs_x = step.abs_origin.0;
        cur_abs_y = step.abs_origin.1;
        cur_w = step.width;
        cur_h = step.height;
        cur = step.occ;
    }

    let crop_bounds = compute_export_crop_bounds(
        doc,
        resolved,
        &cur,
        cur_world_ts,
        (cur_abs_x, cur_abs_y),
        cur_w,
        cur_h,
    );
    Some(StandaloneTarget {
        occ: cur,
        root_world_ts: cur_world_ts,
        parent_origin,
        crop_bounds,
    })
}

fn resolve_standalone_occurrence_target<'a>(
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    target_occ: &OccurrenceId,
) -> Option<StandaloneTarget<'a>> {
    if resolved.instances.contains_key(target_occ) {
        let mut occ_chain = vec![target_occ.clone()];
        let mut visited = BTreeSet::new();
        visited.insert(target_occ.clone());
        let mut cursor = target_occ.clone();
        while let Some(parent_occ) = resolved
            .instances
            .get(&cursor)
            .and_then(|inst| inst.parent.clone())
        {
            if !visited.insert(parent_occ.clone()) {
                break;
            }
            occ_chain.push(parent_occ.clone());
            cursor = parent_occ;
        }
        occ_chain.reverse();

        let top_occ = occ_chain.first()?;
        let top_inst = resolved.instances.get(top_occ)?;
        let occ_as_node = NodeId::new(top_occ.as_str());
        let top_doc_id = if doc.nodes.contains_key(&occ_as_node) {
            Some(occ_as_node)
        } else if doc.nodes.contains_key(&top_inst.source_node_id) {
            Some(top_inst.source_node_id.clone())
        } else {
            None
        };
        let top_ancestors = top_doc_id
            .as_ref()
            .map(|doc_id| collect_node_ancestor_path(doc, doc_id))
            .filter(|ancestors| ancestors.len() > 1);

        let (
            mut cur,
            mut cur_world_ts,
            mut cur_abs_x,
            mut cur_abs_y,
            mut cur_w,
            mut cur_h,
            mut parent_origin,
        ) = if let Some(ancestors) = top_ancestors {
            let mut anc = resolve_root_occurrence(doc, resolved, &ancestors[0])?;
            let (mut ax, mut ay, aw, ah) =
                resolve_occurrence_box(resolved, &anc.occ_id, &anc.node, None);
            let mut awt = resolved
                .world_transforms
                .get(&anc.occ_id)
                .copied()
                .unwrap_or_else(|| build_local_transform2d(ax, ay, aw, ah, &anc.node));
            for step_id in &ancestors[1..ancestors.len() - 1] {
                let (next_occ_id, next_src_id) = anc
                    .children
                    .iter()
                    .find(|(_, src)| src == step_id)
                    .cloned()
                    .unwrap_or_else(|| (anc.occ_id.child(step_id.as_str()), step_id.clone()));
                let step = step_standalone_occurrence(
                    doc,
                    resolved,
                    awt,
                    (ax, ay),
                    &next_occ_id,
                    &next_src_id,
                )?;
                anc = step.occ;
                awt = step.world_ts;
                ax = step.abs_origin.0;
                ay = step.abs_origin.1;
            }
            let p_origin = (ax, ay);
            let top_step = step_standalone_occurrence(
                doc,
                resolved,
                awt,
                p_origin,
                top_occ,
                &top_inst.source_node_id,
            )?;
            (
                top_step.occ,
                top_step.world_ts,
                top_step.abs_origin.0,
                top_step.abs_origin.1,
                top_step.width,
                top_step.height,
                Some(p_origin),
            )
        } else {
            let top_resolved =
                resolve_occurrence(doc, resolved, top_occ, &top_inst.source_node_id)?;
            let (tx, ty, tw, th) =
                resolve_occurrence_box(resolved, &top_resolved.occ_id, &top_resolved.node, None);
            let top_wt = resolved
                .world_transforms
                .get(&top_resolved.occ_id)
                .copied()
                .unwrap_or_else(|| build_local_transform2d(tx, ty, tw, th, &top_resolved.node));
            (top_resolved, top_wt, tx, ty, tw, th, None)
        };

        for step_occ in &occ_chain[1..] {
            let step_src = resolved
                .instances
                .get(step_occ)
                .map(|inst| inst.source_node_id.clone())
                .unwrap_or_else(|| {
                    NodeId::new(
                        step_occ
                            .as_str()
                            .rsplit('/')
                            .next()
                            .unwrap_or(step_occ.as_str()),
                    )
                });
            let p_origin = (cur_abs_x, cur_abs_y);
            let step = step_standalone_occurrence(
                doc,
                resolved,
                cur_world_ts,
                p_origin,
                step_occ,
                &step_src,
            )?;
            parent_origin = Some(p_origin);
            cur_world_ts = step.world_ts;
            cur_abs_x = step.abs_origin.0;
            cur_abs_y = step.abs_origin.1;
            cur_w = step.width;
            cur_h = step.height;
            cur = step.occ;
        }

        let crop_bounds = compute_export_crop_bounds(
            doc,
            resolved,
            &cur,
            cur_world_ts,
            (cur_abs_x, cur_abs_y),
            cur_w,
            cur_h,
        );
        return Some(StandaloneTarget {
            occ: cur,
            root_world_ts: cur_world_ts,
            parent_origin,
            crop_bounds,
        });
    }

    if target_occ.as_str().contains('/') {
        let segments: Vec<&str> = target_occ
            .as_str()
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        let first_seg = *segments.first()?;
        let first_node_id = {
            let direct = NodeId::new(first_seg);
            if doc.nodes.contains_key(&direct) {
                direct
            } else if let Some(n) = doc.nodes.values().find(|n| {
                n.source_id
                    .as_ref()
                    .is_some_and(|s| s.as_str() == first_seg)
            }) {
                n.id.clone()
            } else if let Some(inst) = resolved.instances.get(&OccurrenceId::new(first_seg)) {
                inst.source_node_id.clone()
            } else {
                direct
            }
        };
        let ancestors = collect_node_ancestor_path(doc, &first_node_id);
        let top_id = ancestors.first()?;
        let mut cur = resolve_root_occurrence(doc, resolved, top_id)?;
        let (mut cur_abs_x, mut cur_abs_y, mut cur_w, mut cur_h) =
            resolve_occurrence_box(resolved, &cur.occ_id, &cur.node, None);
        let mut cur_world_ts = resolved
            .world_transforms
            .get(&cur.occ_id)
            .copied()
            .unwrap_or_else(|| {
                build_local_transform2d(cur_abs_x, cur_abs_y, cur_w, cur_h, &cur.node)
            });
        let mut parent_origin: Option<(f32, f32)> = None;

        for step_id in &ancestors[1..] {
            let (next_occ_id, next_src_id) = cur
                .children
                .iter()
                .find(|(_, src)| src == step_id)
                .cloned()
                .unwrap_or_else(|| (cur.occ_id.child(step_id.as_str()), step_id.clone()));
            let p_origin = (cur_abs_x, cur_abs_y);
            let step = step_standalone_occurrence(
                doc,
                resolved,
                cur_world_ts,
                p_origin,
                &next_occ_id,
                &next_src_id,
            )?;
            parent_origin = Some(p_origin);
            cur_world_ts = step.world_ts;
            cur_abs_x = step.abs_origin.0;
            cur_abs_y = step.abs_origin.1;
            cur_w = step.width;
            cur_h = step.height;
            cur = step.occ;
        }

        for &seg in &segments[1..] {
            let expected_occ = cur.occ_id.child(seg);
            let matched = cur
                .children
                .iter()
                .find(|(c_occ, c_src)| {
                    *c_occ == expected_occ
                        || c_src.as_str() == seg
                        || c_occ.as_str().rsplit('/').next() == Some(seg)
                        || doc
                            .nodes
                            .get(c_src)
                            .and_then(|n| n.source_id.as_ref())
                            .is_some_and(|s| s.as_str() == seg)
                })
                .cloned();
            let (next_occ_id, next_src_id) = if let Some(pair) = matched {
                pair
            } else if resolved.instances.contains_key(&expected_occ)
                || resolved.layout.contains_key(&expected_occ)
                || resolved.world_transforms.contains_key(&expected_occ)
            {
                let src = resolved
                    .instances
                    .get(&expected_occ)
                    .map(|inst| inst.source_node_id.clone())
                    .unwrap_or_else(|| NodeId::new(seg));
                (expected_occ, src)
            } else {
                return None;
            };
            let p_origin = (cur_abs_x, cur_abs_y);
            let step = step_standalone_occurrence(
                doc,
                resolved,
                cur_world_ts,
                p_origin,
                &next_occ_id,
                &next_src_id,
            )?;
            parent_origin = Some(p_origin);
            cur_world_ts = step.world_ts;
            cur_abs_x = step.abs_origin.0;
            cur_abs_y = step.abs_origin.1;
            cur_w = step.width;
            cur_h = step.height;
            cur = step.occ;
        }

        let crop_bounds = compute_export_crop_bounds(
            doc,
            resolved,
            &cur,
            cur_world_ts,
            (cur_abs_x, cur_abs_y),
            cur_w,
            cur_h,
        );
        return Some(StandaloneTarget {
            occ: cur,
            root_world_ts: cur_world_ts,
            parent_origin,
            crop_bounds,
        });
    }

    if let Some(node) = doc.nodes.values().find(|n| {
        n.source_id
            .as_ref()
            .is_some_and(|s| s.as_str() == target_occ.as_str())
    }) {
        let path = collect_node_ancestor_path(doc, &node.id);
        return resolve_standalone_from_node_path(doc, resolved, &path);
    }

    None
}

pub(crate) fn resolve_standalone_target<'a>(
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    node_id: &NodeId,
) -> Option<StandaloneTarget<'a>> {
    if doc.nodes.contains_key(node_id) {
        let path = collect_node_ancestor_path(doc, node_id);
        return resolve_standalone_from_node_path(doc, resolved, &path);
    }
    let target_occ = OccurrenceId::new(node_id.as_str());
    resolve_standalone_occurrence_target(doc, resolved, &target_occ)
}

/// What a layer below the root adds to the bounds of a subtree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundsBasis {
    /// Its layout box, which leaves room around the ink of a text.
    LayoutBox,
    /// What Figma exports: the ink of a stored text, and for a stored group only its children.
    ExportedInk,
}

pub(super) fn compute_crop_bounds_from_world_ts(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    root_world_ts: Transform2D,
    abs_origin: (f32, f32),
    w: f32,
    h: f32,
) -> (f32, f32, f32, f32) {
    let root = (root_world_ts, abs_origin, w, h);
    compute_root_bounds(doc, resolved, occ, root, BoundsBasis::LayoutBox)
}

/// The rectangle an export of `occ` shows: always its own box, grown by whatever is drawn outside of it.
fn compute_export_crop_bounds(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    root_world_ts: Transform2D,
    abs_origin: (f32, f32),
    w: f32,
    h: f32,
) -> (f32, f32, f32, f32) {
    let root = (root_world_ts, abs_origin, w, h);
    compute_root_bounds(doc, resolved, occ, root, BoundsBasis::ExportedInk)
}

fn compute_root_bounds(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    (root_world_ts, abs_origin, w, h): (Transform2D, (f32, f32), f32, f32),
    basis: BoundsBasis,
) -> (f32, f32, f32, f32) {
    let node = occ.node.as_ref();
    if !node.visible || node.opacity <= 0.0 {
        let (min_x, min_y, max_x, max_y) = transformed_rect_aabb(root_world_ts, 0.0, 0.0, w, h);
        return (
            min_x,
            min_y,
            (max_x - min_x).max(0.0),
            (max_y - min_y).max(0.0),
        );
    }
    let mut visited = BTreeSet::new();
    visited.insert(occ.occ_id.clone());
    let mut child_bounds = Vec::new();
    if !node.clips_content {
        for (child_occ, child_src) in &occ.children {
            if let Some(cb) = compute_subtree_render_bounds(
                doc,
                resolved,
                child_occ,
                child_src,
                Some(root_world_ts),
                Some(abs_origin),
                &mut visited,
                basis,
            ) {
                child_bounds.push(cb);
            }
        }
    }
    compute_transformed_render_bounds(node, root_world_ts, w, h, &child_bounds)
}

pub(crate) fn compute_page_crop_bounds(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    page: &PageMeta,
) -> (f32, f32, f32, f32) {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    for child_id in &page.root_children {
        let Some(occ) = resolve_root_occurrence(doc, resolved, child_id) else {
            continue;
        };
        if occ.node.visible && occ.node.opacity > 0.0 {
            let (ax, ay, w, h) = resolve_occurrence_box(resolved, &occ.occ_id, &occ.node, None);
            let root_world_ts = resolved
                .world_transforms
                .get(&occ.occ_id)
                .copied()
                .unwrap_or_else(|| build_local_transform2d(ax, ay, w, h, &occ.node));
            let (rx, ry, rw, rh) = compute_crop_bounds_from_world_ts(
                doc,
                resolved,
                &occ,
                root_world_ts,
                (ax, ay),
                w,
                h,
            );
            if rx.is_finite() && ry.is_finite() && rw.is_finite() && rh.is_finite() {
                min_x = min_x.min(rx);
                min_y = min_y.min(ry);
                max_x = max_x.max(rx + rw.max(0.0));
                max_y = max_y.max(ry + rh.max(0.0));
            }
        }
    }

    if min_x.is_finite() && min_y.is_finite() && max_x > min_x && max_y > min_y {
        (min_x, min_y, max_x - min_x, max_y - min_y)
    } else {
        (0.0, 0.0, 1.0, 1.0)
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_subtree_render_bounds(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
    parent_world_ts: Option<Transform2D>,
    parent_origin: Option<(f32, f32)>,
    visited: &mut BTreeSet<OccurrenceId>,
    basis: BoundsBasis,
) -> Option<(f32, f32, f32, f32)> {
    if !visited.insert(occ_id.clone()) {
        return None;
    }
    let Some(occ) = resolve_occurrence(doc, resolved, occ_id, source_id) else {
        visited.remove(occ_id);
        return None;
    };
    let node = occ.node.as_ref();
    if !node.visible || node.opacity <= 0.0 {
        visited.remove(occ_id);
        return None;
    }
    let (abs_x, abs_y, w, h) = resolve_occurrence_box(resolved, &occ.occ_id, node, parent_origin);
    let has_layout_box = lookup_layout_box(resolved, &occ.occ_id, node).is_some();
    let (local_x, local_y) =
        derive_local_origin_2d(abs_x, abs_y, has_layout_box, parent_world_ts, parent_origin);
    let world_ts = if let Some(wt) = resolved.world_transforms.get(&occ.occ_id) {
        *wt
    } else {
        let local_ts = build_local_transform2d(local_x, local_y, w, h, node);
        match parent_world_ts {
            Some(p_ts) => compose_transform2d(p_ts, local_ts),
            None => local_ts,
        }
    };

    let mut child_bounds = Vec::new();
    if !node.clips_content {
        for (child_occ, child_src) in &occ.children {
            if let Some(cb) = compute_subtree_render_bounds(
                doc,
                resolved,
                child_occ,
                child_src,
                Some(world_ts),
                Some((abs_x, abs_y)),
                visited,
                basis,
            ) {
                child_bounds.push(cb);
            }
        }
    }
    visited.remove(occ_id);
    if basis == BoundsBasis::ExportedInk {
        let is_stored = resolved.stored_geometry.contains(&occ.occ_id);
        if node.kind == NodeKind::Group && is_stored && !node.clips_content {
            return compute_group_render_bounds(node, &child_bounds);
        }
        if let Some(ink) = text_ink_bounds(doc, resolved, &occ, w, h) {
            let ink = [ink.left(), ink.top(), ink.right(), ink.bottom()];
            let bounds = compute_ink_render_bounds(node, world_ts, ink, &child_bounds);
            return Some(bounds);
        }
    }
    Some(compute_transformed_render_bounds(
        node,
        world_ts,
        w,
        h,
        &child_bounds,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::display_list::record_text::ink_bounds::fixtures::{
        BLANK, TRIANGLE, glyph, stored_text_doc,
    };

    const IDS: [&str; 3] = ["root", "g", "t1"];

    /// A 122 x 40 frame whose child `g` at x = -1 holds a 106 x 16 text with this one glyph at x = 0.
    fn labels(kind: NodeKind, blob: u32) -> AkDesignDocument {
        let mut doc = stored_text_doc(vec![glyph(blob, 0.0, Some(0))], None);
        let layer = |id: &str, kind, child: &str, x: f32, width: f32| NodeRecord {
            id: NodeId::new(id),
            kind,
            children: vec![NodeId::new(child)],
            transform: Transform2D {
                m02: x,
                ..Transform2D::identity()
            },
            width,
            height: 40.0,
            ..NodeRecord::default()
        };
        let root = layer("root", NodeKind::Frame, "g", 0.0, 122.0);
        let group = layer("g", kind, "t1", -1.0, 123.0);
        doc.nodes.insert(root.id.clone(), root);
        doc.nodes.insert(group.id.clone(), group);
        let text = doc.nodes.get_mut(&NodeId::new("t1")).unwrap();
        (text.width, text.height) = (106.0, 16.0);
        doc
    }

    fn view(stored: &[&str]) -> ResolvedView {
        ResolvedView {
            stored_geometry: stored.iter().map(|id| OccurrenceId::new(*id)).collect(),
            ..ResolvedView::default()
        }
    }

    fn crop(doc: &AkDesignDocument, view: &ResolvedView, target: &str) -> (f32, f32, f32, f32) {
        let target = resolve_standalone_target(doc, view, &NodeId::new(target)).unwrap();
        target.crop_bounds
    }

    #[test]
    fn an_export_starts_at_text_ink_left_of_the_root_and_keeps_the_fraction() {
        let mut doc = labels(NodeKind::Group, TRIANGLE);
        let text = doc.nodes.get_mut(&NodeId::new("t1")).unwrap();
        text.transform.m02 = -0.25;
        assert_eq!(crop(&doc, &view(&IDS), "root"), (-0.25, 0.0, 122.25, 40.0));
    }

    #[test]
    fn ink_inside_the_root_adds_nothing() {
        let doc = labels(NodeKind::Group, TRIANGLE);
        assert_eq!(crop(&doc, &view(&IDS), "root"), (0.0, 0.0, 122.0, 40.0));
    }

    #[test]
    fn layout_boxes_count_where_the_ink_is_unknown_or_the_layer_is_no_stored_group() {
        let whole_box = (-1.0, 0.0, 123.0, 40.0);
        let blank = labels(NodeKind::Group, BLANK);
        assert_eq!(crop(&blank, &view(&IDS), "root"), whole_box);
        let doc = labels(NodeKind::Group, TRIANGLE);
        assert_eq!(crop(&doc, &view(&[]), "root"), whole_box);
        let doc = labels(NodeKind::Frame, TRIANGLE);
        assert_eq!(crop(&doc, &view(&IDS), "root"), whole_box);
    }

    #[test]
    fn an_exported_text_or_group_keeps_its_own_box() {
        let doc = labels(NodeKind::Group, TRIANGLE);
        let view = view(&IDS);
        assert_eq!(crop(&doc, &view, "g"), (-1.0, 0.0, 123.0, 40.0));
        assert_eq!(crop(&doc, &view, "t1"), (-1.0, 0.0, 106.0, 16.0));
    }

    #[test]
    fn layer_bounds_keep_using_layout_boxes() {
        let doc = labels(NodeKind::Group, TRIANGLE);
        let view = view(&IDS);
        let root = resolve_root_occurrence(&doc, &view, &NodeId::new("root")).unwrap();
        let world = Transform2D::identity();
        let bounds =
            compute_crop_bounds_from_world_ts(&doc, &view, &root, world, (0.0, 0.0), 122.0, 40.0);
        assert_eq!(bounds, (-1.0, 0.0, 123.0, 40.0));
    }
}
