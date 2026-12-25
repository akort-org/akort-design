//! The canvas of one attempt and the boxes that clips, layers and shadows have on it.

use kurbo::Point;

use super::super::flatten::CanvasTransform;
use super::super::replay::GpuReplayTarget;
use super::super::replay_effects::{MIN_SIGMA, blur_reach, blur_support, is_large_blur};
use super::super::replay_state::FrameArea;
use crate::ir::{BlurKernel, Transform2D};
use crate::raster::display_list::{
    BooleanExpr, BooleanId, DisplayList, EffectSource, PaintCmd, PathId, PathVerb,
};
use crate::raster::effects::{
    CanvasScale, RoundRectCaster, clamp_effect_sigma, lattice_blur_px, tent_shadow,
};
use crate::raster::exact::tent::TentKind;
use crate::raster::halo::BACKDROP_FILL_RADIUS;
use crate::raster::raster_shadow::has_lattice;
use crate::raster::transform2d_to_skia;

/// The canvas that one attempt draws the whole frame on: its size in texels and how the scene lies on it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::raster::gpu) struct Canvas {
    pub(in crate::raster::gpu) viewport_ts: Transform2D,
    pub(in crate::raster::gpu) eff_scale: f32,
    pub(in crate::raster::gpu) kernel: BlurKernel,
    pub(in crate::raster::gpu) size: [u32; 2],
}

/// Texels by which the edges of regions and masks are rounded outwards.
const EDGE_SLACK: u32 = 2;

/// How far an effect sees and what that takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Blur {
    /// Texels around those it shows from which it computes them.
    pub(super) reach: u32,
    /// Texels that one pass reads for each one it writes, if the blur is large enough for a pyramid.
    pub(super) large_taps: Option<u64>,
}

impl Canvas {
    /// `factor` canvas texels for each output pixel along both axes.
    pub(in crate::raster::gpu) fn of(target: &GpuReplayTarget, factor: u32) -> Self {
        let (ts, scale) = (target.viewport_ts, factor as f32);
        Self {
            viewport_ts: Transform2D {
                m00: ts.m00 * scale,
                m01: ts.m01 * scale,
                m02: ts.m02 * scale,
                m10: ts.m10 * scale,
                m11: ts.m11 * scale,
                m12: ts.m12 * scale,
            },
            eff_scale: target.eff_scale * scale,
            kernel: target.look.kernel,
            size: target.target_size.map(|side| side.saturating_mul(factor)),
        }
    }

    /// Radius of the blur that a shadow command runs, or `None` for other commands and shadows with a closed form.
    ///
    /// Those from the lattice run none either; that of a Boolean is planned like one because of its mask.
    pub(in crate::raster::gpu) fn raster_shadow_radius(&self, cmd: &PaintCmd) -> Option<f32> {
        let (kind, source, offset, radius) = match cmd {
            PaintCmd::DropShadow {
                source,
                offset,
                radius,
                ..
            } => (TentKind::Drop, source, offset, *radius),
            PaintCmd::InnerShadow {
                source,
                offset,
                radius,
                ..
            } => (TentKind::Inner, source, offset, *radius),
            _ => return None,
        };
        let from_lattice = match cmd {
            PaintCmd::DropShadow { spread, .. } | PaintCmd::InnerShadow { spread, .. } => {
                has_lattice(self.kernel, *source, radius, *spread)
            }
            _ => false,
        };
        let path_radius =
            (!from_lattice || matches!(source, EffectSource::Boolean(_))).then_some(radius);
        let EffectSource::RoundRect {
            rect,
            radius: corner_radius,
            transform,
            is_circle,
            ..
        } = source
        else {
            return path_radius;
        };
        let viewport = transform2d_to_skia(self.viewport_ts);
        let scale = CanvasScale {
            viewport,
            shift: [viewport.tx, viewport.ty].map(f64::from),
            eff_scale: self.eff_scale,
        };
        let caster = RoundRectCaster {
            rect: *rect,
            radius: *corner_radius,
            transform: *transform,
            is_circle: *is_circle,
        };
        let offset = offset.map(|v| f64::from(v) * f64::from(self.eff_scale));
        let tent = tent_shadow(kind, caster, scale, offset, radius);
        path_radius.filter(|_| tent.is_err())
    }

    /// The box of a shadow command without a closed form, and its blur.
    pub(super) fn raster_shadow(
        &self,
        dl: &DisplayList,
        cmd: &PaintCmd,
    ) -> Option<(FrameArea, Blur)> {
        let radius = self.raster_shadow_radius(cmd)?;
        let (PaintCmd::DropShadow {
            source,
            offset,
            spread,
            ..
        }
        | PaintCmd::InnerShadow {
            source,
            offset,
            spread,
            ..
        }) = cmd
        else {
            return None;
        };
        let kernel = self.kernel(radius);
        let around =
            blur_reach(self.sigma(radius)).saturating_add(self.shadow_shift(*offset, *spread));
        let blur = Blur {
            reach: kernel.reach.saturating_add(self.length(*spread)),
            ..kernel
        };
        Some((grown(source_box(dl, self, source), around), blur))
    }

    /// The box of a Boolean, or of its stroke of `weight`.
    pub(super) fn boolean_box(&self, dl: &DisplayList, id: BooleanId, weight: f32) -> FrameArea {
        let shape = source_box(dl, self, &EffectSource::Boolean(id));
        grown(shape, self.length(weight))
    }

    /// Texels by which offset and spread may move the edge of a shadow.
    fn shadow_shift(&self, offset: [f32; 2], spread: f32) -> u32 {
        let moved = self.length(offset[0]).max(self.length(offset[1]));
        moved.saturating_add(self.length(spread))
    }

    /// Whole texels of a scene length in either direction, and one for effects that round it themselves.
    fn length(&self, v: f32) -> u32 {
        ((f64::from(v) * f64::from(self.eff_scale)).abs().ceil() + 1.0) as u32
    }

    fn sigma(&self, radius: f32) -> f32 {
        clamp_effect_sigma(radius, self.eff_scale)
    }

    fn kernel(&self, radius: f32) -> Blur {
        let sigma = self.sigma(radius);
        let taps = 2 * u64::from(blur_reach(sigma)) + 1;
        Blur {
            reach: blur_support(sigma) + EDGE_SLACK,
            large_taps: is_large_blur(sigma).then_some(taps),
        }
    }

    /// The blur of a layer, unless it changes nothing.
    pub(super) fn blur(&self, radius: f32) -> Option<Blur> {
        (self.sigma(radius) > MIN_SIGMA).then(|| self.kernel(radius))
    }

    /// A background blur, which first fills the holes in its backdrop.
    pub(super) fn backdrop_blur(&self, radius: f32) -> Blur {
        let reach = lattice_blur_px(self.kernel, radius, self.eff_scale).ceil() as u32;
        Blur {
            reach: reach + EDGE_SLACK + blur_support(self.sigma(BACKDROP_FILL_RADIUS)),
            large_taps: None,
        }
    }

    /// Texels of the canvas that a box in the space of `transform` touches, with one more for rounding and `pad` more on all sides; all of them when that is unknown.
    pub(super) fn touched(
        &self,
        transform: Transform2D,
        [x0, y0, x1, y1]: [f32; 4],
        pad: u32,
    ) -> FrameArea {
        let whole = FrameArea::full(self.size);
        let to_canvas = CanvasTransform::new(self.viewport_ts, transform, [0; 2]).to_canvas();
        let corners = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
            .map(|(x, y)| to_canvas * Point::new(f64::from(x), f64::from(y)));
        if !corners.iter().all(|corner| corner.is_finite()) {
            return whole;
        }
        let corners = [
            corners.map(|corner| corner.x),
            corners.map(|corner| corner.y),
        ];
        let pad = f64::from(pad) + 1.0;
        let least = corners.map(|axis| axis.into_iter().fold(f64::INFINITY, f64::min));
        let most = corners.map(|axis| axis.into_iter().fold(f64::NEG_INFINITY, f64::max));
        // The casts saturate, and the overlap cuts both corners at the canvas.
        overlap(
            FrameArea {
                min: least.map(|v| (v - pad).floor() as u32),
                max: most.map(|v| (v + pad).ceil() as u32),
            },
            whole,
        )
    }
}

/// The common texels of two boxes, without area when there are none.
pub(super) fn overlap(a: FrameArea, b: FrameArea) -> FrameArea {
    let min = [0, 1].map(|axis: usize| a.min[axis].max(b.min[axis]));
    let max = [0, 1].map(|axis: usize| a.max[axis].min(b.max[axis]).max(min[axis]));
    FrameArea { min, max }
}

/// The smallest box around both.
pub(super) fn hull(a: FrameArea, b: FrameArea) -> FrameArea {
    FrameArea {
        min: [0, 1].map(|axis: usize| a.min[axis].min(b.min[axis])),
        max: [0, 1].map(|axis: usize| a.max[axis].max(b.max[axis])),
    }
}

pub(super) fn grown(area: FrameArea, by: u32) -> FrameArea {
    FrameArea {
        min: area.min.map(|v| v.saturating_sub(by)),
        max: area.max.map(|v| v.saturating_add(by)),
    }
}

pub(super) fn texels(area: FrameArea) -> u64 {
    let [width, height] = area.size().map(u64::from);
    width * height
}

/// The box of a clip on the canvas; empty without a path, because such a mask hides everything.
pub(super) fn clip_box(
    dl: &DisplayList,
    canvas: &Canvas,
    clip: Option<(PathId, Transform2D)>,
) -> FrameArea {
    let Some((path, transform)) = clip else {
        return FrameArea::full([0; 2]);
    };
    match dl.path(path) {
        // A path without `MoveTo` starts at an origin that its bounds leave out.
        Some(path) if matches!(path.verbs.first(), Some(PathVerb::MoveTo)) => {
            canvas.touched(transform, path.bounds, 0)
        }
        _ => FrameArea::full(canvas.size),
    }
}

/// The box of what casts a shadow and of the node itself; subtracting and intersecting operands count in full.
pub(super) fn source_box(dl: &DisplayList, canvas: &Canvas, source: &EffectSource) -> FrameArea {
    let boxed =
        |path: PathId, transform: Transform2D| clip_box(dl, canvas, Some((path, transform)));
    match *source {
        EffectSource::Path {
            path, transform, ..
        }
        | EffectSource::RoundRect {
            path, transform, ..
        } => boxed(path, transform),
        EffectSource::SpreadPath {
            path,
            spread_path,
            transform,
            ..
        } => hull(boxed(path, transform), boxed(spread_path, transform)),
        EffectSource::Boolean(id) => {
            let mut left: Vec<_> = dl.boolean(id).into_iter().collect();
            let mut all: Option<FrameArea> = None;
            while let Some(expr) = left.pop() {
                match expr {
                    BooleanExpr::Leaf {
                        path, transform, ..
                    } => {
                        let leaf = boxed(*path, *transform);
                        all = Some(all.map_or(leaf, |all| hull(all, leaf)));
                    }
                    BooleanExpr::Combine { children, .. } => left.extend(children),
                }
            }
            all.unwrap_or(FrameArea::full([0; 2]))
        }
    }
}
