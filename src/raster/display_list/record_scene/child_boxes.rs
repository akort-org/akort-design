//! Where the boxes of a node's children lie, which decides how Figma casts its shadows.

use crate::ir::{NodeId, OccurrenceId, Transform2D};
use crate::layout::{ResolvedOccurrence, resolve_occurrence};
use crate::raster::resolve_occurrence_box;

use super::super::record_ctx::RecordContext;
use super::super::record_silhouette::to_scene;
use super::super::{PathData, PathVerb};
use super::NodeFrame;
use super::closed_form::GAP_SLACK;
use super::shadows::is_frame;

pub(super) fn scene_box(ts: &Transform2D, w: f32, h: f32) -> [f32; 4] {
    let corners = [[0.0, 0.0], [w, 0.0], [w, h], [0.0, h]];
    PathData::compute_bounds(&corners.map(|corner| to_scene(ts, corner)))
}

pub(super) fn shown_children<'n>(
    ctx: &RecordContext<'n>,
    occ: &'n ResolvedOccurrence<'n>,
) -> impl Iterator<Item = ResolvedOccurrence<'n>> {
    let (doc, resolved) = (ctx.doc, ctx.resolved);
    let children = occ.children.iter();
    children
        .filter_map(move |(id, source): &(OccurrenceId, NodeId)| {
            resolve_occurrence(doc, resolved, id, source)
        })
        .filter(|child| child.node.visible && child.node.opacity > 0.0)
}

pub(super) fn shows_children(ctx: &RecordContext<'_>, occ: &ResolvedOccurrence<'_>) -> bool {
    shown_children(ctx, occ).next().is_some()
}

/// The only child that shows, its size and its transform to the scene.
pub(super) fn lone_child<'n>(
    ctx: &RecordContext<'n>,
    occ: &'n ResolvedOccurrence<'n>,
    frame: NodeFrame,
) -> Option<(ResolvedOccurrence<'n>, [f32; 2], Transform2D)> {
    let mut shown = shown_children(ctx, occ);
    let (Some(child), None) = (shown.next(), shown.next()) else {
        return None;
    };
    let (size, transform) = placed(ctx, frame, &child);
    Some((child, size, transform))
}

/// The size of a child and its transform to the scene.
fn placed(
    ctx: &RecordContext<'_>,
    frame: NodeFrame,
    child: &ResolvedOccurrence<'_>,
) -> ([f32; 2], Transform2D) {
    let (node, origin) = (child.node.as_ref(), Some(frame.abs_origin));
    let (id, parent) = (&child.occ_id, frame.world_ts);
    let (_, _, w, h) = resolve_occurrence_box(ctx.resolved, id, node, origin);
    let ts = ctx.resolve_occurrence_scene_transform(id, node, parent, origin, None);
    ([w, h], ts)
}

pub(super) fn child_frame(
    ctx: &RecordContext<'_>,
    parent: NodeFrame,
    child: &ResolvedOccurrence<'_>,
) -> NodeFrame {
    let (node, origin) = (child.node.as_ref(), Some(parent.abs_origin));
    let (x, y, ..) = resolve_occurrence_box(ctx.resolved, &child.occ_id, node, origin);
    let ([w, h], world_ts) = placed(ctx, parent, child);
    NodeFrame {
        world_ts,
        abs_origin: (x, y),
        w,
        h,
    }
}

/// How far the box of a child stays inside each side of its parent, in units of the parent; negative beyond it.
fn gaps(ctx: &RecordContext<'_>, frame: NodeFrame, child: &ResolvedOccurrence<'_>) -> [f32; 4] {
    let ([w, h], ts) = placed(ctx, frame, child);
    let parent = frame.world_ts;
    let [inner, outer] = [scene_box(&ts, w, h), scene_box(&parent, frame.w, frame.h)];
    let scale = parent.m00.hypot(parent.m10);
    [
        inner[0] - outer[0],
        inner[1] - outer[1],
        outer[2] - inner[2],
        outer[3] - inner[3],
    ]
    .map(|gap| gap / scale)
}

/// The least distance of the box of a direct child from a side, whether the child paints there or not.
pub(super) fn least_gap(
    ctx: &RecordContext<'_>,
    occ: &ResolvedOccurrence<'_>,
    frame: NodeFrame,
) -> f32 {
    let boxes = shown_children(ctx, occ).flat_map(|child| gaps(ctx, frame, &child));
    // `min` would drop a NaN, which must count as sticking out.
    boxes.fold(
        f32::INFINITY,
        |least, gap| {
            if gap >= least { least } else { gap }
        },
    )
}

/// Whether `occ` has a hidden direct child and every shown direct child is a clipping frame within `frame`'s box.
pub(super) fn is_clipped_with_hidden(
    ctx: &RecordContext<'_>,
    occ: &ResolvedOccurrence<'_>,
    frame: NodeFrame,
) -> bool {
    let (doc, resolved) = (ctx.doc, ctx.resolved);
    let has_hidden = occ.children.iter().any(|(id, source)| {
        resolve_occurrence(doc, resolved, id, source).is_some_and(|child| !child.node.visible)
    });
    if !has_hidden {
        return false;
    }
    let mut shown = shown_children(ctx, occ).peekable();
    if shown.peek().is_none() {
        return false;
    }
    shown.all(|child| {
        let node = child.node.as_ref();
        is_frame(node)
            && node.clips_content
            && gaps(ctx, frame, &child)
                .into_iter()
                .all(|gap| gap + GAP_SLACK >= 0.0)
    })
}

/// Is the path one rectangle along its axes and nothing else?
pub(in crate::raster::display_list) fn is_rect(data: &PathData) -> bool {
    let near = |a: f32, b: f32| (a - b).abs() <= 1e-3;
    let [x0, y0, x1, y1] = data.bounds;
    let corner = |[x, y]: [f32; 2]| (near(x, x0) || near(x, x1)) && (near(y, y0) || near(y, y1));
    let is_polygon = |verb: &PathVerb| !matches!(verb, PathVerb::QuadTo | PathVerb::CubicTo);
    let turns = |p: &[[f32; 2]]| near(p[0][0], p[1][0]) != near(p[0][1], p[1][1]) || p[0] == p[1];
    x1 > x0
        && y1 > y0
        && data.points.iter().copied().all(corner)
        && data.verbs.iter().all(is_polygon)
        && (4..=5).contains(&data.points.len())
        && data.points.windows(2).all(turns)
}
