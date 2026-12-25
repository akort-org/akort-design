//! Places node-local points on the whole canvas in f64, and only then in the frame that is drawn.

use kurbo::{Affine, Point, Vec2};
use tiny_skia::Transform;

use crate::error::DesignResult;
use crate::ir::Transform2D;
use crate::raster::display_list::{PathData, RoundedOutline};
use crate::raster::effects::UPRIGHT_SLACK;
use crate::raster::exact::curve::{
    GridPoint, RectUse, RoundedRect, Segment, TILE_TEXELS, UNITS_PER_TEXEL, nearest_unit,
};
use crate::raster::transforms::transform2d_to_affine;

/// Node-local units to canvas texels; rounding comes before the whole-texel shift into the frame, so every frame gets the same shapes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasTransform {
    to_canvas: Affine,
    /// First texel of the frame on the canvas.
    origin: [i32; 2],
    page: Option<PageStart>,
}

/// Texels from the origin of the page to the canvas; Figma keeps the middle of every tile in f32.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PageStart([f64; 2]);

impl PageStart {
    /// How far f32 moves the picture of the tile that a texel is in.
    fn shift(self, axis: usize, texel: f64) -> f64 {
        let middle = ((texel / TILE_TEXELS).floor() + 0.5) * TILE_TEXELS + self.0[axis];
        middle - f64::from(middle as f32)
    }
}

impl CanvasTransform {
    pub fn new(viewport: Transform2D, scene: Transform2D, origin: [i32; 2]) -> Self {
        Self {
            to_canvas: transform2d_to_affine(viewport) * transform2d_to_affine(scene),
            origin,
            page: None,
        }
    }

    /// For a scene that has its origin at `scene` on the page; `None` for a picture of its own.
    pub fn on_page(self, viewport: Transform2D, scene: Option<[f32; 2]>) -> Self {
        let axes = [(viewport.m00, viewport.m02), (viewport.m11, viewport.m12)];
        let start = |scene: [f32; 2]| {
            [0, 1].map(|axis: usize| {
                let (scale, shift) = axes[axis];
                f64::from(scene[axis]) * f64::from(scale) - f64::from(shift)
            })
        };
        let page = scene.map(start).map(PageStart);
        Self { page, ..self }
    }

    pub fn to_canvas(&self) -> Affine {
        self.to_canvas
    }

    /// [`Self::to_canvas`] in f32, for what tiny-skia measures and strokes.
    pub fn to_skia(&self) -> Transform {
        let [sx, ky, kx, sy, tx, ty] = self.to_canvas.as_coeffs().map(|v| v as f32);
        Transform::from_row(sx, ky, kx, sy, tx, ty)
    }

    /// For the same frame and paths that are in canvas texels already.
    pub fn of_canvas_paths(self) -> Self {
        Self {
            to_canvas: Affine::IDENTITY,
            ..self
        }
    }

    /// For the same frame, with the node elsewhere on the canvas.
    pub(in crate::raster) fn placed(self, to_canvas: Affine) -> Self {
        Self { to_canvas, ..self }
    }

    /// Moves the shape by so many texels.
    pub fn moved(self, [x, y]: [f64; 2]) -> Self {
        Self {
            to_canvas: self.to_canvas.then_translate(Vec2::new(x, y)),
            ..self
        }
    }

    /// Moves the frame to its own texel `corner`.
    pub fn cropped_at(self, corner: [i32; 2]) -> Self {
        let origin = [0, 1].map(|axis: usize| self.origin[axis].saturating_add(corner[axis]));
        Self { origin, ..self }
    }

    /// The box of a path in texels of the frame; `None` for one without points or beyond f32.
    pub fn bounds_of(&self, path: &PathData) -> Option<[f64; 4]> {
        let path = path.to_tiny_skia_path()?;
        let bounds = path.transform(self.to_skia())?.bounds();
        Some(self.in_frame([bounds.left(), bounds.top(), bounds.right(), bounds.bottom()]))
    }

    /// `[x0, y0, x1, y1]` of the canvas in texels of the frame.
    pub fn in_frame(&self, [x0, y0, x1, y1]: [f32; 4]) -> [f64; 4] {
        let [x, y] = self.origin.map(f64::from);
        let [x0, y0, x1, y1] = [x0, y0, x1, y1].map(f64::from);
        [x0 - x, y0 - y, x1 - x, y1 - y]
    }

    pub(in crate::raster) fn origin(&self) -> [i32; 2] {
        self.origin
    }

    /// The frame texel of a vertex, on the grid of 1/256 texel that cards snap to.
    pub(in crate::raster) fn vertex(&self, point: Point) -> [f32; 2] {
        to_frame(self.place(point).map(nearest_unit), self.origin)
    }

    /// The canvas texels of a point, moved with the picture of its tile.
    fn place(&self, point: Point) -> [f64; 2] {
        let Point { x, y } = self.to_canvas * point;
        let Some(page) = self.page else {
            return [x, y];
        };
        [x + page.shift(0, x), y + page.shift(1, y)]
    }

    /// The curve on the canvas; fails far outside of any canvas.
    pub(in crate::raster) fn cubic(&self, points: [[f64; 2]; 4]) -> DesignResult<Segment> {
        let texels = points.map(|[x, y]| self.place(Point::new(x, y)));
        Segment::of_cubic(texels, points.map(|point| point.map(|v| v as f32)))
    }

    /// A point of the canvas grid in texels of the frame.
    pub(in crate::raster) fn in_frame_texels(&self, point: GridPoint) -> [f32; 2] {
        to_frame(point.map(f64::from), self.origin)
    }

    /// The rounded rect on the canvas; `None` if it is turned or stretched, which leaves its corners cubic.
    pub(in crate::raster) fn rounded(&self, outline: &RoundedOutline) -> Option<RoundedRect> {
        let [sx, ky, kx, sy, ..] = self.to_canvas.as_coeffs();
        let (across, down) = (sx.abs(), sy.abs());
        let slack = across.min(down) * UPRIGHT_SLACK;
        let is_upright = kx.abs().max(ky.abs()) <= slack && (across - down).abs() <= slack;
        let [x0, y0, x1, y1] = outline.rect.map(f64::from);
        let [[left, top], [right, bottom]] =
            [Point::new(x0, y0), Point::new(x1, y1)].map(|corner| self.place(corner));
        is_upright.then(|| RoundedRect {
            edges: [left, top, right, bottom],
            radii: outline.radii.map(|radius| f64::from(radius) * across),
            radii_down: outline.radii_down.map(|radius| f64::from(radius) * across),
            is_smoothed: outline.has_cubic_corners,
            used_as: RectUse::Area,
        })
    }

    /// Largest singular value of the linear part: the most any local length can stretch.
    pub fn max_stretch(&self) -> f64 {
        let [m00, m10, m01, m11, ..] = self.to_canvas.as_coeffs();
        let a = m00 * m00 + m10 * m10;
        let b = m01 * m01 + m11 * m11;
        let c = m00 * m01 + m10 * m11;
        let spread = ((a - b) * (a - b) + 4.0 * c * c).sqrt();
        (0.5 * (a + b + spread)).sqrt()
    }

    #[cfg(feature = "gpu")]
    pub(in crate::raster) fn is_finite(&self) -> bool {
        self.to_canvas.is_finite()
    }
}

/// Units of the canvas in texels of a frame at `origin`.
pub(in crate::raster) fn to_frame(units: [f64; 2], origin: [i32; 2]) -> [f32; 2] {
    let unit = f64::from(UNITS_PER_TEXEL);
    [0, 1].map(|axis: usize| (units[axis] / unit - f64::from(origin[axis])) as f32)
}

/// A frame that starts where the canvas does.
impl From<Transform2D> for CanvasTransform {
    fn from(to_canvas: Transform2D) -> Self {
        Self::new(Transform2D::identity(), to_canvas, [0; 2])
    }
}
