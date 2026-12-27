//! The outline around the result of a Boolean operation, which its strokes follow.
use std::collections::BTreeMap;
use std::ops::Range;

use kurbo::{
    BezPath, Line, ParamCurve, ParamCurveDeriv, ParamCurveNearest, PathSeg, Point, Rect,
    Shape as _, Vec2,
};
use tiny_skia::{Path, PathBuilder};

use crate::ir::BooleanOp;

/// Points closer than this are one vertex.
const WELD: f64 = 1e-4;
/// How far from an edge its two sides are probed.
const PROBE: f64 = 4e-4;
/// Curves are met as their chords once they differ by less, and then refined.
const FLAT: f64 = 1e-3;
/// The probes cost the square of the edges.
const MAX_EDGES: usize = 8192;

/// A Boolean expression in one space.
#[derive(Debug, Clone)]
pub(crate) enum BooleanShape {
    Leaf {
        outline: BezPath,
        even_odd: bool,
    },
    Combine {
        op: BooleanOp,
        parts: Vec<BooleanShape>,
    },
}

impl BooleanShape {
    /// An explicitly empty shape covering no points.
    pub(crate) fn empty() -> Self {
        Self::Leaf {
            outline: BezPath::new(),
            even_odd: false,
        }
    }

    /// Every subpath of a leaf counts as closed, like a filled one.
    pub(crate) fn leaf(path: &Path, to_space: kurbo::Affine, even_odd: bool) -> Self {
        use tiny_skia::PathSegment as S;
        let of = |p: tiny_skia::Point| to_space * Point::new(f64::from(p.x), f64::from(p.y));
        let (mut outline, mut is_open) = (BezPath::new(), false);
        for segment in path.segments() {
            if is_open && matches!(segment, S::MoveTo(_)) {
                outline.close_path();
            }
            is_open = !matches!(segment, S::Close);
            match segment {
                S::MoveTo(p) => outline.move_to(of(p)),
                S::LineTo(p) => outline.line_to(of(p)),
                S::QuadTo(a, p) => outline.quad_to(of(a), of(p)),
                S::CubicTo(a, b, p) => outline.curve_to(of(a), of(b), of(p)),
                S::Close => outline.close_path(),
            }
        }
        if is_open {
            outline.close_path();
        }
        Self::Leaf { outline, even_odd }
    }

    fn contains(&self, at: Point) -> bool {
        match self {
            Self::Leaf { outline, even_odd } => {
                let winding = outline.winding(at);
                if *even_odd {
                    winding % 2 != 0
                } else {
                    winding != 0
                }
            }
            Self::Combine { op, parts } => {
                let mut inside = parts.iter().map(|part| part.contains(at));
                match op {
                    BooleanOp::Union => inside.any(|is_in| is_in),
                    BooleanOp::Intersect => !parts.is_empty() && inside.all(|is_in| is_in),
                    BooleanOp::Exclude => inside.filter(|is_in| *is_in).count() % 2 == 1,
                    BooleanOp::Subtract => {
                        inside.next().unwrap_or(false) && !inside.any(|is_in| is_in)
                    }
                }
            }
        }
    }

    fn push_edges(&self, out: &mut Vec<Edge>) {
        match self {
            Self::Leaf { outline, .. } => {
                let edges = outline.segments().map(|segment| Edge {
                    segment,
                    bounds: segment.bounding_box(),
                    cuts: vec![0.0, 1.0],
                });
                out.extend(
                    edges.filter(|edge| edge.bounds.width().max(edge.bounds.height()) > WELD),
                );
            }
            Self::Combine { parts, .. } => parts.iter().for_each(|part| part.push_edges(out)),
        }
    }
}

struct Edge {
    segment: PathSeg,
    bounds: Rect,
    /// Parameters where another edge meets this one.
    cuts: Vec<f64>,
}

/// A part of an edge with the result on one side only, which lies to the right of its direction.
struct Piece {
    edge: usize,
    from: f64,
    to: f64,
    start: usize,
    end: usize,
}

fn overlap(a: Rect, b: Rect) -> bool {
    a.x0 <= b.x1 + WELD && b.x0 <= a.x1 + WELD && a.y0 <= b.y1 + WELD && b.y0 <= a.y1 + WELD
}

fn speed_at(segment: PathSeg, t: f64) -> Vec2 {
    match segment {
        PathSeg::Line(line) => line.p1 - line.p0,
        PathSeg::Quad(quad) => quad.deriv().eval(t).to_vec2(),
        PathSeg::Cubic(cubic) => cubic.deriv().eval(t).to_vec2(),
    }
}

fn is_flat(segment: PathSeg) -> bool {
    let line = Line::new(segment.start(), segment.end());
    let near = |p: Point| line.nearest(p, 1e-9).distance_sq < FLAT * FLAT;
    match segment {
        PathSeg::Line(_) => true,
        PathSeg::Quad(quad) => near(quad.p1),
        PathSeg::Cubic(cubic) => near(cubic.p1) && near(cubic.p2),
    }
}

/// Where the lines through two chords meet, as parameters of both; `None` for parallel ones.
fn chords_meet(a: PathSeg, b: PathSeg) -> Option<[f64; 2]> {
    let (along_a, along_b) = (a.end() - a.start(), b.end() - b.start());
    let (between, cross) = (b.start() - a.start(), along_a.cross(along_b));
    let is_parallel = cross.abs() <= 1e-9 * along_a.hypot() * along_b.hypot();
    (!is_parallel).then(|| {
        [
            between.cross(along_b) / cross,
            between.cross(along_a) / cross,
        ]
    })
}

fn meet(
    [a, b]: [PathSeg; 2],
    [on_a, on_b]: [Range<f64>; 2],
    depth: usize,
    out: &mut Vec<[f64; 2]>,
) {
    let (part_a, part_b) = (a.subsegment(on_a.clone()), b.subsegment(on_b.clone()));
    if !overlap(part_a.bounding_box(), part_b.bounding_box()) {
        return;
    }
    let (flat_a, flat_b) = (is_flat(part_a), is_flat(part_b));
    if (flat_a && flat_b) || depth == 0 {
        let guess =
            chords_meet(part_a, part_b).filter(|at| at.iter().all(|t| (-0.1..=1.1).contains(t)));
        let refined = guess.and_then(|[t, u]| {
            let at = |range: &Range<f64>, t: f64| range.start + (range.end - range.start) * t;
            refine([a, b], [at(&on_a, t), at(&on_b, u)])
        });
        out.extend(refined);
        return;
    }
    let halves = |range: Range<f64>, is_whole: bool| {
        let mid = (range.start + range.end) * 0.5;
        if is_whole {
            vec![range]
        } else {
            vec![range.start..mid, mid..range.end]
        }
    };
    for half_a in halves(on_a, flat_a) {
        for half_b in halves(on_b.clone(), flat_b) {
            meet([a, b], [half_a.clone(), half_b], depth - 1, out);
        }
    }
}

/// Newton's steps to the point that both curves share.
fn refine([a, b]: [PathSeg; 2], [mut t, mut u]: [f64; 2]) -> Option<[f64; 2]> {
    for _ in 0..8 {
        let apart = b.eval(u) - a.eval(t);
        let (along_a, along_b) = (speed_at(a, t), speed_at(b, u));
        let cross = along_a.cross(along_b);
        if cross.abs() < 1e-12 {
            break;
        }
        t = (t + apart.cross(along_b) / cross).clamp(0.0, 1.0);
        u = (u + apart.cross(along_a) / cross).clamp(0.0, 1.0);
    }
    (a.eval(t).distance(b.eval(u)) < WELD * 0.1).then_some([t, u])
}

/// Cuts both edges where they cross, touch at an end or start to run along each other.
fn cut_pair(edges: &mut [Edge], i: usize, j: usize) {
    let (a, b) = (edges[i].segment, edges[j].segment);
    let mut found = Vec::new();
    meet([a, b], [0.0..1.0, 0.0..1.0], 40, &mut found);
    for [t, u] in found {
        edges[i].cuts.push(t);
        edges[j].cuts.push(u);
    }
    for (this, other) in [(i, j), (j, i)] {
        let segment = edges[this].segment;
        for end in [edges[other].segment.start(), edges[other].segment.end()] {
            let near = segment.nearest(end, 1e-9);
            if near.distance_sq < WELD * WELD {
                edges[this].cuts.push(near.t);
            }
        }
    }
}

/// Numbers for points, the same for those that weld.
#[derive(Default)]
struct Vertices {
    cells: BTreeMap<[i64; 2], Vec<usize>>,
    points: Vec<Point>,
}

impl Vertices {
    fn number(&mut self, p: Point) -> usize {
        let cell = [p.x, p.y].map(|v| (v / (2.0 * WELD)).floor() as i64);
        for x in cell[0] - 1..=cell[0] + 1 {
            for y in cell[1] - 1..=cell[1] + 1 {
                let near = self.cells.get(&[x, y]).into_iter().flatten();
                let near = near
                    .copied()
                    .find(|&i| self.points[i].distance(p) < 2.0 * WELD);
                if let Some(found) = near {
                    return found;
                }
            }
        }
        self.points.push(p);
        self.cells
            .entry(cell)
            .or_default()
            .push(self.points.len() - 1);
        self.points.len() - 1
    }
}

/// The closed outline of what `shape` covers, `None` when that is nothing, or why it was not found.
pub(crate) fn outline_of(shape: &BooleanShape) -> Result<Option<BezPath>, &'static str> {
    let mut edges = Vec::new();
    shape.push_edges(&mut edges);
    if edges.len() > MAX_EDGES {
        return Err("its parts have too many sides");
    }
    if edges.iter().any(|edge| !edge.bounds.is_finite()) {
        return Err("a part has no finite outline");
    }
    edges.sort_by(|a, b| a.bounds.x0.total_cmp(&b.bounds.x0));
    for i in 0..edges.len() {
        for j in i + 1..edges.len() {
            if edges[j].bounds.x0 > edges[i].bounds.x1 + WELD {
                break;
            }
            if overlap(edges[i].bounds, edges[j].bounds) {
                cut_pair(&mut edges, i, j);
            }
        }
    }
    let pieces = pieces_of(shape, &mut edges);
    chain(&edges, &pieces)
}

fn pieces_of(shape: &BooleanShape, edges: &mut [Edge]) -> Vec<Piece> {
    let (mut vertices, mut pieces) = (Vertices::default(), Vec::new());
    // Parts that lie on each other are kept once.
    let mut seen: BTreeMap<[usize; 2], Vec<Point>> = BTreeMap::new();
    for (i, edge) in edges.iter_mut().enumerate() {
        edge.cuts.sort_by(f64::total_cmp);
        let mut from = 0.0;
        let mut start = vertices.number(edge.segment.start());
        for &to in &edge.cuts[1..] {
            let end = vertices.number(edge.segment.eval(to));
            let part = edge.segment.subsegment(from..to);
            let mid = part.eval(0.5);
            if start == end && mid.distance(part.start()) < 4.0 * WELD {
                continue;
            }
            let along = speed_at(part, 0.5).normalize();
            let side = Vec2::new(-along.y, along.x) * PROBE;
            let [right, left] = [mid + side, mid - side].map(|at| shape.contains(at));
            if right != left {
                let mids = seen.entry([start.min(end), start.max(end)]).or_default();
                if mids.iter().all(|other| other.distance(mid) > 4.0 * WELD) {
                    mids.push(mid);
                    let piece = Piece {
                        edge: i,
                        from,
                        to,
                        start,
                        end,
                    };
                    pieces.push(if right { piece } else { turned(piece) });
                }
            }
            (from, start) = (to, end);
        }
    }
    pieces
}

/// The same piece the other way, which its parameters then run back.
fn turned(piece: Piece) -> Piece {
    Piece {
        edge: piece.edge,
        from: piece.to,
        to: piece.from,
        start: piece.end,
        end: piece.start,
    }
}

fn part_of(edges: &[Edge], piece: &Piece) -> PathSeg {
    let segment = edges[piece.edge].segment;
    if piece.from <= piece.to {
        segment.subsegment(piece.from..piece.to)
    } else {
        segment.subsegment(piece.to..piece.from).reverse()
    }
}

/// Joins the pieces to closed rings; where areas touch at a point, each ring stays on its own area.
fn chain(edges: &[Edge], pieces: &[Piece]) -> Result<Option<BezPath>, &'static str> {
    let mut leaving: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, piece) in pieces.iter().enumerate() {
        leaving.entry(piece.start).or_default().push(i);
    }
    let mut out = BezPath::new();
    let mut is_used = vec![false; pieces.len()];
    for first in 0..pieces.len() {
        if is_used[first] {
            continue;
        }
        let (mut ring, mut at) = (Vec::new(), first);
        loop {
            is_used[at] = true;
            ring.push(at);
            if pieces[at].end == pieces[first].start {
                break;
            }
            let back = -speed_at(part_of(edges, &pieces[at]), 1.0);
            // The area lies to the right, so the sharpest turn to the right stays on it.
            let turn = |&i: &usize| {
                let ahead = speed_at(part_of(edges, &pieces[i]), 0.0);
                let angle = back.cross(ahead).atan2(back.dot(ahead));
                -angle.rem_euclid(std::f64::consts::TAU)
            };
            let ways = leaving.get(&pieces[at].end).into_iter().flatten().copied();
            let next = ways
                .filter(|&i| !is_used[i])
                .max_by(|a, b| turn(a).total_cmp(&turn(b)));
            at = next.ok_or("its sides do not close")?;
        }
        push_ring(edges, pieces, &ring, &mut out);
    }
    Ok((!out.is_empty()).then_some(out))
}

/// Adds a ring in which the cuts of an edge that led to nothing are gone.
fn push_ring(edges: &[Edge], pieces: &[Piece], ring: &[usize], out: &mut BezPath) {
    let goes_on = |a: &Piece, b: &Piece| {
        a.edge == b.edge && a.to == b.from && (a.from < a.to) == (b.from < b.to)
    };
    let mut merged: Vec<Piece> = Vec::new();
    for &i in ring {
        let piece = &pieces[i];
        match merged.last_mut() {
            Some(last) if goes_on(last, piece) => (last.to, last.end) = (piece.to, piece.end),
            _ => merged.push(Piece { ..*piece }),
        }
    }
    if merged.len() > 1 && goes_on(&merged[merged.len() - 1], &merged[0]) {
        let last = merged.remove(merged.len() - 1);
        (merged[0].from, merged[0].start) = (last.from, last.start);
    }
    for (i, piece) in merged.iter().enumerate() {
        let part = part_of(edges, piece);
        if i == 0 {
            out.move_to(part.start());
        }
        match part {
            // The last line is the one that closes the ring.
            PathSeg::Line(_) if i + 1 == merged.len() => {}
            PathSeg::Line(line) => out.line_to(line.p1),
            PathSeg::Quad(quad) => out.quad_to(quad.p1, quad.p2),
            PathSeg::Cubic(cubic) => out.curve_to(cubic.p1, cubic.p2, cubic.p3),
        }
    }
    out.close_path();
}

/// `outline` moved by `to_space`, for the renderer.
pub(crate) fn skia_path(outline: &BezPath, to_space: kurbo::Affine) -> Option<Path> {
    let mut pb = PathBuilder::new();
    let of = |p: Point| {
        let p = to_space * p;
        (p.x as f32, p.y as f32)
    };
    for element in outline.elements() {
        match *element {
            kurbo::PathEl::MoveTo(p) => pb.move_to(of(p).0, of(p).1),
            kurbo::PathEl::LineTo(p) => pb.line_to(of(p).0, of(p).1),
            kurbo::PathEl::QuadTo(a, p) => pb.quad_to(of(a).0, of(a).1, of(p).0, of(p).1),
            kurbo::PathEl::CurveTo(a, b, p) => {
                let ((ax, ay), (bx, by), (x, y)) = (of(a), of(b), of(p));
                pb.cubic_to(ax, ay, bx, by, x, y);
            }
            kurbo::PathEl::ClosePath => pb.close(),
        }
    }
    pb.finish()
}

#[cfg(test)]
#[path = "boolean_outline_tests.rs"]
mod tests;
