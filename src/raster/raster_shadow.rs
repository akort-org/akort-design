//! Which drop shadows are drawn from the lattice of `exact::lattice`, on both backends.

use kurbo::{Affine, PathEl, Point};

use super::display_list::{
    BooleanExpr, DisplayList, EffectSource, PathData, PathFillRule, PathId, PathVerb,
};
use super::effects::{CanvasScale, tent_reach_px};
use super::exact::FigmaRounding;
use super::exact::lattice::{LatticeShadow, Silhouette};
use super::transforms::transform2d_to_affine;
use crate::error::{DesignError, DesignResult};
use crate::ir::{ColorRgba, Transform2D};
use crate::limits::MAX_AST_DEPTH;

/// At scale 1 the lattice of this blur interpolates exactly between two parts of a cell, and no rule for these ties is known.
const TIED_RADIUS: f32 = 3.0;
/// Canvas texels between a curve and its lines.
const TOLERANCE: f64 = 0.002;

/// Is a drop shadow with this blur and spread drawn from the lattice, unless it has a closed form?
pub(super) fn has_lattice(source: EffectSource, radius: f32, spread: f32) -> bool {
    radius.is_finite() && radius > 0.0 && source.kernel_spread(spread) == 0.0
}

/// Whether the lattice is known to equal Figma's for this blur; shadows where it is not are reported.
pub(super) fn is_exact_radius(radius: f32) -> bool {
    radius != TIED_RADIUS
}

/// How far such a shadow reaches beyond its caster, in canvas texels; 0 for one that keeps the Gaussian.
pub(super) fn lattice_reach_px(
    source: EffectSource,
    radius: f32,
    spread: f32,
    eff_scale: f32,
) -> f64 {
    if !has_lattice(source, radius, spread) {
        return 0.0;
    }
    // Two cells more, which are a 32nd of the radius or up to about three texels wide.
    tent_reach_px(radius, eff_scale) * (1.0 + 3.0 / 32.0) + 8.0
}

/// A drop shadow of the display list.
#[derive(Debug, Clone, Copy)]
pub(super) struct Caster {
    /// What throws the shadow.
    pub(super) source: EffectSource,
    /// In canvas texels.
    pub(super) offset: [f64; 2],
    pub(super) radius: f32,
    pub(super) spread: f32,
    pub(super) color: ColorRgba,
}

/// A shadow on the lattice and the box it can reach, in canvas texels.
#[derive(Debug)]
pub(super) struct RasterShadow {
    pub(super) lattice: LatticeShadow,
    pub(super) reach: [f64; 4],
}

/// `None` for a shadow that keeps the Gaussian.
pub(super) fn raster_shadow(
    dl: &DisplayList,
    caster: Caster,
    scale: CanvasScale,
    rounding: FigmaRounding,
) -> DesignResult<Option<RasterShadow>> {
    if !has_lattice(caster.source, caster.radius, caster.spread) {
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
    ]);
    let mut outlines = Outlines {
        dl,
        to_canvas,
        bounds: [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ],
    };
    let silhouette = match caster.source {
        EffectSource::Path {
            path,
            fill_rule,
            transform,
        }
        | EffectSource::RoundRect {
            path,
            fill_rule,
            transform,
            ..
        } => outlines.outline(path, fill_rule, transform)?,
        EffectSource::SpreadPath {
            spread_path,
            fill_rule,
            transform,
            ..
        } => outlines.outline(spread_path, fill_rule, transform)?,
        EffectSource::Boolean(id) => {
            let expr = dl.boolean(id).ok_or_else(|| {
                DesignError::Internal(format!("display list has no boolean expression {}", id.0))
            })?;
            outlines.boolean(expr, 0)?
        }
    };
    let ColorRgba { r, g, b, a } = caster.color;
    let [r, g, b, a] = [r, g, b, a].map(|v| v.clamp(0.0, 1.0));
    let color = [r * a, g * a, b * a, a];
    let radius = f64::from(caster.radius) * f64::from(scale.eff_scale);
    let silhouette = silhouette.unwrap_or_else(|| Silhouette::outline(&[], false));
    let [x0, y0, x1, y1] = outlines.bounds;
    let grow = lattice_reach_px(caster.source, caster.radius, caster.spread, scale.eff_scale);
    let reach = if x0 <= x1 && y0 <= y1 {
        [x0 - grow, y0 - grow, x1 + grow, y1 + grow]
    } else {
        [0.0; 4]
    };
    let lattice = LatticeShadow::new(silhouette, color, radius, rounding);
    Ok(Some(RasterShadow { lattice, reach }))
}

/// Brings outlines of the display list to the canvas and keeps the box around all of them.
struct Outlines<'d> {
    dl: &'d DisplayList,
    to_canvas: Affine,
    bounds: [f64; 4],
}

impl Outlines<'_> {
    /// `None` without a path.
    fn outline(
        &mut self,
        path: PathId,
        fill_rule: PathFillRule,
        transform: Transform2D,
    ) -> DesignResult<Option<Silhouette>> {
        let path = self
            .dl
            .path(path)
            .ok_or_else(|| DesignError::Internal(format!("display list has no path {}", path.0)))?;
        let to_canvas = self.to_canvas * transform2d_to_affine(transform);
        let lines = canvas_lines(path, to_canvas)?;
        if lines.is_empty() {
            return Ok(None);
        }
        for [x, y] in lines.iter().flatten().copied() {
            let [x0, y0, x1, y1] = self.bounds;
            self.bounds = [x0.min(x), y0.min(y), x1.max(x), y1.max(y)];
        }
        let even_odd = fill_rule == PathFillRule::EvenOdd;
        Ok(Some(Silhouette::outline(&lines, even_odd)))
    }

    /// Skips operands without a path, like the coverage of a Boolean.
    fn boolean(&mut self, expr: &BooleanExpr, depth: usize) -> DesignResult<Option<Silhouette>> {
        if depth > MAX_AST_DEPTH {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: depth as u64,
                max: MAX_AST_DEPTH as u64,
            });
        }
        let (op, children) = match expr {
            BooleanExpr::Leaf {
                path,
                fill_rule,
                transform,
            } => return self.outline(*path, *fill_rule, *transform),
            BooleanExpr::Combine { op, children } => (*op, children),
        };
        let mut parts = Vec::with_capacity(children.len());
        for child in children {
            parts.extend(self.boolean(child, depth + 1)?);
        }
        Ok((!parts.is_empty()).then_some(Silhouette::Combined { op, parts }))
    }
}

fn path_elements(path: &PathData, to_canvas: Affine) -> Vec<PathEl> {
    let mut points = path.points.iter();
    let mut next = || {
        let [x, y] = points.next().copied().unwrap_or([f32::NAN; 2]);
        to_canvas * Point::new(f64::from(x), f64::from(y))
    };
    let elements = path.verbs.iter().map(|verb| match verb {
        PathVerb::MoveTo => PathEl::MoveTo(next()),
        PathVerb::LineTo => PathEl::LineTo(next()),
        PathVerb::QuadTo => PathEl::QuadTo(next(), next()),
        PathVerb::CubicTo => PathEl::CurveTo(next(), next(), next()),
        PathVerb::Close => PathEl::ClosePath,
    });
    elements.collect()
}

fn canvas_lines(path: &PathData, to_canvas: Affine) -> DesignResult<Vec<[[f64; 2]; 2]>> {
    let mut lines = Vec::new();
    let (mut start, mut last) = ([0.0; 2], [0.0; 2]);
    let mut outcome: DesignResult<()> = Ok(());
    kurbo::flatten(path_elements(path, to_canvas), TOLERANCE, |element| {
        let mut accept = || {
            match element {
                PathEl::MoveTo(p) => {
                    lines.push([last, start]);
                    start = grid_point(p)?;
                    last = start;
                }
                PathEl::LineTo(p) => {
                    let next = grid_point(p)?;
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
    lines.retain(|[from, to]| from != to);
    Ok(lines)
}

/// Keeps f32 noise from deciding on which side of a tie a point is rounded later.
fn grid_point(point: Point) -> DesignResult<[f64; 2]> {
    const PARTS: f64 = 65_536.0;
    let at = [point.x, point.y];
    if at.iter().any(|v| !v.is_finite()) {
        return Err(DesignError::InvalidParams(format!(
            "outline of a shadow has the point {at:?}, which is not finite"
        )));
    }
    Ok(at.map(|v| (v * PARTS).round() / PARTS))
}
