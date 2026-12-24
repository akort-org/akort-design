//! Where the boxes of a node's children lie, which decides how Figma casts its shadows.

use crate::ir::{NodeId, NodeKind, OccurrenceId, PaintKind, Transform2D};
use crate::layout::{ResolvedOccurrence, resolve_occurrence};
use crate::raster::resolve_occurrence_box;

use super::super::record_ctx::RecordContext;
use super::super::record_fills::is_visible_paint;
use super::super::record_silhouette::to_scene;
use super::super::{PathData, PathId, PathVerb};
use super::NodeFrame;
use super::closed_form::visible_strokes;

/// Units by which boxes that ought to coincide may differ.
const BOX_SLACK: f32 = 1e-2;

fn scene_box(ts: &Transform2D, w: f32, h: f32) -> [f32; 4] {
    let corners = [[0.0, 0.0], [w, 0.0], [w, h], [0.0, h]];
    PathData::compute_bounds(&corners.map(|corner| to_scene(ts, corner)))
}

fn shown_children<'n>(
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

/// How far the box of a child stays inside each side of its parent, in units of the parent; negative beyond it.
fn gaps(ctx: &RecordContext<'_>, frame: NodeFrame, child: &ResolvedOccurrence<'_>) -> [f32; 4] {
    let (node, origin) = (child.node.as_ref(), Some(frame.abs_origin));
    let (x, y, w, h) = resolve_occurrence_box(ctx.resolved, &child.occ_id, node, origin);
    let id = &child.occ_id;
    let parent = frame.world_ts;
    let ts = ctx.resolve_occurrence_scene_transform(id, node, parent, origin, None, x, y, w, h);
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

/// Whether all that the node shows is one opaque rectangle that fills its box.
pub(super) fn is_filled_by_one_rect(
    ctx: &RecordContext<'_>,
    occ: &ResolvedOccurrence<'_>,
    frame: NodeFrame,
) -> bool {
    let mut children = shown_children(ctx, occ);
    let (Some(child), None) = (children.next(), children.next()) else {
        return false;
    };
    let node = child.node.as_ref();
    let is_opaque =
        |kind: &PaintKind| matches!(kind, PaintKind::Solid { color, .. } if color.a >= 1.0);
    let mut fills = node.fills.iter().filter(|fill| is_visible_paint(fill));
    // The recorder checks that a vector is a rectangle.
    let is_shape = matches!(
        node.kind,
        NodeKind::Rectangle | NodeKind::RoundedRectangle | NodeKind::Vector
    );
    is_shape
        && node.opacity >= 1.0
        && fills.any(|fill| fill.opacity >= 1.0 && is_opaque(&fill.kind))
        && visible_strokes(node).next().is_none()
        && !node.effects.iter().any(|effect| effect.visible)
        && gaps(ctx, frame, &child)
            .iter()
            .all(|gap| gap.abs() <= BOX_SLACK)
}

/// Is the path the rectangle from the origin to `size` and nothing else?
pub(super) fn is_rect(ctx: &RecordContext<'_>, path: PathId, [w, h]: [f32; 2]) -> bool {
    let near = |a: f32, b: f32| (a - b).abs() <= 1e-3;
    ctx.builder.path(path).is_some_and(|data| {
        let corners =
            |[x, y]: [f32; 2]| (near(x, 0.0) || near(x, w)) && (near(y, 0.0) || near(y, h));
        let is_polygon = |verb: &PathVerb| !matches!(verb, PathVerb::QuadTo | PathVerb::CubicTo);
        let [x0, y0, x1, y1] = data.bounds;
        let turns = data
            .points
            .windows(2)
            .all(|p| near(p[0][0], p[1][0]) || near(p[0][1], p[1][1]));
        [[x0, 0.0], [y0, 0.0], [x1, w], [y1, h]]
            .iter()
            .all(|[a, b]| near(*a, *b))
            && data.points.iter().copied().all(corners)
            && data.verbs.iter().all(is_polygon)
            && (4..=5).contains(&data.points.len())
            && turns
    })
}
