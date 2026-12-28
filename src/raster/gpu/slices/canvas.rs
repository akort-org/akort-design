//! The canvas of one attempt and the boxes that clips, layers and shadows have on it.

use kurbo::Point;

use super::super::flatten::CanvasTransform;
use super::super::replay::GpuReplayTarget;
use super::super::replay_state::FrameArea;
use crate::ir::{BlurKernel, Transform2D};
use crate::raster::display_list::{
    BooleanId, DisplayList, EffectSource, GlassSpec, PaintCmd, PathId, PathVerb,
};
use crate::raster::effects::lattice_blur_px;
use crate::raster::layer_bounds::{Extent, Scene};
use crate::raster::raster_shadow::has_lattice;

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
/// Texels around a box, because some draws lie half a texel beside their outline and others round outwards.
const MARGIN: u32 = 2;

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

    /// The box of a shadow command that is drawn as a mask, and what its spread reads around it.
    ///
    /// Those with hard edges are; a blurred one of a Boolean is planned like one because of the mask of the node.
    pub(super) fn shadow_mask(&self, dl: &DisplayList, cmd: &PaintCmd) -> Option<(FrameArea, u32)> {
        let (PaintCmd::DropShadow {
            source,
            offset,
            radius,
            spread,
            ..
        }
        | PaintCmd::InnerShadow {
            source,
            offset,
            radius,
            spread,
            ..
        }) = cmd
        else {
            return None;
        };
        if has_lattice(*radius)
            && !matches!(
                source,
                EffectSource::Boolean(_) | EffectSource::SpreadBoolean { .. }
            )
        {
            return None;
        }
        let read = EDGE_SLACK.saturating_add(self.length(*spread));
        let drawn = |scene: &mut Scene<'_>| scene.drop_shadow(source, *offset, *radius, *spread);
        Some((self.area_of(dl, drawn), read))
    }

    /// The box of a Boolean, or of its stroke of `weight`.
    pub(super) fn boolean_box(&self, dl: &DisplayList, id: BooleanId, weight: f32) -> FrameArea {
        grown(
            self.area_of(dl, |scene| scene.boolean(id)),
            self.length(weight),
        )
    }

    fn area_of(&self, dl: &DisplayList, found: impl FnOnce(&mut Scene<'_>) -> Extent) -> FrameArea {
        let scale = (self.eff_scale, self.kernel);
        let scene = Scene::new(dl, self.viewport_ts, scale, self.size);
        self.area(scene.map_or(Extent::Unknown, |mut scene| found(&mut scene)))
    }

    /// The texels that lie in a box of the scene.
    pub(super) fn area(&self, extent: Extent) -> FrameArea {
        match extent {
            Extent::Empty => FrameArea::full([0; 2]),
            Extent::Unknown => FrameArea::full(self.size),
            Extent::Known(bounds) => {
                self.touched(Transform2D::identity(), bounds.map(|v| v as f32), MARGIN)
            }
        }
    }

    /// Whole texels of a scene length in either direction, and one for effects that round it themselves.
    fn length(&self, v: f32) -> u32 {
        ((f64::from(v) * f64::from(self.eff_scale)).abs().ceil() + 1.0) as u32
    }

    /// Texels around those that a background blur shows from which it computes them.
    pub(super) fn backdrop_reach(&self, radius: f32, transform: Transform2D) -> u32 {
        (lattice_blur_px(self.kernel, radius, self.eff_scale)
            * crate::raster::effects::bg_blur_l1_scale(transform))
        .ceil() as u32
            + EDGE_SLACK
    }

    /// Whether the viewport maps scene axes straight onto canvas axes so redrawn glasses apply.
    pub(super) fn is_axis_aligned(&self) -> bool {
        let ts = self.viewport_ts;
        ts.m01 == 0.0 && ts.m10 == 0.0 && ts.m00 > 0.0 && ts.m11 > 0.0
    }

    /// Texels around those that a glass effect shows from which it reads its backdrop.
    pub(super) fn glass_reach(&self, spec: &GlassSpec) -> u32 {
        let reach = spec
            .params
            .backdrop_reach_canvas_max(self.eff_scale, self.viewport_ts, spec.transform)
            .ceil()
            .clamp(0.0, f64::from(u32::MAX / 2)) as u32;
        reach.saturating_add(EDGE_SLACK)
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
