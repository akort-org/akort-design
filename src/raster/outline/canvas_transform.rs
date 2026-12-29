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

/// Texels from the origin of the page to the canvas; Figma rounds the node's page place, scaled place and tile centre in f32.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PageStart {
    orig_page: [f64; 2],
    orig_tex: [f32; 2],
    scale: [f32; 2],
    world_tex: [f32; 2],
    exact_t: [f64; 2],
}

impl PageStart {
    fn new(
        viewport: Transform2D,
        to_canvas: Affine,
        scene_origin: [f32; 2],
        anchor: Option<[f32; 2]>,
    ) -> Option<Self> {
        let scale = [viewport.m00, viewport.m11];
        if viewport.m01 != 0.0
            || viewport.m10 != 0.0
            || !scale.iter().all(|v| v.is_finite() && *v != 0.0)
        {
            return None;
        }
        let v_shift = [viewport.m02, viewport.m12];
        let exact_t = match anchor {
            Some([ax, ay]) => [
                f64::from(scale[0]) * f64::from(ax) + f64::from(v_shift[0]),
                f64::from(scale[1]) * f64::from(ay) + f64::from(v_shift[1]),
            ],
            None => {
                let [.., tx, ty] = to_canvas.as_coeffs();
                [tx, ty]
            }
        };
        let orig_page = [0, 1].map(|axis: usize| {
            f64::from(scene_origin[axis]) - f64::from(v_shift[axis]) / f64::from(scale[axis])
        });
        let orig_tex = [0, 1].map(|axis: usize| (orig_page[axis] as f32) * scale[axis]);
        let world_tex = [0, 1].map(|axis: usize| {
            let world_page = (orig_page[axis] + exact_t[axis] / f64::from(scale[axis])) as f32;
            world_page * scale[axis]
        });
        Some(Self {
            orig_page,
            orig_tex,
            scale,
            world_tex,
            exact_t,
        })
    }

    fn with_exact_t(self, exact_t: [f64; 2]) -> Self {
        let world_tex = [0, 1].map(|axis: usize| {
            let world_page =
                (self.orig_page[axis] + exact_t[axis] / f64::from(self.scale[axis])) as f32;
            world_page * self.scale[axis]
        });
        Self {
            world_tex,
            exact_t,
            ..self
        }
    }

    /// How far f32 moves the node's origin relative to the tile that a texel is in.
    fn shift(self, axis: usize, texel: f64) -> f64 {
        let middle = ((texel / TILE_TEXELS).floor() + 0.5) * TILE_TEXELS;
        let tile_center = self.orig_tex[axis] + middle as f32;
        let rel = self.world_tex[axis] - tile_center;
        f64::from(rel) + middle - self.exact_t[axis]
    }

    /// Sound `[min, max]` of [`Self::shift`] over every texel in `[lo, hi]`.
    fn shift_range(self, axis: usize, lo: f64, hi: f64) -> [f64; 2] {
        let (t_lo, t_hi) = ((lo / TILE_TEXELS).floor(), (hi / TILE_TEXELS).floor());
        if !t_lo.is_finite() || !t_hi.is_finite() {
            return [f64::NEG_INFINITY, f64::INFINITY];
        }
        if t_lo == t_hi {
            let s = self.shift(axis, lo);
            return [s, s];
        }
        let span = t_hi - t_lo;
        if span <= 16.0 {
            let mut min_s = f64::INFINITY;
            let mut max_s = f64::NEG_INFINITY;
            let count = span as u64;
            for step in 0..=count {
                let s = self.shift(axis, (t_lo + step as f64) * TILE_TEXELS);
                min_s = min_s.min(s);
                max_s = max_s.max(s);
            }
            return [min_s, max_s];
        }
        let m_max = (((t_lo + 0.5) * TILE_TEXELS)
            .abs()
            .max(((t_hi + 0.5) * TILE_TEXELS).abs())) as f32;
        let tc_max = (f64::from(self.orig_tex[axis]).abs() + f64::from(m_max)) as f32;
        let rel_max = (f64::from(self.world_tex[axis]).abs() + f64::from(tc_max)) as f32;
        let err = 0.5 * (f32_ulp(m_max) + f32_ulp(tc_max) + f32_ulp(rel_max));
        let base =
            f64::from(self.world_tex[axis]) - f64::from(self.orig_tex[axis]) - self.exact_t[axis];
        let (s_lo, s_hi) = (self.shift(axis, lo), self.shift(axis, hi));
        [
            s_lo.min(s_hi).min(base - err),
            s_lo.max(s_hi).max(base + err),
        ]
    }

    /// Sound upper bound on `|shift|` for any node whose texels lie inside `canvas_box`.
    fn max_shift_in_box(
        viewport: Transform2D,
        scene_origin: [f32; 2],
        canvas_box: [f64; 4],
    ) -> [f64; 2] {
        let scale = [viewport.m00, viewport.m11];
        if viewport.m01 != 0.0
            || viewport.m10 != 0.0
            || !scale.iter().all(|v| v.is_finite() && *v != 0.0)
        {
            return [0.0; 2];
        }
        let v_shift = [viewport.m02, viewport.m12];
        [0, 1].map(|axis: usize| {
            let s = scale[axis];
            let s_abs = f64::from(s).abs();
            let orig_page = f64::from(scene_origin[axis]) - f64::from(v_shift[axis]) / f64::from(s);
            let t_max = canvas_box[axis].abs().max(canvas_box[axis + 2].abs());
            let orig_page_f = orig_page as f32;
            let world_page_max = (orig_page.abs() + t_max / s_abs) as f32;
            let orig_tex = orig_page_f * s;
            let world_tex_max = world_page_max * s;
            let m_max = (t_max + TILE_TEXELS) as f32;
            let tc_max = (f64::from(orig_tex).abs() + f64::from(m_max)) as f32;
            let rel_max = (f64::from(world_tex_max).abs() + f64::from(tc_max)) as f32;
            let pad = 0.5 * s_abs * (f32_ulp(orig_page_f) + f32_ulp(world_page_max))
                + 0.5
                    * (f32_ulp(orig_tex)
                        + f32_ulp(world_tex_max)
                        + f32_ulp(m_max)
                        + f32_ulp(tc_max)
                        + f32_ulp(rel_max));
            if pad.is_finite() { pad } else { f64::INFINITY }
        })
    }
}

fn f32_ulp(v: f32) -> f64 {
    let a = v.abs();
    if a.is_finite() {
        f64::from(a.next_up()) - f64::from(a)
    } else {
        f64::INFINITY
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
        self.on_page_anchored(viewport, scene, None)
    }

    /// Like [`Self::on_page`], anchoring f32 page rounding at `anchor` (e.g. a Boolean node) so operand offsets stay exact.
    pub fn on_page_anchored(
        self,
        viewport: Transform2D,
        scene: Option<[f32; 2]>,
        anchor: Option<[f32; 2]>,
    ) -> Self {
        let page =
            scene.and_then(|origin| PageStart::new(viewport, self.to_canvas, origin, anchor));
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
        let [.., tx, ty] = to_canvas.as_coeffs();
        let page = self.page.map(|page| page.with_exact_t([tx, ty]));
        Self {
            to_canvas,
            page,
            ..self
        }
    }

    /// Moves the shape by so many texels.
    pub fn moved(self, [x, y]: [f64; 2]) -> Self {
        let to_canvas = self.to_canvas.then_translate(Vec2::new(x, y));
        let page = self
            .page
            .map(|page| page.with_exact_t([page.exact_t[0] + x, page.exact_t[1] + y]));
        Self {
            to_canvas,
            page,
            ..self
        }
    }

    /// Moves the frame to its own texel `corner`.
    pub fn cropped_at(self, corner: [i32; 2]) -> Self {
        let origin = [0, 1].map(|axis: usize| self.origin[axis].saturating_add(corner[axis]));
        Self { origin, ..self }
    }

    /// The box of a path in texels of the frame, including any f32 page-place shift; `None` without points or beyond finite coords.
    pub fn bounds_of(&self, path: &PathData) -> Option<[f64; 4]> {
        let skia = path.to_tiny_skia_path()?;
        let mut min = [f64::INFINITY; 2];
        let mut max = [f64::NEG_INFINITY; 2];
        for p in skia.points() {
            let mapped = self.to_canvas * Point::new(f64::from(p.x), f64::from(p.y));
            if !mapped.is_finite() {
                return None;
            }
            min = [min[0].min(mapped.x), min[1].min(mapped.y)];
            max = [max[0].max(mapped.x), max[1].max(mapped.y)];
        }
        self.finish_canvas_bounds([min[0], min[1], max[0], max[1]])
    }

    /// The box of a local rectangle in texels of the frame, including any f32 page-place shift; `None` if non-finite.
    pub fn bounds_of_rect(&self, [x0, y0, x1, y1]: [f32; 4]) -> Option<[f64; 4]> {
        let mut min = [f64::INFINITY; 2];
        let mut max = [f64::NEG_INFINITY; 2];
        for (x, y) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1)] {
            let mapped = self.to_canvas * Point::new(f64::from(x), f64::from(y));
            if !mapped.is_finite() {
                return None;
            }
            min = [min[0].min(mapped.x), min[1].min(mapped.y)];
            max = [max[0].max(mapped.x), max[1].max(mapped.y)];
        }
        self.finish_canvas_bounds([min[0], min[1], max[0], max[1]])
    }

    /// Sound per-axis texel slack for f32 page-place rounding of any node drawn inside `canvas_box`.
    pub fn page_shift_pad(
        viewport: Transform2D,
        page_origin: Option<[f32; 2]>,
        canvas_box: [f64; 4],
    ) -> [f64; 2] {
        match page_origin {
            Some(origin) => PageStart::max_shift_in_box(viewport, origin, canvas_box),
            None => [0.0; 2],
        }
    }

    /// Maps a scene-space `[x0, y0, x1, y1]` box into frame texels, widened by any f32 page-place shift; `None` if non-finite.
    pub fn scene_bounds_in_frame(
        viewport: Transform2D,
        origin: [i32; 2],
        page_origin: Option<[f32; 2]>,
        [x0, y0, x1, y1]: [f32; 4],
    ) -> Option<[f64; 4]> {
        let to_canvas = transform2d_to_affine(viewport);
        let mut min = [f64::INFINITY; 2];
        let mut max = [f64::NEG_INFINITY; 2];
        for (x, y) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1)] {
            let mapped = to_canvas * Point::new(f64::from(x), f64::from(y));
            if !mapped.is_finite() {
                return None;
            }
            min = [min[0].min(mapped.x), min[1].min(mapped.y)];
            max = [max[0].max(mapped.x), max[1].max(mapped.y)];
        }
        let pad = Self::page_shift_pad(viewport, page_origin, [min[0], min[1], max[0], max[1]]);
        let [ox, oy] = origin.map(f64::from);
        let out = [
            min[0] - pad[0] - ox,
            min[1] - pad[1] - oy,
            max[0] + pad[0] - ox,
            max[1] + pad[1] - oy,
        ];
        out.iter().all(|v| v.is_finite()).then_some(out)
    }

    fn finish_canvas_bounds(&self, [mut x0, mut y0, mut x1, mut y1]: [f64; 4]) -> Option<[f64; 4]> {
        if let Some(page) = self.page {
            let [sx0, sx1] = page.shift_range(0, x0, x1);
            let [sy0, sy1] = page.shift_range(1, y0, y1);
            (x0, x1) = (x0 + sx0, x1 + sx1);
            (y0, y1) = (y0 + sy0, y1 + sy1);
        }
        let [ox, oy] = self.origin.map(f64::from);
        let out = [x0 - ox, y0 - oy, x1 - ox, y1 - oy];
        out.iter().all(|v| v.is_finite()).then_some(out)
    }

    /// `[x0, y0, x1, y1]` of the canvas in texels of the frame.
    #[cfg(test)]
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
