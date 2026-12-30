//! Which part of a small rectangle a layer covers.

use crate::ir::Transform2D;
use crate::layout::{invert_transform2d, transform_point_2d, transformed_rect_aabb};

/// Left, top, right, bottom.
pub(super) type Edges = [f32; 4];

/// Rounding of a straight edge, in units.
const EDGE_SLACK: f32 = 0.05;
/// A corner arc may cut this much of a rectangle, less than the side bearing of a letter.
const ARC_SLACK: f32 = 0.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Coverage {
    None,
    Partial,
    Full,
}

pub(super) fn intersect(a: Edges, b: Edges) -> Edges {
    [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ]
}

pub(super) fn is_disjoint(a: Edges, b: Edges) -> bool {
    let [left, top, right, bottom] = intersect(a, b);
    right - left <= EDGE_SLACK || bottom - top <= EDGE_SLACK
}

pub(super) fn world_edges(world: Transform2D, [left, top, right, bottom]: Edges) -> Edges {
    let (x0, y0, x1, y1) = transformed_rect_aabb(world, left, top, right, bottom);
    [x0, y0, x1, y1]
}

/// Whether the sides of a box stay along the axes.
pub(super) fn is_upright(t: Transform2D) -> bool {
    let is_zero = |v: f32| v.abs() < 1e-4;
    (is_zero(t.m01) && is_zero(t.m10)) || (is_zero(t.m00) && is_zero(t.m11))
}

#[derive(Debug, Clone, Copy)]
enum Outline {
    /// Corner radii in the order TL, TR, BR, BL.
    Rounded([f32; 4]),
    Ellipse,
}

/// A rounded rectangle or an ellipse, turned in any way.
#[derive(Debug, Clone, Copy)]
pub(super) struct Convex {
    to_local: Transform2D,
    local: Edges,
    outline: Outline,
    bounds: Edges,
}

impl Convex {
    /// `None` for a collapsed box, which paints nothing.
    pub(super) fn rounded(world: Transform2D, local: Edges, radii: [f32; 4]) -> Option<Self> {
        Self::new(world, local, Outline::Rounded(radii))
    }

    pub(super) fn ellipse(world: Transform2D, local: Edges) -> Option<Self> {
        Self::new(world, local, Outline::Ellipse)
    }

    fn new(world: Transform2D, local: Edges, outline: Outline) -> Option<Self> {
        let is_open = local[2] > local[0] && local[3] > local[1];
        Some(Self {
            to_local: invert_transform2d(world).filter(|_| is_open)?,
            local,
            outline,
            bounds: world_edges(world, local),
        })
    }

    fn contains(&self, x: f32, y: f32) -> bool {
        let [left, top, right, bottom] = self.local;
        if x < left - EDGE_SLACK
            || x > right + EDGE_SLACK
            || y < top - EDGE_SLACK
            || y > bottom + EDGE_SLACK
        {
            return false;
        }
        match self.outline {
            Outline::Ellipse => {
                let (rx, ry) = ((right - left) * 0.5, (bottom - top) * 0.5);
                let (dx, dy) = (x - left - rx, y - top - ry);
                (dx / (rx + ARC_SLACK)).hypot(dy / (ry + ARC_SLACK)) <= 1.0
            }
            Outline::Rounded(radii) => {
                let is_left = x < (left + right) * 0.5;
                let is_top = y < (top + bottom) * 0.5;
                let r = match (is_left, is_top) {
                    (true, true) => radii[0],
                    (false, true) => radii[1],
                    (false, false) => radii[2],
                    (true, false) => radii[3],
                };
                let dx = r - if is_left { x - left } else { right - x };
                let dy = r - if is_top { y - top } else { bottom - y };
                dx <= 0.0 || dy <= 0.0 || dx.hypot(dy) <= r + ARC_SLACK
            }
        }
    }

    fn coverage(&self, cell: Edges) -> Coverage {
        if is_disjoint(self.bounds, cell) {
            return Coverage::None;
        }
        let [left, top, right, bottom] = cell;
        let corners = [(left, top), (right, top), (right, bottom), (left, bottom)]
            .map(|(x, y)| transform_point_2d(self.to_local, x, y));
        if corners.iter().all(|&(x, y)| self.contains(x, y)) {
            return Coverage::Full;
        }
        if is_disjoint(world_edges(self.to_local, cell), self.local) {
            return Coverage::None;
        }
        Coverage::Partial
    }
}

#[derive(Debug, Clone)]
pub(super) enum Shape {
    /// Nothing limits it.
    Everywhere,
    Convex(Convex),
    /// Something within these edges, such as glyphs or a vector path.
    Vague(Edges),
    /// Something within these edges that leaves the middle open, such as a stroke.
    Ring {
        outer: Edges,
        open: Option<Convex>,
    },
}

impl Shape {
    pub(super) fn coverage(&self, cell: Edges) -> Coverage {
        let vague = |edges: Edges| {
            if is_disjoint(edges, cell) {
                Coverage::None
            } else {
                Coverage::Partial
            }
        };
        match self {
            Self::Everywhere => Coverage::Full,
            Self::Convex(convex) => convex.coverage(cell),
            Self::Vague(edges) => vague(*edges),
            Self::Ring { outer, open } => {
                if open.is_some_and(|open| open.coverage(cell) == Coverage::Full) {
                    Coverage::None
                } else {
                    vague(*outer)
                }
            }
        }
    }

    /// The rectangles whose sides may part one colour from another.
    pub(super) fn cuts(&self) -> [Option<Edges>; 2] {
        match self {
            Self::Everywhere => [None, None],
            Self::Convex(convex) => [Some(convex.bounds), None],
            Self::Vague(edges) => [Some(*edges), None],
            Self::Ring { outer, open } => [Some(*outer), open.map(|open| open.bounds)],
        }
    }

    pub(super) fn bounds(&self) -> Option<Edges> {
        self.cuts()[0]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT_ORIGIN: Transform2D = Transform2D {
        m00: 1.0,
        m01: 0.0,
        m02: 0.0,
        m10: 0.0,
        m11: 1.0,
        m12: 0.0,
    };
    const BOX: Edges = [0.0, 0.0, 100.0, 40.0];

    fn coverage(convex: Option<Convex>, cell: Edges) -> Coverage {
        convex.expect("an open box").coverage(cell)
    }

    #[test]
    fn a_round_corner_covers_only_what_lies_inside_its_arc() {
        let pill = || Convex::rounded(AT_ORIGIN, BOX, [20.0; 4]);
        assert_eq!(coverage(pill(), [12.0, 10.0, 88.0, 30.0]), Coverage::Full);
        assert_eq!(coverage(pill(), [0.0, 0.0, 50.0, 20.0]), Coverage::Partial);
        assert_eq!(coverage(pill(), [100.0, 0.0, 120.0, 20.0]), Coverage::None);
        let ellipse = Convex::ellipse(AT_ORIGIN, BOX);
        assert_eq!(coverage(ellipse, [30.0, 10.0, 70.0, 30.0]), Coverage::Full);
        assert_eq!(coverage(ellipse, BOX), Coverage::Partial);
    }

    #[test]
    fn a_turned_box_leaves_the_corners_of_its_bounds_open() {
        let half = std::f32::consts::FRAC_1_SQRT_2;
        let turned = Transform2D {
            m00: half,
            m01: -half,
            m10: half,
            m11: half,
            ..AT_ORIGIN
        };
        let square = Convex::rounded(turned, [0.0, 0.0, 100.0, 100.0], [0.0; 4]);
        assert_eq!(coverage(square, [-5.0, 60.0, 5.0, 80.0]), Coverage::Full);
        assert_eq!(
            coverage(square, [-20.0, 10.0, 20.0, 50.0]),
            Coverage::Partial
        );
        assert_eq!(coverage(square, [50.0, 0.0, 60.0, 10.0]), Coverage::None);
    }

    #[test]
    fn a_ring_is_open_in_the_middle() {
        let open = Convex::rounded(AT_ORIGIN, [4.0, 4.0, 96.0, 36.0], [0.0; 4]);
        let ring = Shape::Ring { outer: BOX, open };
        assert_eq!(ring.coverage([10.0, 10.0, 90.0, 30.0]), Coverage::None);
        assert_eq!(ring.coverage([0.0, 10.0, 90.0, 30.0]), Coverage::Partial);
    }
}
