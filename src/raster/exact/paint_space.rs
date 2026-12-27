//! Where a paint lies on the canvas, measured from a grid point so that f32 is exact and every frame gets the same bits.

use kurbo::{Affine, Point, Vec2};

use super::curve::UNITS_PER_TEXEL;

/// Steps of the grid to which a card snaps the corners of a shape.
const STEPS_PER_TEXEL: f64 = UNITS_PER_TEXEL as f64;

/// Off-diagonal terms below this count as an unrotated node, as in the measured rule of gradients.
const UNROTATED_BELOW: f64 = 1e-9;

/// The smallest node side the renderers divide by.
const MIN_NODE_SIDE: f32 = 1e-4;

/// Farthest [`PaintSpace::corner`], so that f32 holds it relative to any frame of a canvas of 32,768 texels.
const MAX_CORNER: f64 = 32_768.0 * STEPS_PER_TEXEL;

/// Bound of [`NodeBox::upright_units`], which leaves room to multiply them in i128.
const MAX_UNITS: f64 = (1_u64 << 40) as f64;

/// An affine from canvas texels to a paint: gradient space, or an image of size 1.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PaintSpace {
    /// The point that `rows` measure from, in 1/[`UNITS_PER_TEXEL`] texel: the corner of the node on that grid.
    pub corner: [i32; 2],
    /// Factors of x and y in texels from the corner, and an offset.
    pub rows: [[f32; 3]; 2],
}

impl PaintSpace {
    /// The same space for texels that are counted from `origin`.
    pub fn seen_from(self, origin: [i32; 2]) -> Self {
        let steps = origin.map(|texel| texel.saturating_mul(UNITS_PER_TEXEL));
        let corner = [0, 1].map(|axis: usize| self.corner[axis].saturating_sub(steps[axis]));
        Self { corner, ..self }
    }

    pub fn is_finite(&self) -> bool {
        self.rows
            .iter()
            .flatten()
            .all(|constant| constant.is_finite())
    }

    /// The paint at a point in texels, with the f32 steps of a shader.
    pub fn at(&self, point: [f32; 2]) -> [f32; 2] {
        let [dx, dy] = [0, 1].map(|axis: usize| {
            let steps = point[axis] * STEPS_PER_TEXEL as f32 - self.corner[axis] as f32;
            steps * (1.0 / STEPS_PER_TEXEL) as f32
        });
        self.rows.map(|[x, y, offset]| (x * dx + y * dy) + offset)
    }
}

/// The unit box of a node on the canvas: its corner, and its sides from there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NodeBox {
    corner: Point,
    across: Vec2,
    down: Vec2,
}

impl NodeBox {
    pub fn new(node_to_canvas: Affine, node_size: [f32; 2]) -> Self {
        let [a, b, c, d, x, y] = node_to_canvas.as_coeffs();
        let [width, height] = node_size.map(|side| f64::from(side.max(MIN_NODE_SIDE)));
        Self {
            corner: Point::new(x, y),
            across: Vec2::new(a * width, b * width),
            down: Vec2::new(c * height, d * height),
        }
    }

    /// The box with its corners where a card draws them.
    ///
    /// The fourth corner of a turned node may lie a step beside the parallelogram of the others, and Figma leaves it out:
    /// vesuvite 4:219 is right with these three alone, on both sides of the diagonal.
    pub fn snapped(node_to_canvas: Affine, node_size: [f32; 2]) -> Self {
        let [_, skew_y, skew_x, _, x, y] = node_to_canvas.as_coeffs();
        if skew_x.abs() + skew_y.abs() >= UNROTATED_BELOW {
            return Self::on_pixels(node_to_canvas, node_size, 1);
        }
        let exact = Self::new(node_to_canvas, node_size);
        Self {
            corner: Point::new(snap(x), snap(y)),
            across: Vec2::new(snapped_side(x, exact.across.x), 0.0),
            down: Vec2::new(0.0, snapped_side(y, exact.down.y)),
        }
    }

    /// The box of a filtered image, whose pass has the size of the output: its corners lie on 1/256 of an output pixel of so many texels, those of a turned box too.
    pub fn on_pixels(node_to_canvas: Affine, node_size: [f32; 2], texels_per_px: u8) -> Self {
        let Self {
            corner,
            across,
            down,
        } = Self::new(node_to_canvas, node_size);
        let per_px = f64::from(texels_per_px);
        let snap = |v: f64| snap(v / per_px) * per_px;
        let side = |side: Vec2| {
            let end = corner + side;
            let snapped = Vec2::new(snap(end.x) - snap(corner.x), snap(end.y) - snap(corner.y));
            if snapped == Vec2::ZERO { side } else { snapped }
        };
        Self {
            corner: Point::new(snap(corner.x), snap(corner.y)),
            across: side(across),
            down: side(down),
        }
    }

    /// Where the points of a node with this size lie if its corners are those of the box.
    pub fn node_to_canvas(&self, node_size: [f32; 2]) -> Affine {
        let [width, height] = node_size.map(|side| f64::from(side.max(MIN_NODE_SIDE)));
        let (across, down) = (self.across / width, self.down / height);
        Affine::new([
            across.x,
            across.y,
            down.x,
            down.y,
            self.corner.x,
            self.corner.y,
        ])
    }

    /// Corner and signed side per axis in 1/[`UNITS_PER_TEXEL`] texel, if the box is upright and snapped to that grid.
    pub(super) fn upright_units(&self) -> Option<[[i64; 2]; 2]> {
        if self.across.y != 0.0 || self.down.x != 0.0 {
            return None;
        }
        let units = |[corner, side]: [f64; 2]| {
            let steps = [corner, side].map(|v| v * STEPS_PER_TEXEL);
            let whole = steps
                .iter()
                .all(|v| v.fract() == 0.0 && v.abs() < MAX_UNITS);
            (whole && side != 0.0).then(|| steps.map(|v| v as i64))
        };
        Some([
            units([self.corner.x, self.across.x])?,
            units([self.corner.y, self.down.y])?,
        ])
    }

    /// The upper left and the lower right corner in 1/[`UNITS_PER_TEXEL`] texel, like [`Self::upright_units`].
    pub(in crate::raster::exact) fn upright_corners(&self) -> Option<[[i32; 2]; 2]> {
        let axes = self.upright_units()?;
        let clamped = |v: i64| v.clamp(i32::MIN.into(), i32::MAX.into()) as i32;
        let first = axes.map(|[corner, side]| clamped(corner.min(corner + side)));
        let last = axes.map(|[corner, side]| clamped(corner.max(corner + side)));
        Some([first, last])
    }

    /// Composes the box with `paint`, which maps it to the paint; not finite for a box without area.
    pub fn paint_space(&self, paint: Affine) -> PaintSpace {
        let determinant = self.across.cross(self.down);
        let to_unit = |v: Vec2| {
            Vec2::new(
                v.cross(self.down) / determinant,
                self.across.cross(v) / determinant,
            )
        };
        let corner = [self.corner.x, self.corner.y]
            .map(|v| (v * STEPS_PER_TEXEL).round().clamp(-MAX_CORNER, MAX_CORNER));
        let from_corner = Point::new(corner[0], corner[1]).to_vec2() / STEPS_PER_TEXEL;
        let start = to_unit(from_corner - self.corner.to_vec2());
        let (x, y) = (to_unit(Vec2::new(1.0, 0.0)), to_unit(Vec2::new(0.0, 1.0)));
        let [a, b, c, d, e, f] = paint.as_coeffs();
        let row = |[u, v, offset]: [f64; 3]| {
            [
                u * x.x + v * x.y,
                u * y.x + v * y.y,
                (u * start.x + v * start.y) + offset,
            ]
            .map(|constant| constant as f32)
        };
        PaintSpace {
            corner: corner.map(|steps| steps as i32),
            rows: [row([a, c, e]), row([b, d, f])],
        }
    }
}

/// To the grid of a card, halves to the even step like the points of an outline.
///
/// Behind a glass every corner of an image may be such a half: sds 227:20283, 319:33056 and 227:20344.
fn snap(coordinate: f64) -> f64 {
    (coordinate * STEPS_PER_TEXEL).round_ties_even() / STEPS_PER_TEXEL
}

/// A side between snapped ends; one that would vanish, such as the height of a line, stays as it is.
fn snapped_side(start: f64, side: f64) -> f64 {
    let snapped = snap(start + side) - snap(start);
    if snapped == 0.0 { side } else { snapped }
}

#[cfg(test)]
mod tests;
