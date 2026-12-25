//! Where single commands draw in the scene, and from that the bounds of layers.

use std::f64::consts::SQRT_2;

use crate::ir::{BlurKernel, StrokeAlign, StrokeJoin, Transform2D};
use crate::limits::MAX_AST_DEPTH;
use crate::raster::display_list::{
    BgBlurSpec, BooleanExpr, BooleanId, DisplayList, EffectSource, PaintCmd, PathData, PathId,
    PathVerb, StrokeSpec,
};
use crate::raster::effects::{blur_reach, clamp_effect_sigma, rect_shadow_px, scaled_effect_i64};
use crate::raster::paint::CapShape;
use crate::raster::raster_shadow::lattice_reach_px;

#[cfg(feature = "gpu")]
mod layers;

#[cfg(feature = "gpu")]
pub(super) use layers::LayerBounds;

/// Eight f32 rounding errors, relative to the largest term of a mapped coordinate.
const F32_SLACK: f64 = 1.0 / 2_097_152.0;
/// Pixels around a stroke for the stroker's tolerance and for hairlines, which are one pixel wide at any scale.
const STROKE_PAD_PX: f64 = 2.0;
/// Pixels that every isolated layer and blur region keeps around its content besides the blur reach.
const REGION_PAD_PX: f64 = 2.0;

/// Scene-space box of everything some commands touch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Extent {
    /// Nothing is touched at all.
    Empty,
    /// Finite `[min_x, min_y, max_x, max_y]`.
    Known([f64; 4]),
    /// Contagious: a union with it is unknown too.
    Unknown,
}

fn join(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

/// Directly constructed paths that start without `MoveTo` draw from the implicit `(0, 0)` origin,
/// which is not present in `path.points` / `path.bounds`.
fn path_local_bounds(path: &PathData) -> [f64; 4] {
    let mut bounds = path.bounds.map(f64::from);
    if !matches!(path.verbs.first(), Some(PathVerb::MoveTo)) {
        bounds = join(bounds, [0.0; 4]);
    }
    bounds
}

impl Extent {
    fn known(bounds: [f64; 4]) -> Self {
        if bounds.iter().all(|v| v.is_finite()) {
            Self::Known(bounds)
        } else {
            Self::Unknown
        }
    }

    /// Box of a node-local rectangle in the scene, widened by what the replay's f32 math may be off.
    fn mapped(ts: &Transform2D, local: [f64; 4]) -> Self {
        if !local.iter().all(|v| v.is_finite()) {
            return Self::Unknown;
        }
        let [x0, y0, x1, y1] = local;
        let axis = |along_x: f32, along_y: f32, shift: f32| {
            let [along_x, along_y, shift] = [along_x, along_y, shift].map(f64::from);
            let ([a, b], [c, d]) = ([along_x * x0, along_x * x1], [along_y * y0, along_y * y1]);
            let largest = a.abs().max(b.abs()) + c.abs().max(d.abs()) + shift.abs();
            let slack = largest * F32_SLACK;
            let low = a.min(b) + c.min(d) + shift - slack;
            [low, a.max(b) + c.max(d) + shift + slack]
        };
        let [left, right] = axis(ts.m00, ts.m01, ts.m02);
        let [top, bottom] = axis(ts.m10, ts.m11, ts.m12);
        Self::known([left, top, right, bottom])
    }

    fn union(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
            (Self::Empty, extent) | (extent, Self::Empty) => extent,
            (Self::Known(a), Self::Known(b)) => Self::Known(join(a, b)),
        }
    }

    fn grown(self, by: f64) -> Self {
        match self {
            Self::Known([x0, y0, x1, y1]) => Self::known([x0 - by, y0 - by, x1 + by, y1 + by]),
            Self::Empty | Self::Unknown => self,
        }
    }

    fn shifted(self, [x, y]: [f64; 2]) -> Self {
        match self {
            Self::Known([x0, y0, x1, y1]) => Self::known([x0 + x, y0 + y, x1 + x, y1 + y]),
            Self::Empty | Self::Unknown => self,
        }
    }
}

/// Whether single commands may draw in an area of the scene, at one viewport.
pub(super) struct Toucher<'d> {
    scene: Option<Scene<'d>>,
    area: [f64; 4],
}

impl<'d> Toucher<'d> {
    pub(super) fn new(
        dl: &'d DisplayList,
        viewport_ts: Transform2D,
        (eff_scale, kernel): (f32, BlurKernel),
        target_size: [u32; 2],
        area: [f64; 4],
    ) -> Self {
        let scene = Scene::new(dl, viewport_ts, (eff_scale, kernel), target_size);
        Self { scene, area }
    }

    pub(super) fn touches(&mut self, cmd: &PaintCmd) -> bool {
        let Some(scene) = &mut self.scene else {
            return true;
        };
        match scene.touched(cmd) {
            Extent::Empty => false,
            Extent::Unknown => true,
            Extent::Known([x0, y0, x1, y1]) => {
                let [left, top, right, bottom] = self.area;
                x0 <= right && left <= x1 && y0 <= bottom && top <= y1
            }
        }
    }
}

/// Turns single commands into extents for one viewport.
pub(super) struct Scene<'d> {
    dl: &'d DisplayList,
    eff_scale: f32,
    kernel: BlurKernel,
    /// Growth of a scene box on all sides that moves its pixel bounds by at least one pixel.
    per_px: f64,
    /// Row-major inverse of the viewport's linear part.
    inverse: [f64; 4],
    max_side: i64,
    /// The latest Boolean, because its fills, strokes and shadows follow each other.
    boolean: Option<(BooleanId, Extent)>,
}

impl<'d> Scene<'d> {
    /// `None` when pixels cannot be converted into scene units.
    pub(super) fn new(
        dl: &'d DisplayList,
        viewport: Transform2D,
        (eff_scale, kernel): (f32, BlurKernel),
        [width, height]: [u32; 2],
    ) -> Option<Self> {
        let linear = [viewport.m00, viewport.m01, viewport.m10, viewport.m11];
        let [a, b, c, d] = linear.map(f64::from);
        let det = a * d - b * c;
        let per_px = 1.0 / (a.abs() + b.abs()).min(c.abs() + d.abs());
        let inverse = [d / det, -b / det, -c / det, a / det];
        let usable =
            eff_scale.is_finite() && per_px.is_finite() && inverse.iter().all(|v| v.is_finite());
        usable.then_some(Self {
            dl,
            eff_scale,
            kernel,
            per_px,
            inverse,
            max_side: i64::from(width.max(height)),
            boolean: None,
        })
    }

    /// What a command that opens and closes nothing touches; `Empty` for the others.
    pub(super) fn touched(&mut self, cmd: &PaintCmd) -> Extent {
        match cmd {
            PaintCmd::FillPath {
                path, transform, ..
            } => self.path(*path, transform),
            PaintCmd::StrokePath {
                path,
                transform,
                node_size,
                stroke,
                ..
            } => self.stroke(*path, transform, *node_size, stroke),
            PaintCmd::BackgroundBlur { spec, .. } => self.background_blur(spec),
            PaintCmd::DropShadow {
                source,
                offset,
                radius,
                spread,
                ..
            } => self.drop_shadow(source, *offset, *radius, *spread),
            // Never leaves its shape, but its region keeps one uncovered pixel around it.
            PaintCmd::InnerShadow { source, .. } => {
                let shape = self.source(source);
                shape.grown(self.px(REGION_PAD_PX))
            }
            PaintCmd::FillBoolean { bool_id, .. } => self.boolean(*bool_id),
            PaintCmd::StrokeBoolean {
                bool_id, weight, ..
            } => {
                let shape = self.boolean(*bool_id);
                shape.grown(self.boolean_stroke_pad(*weight))
            }
            // The icon is an image inside exactly this rectangle, so nothing overflows it.
            PaintCmd::DrawSvgIcon {
                transform,
                node_size,
                ..
            } => {
                let [width, height] = node_size.map(|side| f64::from(side.max(1.0)));
                Extent::mapped(transform, [0.0, 0.0, width, height])
            }
            PaintCmd::DrawInlineImage {
                transform,
                node_size,
                ..
            } => {
                let [width, height] = node_size.map(f64::from);
                Extent::mapped(transform, [0.0, 0.0, width, height])
            }
            _ => Extent::Empty,
        }
    }

    fn px(&self, pixels: f64) -> f64 {
        pixels * self.per_px
    }

    fn blur_px(&self, radius: f32) -> f64 {
        f64::from(blur_reach(clamp_effect_sigma(radius, self.eff_scale)))
    }

    /// Scene units between a shape and the edge of the region its blur works on.
    fn blur_pad(&self, radius: f32) -> f64 {
        self.px(self.blur_px(radius) + REGION_PAD_PX)
    }

    fn known_path(&self, id: PathId) -> Extent {
        match self.dl.path(id) {
            Some(_) => Extent::Empty,
            None => Extent::Unknown,
        }
    }

    fn path(&self, id: PathId, transform: &Transform2D) -> Extent {
        match self.dl.path(id) {
            None => Extent::Unknown,
            Some(path) if path.is_empty() => Extent::Empty,
            Some(path) => Extent::mapped(transform, path_local_bounds(path)),
        }
    }

    /// Over-estimates `expand_stroke_path_for_scale` and hairlines for every align, join, cap and dash.
    fn stroke(
        &self,
        path: PathId,
        transform: &Transform2D,
        node_size: [f32; 2],
        spec: &StrokeSpec,
    ) -> Extent {
        let Some(base) = self.dl.path(path) else {
            return Extent::Unknown;
        };
        if base.is_empty() {
            return Extent::Empty;
        }
        let mut local = path_local_bounds(base);
        if spec.ring.is_some() {
            // This outline runs beside the node box instead of along the path.
            let [w, h] = node_size.map(f64::from);
            local = join(local, [w.min(0.0), h.min(0.0), w.max(0.0), h.max(0.0)]);
        }
        let weight = f64::from(spec.weight).max(0.0);
        // Inside and outside strokes are centered ones of twice the weight under a clip.
        let radius = if spec.open_shape || spec.align == StrokeAlign::Center {
            weight * 0.5
        } else {
            weight
        };
        let miter = match spec.join {
            StrokeJoin::Miter => f64::from(spec.miter_limit.max(1.0)),
            StrokeJoin::Bevel | StrokeJoin::Round => 1.0,
        };
        let arrow = match spec.cap {
            cap if CapShape::is_head(cap) => f64::from(CapShape::of(cap).reach) * weight,
            _ => 0.0,
        };
        // A square cap reaches sqrt(2) radii from its end point.
        let reach = (radius * miter.max(SQRT_2)).max(arrow);
        let [x0, y0, x1, y1] = local;
        let local = [x0 - reach, y0 - reach, x1 + reach, y1 + reach];
        Extent::mapped(transform, local).grown(self.px(STROKE_PAD_PX))
    }

    /// Changes only pixels inside the path, but reads up to the blur reach around it.
    fn background_blur(&self, spec: &BgBlurSpec) -> Extent {
        let shape = self.path(spec.path, &spec.transform);
        shape.grown(self.blur_pad(spec.radius))
    }

    fn source(&mut self, source: &EffectSource) -> Extent {
        match source {
            EffectSource::Path {
                path, transform, ..
            }
            | EffectSource::RoundRect {
                path, transform, ..
            } => self.path(*path, transform),
            EffectSource::Boolean(id) => self.boolean(*id),
            // The spread outline lies within the command's `spread` of the shape.
            EffectSource::SpreadPath {
                path,
                spread_path,
                transform,
                ..
            } => self
                .known_path(*spread_path)
                .union(self.path(*path, transform)),
        }
    }

    /// Union of all operands, although subtracting and intersecting cover less.
    fn boolean(&mut self, id: BooleanId) -> Extent {
        if let Some((cached, extent)) = self.boolean
            && cached == id
        {
            return extent;
        }
        let expr = self.dl.boolean(id);
        let extent = expr.map_or(Extent::Unknown, |expr| self.operand(expr, 0));
        self.boolean = Some((id, extent));
        extent
    }

    fn operand(&self, expr: &BooleanExpr, depth: usize) -> Extent {
        match expr {
            BooleanExpr::Leaf {
                path, transform, ..
            } => self.path(*path, transform),
            // The replay rejects deeper expressions.
            BooleanExpr::Combine { .. } if depth > MAX_AST_DEPTH => Extent::Unknown,
            BooleanExpr::Combine { children, .. } => {
                children.iter().fold(Extent::Empty, |all, child| {
                    all.union(self.operand(child, depth + 1))
                })
            }
        }
    }

    /// The radius rounds to whole pixels, at least one, and its region keeps one more.
    fn boolean_stroke_pad(&self, weight: f32) -> f64 {
        let pixels = f64::from(weight) * f64::from(self.eff_scale);
        self.px(pixels.clamp(0.0, self.max_side as f64) + 2.0)
    }

    /// Covers the source too, because the mask of a Boolean is cut at the frame before it is moved.
    fn drop_shadow(
        &mut self,
        source: &EffectSource,
        offset: [f32; 2],
        radius: f32,
        spread: f32,
    ) -> Extent {
        let shape = self.source(source);
        let [x, y] = offset.map(|v| f64::from(v) * f64::from(self.eff_scale));
        // The replay clamps each axis of the offset, which stays between these corners.
        let corners = [[x, 0.0], [0.0, y], [x, y]];
        let moved = |shape: Extent| {
            corners.into_iter().fold(shape, |all, corner| {
                all.union(shape.shifted(self.scene_vector(corner)))
            })
        };
        let lattice = lattice_reach_px(self.kernel, *source, radius, spread, self.eff_scale);
        let spread = scaled_effect_i64(spread, self.eff_scale, self.max_side).unsigned_abs();
        // Boolean masks move by whole pixels, which rounds the offset by up to half a pixel.
        let blur = self.blur_px(radius).max(lattice);
        let pad = blur + spread as f64 + REGION_PAD_PX + 1.0;
        let masked = moved(shape).grown(self.px(pad));
        let EffectSource::RoundRect {
            rect, transform, ..
        } = source
        else {
            return masked;
        };
        // The closed form starts from its own rect, spread included, and no kernel limit cuts its radius.
        let caster = Extent::mapped(transform, rect.map(f64::from));
        let reach = rect_shadow_px(self.kernel, radius, self.eff_scale) + REGION_PAD_PX;
        masked.union(moved(caster).grown(self.px(reach)))
    }

    /// Scene vector that the viewport turns into this pixel offset.
    fn scene_vector(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let [a, b, c, d] = self.inverse;
        [a * x + b * y, c * x + d * y]
    }
}
