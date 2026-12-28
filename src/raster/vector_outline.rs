//! What single vertices of a vector change: rounded corners of its outline, and caps and joins of its stroke.

use tiny_skia::{FillRule, LineCap, LineJoin, Path, PathBuilder, PathSegment, Point, Transform};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    CornerRadii, NodeKind, NodeRecord, Stroke, StrokeAlign, StrokeCap, StrokeJoin, VectorData,
};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::record_strokes::all_subpaths_closed;
use crate::raster::geometry::{
    ThinStroke, build_node_path, build_vector_path, build_vector_path_checked,
    scale_vector_path_for_node, thin_shape_stroke,
};
use crate::raster::paint::{
    CapShape, build_skia_stroke, fit_and_stroke_budgeted, line_ends, push_cap, push_join, trim_ends,
};
use crate::raster::{fill_rule_from_str, resolve_fill_rule};

/// Handle length of a quarter circle with radius 1.
const KAPPA: f64 = 0.552_284_749_8;
/// Corners that turn by less than this stay as they are, in radians.
const MIN_TURN: f64 = 1e-3;
/// How much of its sides a corner may use, as measured on 287 outlines that Figma stored.
const SIDE_SHARE: f64 = 0.5;

/// One subpath as its points, in drawing order, with the segment that leads to each but the first.
#[derive(Debug, Clone, Default)]
struct Subpath {
    points: Vec<Point>,
    /// Handles of the segment to `points[i + 1]`, or to the first point for the last one of a closed subpath.
    handles: Vec<Option<[Point; 2]>>,
    is_closed: bool,
}

fn subpaths(path: &Path) -> Vec<Subpath> {
    let mut all: Vec<Subpath> = Vec::new();
    let mut open: Option<Subpath> = None;
    let mut start = Point::zero();
    let finish = |sub: &mut Option<Subpath>, all: &mut Vec<Subpath>, is_closed: bool| {
        let Some(mut sub) = sub.take().filter(|sub| !sub.handles.is_empty()) else {
            return;
        };
        sub.is_closed = is_closed;
        if is_closed {
            let returns = sub.points.len() > 1 && sub.points.first() == sub.points.last();
            if returns {
                sub.points.pop();
            } else {
                sub.handles.push(None);
            }
        }
        all.push(sub);
    };
    let quad = |from: Point, c: Point, to: Point| {
        let third =
            |end: Point| Point::from_xy((end.x + 2.0 * c.x) / 3.0, (end.y + 2.0 * c.y) / 3.0);
        [third(from), third(to)]
    };
    for segment in path.segments() {
        let (handles, to) = match segment {
            PathSegment::MoveTo(p) => {
                finish(&mut open, &mut all, false);
                start = p;
                continue;
            }
            PathSegment::Close => {
                finish(&mut open, &mut all, true);
                continue;
            }
            PathSegment::LineTo(p) => (None, p),
            PathSegment::QuadTo(c, p) => {
                let from = open.as_ref().and_then(|sub| sub.points.last().copied());
                (Some(quad(from.unwrap_or(start), c, p)), p)
            }
            PathSegment::CubicTo(a, b, p) => (Some([a, b]), p),
        };
        let sub = open.get_or_insert_with(|| Subpath {
            points: vec![start],
            ..Subpath::default()
        });
        sub.points.push(to);
        sub.handles.push(handles);
    }
    finish(&mut open, &mut all, false);
    all
}

/// The number of vertices that `vertex` rows count: every drawn point, but not the return to the start of a closed subpath.
pub(crate) fn vertex_count(commands: &[String]) -> usize {
    let path = build_vector_path_checked(commands).0;
    let subs = path.as_ref().map(subpaths).unwrap_or_default();
    subs.iter().map(|sub| sub.points.len()).sum()
}

/// How a stroke and its corner look at one vertex.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Look {
    cap: StrokeCap,
    join: StrokeJoin,
    radius: f32,
}

fn look(node_radius: f32, stroke: Option<&Stroke>, data: &VectorData, vertex: usize) -> Look {
    let own = data
        .vertex_styles
        .iter()
        .find(|style| style.vertex as usize == vertex);
    let stroke = stroke.map_or((StrokeCap::None, StrokeJoin::Miter), |s| (s.cap, s.join));
    Look {
        cap: own.and_then(|style| style.cap).unwrap_or(stroke.0),
        join: own.and_then(|style| style.join).unwrap_or(stroke.1),
        radius: own.and_then(|style| style.radius).unwrap_or(node_radius),
    }
}

/// The one radius of a vector; its corners have no names.
fn node_radius(node: &NodeRecord) -> f32 {
    let CornerRadii { top_left, .. } = node.corner_radii;
    if top_left.is_finite() { top_left } else { 0.0 }
}

struct Corner {
    /// Where the arc leaves the side before, its handles, and where it meets the side after.
    arc: [Point; 4],
}

/// The arc that rounds `at` between two straight sides; `None` where there is nothing to round.
fn corner(before: Point, at: Point, after: Point, radius: f32) -> Option<Corner> {
    let xy = |p: Point| [f64::from(p.x), f64::from(p.y)];
    let [at, before, after] = [at, before, after].map(xy);
    let side = |end: [f64; 2]| {
        let (dx, dy) = (end[0] - at[0], end[1] - at[1]);
        let length = dx.hypot(dy);
        (length > 0.0).then(|| ([dx / length, dy / length], length))
    };
    let ((u, first), (v, second)) = (side(before)?, side(after)?);
    let angle = (u[0] * v[0] + u[1] * v[1]).clamp(-1.0, 1.0).acos();
    let turn = std::f64::consts::PI - angle;
    if radius <= 0.0 || turn < MIN_TURN || angle < MIN_TURN {
        return None;
    }
    let slope = (angle / 2.0).tan();
    let reach = (f64::from(radius) / slope)
        .min(first * SIDE_SHARE)
        .min(second * SIDE_SHARE);
    let handle = 4.0 / 3.0 * (turn / 4.0).tan() * reach * slope;
    let point = |along: [f64; 2], from: f64| {
        Point::from_xy(
            (at[0] + along[0] * from) as f32,
            (at[1] + along[1] * from) as f32,
        )
    };
    Some(Corner {
        arc: [
            point(u, reach),
            point(u, reach - handle),
            point(v, reach - handle),
            point(v, reach),
        ],
    })
}

/// `path` with the corners between straight sides rounded; `radius_of` gets the number of the vertex.
fn round_corners(path: &Path, radius_of: impl Fn(usize) -> f32) -> DesignResult<Option<Path>> {
    let mut out = PathBuilder::new();
    let mut first_vertex = 0;
    for sub in subpaths(path) {
        let count = sub.points.len();
        let corner_at = |at: usize| -> DesignResult<Option<Corner>> {
            let radius = radius_of(first_vertex + at);
            let is_end = !sub.is_closed && (at == 0 || at + 1 == count);
            if is_end || radius <= 0.0 {
                return Ok(None);
            }
            let (before, after) = ((at + count - 1) % count, (at + 1) % count);
            if sub.handles[before].is_some() || sub.handles[at].is_some() {
                let (from, to) = (sub.handles[before], sub.handles[at]);
                if turns(
                    sub.points[before],
                    from,
                    sub.points[at],
                    to,
                    sub.points[after],
                ) {
                    return Err(DesignError::Validation(format!(
                        "vertex {} of a vector has a corner radius beside a curve, which cannot be rounded",
                        first_vertex + at
                    )));
                }
                return Ok(None);
            }
            Ok(corner(
                sub.points[before],
                sub.points[at],
                sub.points[after],
                radius,
            ))
        };
        let mut corners = Vec::with_capacity(count);
        for at in 0..count {
            corners.push(corner_at(at)?);
        }
        let arrive = |out: &mut PathBuilder, at: usize, handles: Option<[Point; 2]>| {
            let to = corners[at].as_ref().map_or(sub.points[at], |c| c.arc[0]);
            match handles {
                Some([a, b]) => out.cubic_to(a.x, a.y, b.x, b.y, to.x, to.y),
                None => out.line_to(to.x, to.y),
            }
            if let Some(Corner {
                arc: [_, a, b, end],
            }) = &corners[at]
            {
                out.cubic_to(a.x, a.y, b.x, b.y, end.x, end.y);
            }
        };
        // Like Figma, starts with the arc of the first corner.
        let start = corners[0].as_ref().map_or(sub.points[0], |c| c.arc[0]);
        out.move_to(start.x, start.y);
        if let Some(Corner {
            arc: [_, a, b, end],
        }) = &corners[0]
        {
            out.cubic_to(a.x, a.y, b.x, b.y, end.x, end.y);
        }
        for at in 1..count {
            arrive(&mut out, at, sub.handles[at - 1]);
        }
        if sub.is_closed {
            match sub.handles[count - 1] {
                Some([a, b]) => out.cubic_to(a.x, a.y, b.x, b.y, start.x, start.y),
                None => out.line_to(start.x, start.y),
            }
            out.close();
        }
        first_vertex += count;
    }
    Ok(out.finish())
}

/// Whether two segments meet at an angle.
fn turns(
    before: Point,
    from: Option<[Point; 2]>,
    at: Point,
    to: Option<[Point; 2]>,
    after: Point,
) -> bool {
    let direction = |a: Point, b: Point| {
        let (dx, dy) = (f64::from(b.x - a.x), f64::from(b.y - a.y));
        let length = dx.hypot(dy);
        (length > 0.0).then(|| [dx / length, dy / length])
    };
    let into = from.and_then(|[a, b]| direction(b, at).or_else(|| direction(a, at)));
    let out = to.and_then(|[a, b]| direction(at, a).or_else(|| direction(at, b)));
    let into = into.or_else(|| direction(before, at));
    let out = out.or_else(|| direction(at, after));
    let (Some(u), Some(v)) = (into, out) else {
        return false;
    };
    (u[0] * v[0] + u[1] * v[1]).clamp(-1.0, 1.0).acos() > MIN_TURN
}

/// Whether `path_commands` already are what is drawn, as in every imported vector.
fn is_drawn_as_stated(data: &VectorData) -> bool {
    !data.outline.is_empty()
        || !data.baked_stroke_paths.is_empty()
        || !data.fill_geometry_blobs.is_empty()
        || !data.stroke_geometry_blobs.is_empty()
        || data.network_blob_index.is_some()
}

/// Rounds the corners of an authored vector: `path_commands` become what is drawn, and `outline` keeps its vertices.
pub(crate) fn round_authored_vector(node: &mut NodeRecord) -> DesignResult<()> {
    if node.kind != NodeKind::Vector {
        return Ok(());
    }
    let radius = node_radius(node);
    let is_bound = ["corner_radius", "radius"]
        .iter()
        .any(|field| node.variable_bindings.fields.contains_key(*field));
    let Some(data) = node
        .vector
        .as_mut()
        .filter(|data| !is_drawn_as_stated(data))
    else {
        return Ok(());
    };
    let states_radius = data
        .vertex_styles
        .iter()
        .any(|style| style.radius.is_some());
    if !(states_radius || radius > 0.0 || is_bound) {
        return Ok(());
    }
    if is_bound {
        return Err(DesignError::Validation(format!(
            "vector `{}`: its corner radius must be a number, because its outline is rounded when it is built",
            node.name
        )));
    }
    let rounded = rounded(data, &data.path_commands, radius)
        .map_err(|error| DesignError::Validation(format!("vector `{}`: {error}", node.name)))?;
    data.outline = std::mem::replace(&mut data.path_commands, rounded);
    Ok(())
}

/// The paths of `sharp`, which hold the vertices of `data`, with the radius of each vertex.
pub(crate) fn rounded(
    data: &VectorData,
    sharp: &[String],
    radius: f32,
) -> DesignResult<Vec<String>> {
    let mut first_vertex = 0;
    let mut rounded = Vec::with_capacity(sharp.len());
    for command in sharp {
        let commands = std::slice::from_ref(command);
        let offset = first_vertex;
        first_vertex += vertex_count(commands);
        let path = build_vector_path_checked(commands).0;
        let radius_of = |vertex: usize| look(radius, None, data, offset + vertex).radius;
        let path = match &path {
            Some(path) => round_corners(path, radius_of)?,
            None => None,
        };
        rounded.push(path.map_or_else(|| command.clone(), |path| path_text(&path)));
    }
    Ok(rounded)
}

/// What a stretched vector with round corners draws, whose radii stay; `None` for one that states no radius.
pub(crate) fn resized_outline(node: &NodeRecord, resize: Transform) -> DesignResult<Option<Path>> {
    let Some(data) = node.vector.as_ref().filter(|data| !data.outline.is_empty()) else {
        return Ok(None);
    };
    let sharp = build_vector_path_checked(&data.outline).0;
    let Some(sharp) = sharp.and_then(|path| path.transform(resize)) else {
        return Ok(None);
    };
    round_corners(&sharp, |vertex| {
        look(node_radius(node), None, data, vertex).radius
    })
}

/// Absolute path data, in the form that imported outlines have.
pub(crate) fn path_text(path: &Path) -> String {
    let segments = path.segments().map(|segment| match segment {
        PathSegment::MoveTo(p) => format!("M {} {}", p.x, p.y),
        PathSegment::LineTo(p) => format!("L {} {}", p.x, p.y),
        PathSegment::QuadTo(a, p) => format!("Q {} {} {} {}", a.x, a.y, p.x, p.y),
        PathSegment::CubicTo(a, b, p) => {
            format!("C {} {} {} {} {} {}", a.x, a.y, b.x, b.y, p.x, p.y)
        }
        PathSegment::Close => "Z".to_owned(),
    });
    segments.collect::<Vec<_>>().join(" ")
}

/// Aligned strokes of closed vectors are clipped to the fill edge, so half of their outline is hidden.
pub(crate) fn straddling(stroke: &Stroke, closed: bool) -> Stroke {
    let mut stroke = stroke.clone();
    if closed && stroke.align != StrokeAlign::Center {
        stroke.weight *= 2.0;
    }
    stroke
}

/// Whether some vertex has another cap or join than `stroke`.
pub(crate) fn mixes_caps_or_joins(data: &VectorData, stroke: &Stroke) -> bool {
    data.vertex_styles.iter().any(|style| {
        style.cap.is_some_and(|cap| cap != stroke.cap)
            || style.join.is_some_and(|join| join != stroke.join)
    })
}

/// The box around the heads of a line in the space of the node, `None` without a head.
pub(crate) fn heads_bounds(node: &NodeRecord, stroke: &Stroke, w: f32, h: f32) -> Option<[f32; 4]> {
    let styles = node.vector.iter().flat_map(|data| &data.vertex_styles);
    let mut caps = styles.filter_map(|style| style.cap).chain([stroke.cap]);
    if !caps.any(CapShape::is_head) || !stroke.weight.is_finite() || stroke.weight <= 0.0 {
        return None;
    }
    let path = match thin_shape_stroke(node, w, h, stroke) {
        Some(thin) => thin.path,
        None => build_node_path(node, w, h).ok()??,
    };
    let empty = VectorData::default();
    let data = node.vector.as_ref().unwrap_or(&empty);
    let sharp = build_vector_path_checked(&data.outline).0;
    let subpaths = subpaths(sharp.as_ref().unwrap_or(&path));
    let caps = |at: usize| end_caps(node_radius(node), stroke, data, &subpaths, at);
    // Bounds need no exact curves and no share of a budget.
    let budget = RequestMemoryBudget::new(1 << 20);
    let mut heads = PathBuilder::new();
    let ends = line_ends(&path, stroke.weight, caps)
        .into_iter()
        .enumerate();
    for (at, ends) in ends.filter_map(|(at, ends)| Some((at, ends?))) {
        for (cap, end) in caps(at).into_iter().zip(&ends) {
            if CapShape::is_head(cap) {
                push_cap(&mut heads, cap, end, stroke, &budget).ok()?;
            }
        }
    }
    // The handles of round ends reach beyond them.
    let bounds = heads.finish()?.compute_tight_bounds()?;
    Some([bounds.left(), bounds.top(), bounds.right(), bounds.bottom()])
}

/// The caps of the first and the last vertex of a subpath.
fn end_caps(
    radius: f32,
    stroke: &Stroke,
    data: &VectorData,
    subpaths: &[Subpath],
    at: usize,
) -> [StrokeCap; 2] {
    let Some(sub) = subpaths.get(at) else {
        return [stroke.cap; 2];
    };
    let first: usize = subpaths[..at].iter().map(|sub| sub.points.len()).sum();
    let last = first + sub.points.len().saturating_sub(1);
    [first, last].map(|vertex| look(radius, Some(stroke), data, vertex).cap)
}

/// The area that `stroke` covers around the vector, with the cap and the join of every vertex; `None` without any.
///
/// `resize` moves the vertices alone: weights, caps and radii keep their size when an instance stretches a vector.
///
/// The parts overlap with one direction, so they fill as one shape by the non-zero rule.
pub(crate) fn stroke_with_vertex_styles(
    node: &NodeRecord,
    data: &VectorData,
    stroke: &Stroke,
    resize: Option<Transform>,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<Path>> {
    let commands = if data.outline.is_empty() {
        &data.path_commands
    } else {
        &data.outline
    };
    let outline = build_vector_path_checked(commands).0;
    let outline = outline.and_then(|path| path.transform(resize.unwrap_or_default()));
    let Some(outline) = outline else {
        return Ok(None);
    };
    let radius = node_radius(node);
    let look = |vertex: usize| look(radius, Some(stroke), data, vertex);
    let Some(centre) = round_corners(&outline, |vertex| look(vertex).radius)? else {
        return Ok(None);
    };
    // A bevel lies inside every other join, and a butt end inside every cap.
    let mut plain = build_skia_stroke(stroke);
    (plain.line_cap, plain.line_join) = (LineCap::Butt, LineJoin::Bevel);
    let subpaths = subpaths(&outline);
    let caps = |at: usize| end_caps(radius, stroke, data, &subpaths, at);
    let cuts = |at: usize| caps(at).map(|cap| CapShape::of(cap).line_end * stroke.weight);
    let ends = line_ends(&centre, stroke.weight, caps);
    let base = match trim_ends(&centre, cuts) {
        Some(line) => fit_and_stroke_budgeted(&line, &stroke.dash_pattern, &plain, budget)?,
        None => None,
    };
    let mut out = PathBuilder::new();
    if let Some((base, _res)) = &base {
        out.push_path(base);
    }
    let mut first_vertex = 0;
    for (number, sub) in subpaths.iter().enumerate() {
        let count = sub.points.len();
        for at in 0..count {
            let look = look(first_vertex + at);
            let is_end = !sub.is_closed && (at == 0 || at + 1 == count);
            let arms = arms(sub, at, stroke.weight);
            if is_end {
                if let Some(Some(ends)) = ends.get(number) {
                    let end = &ends[usize::from(at > 0)];
                    push_cap(&mut out, look.cap, end, stroke, budget)?;
                }
            } else if look.join != StrokeJoin::Bevel
                && let [Some(before), Some(after)] = arms
                && (look.radius <= 0.0 || sub.handles[at].is_some())
            {
                plain.line_join = match look.join {
                    StrokeJoin::Miter => LineJoin::Miter,
                    StrokeJoin::Round => LineJoin::Round,
                    StrokeJoin::Bevel => LineJoin::Bevel,
                };
                push_join(&mut out, [before, sub.points[at], after], &plain, budget)?;
            }
        }
        first_vertex += count;
    }
    Ok(out.finish())
}

/// Points a little way back and ahead along the subpath from a vertex; a join depends on their directions alone.
fn arms(sub: &Subpath, at: usize, weight: f32) -> [Option<Point>; 2] {
    let count = sub.points.len();
    let here = sub.points[at];
    let toward = |points: [Point; 3]| {
        let far = points.into_iter().find(|p| *p != here)?;
        let (dx, dy) = (far.x - here.x, far.y - here.y);
        let scale = weight.max(1e-3) * 0.01 / dx.hypot(dy);
        Some(Point::from_xy(here.x + dx * scale, here.y + dy * scale))
    };
    let before = (at > 0 || sub.is_closed).then(|| (at + count - 1) % count);
    let after = (at + 1 < count || sub.is_closed).then(|| (at + 1) % count);
    [
        before.and_then(|from| {
            let end = sub.points[from];
            toward(sub.handles[from].map_or([end; 3], |[a, b]| [b, a, end]))
        }),
        after.and_then(|to| {
            let end = sub.points[to];
            toward(sub.handles[at].map_or([end; 3], |[a, b]| [a, b, end]))
        }),
    ]
}

/// Half a circle of `radius` around `centre`, from one side of the line to the other, on the side that `outward` points to.
pub(crate) fn push_half_circle(
    out: &mut PathBuilder,
    centre: Point,
    outward: [f32; 2],
    radius: f32,
) {
    let [dx, dy] = outward;
    let at = |along: f32, across: f32| {
        [
            centre.x + (dx * along - dy * across) * radius,
            centre.y + (dy * along + dx * across) * radius,
        ]
    };
    let k = KAPPA as f32;
    let [start, a, b, tip, c, d, end] = [
        at(0.0, -1.0),
        at(k, -1.0),
        at(1.0, -k),
        at(1.0, 0.0),
        at(1.0, k),
        at(k, 1.0),
        at(0.0, 1.0),
    ];
    out.move_to(start[0], start[1]);
    out.cubic_to(a[0], a[1], b[0], b[1], tip[0], tip[1]);
    out.cubic_to(c[0], c[1], d[0], d[1], end[0], end[1]);
    out.close();
}

/// Resolved geometry for stroking a node: either a centreline to expand or stored filled outlines.
pub(crate) enum StrokeGeometry {
    Centerline {
        path: Path,
        open_shape: bool,
        weight: f32,
        thin: Option<ThinStroke>,
    },
    BakedOutlines {
        outlines: Vec<(Path, FillRule)>,
        fill_path: Option<Path>,
    },
}

/// Fallback centreline path strings for a vector without a current stored outline.
pub(crate) fn vector_stroke_fallback_commands(
    vd: &VectorData,
    allow_outline: bool,
) -> Option<&[String]> {
    if !vd.stroke_path_commands.is_empty() {
        Some(&vd.stroke_path_commands)
    } else if allow_outline && vd.path_commands.is_empty() && !vd.outline.is_empty() {
        Some(&vd.outline)
    } else {
        None
    }
}

/// Resolves the centreline or stored stroke outline of `node` as the rasterizer does.
pub(crate) fn resolve_node_stroke_geometry(
    node: &NodeRecord,
    w: f32,
    h: f32,
    stroke: &Stroke,
) -> DesignResult<Option<StrokeGeometry>> {
    if let Some(thin) = thin_shape_stroke(node, w, h, stroke) {
        let path = thin.path.clone();
        let weight = thin.weight;
        return Ok(Some(StrokeGeometry::Centerline {
            path,
            open_shape: true,
            weight,
            thin: Some(thin),
        }));
    }
    if node.kind == NodeKind::Vector
        && let Some(vd) = node.vector.as_ref()
    {
        if let Some(cmds) = vector_stroke_fallback_commands(vd, true)
            && let Some(path) =
                build_vector_path(cmds).and_then(|p| scale_vector_path_for_node(node, p, w, h))
        {
            let open_shape = !all_subpaths_closed(&path);
            return Ok(Some(StrokeGeometry::Centerline {
                path,
                open_shape,
                weight: stroke.weight,
                thin: None,
            }));
        }
        if let Some(path) = build_node_path(node, w, h)? {
            let open_shape = !all_subpaths_closed(&path);
            return Ok(Some(StrokeGeometry::Centerline {
                path,
                open_shape,
                weight: stroke.weight,
                thin: None,
            }));
        }
        if !vd.baked_stroke_paths.is_empty() {
            let default_rule = resolve_fill_rule(node);
            let mut outlines = Vec::with_capacity(vd.baked_stroke_paths.len());
            for (i, cmd) in vd.baked_stroke_paths.iter().enumerate() {
                let rule = vd
                    .baked_stroke_windings
                    .get(i)
                    .map_or(default_rule, |s| fill_rule_from_str(s));
                if let Some(p) = build_vector_path(std::slice::from_ref(cmd))
                    .and_then(|p| scale_vector_path_for_node(node, p, w, h))
                {
                    outlines.push((p, rule));
                }
            }
            if !outlines.is_empty() {
                return Ok(Some(StrokeGeometry::BakedOutlines {
                    outlines,
                    fill_path: None,
                }));
            }
        }
        return Ok(None);
    }
    let Some(path) = build_node_path(node, w, h)? else {
        return Ok(None);
    };
    Ok(Some(StrokeGeometry::Centerline {
        path,
        open_shape: node.kind == NodeKind::Line,
        weight: stroke.weight,
        thin: None,
    }))
}

#[cfg(test)]
#[path = "vector_outline_tests.rs"]
mod tests;
