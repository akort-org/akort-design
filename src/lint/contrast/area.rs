//! The part of a text that shows, as a convex polygon on the page.

use crate::ir::Transform2D;
use crate::layout::transform_point_2d;

use super::shape::{Convex, EDGE_SLACK, Edges, Shape};

pub(super) type Point = (f32, f32);

#[derive(Debug, Clone)]
pub(super) struct Area {
    points: Vec<Point>,
    bounds: Edges,
}

fn corners([left, top, right, bottom]: Edges) -> [Point; 4] {
    [(left, top), (right, top), (right, bottom), (left, bottom)]
}

/// Twice the area, positive if the points turn like the corners of [`corners`].
fn doubled_area(points: &[Point]) -> f32 {
    let Some(&origin) = points.first() else {
        return 0.0;
    };
    let from_origin = |(x, y): Point| (x - origin.0, y - origin.1);
    let sides = points.windows(2).map(|side| {
        let (a, b) = (from_origin(side[0]), from_origin(side[1]));
        a.0 * b.1 - a.1 * b.0
    });
    sides.sum()
}

impl Area {
    /// The box `local` of a layer placed by `world`; `None` for a collapsed one.
    pub(super) fn of_box(world: Transform2D, local: Edges) -> Option<Self> {
        let place = |(x, y)| transform_point_2d(world, x, y);
        Self::new(corners(local).map(place).to_vec())
    }

    /// `None` if nothing thicker than rounding is left.
    fn new(points: Vec<Point>) -> Option<Self> {
        let mut bounds = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for &(x, y) in &points {
            bounds = [
                bounds[0].min(x),
                bounds[1].min(y),
                bounds[2].max(x),
                bounds[3].max(y),
            ];
        }
        let (w, h) = (bounds[2] - bounds[0], bounds[3] - bounds[1]);
        let is_open = doubled_area(&points).abs() * 0.5 > EDGE_SLACK * w.max(h);
        (w > EDGE_SLACK && h > EDGE_SLACK && is_open).then_some(Self { points, bounds })
    }

    pub(super) const fn bounds(&self) -> Edges {
        self.bounds
    }

    pub(super) fn points(&self) -> &[Point] {
        &self.points
    }

    /// What lies within a convex outline, by cutting along each of its sides.
    fn within(&self, outline: &[Point]) -> Option<Self> {
        let turn = doubled_area(outline).signum();
        let mut points = self.points.clone();
        for (at, &from) in outline.iter().enumerate() {
            let to = outline[(at + 1) % outline.len()];
            // Positive on the inner side.
            let side = |(x, y): Point| {
                turn * ((to.0 - from.0) * (y - from.1) - (to.1 - from.1) * (x - from.0))
            };
            let mut kept = Vec::with_capacity(points.len() + 1);
            for (at, &a) in points.iter().enumerate() {
                let b = points[(at + 1) % points.len()];
                let (from_a, from_b) = (side(a), side(b));
                if from_a >= 0.0 {
                    kept.push(a);
                }
                if (from_a > 0.0 && from_b < 0.0) || (from_a < 0.0 && from_b > 0.0) {
                    let part = from_a / (from_a - from_b);
                    kept.push((a.0 + (b.0 - a.0) * part, a.1 + (b.1 - a.1) * part));
                }
            }
            points = kept;
        }
        Self::new(points)
    }

    pub(super) fn within_edges(&self, edges: Edges) -> Option<Self> {
        self.within(&corners(edges))
    }

    pub(super) fn within_convex(&self, convex: &Convex) -> Option<Self> {
        self.within(&convex.points())
    }

    /// What a clip or a mask leaves; of one without a plain outline only the bounds are known.
    pub(super) fn within_shape(&self, shape: &Shape) -> Option<Self> {
        match shape {
            Shape::Everywhere => Some(self.clone()),
            Shape::Convex(convex) => self.within_convex(convex),
            Shape::Vague(edges) | Shape::Ring { outer: edges, .. } => self.within_edges(*edges),
        }
    }
}
