//! Where single commands draw in the scene, and from that the bounds of layers.

use std::f64::consts::SQRT_2;

use crate::ir::{BlurKernel, StrokeAlign, StrokeJoin, Transform2D};
use crate::raster::display_list::{
    BgBlurSpec, BooleanId, DisplayList, EffectSource, GlassSpec, PaintCmd, PathId,
    ProgressiveBlurSpec, StrokeSpec,
};
use crate::raster::effects::{
    MAX_OFFSET_PX, bg_blur_read_reach_px, progressive_blur_px, scaled_effect_i64,
};
use crate::raster::outline::CanvasTransform;
use crate::raster::paint::CapShape;
use crate::raster::raster_shadow::lattice_reach_px;
use crate::raster::shadow_box::{
    Shapes, Throw, boolean_box, join, path_box, path_local_bounds, shadow_box, source_box,
};

mod layers;

pub(super) use layers::{LayerBounds, drawn_extent};

pub(super) use super::shadow_box::Extent;

/// Pixels around a stroke for the stroker's tolerance and for hairlines, which are one pixel wide at any scale.
const STROKE_PAD_PX: f64 = 2.0;
/// Pixels that every isolated layer and blur region keeps around its content besides the blur reach.
const REGION_PAD_PX: f64 = 2.0;

/// The box of a stroke, which over-estimates `expand_stroke_path_for_scale` for every align, join, cap and dash.
pub(crate) fn stroke_box(
    shapes: &impl Shapes,
    path: PathId,
    transform: &Transform2D,
    node_size: [f32; 2],
    spec: &StrokeSpec,
) -> Extent {
    let Some(base) = shapes.outline(path) else {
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
    Extent::mapped(transform, local)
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
        let scene = Scene::exact(dl, viewport_ts, (eff_scale, kernel), target_size);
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
    viewport: Transform2D,
    eff_scale: f32,
    kernel: BlurKernel,
    /// Growth of a scene box on all sides that moves its pixel bounds by at least one pixel.
    per_px: f64,
    /// Row-major inverse of the viewport's linear part.
    inverse: [f64; 4],
    max_side: i64,
    /// Widens scene boxes by `PageStart` f32 rounding for ROI/cull planning; off for exact backdrop hit-tests.
    pad_page: bool,
    /// The latest Boolean, because its fills, strokes and shadows follow each other.
    boolean: Option<(BooleanId, Extent)>,
}

impl<'d> Scene<'d> {
    /// `None` when pixels cannot be converted into scene units.
    pub(super) fn new(
        dl: &'d DisplayList,
        viewport: Transform2D,
        scale: (f32, BlurKernel),
        size: [u32; 2],
    ) -> Option<Self> {
        Self::with_pad(dl, viewport, scale, size, true)
    }

    /// Scene bounds without `PageStart` padding, for exact scene-space hit tests such as `Toucher`.
    fn exact(
        dl: &'d DisplayList,
        viewport: Transform2D,
        scale: (f32, BlurKernel),
        size: [u32; 2],
    ) -> Option<Self> {
        Self::with_pad(dl, viewport, scale, size, false)
    }

    fn with_pad(
        dl: &'d DisplayList,
        viewport: Transform2D,
        (eff_scale, kernel): (f32, BlurKernel),
        [width, height]: [u32; 2],
        pad_page: bool,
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
            viewport,
            eff_scale,
            kernel,
            per_px,
            inverse,
            max_side: i64::from(width.max(height)),
            pad_page,
            boolean: None,
        })
    }

    /// What a command that opens and closes nothing touches; `Empty` for the others.
    pub(super) fn touched(&mut self, cmd: &PaintCmd) -> Extent {
        self.touched_with(None, cmd)
    }

    pub(super) fn touched_at(&mut self, command: usize, cmd: &PaintCmd) -> Extent {
        self.touched_with(Some(command), cmd)
    }

    /// Where `cmd` can draw non-transparent pixels (excludes backdrop read reach of glass/background blur).
    pub(super) fn drawn(&mut self, cmd: &PaintCmd) -> Extent {
        let extent = match cmd {
            PaintCmd::BackgroundBlur { spec, .. } => self
                .path(spec.path, &spec.transform)
                .grown(self.px(REGION_PAD_PX)),
            PaintCmd::Glass { spec, .. } => self
                .path(spec.path, &spec.transform)
                .grown(self.px(REGION_PAD_PX)),
            _ => return self.touched_with(None, cmd),
        };
        self.with_page_pad(extent)
    }

    fn with_page_pad(&self, extent: Extent) -> Extent {
        if !self.pad_page {
            return extent;
        }
        let (Some(origin), Extent::Known([x0, y0, x1, y1])) = (self.dl.page_origin, extent) else {
            return extent;
        };
        let to_canvas = crate::raster::transforms::transform2d_to_affine(self.viewport);
        let mut min = [f64::INFINITY; 2];
        let mut max = [f64::NEG_INFINITY; 2];
        for (x, y) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1)] {
            let p = to_canvas * kurbo::Point::new(x, y);
            if !p.is_finite() {
                return Extent::Unknown;
            }
            min = [min[0].min(p.x), min[1].min(p.y)];
            max = [max[0].max(p.x), max[1].max(p.y)];
        }
        let pad = CanvasTransform::page_shift_pad(
            self.viewport,
            Some(origin),
            [min[0], min[1], max[0], max[1]],
        );
        extent.grown(self.px(pad[0].max(pad[1])))
    }

    fn touched_with(&mut self, command: Option<usize>, cmd: &PaintCmd) -> Extent {
        let extent = match cmd {
            PaintCmd::FillPath {
                path, transform, ..
            } => self.path(*path, transform),
            PaintCmd::StrokePath {
                path,
                transform,
                node_size,
                stroke,
                ..
            } => stroke_box(self.dl, *path, transform, *node_size, stroke)
                .grown(self.px(STROKE_PAD_PX)),
            PaintCmd::BackgroundBlur { spec, .. } => {
                let prog = command.and_then(|at| self.dl.progressive_bg_blur(at, 0));
                self.background_blur(spec, prog)
            }
            PaintCmd::Glass { spec, .. } => self.glass(spec),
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
        };
        self.with_page_pad(extent)
    }

    fn px(&self, pixels: f64) -> f64 {
        pixels * self.per_px
    }

    fn known_path(&self, id: PathId) -> Extent {
        match self.dl.path(id) {
            Some(_) => Extent::Empty,
            None => Extent::Unknown,
        }
    }

    fn path(&self, id: PathId, transform: &Transform2D) -> Extent {
        path_box(self.dl, id, transform)
    }

    /// Changes only pixels inside the path, but reads up to the blur reach around it.
    pub(super) fn background_blur(
        &self,
        spec: &BgBlurSpec,
        prog: Option<ProgressiveBlurSpec>,
    ) -> Extent {
        let shape = self.path(spec.path, &spec.transform);
        let reach = match prog {
            Some(pspec) => f64::from(progressive_blur_px(self.kernel, pspec, self.eff_scale)),
            None => bg_blur_read_reach_px(self.kernel, spec.radius, self.eff_scale, spec.transform),
        };
        shape.grown(self.px(reach + REGION_PAD_PX))
    }

    /// Changes only pixels inside the path, but reads the backdrop up to `backdrop_reach_canvas_max` around it.
    fn glass(&self, spec: &GlassSpec) -> Extent {
        let shape = self.path(spec.path, &spec.transform);
        let reach_px =
            spec.params
                .backdrop_reach_canvas_max(self.eff_scale, self.viewport, spec.transform);
        shape.grown(self.px(reach_px + REGION_PAD_PX))
    }

    fn source(&mut self, source: &EffectSource) -> Extent {
        match source {
            EffectSource::Boolean(id) | EffectSource::SpreadBoolean { own: id, .. } => {
                self.boolean(*id)
            }
            source => source_box(self.dl, source),
        }
    }

    pub(super) fn boolean(&mut self, id: BooleanId) -> Extent {
        if let Some((cached, extent)) = self.boolean
            && cached == id
        {
            return extent;
        }
        let extent = self.with_page_pad(boolean_box(self.dl, id));
        self.boolean = Some((id, extent));
        extent
    }

    /// The radius rounds to whole pixels, at least one, and its region keeps one more.
    fn boolean_stroke_pad(&self, weight: f32) -> f64 {
        let pixels = f64::from(weight) * f64::from(self.eff_scale);
        self.px(pixels.clamp(0.0, self.max_side as f64) + 2.0)
    }

    /// Covers the source too, because the mask of a Boolean is cut at the frame before it is moved.
    pub(super) fn drop_shadow(
        &mut self,
        source: &EffectSource,
        offset: [f32; 2],
        radius: f32,
        spread: f32,
    ) -> Extent {
        // Masks move and grow by whole pixels, which rounds up to half a pixel each.
        let pad = self.px(REGION_PAD_PX + 1.0);
        let node = self.source(source);
        self.with_page_pad(
            node.union(self.shadow(source, offset, radius, spread))
                .grown(pad),
        )
    }

    /// The shadow alone, without the pixels by which its replay may round.
    pub(super) fn shadow(
        &self,
        source: &EffectSource,
        offset: [f32; 2],
        radius: f32,
        spread: f32,
    ) -> Extent {
        // As far as the replays move one.
        let offset = offset.map(|v| {
            let limit = MAX_OFFSET_PX as f64;
            (f64::from(v) * f64::from(self.eff_scale)).clamp(-limit, limit)
        });
        let spread = scaled_effect_i64(spread, self.eff_scale, MAX_OFFSET_PX);
        let throw = Throw {
            offset: self.scene_vector(offset),
            blur: self.px(lattice_reach_px(self.kernel, radius, self.eff_scale)),
            spread: self.px(spread as f64),
        };
        shadow_box(self.dl, source, throw)
    }

    /// Scene vector that the viewport turns into this pixel offset.
    fn scene_vector(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let [a, b, c, d] = self.inverse;
        [a * x + b * y, c * x + d * y]
    }
}
