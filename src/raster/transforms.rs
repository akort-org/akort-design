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
use super::masks::is_active_sibling_mask;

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

pub(crate) fn transform2d_to_affine(t: Transform2D) -> kurbo::Affine {
    kurbo::Affine::new([t.m00, t.m10, t.m01, t.m11, t.m02, t.m12].map(f64::from))
}

pub(crate) fn build_node_local_transform(
    local_x: f32,
    local_y: f32,
    w: f32,
    h: f32,
    node: &NodeRecord,
) -> Transform {
    transform2d_to_skia(build_local_transform2d(local_x, local_y, w, h, node))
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

/// A node that is exported on its own, and what encloses it on its page.
pub(crate) struct StandaloneTarget<'a> {
    pub occ: ResolvedOccurrence<'a>,
    pub root_world_ts: Transform2D,
    pub parent_origin: Option<(f32, f32)>,
    pub crop_bounds: (f32, f32, f32, f32),
    /// From the outermost to the parent; empty for a node that lies on the page itself.
    pub ancestors: Vec<PlacedOccurrence<'a>>,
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

/// An occurrence and where it lies on its page.
pub(crate) struct PlacedOccurrence<'a> {
    pub occ: ResolvedOccurrence<'a>,
    pub world_ts: Transform2D,
    pub abs_origin: (f32, f32),
    pub width: f32,
    pub height: f32,
}

impl<'a> PlacedOccurrence<'a> {
    /// An occurrence that no other encloses.
    pub(super) fn on_page(resolved: &ResolvedView, occ: ResolvedOccurrence<'a>) -> Self {
        let (x, y, width, height) = resolve_occurrence_box(resolved, &occ.occ_id, &occ.node, None);
        let world_ts = resolved
            .world_transforms
            .get(&occ.occ_id)
            .copied()
            .unwrap_or_else(|| build_local_transform2d(x, y, width, height, &occ.node));
        Self {
            occ,
            world_ts,
            abs_origin: (x, y),
            width,
            height,
        }
    }

    /// The occurrence of the child `step_id`, listed or not.
    fn child_named(&self, step_id: &NodeId) -> (OccurrenceId, NodeId) {
        let mut children = self.occ.children.iter();
        children
            .find(|(_, src)| src == step_id)
            .cloned()
            .unwrap_or_else(|| (self.occ.occ_id.child(step_id.as_str()), step_id.clone()))
    }
}

/// The way from the page down to an occurrence.
struct Descent<'a> {
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    passed: Vec<PlacedOccurrence<'a>>,
    at: PlacedOccurrence<'a>,
}

impl<'a> Descent<'a> {
    fn from(
        doc: &'a AkDesignDocument,
        resolved: &'a ResolvedView,
        top: ResolvedOccurrence<'a>,
    ) -> Self {
        Self {
            doc,
            resolved,
            passed: Vec::new(),
            at: PlacedOccurrence::on_page(resolved, top),
        }
    }

    fn enter(&mut self, occ_id: &OccurrenceId, source_id: &NodeId) -> Option<()> {
        let (world_ts, abs_origin) = (self.at.world_ts, self.at.abs_origin);
        let next = step_standalone_occurrence(
            self.doc,
            self.resolved,
            world_ts,
            abs_origin,
            occ_id,
            source_id,
        )?;
        self.passed.push(std::mem::replace(&mut self.at, next));
        Some(())
    }

    fn along(&mut self, path: &[NodeId]) -> Option<()> {
        for step_id in path {
            let (occ_id, source_id) = self.at.child_named(step_id);
            self.enter(&occ_id, &source_id)?;
        }
        Some(())
    }

    fn finish(self) -> StandaloneTarget<'a> {
        let PlacedOccurrence {
            occ,
            world_ts,
            abs_origin,
            width,
            height,
        } = self.at;
        let crop_bounds = compute_export_crop_bounds(
            self.doc,
            self.resolved,
            &occ,
            world_ts,
            abs_origin,
            width,
            height,
        );
        StandaloneTarget {
            occ,
            root_world_ts: world_ts,
            parent_origin: self.passed.last().map(|parent| parent.abs_origin),
            crop_bounds,
            ancestors: self.passed,
        }
    }
}

fn step_standalone_occurrence<'a>(
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    cur_world_ts: Transform2D,
    cur_abs: (f32, f32),
    next_occ_id: &OccurrenceId,
    next_src_id: &NodeId,
) -> Option<PlacedOccurrence<'a>> {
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
    Some(PlacedOccurrence {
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
    let (top_id, below) = path.split_first()?;
    let top = resolve_root_occurrence(doc, resolved, top_id)?;
    let mut descent = Descent::from(doc, resolved, top);
    descent.along(below)?;
    Some(descent.finish())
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

        let mut descent = if let Some(ancestors) = top_ancestors {
            let top = resolve_root_occurrence(doc, resolved, &ancestors[0])?;
            let mut descent = Descent::from(doc, resolved, top);
            descent.along(&ancestors[1..ancestors.len() - 1])?;
            descent.enter(top_occ, &top_inst.source_node_id)?;
            descent
        } else {
            let top = resolve_occurrence(doc, resolved, top_occ, &top_inst.source_node_id)?;
            Descent::from(doc, resolved, top)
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
            descent.enter(step_occ, &step_src)?;
        }
        return Some(descent.finish());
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
        let (top_id, below) = ancestors.split_first()?;
        let top = resolve_root_occurrence(doc, resolved, top_id)?;
        let mut descent = Descent::from(doc, resolved, top);
        descent.along(below)?;

        for &seg in &segments[1..] {
            let cur = &descent.at.occ;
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
            descent.enter(&next_occ_id, &next_src_id)?;
        }
        return Some(descent.finish());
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
    /// All that it may draw: of a text its box and its ink, which may leave the box.
    Drawn,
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

/// The area that `occ` and all below it may draw in, for the layer that collects them.
pub(super) fn compute_drawn_bounds(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    root_world_ts: Transform2D,
    abs_origin: (f32, f32),
    w: f32,
    h: f32,
) -> (f32, f32, f32, f32) {
    let root = (root_world_ts, abs_origin, w, h);
    compute_root_bounds(doc, resolved, occ, root, BoundsBasis::Drawn)
}

/// The box of a text joined with its stored ink, or grown by its font size where the ink is unknown.
fn drawn_text_box(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    w: f32,
    h: f32,
) -> [f32; 4] {
    if let Some(ink) = text_ink_bounds(doc, resolved, occ, w, h) {
        return [
            ink.left().min(0.0),
            ink.top().min(0.0),
            ink.right().max(w),
            ink.bottom().max(h),
        ];
    }
    let reach = occ.node.text.as_ref().map_or(0.0, |text| {
        let runs = text.runs.iter().map(|run| run.style.font_size);
        runs.fold(text.default_style.font_size, f32::max)
    });
    [-reach, -reach, w + reach, h + reach]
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
    if basis == BoundsBasis::Drawn && node.kind == NodeKind::Text {
        let ink = drawn_text_box(doc, resolved, occ, w, h);
        return compute_ink_render_bounds(node, root_world_ts, ink, &child_bounds);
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

/// `[x0, y0, x1, y1]` on the page of all that `occ_id` shows; `None` when that is nothing.
pub(super) fn shown_page_bounds(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
    parent: Option<&PlacedOccurrence<'_>>,
) -> Option<[f32; 4]> {
    let (x, y, w, h) = compute_subtree_render_bounds(
        doc,
        resolved,
        occ_id,
        source_id,
        parent.map(|p| p.world_ts),
        parent.map(|p| p.abs_origin),
        &mut BTreeSet::new(),
        BoundsBasis::LayoutBox,
    )?;
    let bounds = [x, y, x + w, y + h];
    bounds.iter().all(|v| v.is_finite()).then_some(bounds)
}

/// Whether the box of the first of `siblings`, which must lie along the axes of its parent, covers all that the others show up to the next mask.
pub(crate) fn covers_masked_siblings(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    siblings: &[(OccurrenceId, NodeId)],
    parent_ts: Option<Transform2D>,
    parent_origin: Option<(f32, f32)>,
) -> bool {
    /// Rounding far out on a page, in units.
    const SLACK: f32 = 0.02;
    let bounds = |(occ, source): &(OccurrenceId, NodeId)| {
        let (visited, basis) = (&mut BTreeSet::new(), BoundsBasis::LayoutBox);
        let (x, y, w, h) = compute_subtree_render_bounds(
            doc,
            resolved,
            occ,
            source,
            parent_ts,
            parent_origin,
            visited,
            basis,
        )?;
        Some([x, y, x + w, y + h])
    };
    let Some((mask, content)) = siblings.split_first() else {
        return false;
    };
    let (Some(node), Some([x0, y0, x1, y1])) = (
        resolve_occurrence(doc, resolved, &mask.0, &mask.1),
        bounds(mask),
    ) else {
        return false;
    };
    let is_mask = |(occ, source): &&(OccurrenceId, NodeId)| {
        resolve_occurrence(doc, resolved, occ, source)
            .is_some_and(|o| is_active_sibling_mask(&o.node))
    };
    let mut content = content.iter().take_while(|sibling| !is_mask(sibling));
    let is_along_axes = (node.node.rotation / 90.0).fract().abs() <= 1e-4;
    is_along_axes
        && content.all(|sibling| {
            bounds(sibling).is_none_or(|[left, top, right, bottom]| {
                left >= x0 - SLACK
                    && top >= y0 - SLACK
                    && right <= x1 + SLACK
                    && bottom <= y1 + SLACK
            })
        })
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
    if basis == BoundsBasis::Drawn && node.kind == NodeKind::Text {
        let ink = drawn_text_box(doc, resolved, &occ, w, h);
        let bounds = compute_ink_render_bounds(node, world_ts, ink, &child_bounds);
        return Some(bounds);
    }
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

    #[test]
    fn the_layer_of_a_faded_group_holds_ink_that_leaves_the_box_of_its_text() {
        let mut doc = labels(NodeKind::Group, TRIANGLE);
        let text = doc.nodes.get_mut(&NodeId::new("t1")).unwrap();
        (text.width, text.height) = (3.0, 9.0);
        let bounds = |view: &ResolvedView| {
            let group = OccurrenceId::new("g");
            let group = resolve_occurrence(&doc, view, &group, &NodeId::new("g")).unwrap();
            let world = Transform2D::identity();
            compute_drawn_bounds(&doc, view, &group, world, (0.0, 0.0), 2.0, 2.0)
        };
        // The triangle is 0.5 em wide and stands on the snapped baseline at 12.
        assert_eq!(bounds(&view(&IDS)), (0.0, 0.0, 5.0, 12.0));
        let size = doc.nodes[&NodeId::new("t1")].text.as_ref().unwrap();
        let size = size.default_style.font_size;
        let (x, y, w, h) = bounds(&view(&[]));
        assert_eq!((x, y), (-size, -size));
        assert_eq!((w, h), (3.0 + 2.0 * size, 9.0 + 2.0 * size));
    }
}
