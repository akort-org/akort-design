//! Which shadows of paths are drawn from the lattice of `exact::lattice`, on both backends.

use kurbo::{Affine, PathEl, Point};
use tiny_skia::{Path, PathSegment};

use super::effects::CanvasScale;
use super::exact::curve::{GridPoint, snap_point};
use super::exact::lattice::{LatticeShadow, Silhouette};
use super::exact::store;
use super::transforms::transform2d_to_affine;
use crate::error::DesignResult;
use crate::ir::{ColorRgba, Transform2D};

/// The rule was measured on layers that blur by 216 canvas texels and are at least this long with their blur; others keep the Gaussian.
const MEASURED_RADIUS: f64 = 216.0;
const MEASURED_LENGTH: f64 = 4984.0;
/// Canvas texels between a curve and its lines.
const TOLERANCE: f64 = 0.002;

/// A node's outline and the way it casts a drop shadow.
#[derive(Debug, Clone, Copy)]
pub(super) struct PathCaster<'p> {
    pub(super) path: &'p Path,
    pub(super) even_odd: bool,
    pub(super) transform: Transform2D,
    /// In canvas texels.
    pub(super) offset: [f64; 2],
    pub(super) blur_radius: f32,
    pub(super) color: ColorRgba,
}

/// The shadow and the box it can reach, in canvas texels; `None` for one the rule was not measured on.
pub(super) fn large_shadow(
    caster: PathCaster<'_>,
    scale: CanvasScale,
    canvas: [u32; 2],
) -> DesignResult<Option<(LatticeShadow, [f64; 4])>> {
    let radius = f64::from(caster.blur_radius) * f64::from(scale.eff_scale);
    if radius < MEASURED_RADIUS || radius > f64::from(u16::MAX) || radius.fract() != 0.0 {
        return Ok(None);
    }
    let [shift_x, shift_y] = scale.shift;
    let [offset_x, offset_y] = caster.offset;
    let viewport = scale.viewport;
    let to_canvas = Affine::new([
        f64::from(viewport.sx),
        f64::from(viewport.ky),
        f64::from(viewport.kx),
        f64::from(viewport.sy),
        shift_x + offset_x,
        shift_y + offset_y,
    ]) * transform2d_to_affine(caster.transform);
    let bounds = caster.path.bounds();
    let corners = [
        (bounds.left(), bounds.top()),
        (bounds.right(), bounds.top()),
        (bounds.right(), bounds.bottom()),
        (bounds.left(), bounds.bottom()),
    ]
    .map(|(x, y)| to_canvas * Point::new(f64::from(x), f64::from(y)));
    let least = |of: fn(Point) -> f64| corners.map(of).into_iter().fold(f64::INFINITY, f64::min);
    let most = |of: fn(Point) -> f64| {
        corners
            .map(of)
            .into_iter()
            .fold(f64::NEG_INFINITY, f64::max)
    };
    // Two cells more, because the last one is interpolated and wider than a texel.
    let reach = radius * (1.0 + 2.0 / 32.0) + 1.0;
    let [x0, y0] = [least(|p| p.x), least(|p| p.y)].map(|v| v - reach);
    let [x1, y1] = [most(|p| p.x), most(|p| p.y)].map(|v| v + reach);
    let length = (x1 - x0).max(y1 - y0) - 2.0 * (reach - radius);
    if !(MEASURED_LENGTH..f64::from(i32::MAX)).contains(&length) {
        return Ok(None);
    }
    let lines = canvas_lines(caster.path, to_canvas)?;
    let ColorRgba { r, g, b, a } = caster.color;
    let [r, g, b, a] = [r, g, b, a].map(|v| v.clamp(0.0, 1.0));
    let color = [r * a, g * a, b * a, a].map(store);
    let silhouette = Silhouette::new(lines, caster.even_odd);
    let shadow = LatticeShadow::new(silhouette, color, radius as u32, canvas.map(Some));
    Ok(shadow.map(|shadow| (shadow, [x0, y0, x1, y1])))
}

fn canvas_lines(path: &Path, to_canvas: Affine) -> DesignResult<Vec<[GridPoint; 2]>> {
    let at = |p: tiny_skia::Point| to_canvas * Point::new(f64::from(p.x), f64::from(p.y));
    let elements = path.segments().map(|segment| match segment {
        PathSegment::MoveTo(p) => PathEl::MoveTo(at(p)),
        PathSegment::LineTo(p) => PathEl::LineTo(at(p)),
        PathSegment::QuadTo(a, b) => PathEl::QuadTo(at(a), at(b)),
        PathSegment::CubicTo(a, b, c) => PathEl::CurveTo(at(a), at(b), at(c)),
        PathSegment::Close => PathEl::ClosePath,
    });
    let mut lines = Vec::new();
    let (mut start, mut last) = ([0; 2], [0; 2]);
    let mut outcome: DesignResult<()> = Ok(());
    kurbo::flatten(elements, TOLERANCE, |element| {
        let mut accept = || {
            match element {
                PathEl::MoveTo(p) => {
                    lines.push([last, start]);
                    start = snap_point([p.x, p.y])?;
                    last = start;
                }
                PathEl::LineTo(p) => {
                    let next = snap_point([p.x, p.y])?;
                    lines.push([last, next]);
                    last = next;
                }
                _ => {
                    lines.push([last, start]);
                    last = start;
                }
            }
            Ok(())
        };
        if outcome.is_ok() {
            outcome = accept();
        }
    });
    outcome?;
    lines.push([last, start]);
    lines.retain(|[from, to]| from[1] != to[1]);
    Ok(lines)
}
