//! Which drop shadows are drawn from the lattice of `exact::lattice`, on both backends.

use std::cell::Cell;
use std::f64::consts::{FRAC_PI_2, PI};

use kurbo::{Affine, Arc, CubicBez, Ellipse, PathEl, Point, QuadBez, Rect, Shape, Vec2};

use super::display_list::{
    BooleanExpr, DisplayList, EffectSource, PathData, PathFillRule, PathId, PathVerb,
    ResolvedPaint, RoundedOutline,
};
use super::effects::{CanvasScale, lattice_blur_px};
use super::exact::gradient::{GradientShape, GradientTable};
use super::exact::lattice::{FadingGradient, LatticeShadow, RoundedBox, Silhouette};
use super::exact::noise::NoiseTile;
use super::exact::{FigmaRounding, SampleBox};
use super::transforms::transform2d_to_affine;
use crate::error::{DesignError, DesignResult};
use crate::ir::{BlurKernel, BlurLook, BooleanOp, CapabilityDiagnostic, ColorRgba, Transform2D};
use crate::limits::MAX_AST_DEPTH;

/// At scale 1 the lattice of this blur interpolates exactly between two parts of a cell, and no rule for these ties is known.
const TIED_RADIUS: f32 = 3.0;
/// Canvas texels between a curve and its lines.
const TOLERANCE: f64 = 0.002;
/// Of one curve, whose lines or quadratic buffer are reserved at once. A circle over the largest canvas needs about 9,000.
const MAX_CURVE_SEGMENTS: usize = 1_000_000;
/// Emitted segments of one outline: 16M lines take ~512 MiB here and ~640 MiB in `Silhouette::outline` (>2x the 512 MiB default request budget).
const MAX_SHADOW_FLATTEN_SEGMENTS: usize = 16_000_000;

/// Is a shadow with this blur drawn from the lattice, unless it has a closed form? All others have hard edges.
pub(super) fn has_lattice(radius: f32) -> bool {
    radius.is_finite() && radius > 0.0
}

/// Whether the lattice is known to equal Figma's for this blur; shadows where it is not are reported.
pub(super) fn is_exact_radius(radius: f32) -> bool {
    radius != TIED_RADIUS
}

/// Says that a blurred shadow is drawn without its spread, because its source has no outline that holds it.
pub(super) fn left_out_spread(source: EffectSource, spread: f32) -> Option<CapabilityDiagnostic> {
    let is_held = matches!(source, EffectSource::RoundRect { .. });
    (!is_held && source.kernel_spread(spread) != 0.0).then(|| CapabilityDiagnostic {
        code: "ShadowSpreadApproximated".to_owned(),
        node_id: None,
        message: format!(
            "a blurred shadow with a spread of {spread} has no outline for it and is drawn without"
        ),
    })
}

/// How far such a shadow reaches beyond its caster, in canvas texels; 0 for one with hard edges.
pub(super) fn lattice_reach_px(kernel: BlurKernel, radius: f32, eff_scale: f32) -> f64 {
    if !has_lattice(radius) {
        return 0.0;
    }
    lattice_blur_px(kernel, radius, eff_scale)
}

/// A shadow of the display list.
#[derive(Debug, Clone, Copy)]
pub(super) struct Caster {
    /// What throws the shadow, or the node and the hole of an inner one.
    pub(super) source: EffectSource,
    /// In canvas texels.
    pub(super) offset: [f64; 2],
    pub(super) radius: f32,
    pub(super) spread: f32,
    pub(super) color: ColorRgba,
    /// Whether the shadow lies in the node, around the moved hole.
    pub(super) is_inner: bool,
    /// Whether a picture casts it, see `PaintCmd::DropShadow`.
    pub(super) is_layered: bool,
}

/// A shadow on the lattice and the box it can reach, in canvas texels; the box of the node for an inner one.
#[derive(Debug)]
pub(super) struct RasterShadow {
    pub(super) lattice: LatticeShadow,
    pub(super) reach: [f64; 4],
    /// Those in which it shows.
    pub(super) samples: SampleBox,
    /// Premultiplied; the ink of an inner shadow, whose cells hold the light that falls into the node.
    pub(super) color: [f32; 4],
}

/// `None` for a shadow with hard edges.
pub(super) fn raster_shadow(
    dl: &DisplayList,
    caster: Caster,
    scale: CanvasScale,
    (rounding, look): (FigmaRounding, BlurLook),
) -> DesignResult<Option<RasterShadow>> {
    if !has_lattice(caster.radius) {
        return Ok(None);
    }
    let [shift_x, shift_y] = scale.shift;
    let [offset_x, offset_y] = caster.offset;
    let viewport = scale.viewport;
    let at_rest = Affine::new([
        f64::from(viewport.sx),
        f64::from(viewport.ky),
        f64::from(viewport.kx),
        f64::from(viewport.sy),
        shift_x,
        shift_y,
    ]);
    let to_canvas = Affine::translate((offset_x, offset_y)) * at_rest;
    let mut outlines = Outlines::new(dl, to_canvas);
    let silhouette = match caster.source {
        EffectSource::RoundRect {
            rect,
            radius,
            transform,
            ..
        } if caster.spread != 0.0 => outlines.closed_form(rect, radius, transform)?,
        source => outlines.source(source, true)?,
    };
    let ColorRgba { r, g, b, a } = caster.color;
    let [r, g, b, a] = [r, g, b, a].map(|v| v.clamp(0.0, 1.0));
    let color = [r * a, g * a, b * a, a];
    let radius = f64::from(caster.radius) * f64::from(scale.eff_scale);
    let blur = (look.kernel, radius);
    let silhouette = silhouette.unwrap_or_else(|| Silhouette::outline(&[], false));
    let [x0, y0, x1, y1] = outlines.bounds;
    let grown = |[x0, y0, x1, y1]: [f64; 4], by: f64| {
        if x0 <= x1 && y0 <= y1 {
            [x0 - by, y0 - by, x1 + by, y1 + by]
        } else {
            [0.0; 4]
        }
    };
    // The light in the hole of an inner shadow is blurred alone, and the ink shows where it is missing.
    let lattice = if caster.is_inner {
        LatticeShadow::new(silhouette, [0.0, 0.0, 0.0, 1.0], blur, rounding)
    } else if caster.is_layered {
        LatticeShadow::of_picture(silhouette, color, blur, rounding)
    } else {
        LatticeShadow::new(silhouette, color, blur, rounding)
    };
    if caster.is_inner {
        let mut own = Outlines::new(dl, at_rest);
        own.source(caster.source, false)?;
        let reach = grown(own.bounds, 1.0);
        return Ok(Some(RasterShadow {
            lattice,
            reach,
            samples: SampleBox::ALL,
            color,
        }));
    }
    let lattice = match fading_gradient(dl, caster.source, to_canvas, look.dither)? {
        Some(fade) => lattice.faded_by(fade),
        None => lattice,
    };
    // The cells reach a little further, but Figma draws no more than this box (material3 58966:3975 and 3972).
    let reach = grown([x0, y0, x1, y1], f64::from(look.kernel.reach(1.0)) * radius);
    Ok(Some(RasterShadow {
        lattice,
        reach,
        samples: SampleBox::new(reach),
        color,
    }))
}

/// The gradient of a caster that does not cast from all of its outline.
fn fading_gradient(
    dl: &DisplayList,
    source: EffectSource,
    to_canvas: Affine,
    dithers: bool,
) -> DesignResult<Option<FadingGradient>> {
    let EffectSource::Path {
        path, transform, ..
    } = source
    else {
        return Ok(None);
    };
    let Some(fill) = dl.fading_fill(path) else {
        return Ok(None);
    };
    let (shape, stops, paint) = match fill.gradient {
        ResolvedPaint::LinearGradient { stops, transform } => {
            (GradientShape::Linear, stops, transform)
        }
        ResolvedPaint::RadialGradient { stops, transform } => {
            (GradientShape::Radial, stops, transform)
        }
        ResolvedPaint::AngularGradient { stops, transform } => {
            (GradientShape::Angular, stops, transform)
        }
        ResolvedPaint::DiamondGradient { stops, transform } => {
            (GradientShape::Diamond, stops, transform)
        }
        ResolvedPaint::Solid(_)
        | ResolvedPaint::Constant(_)
        | ResolvedPaint::Image { .. }
        | ResolvedPaint::Pattern { .. } => {
            let message = "a fill that is no gradient was noted as a fading one";
            return Err(DesignError::Internal(message.to_owned()));
        }
    };
    let stops = dl.stops(stops).iter();
    let table = GradientTable::new(shape, stops.map(|stop| (stop.position, stop.color)));
    let Some(table) = table else {
        return Ok(None);
    };
    Ok(Some(FadingGradient {
        table,
        shape,
        node_to_canvas: to_canvas * transform2d_to_affine(transform),
        node_size: fill.node_size,
        paint: transform2d_to_affine(paint),
        opacity: fill.opacity,
        noise: NoiseTile::of(dithers).map_err(|error| DesignError::Render(error.to_string()))?,
    }))
}

/// Brings outlines of the display list to the canvas and keeps the box around all of them.
struct Outlines<'d> {
    dl: &'d DisplayList,
    to_canvas: Affine,
    bounds: [f64; 4],
}

impl<'d> Outlines<'d> {
    fn new(dl: &'d DisplayList, to_canvas: Affine) -> Self {
        Self {
            dl,
            to_canvas,
            bounds: [
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ],
        }
    }

    /// What casts a shadow, or the node itself.
    fn source(&mut self, source: EffectSource, casts: bool) -> DesignResult<Option<Silhouette>> {
        let (path, fill_rule, transform) = match source {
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
            } => (path, fill_rule, transform),
            EffectSource::SpreadPath {
                path,
                spread_path,
                fill_rule,
                transform,
            } => (if casts { spread_path } else { path }, fill_rule, transform),
            EffectSource::Boolean(id) => {
                let expr = self.dl.boolean(id).ok_or_else(|| {
                    let message = format!("display list has no boolean expression {}", id.0);
                    DesignError::Internal(message)
                })?;
                return self.boolean(expr, 0);
            }
        };
        // A spread grows an ellipse to another one.
        let is_ellipse = |path| self.dl.rounded_rect(path).is_some_and(|r| r.is_ellipse());
        if let EffectSource::SpreadPath { path: own, .. } = source
            && is_ellipse(own)
        {
            return self.ellipse(path, transform);
        }
        self.outline(path, fill_rule, transform)
    }

    /// What casts a shadow that has a closed form with the tent: a rect with four equal corners.
    fn closed_form(
        &mut self,
        rect: [f32; 4],
        radius: f32,
        transform: Transform2D,
    ) -> DesignResult<Option<Silhouette>> {
        let [x0, y0, x1, y1] = rect;
        if !(x0 < x1 && y0 < y1) {
            return Ok(None);
        }
        let to_canvas = self.to_canvas * transform2d_to_affine(transform);
        let rounded = RoundedOutline {
            rect,
            radii: [radius; 4],
            radii_down: [radius; 4],
            has_cubic_corners: false,
            is_stroked: false,
        };
        if let Some(found) = self.rounded_box(rect, Some(&rounded), to_canvas, true)? {
            return Ok(Some(found));
        }
        self.silhouette(round_elements(&rounded, to_canvas)?, PathFillRule::NonZero)
    }

    fn path(&self, path: PathId) -> DesignResult<&'d PathData> {
        let found = self.dl.path(path);
        found.ok_or_else(|| DesignError::Internal(format!("display list has no path {}", path.0)))
    }

    /// `None` without a path.
    fn outline(
        &mut self,
        path: PathId,
        fill_rule: PathFillRule,
        transform: Transform2D,
    ) -> DesignResult<Option<Silhouette>> {
        let to_canvas = self.to_canvas * transform2d_to_affine(transform);
        match self.dl.rounded_rect(path) {
            Some(rounded) if rounded.is_ellipse() => self.ellipse(path, transform),
            // A box that is drawn, from which a shader cuts the corners.
            Some(rounded) if rounded.is_primitive() => {
                if let Some(found) =
                    self.rounded_box(rounded.rect, Some(&rounded), to_canvas, true)?
                {
                    return Ok(Some(found));
                }
                let [x0, y0, x1, y1] = rounded.rect.map(f64::from);
                let sides = Rect::new(x0, y0, x1, y1).path_elements(TOLERANCE);
                let sides = sides.map(|element| to_canvas * element).collect();
                let sides = self.silhouette(sides, PathFillRule::NonZero)?;
                let parts = sides.into_iter().chain(self.round(&rounded, to_canvas)?);
                Ok(Some(Silhouette::Combined {
                    op: BooleanOp::Intersect,
                    parts: parts.collect(),
                }))
            }
            _ => self.silhouette(path_elements(self.path(path)?, to_canvas), fill_rule),
        }
    }

    /// A box with the corners of an outline, or the ellipse in it, if its sides run along the canvas.
    fn rounded_box(
        &mut self,
        rect: [f32; 4],
        corners: Option<&RoundedOutline>,
        to_canvas: Affine,
        snaps: bool,
    ) -> DesignResult<Option<Silhouette>> {
        let [across, skew_y, skew_x, down, ..] = to_canvas.as_coeffs();
        if skew_y != 0.0 || skew_x != 0.0 || across == 0.0 || down == 0.0 {
            return Ok(None);
        }
        let [x0, y0, x1, y1] = rect.map(f64::from);
        let ends = [
            grid_point(to_canvas * Point::new(x0, y0))?,
            grid_point(to_canvas * Point::new(x1, y1))?,
        ];
        let [low, high] = [f64::min, f64::max]
            .map(|pick| [0, 1].map(|axis: usize| pick(ends[0][axis], ends[1][axis])));
        self.hold([low, high]);
        let radii = corners.map(|outline| {
            // A mirrored box swaps its corners: TL, TR, BR, BL.
            [0_usize, 1, 2, 3].map(|at| {
                let at = if across < 0.0 { [1, 0, 3, 2][at] } else { at };
                let at = if down < 0.0 { [3, 2, 1, 0][at] } else { at };
                [
                    f64::from(outline.radii[at]) * across.abs(),
                    f64::from(outline.radii_down[at]) * down.abs(),
                ]
            })
        });
        Ok(Some(Silhouette::Rounded(RoundedBox {
            rect: [low[0], low[1], high[0], high[1]],
            radii,
            snaps,
        })))
    }

    /// Widens the box to hold some points.
    fn hold(&mut self, points: impl IntoIterator<Item = [f64; 2]>) {
        for [x, y] in points {
            let [x0, y0, x1, y1] = self.bounds;
            self.bounds = [x0.min(x), y0.min(y), x1.max(x), y1.max(y)];
        }
    }

    /// The outline with true corners, in which nothing is rounded to a grid.
    fn round(
        &mut self,
        rounded: &RoundedOutline,
        to_canvas: Affine,
    ) -> DesignResult<Option<Silhouette>> {
        if let Some(found) = self.rounded_box(rounded.rect, Some(rounded), to_canvas, false)? {
            return Ok(Some(found));
        }
        let elements = round_elements(rounded, to_canvas)?;
        let silhouette = self.silhouette(elements, PathFillRule::NonZero)?;
        Ok(silhouette.map(Silhouette::exact))
    }

    /// The true ellipse in the box of `path`, which casts the shadow even where Figma draws four cubics (`ce-*` in `N10`).
    fn ellipse(
        &mut self,
        path: PathId,
        transform: Transform2D,
    ) -> DesignResult<Option<Silhouette>> {
        let to_canvas = self.to_canvas * transform2d_to_affine(transform);
        let rect = self.path(path)?.bounds;
        if let Some(found) = self.rounded_box(rect, None, to_canvas, true)? {
            return Ok(Some(found));
        }
        let elements = ellipse_elements(rect, to_canvas)?;
        self.silhouette(elements, PathFillRule::NonZero)
    }

    fn silhouette(
        &mut self,
        elements: Vec<PathEl>,
        fill_rule: PathFillRule,
    ) -> DesignResult<Option<Silhouette>> {
        let lines = canvas_lines(elements)?;
        if lines.is_empty() {
            return Ok(None);
        }
        self.hold(lines.iter().flatten().copied());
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
        let mut children = children.iter();
        // Only the clip of a frame is a rounded rect that comes first; the operands of a Boolean are paths.
        if op == BooleanOp::Intersect
            && let Some(BooleanExpr::Leaf {
                path, transform, ..
            }) = children.as_slice().first()
            && let Some(clip) = self.dl.rounded_rect(*path)
        {
            let to_canvas = self.to_canvas * transform2d_to_affine(*transform);
            parts.extend(self.round(&clip, to_canvas)?);
            children.next();
        }
        for child in children {
            parts.extend(self.boolean(child, depth + 1)?);
        }
        Ok((!parts.is_empty()).then_some(Silhouette::Combined { op, parts }))
    }
}

fn shadow_flatten_limit(actual: u64, max: u64) -> DesignError {
    DesignError::LimitExceeded {
        limit: "SHADOW_FLATTEN_SEGMENTS",
        actual,
        max,
    }
}

fn curve_limit() -> DesignError {
    DesignError::LimitExceeded {
        limit: "SHADOW_CURVE_SEGMENTS",
        actual: u64::MAX,
        max: MAX_CURVE_SEGMENTS as u64,
    }
}

fn check_finite_point(p: Point) -> DesignResult<()> {
    if !p.x.is_finite() || !p.y.is_finite() {
        return Err(DesignError::InvalidParams(format!(
            "outline of a shadow has the point [{}, {}], which is not finite",
            p.x, p.y
        )));
    }
    Ok(())
}

/// Matches `kurbo::QuadBez::approx_parabola_integral` so per-curve guards reflect what `kurbo::flatten` actually emits.
fn approx_parabola_integral(x: f64) -> f64 {
    const D: f64 = 0.67;
    x / (1.0 - D + (D.powi(4) + 0.25 * x * x).sqrt().sqrt())
}

/// Matches `kurbo::QuadBez::estimate_subdiv(...).val`; collinear or degenerate quadratics return 0 (one segment).
fn quad_subdiv_val(q: QuadBez, sqrt_tol: f64) -> f64 {
    let d01 = q.p1 - q.p0;
    let d12 = q.p2 - q.p1;
    let dd = d01 - d12;
    let cross = (q.p2 - q.p0).cross(dd);
    let x0 = d01.dot(dd) * cross.recip();
    let x2 = d12.dot(dd) * cross.recip();
    let scale = (cross / (dd.hypot() * (x2 - x0))).abs();
    if !scale.is_finite() {
        return 0.0;
    }
    let a0 = approx_parabola_integral(x0);
    let a2 = approx_parabola_integral(x2);
    let da = (a2 - a0).abs();
    let sqrt_scale = scale.sqrt();
    if x0.signum() == x2.signum() {
        da * sqrt_scale
    } else {
        let xmin = sqrt_tol / sqrt_scale;
        sqrt_tol * da / approx_parabola_integral(xmin)
    }
}

fn check_subdiv_count(val: f64, sqrt_tol: f64) -> DesignResult<()> {
    if val.is_infinite() {
        return Err(curve_limit());
    }
    let est = (0.5 * val / sqrt_tol).ceil();
    if est.is_infinite() || est > MAX_CURVE_SEGMENTS as f64 {
        return Err(curve_limit());
    }
    Ok(())
}

/// Bounds what `kurbo::flatten` will reserve or loop per curve before flattening starts.
fn check_curves(elements: &[PathEl]) -> DesignResult<()> {
    const TO_QUAD_TOL: f64 = 0.1;
    let sqrt_tol = TOLERANCE.sqrt();
    let sqrt_remain_tol = sqrt_tol * (1.0 - TO_QUAD_TOL).sqrt();
    let mut last_pt: Option<Point> = None;

    for &el in elements {
        match el {
            PathEl::MoveTo(p) | PathEl::LineTo(p) => {
                check_finite_point(p)?;
                last_pt = Some(p);
            }
            PathEl::QuadTo(p1, p2) => {
                check_finite_point(p1)?;
                check_finite_point(p2)?;
                if let Some(p0) = last_pt {
                    let val = quad_subdiv_val(QuadBez::new(p0, p1, p2), sqrt_tol);
                    check_subdiv_count(val, sqrt_tol)?;
                }
                last_pt = Some(p2);
            }
            PathEl::CurveTo(p1, p2, p3) => {
                check_finite_point(p1)?;
                check_finite_point(p2)?;
                check_finite_point(p3)?;
                if let Some(p0) = last_pt {
                    let cubic = CubicBez::new(p0, p1, p2, p3);
                    let iter = cubic.to_quads(TOLERANCE * TO_QUAD_TOL);
                    if iter.size_hint().0 > MAX_CURVE_SEGMENTS {
                        return Err(curve_limit());
                    }
                    let mut sum = 0.0;
                    for (_, _, q) in iter {
                        let val = quad_subdiv_val(q, sqrt_remain_tol);
                        if val.is_infinite() {
                            return Err(curve_limit());
                        }
                        if !val.is_nan() {
                            sum += val;
                        }
                        check_subdiv_count(sum, sqrt_remain_tol)?;
                    }
                }
                last_pt = Some(p3);
            }
            PathEl::ClosePath => {
                last_pt = None;
            }
        }
    }
    Ok(())
}

fn ellipse_elements(rect: [f32; 4], to_canvas: Affine) -> DesignResult<Vec<PathEl>> {
    const ARC_TOLERANCE: f64 = 1e-5;
    if rect.iter().any(|v| !v.is_finite()) || to_canvas.as_coeffs().iter().any(|v| !v.is_finite()) {
        return Err(DesignError::InvalidParams(
            "shadow ellipse outline has non-finite geometry".to_owned(),
        ));
    }
    let [x0, y0, x1, y1] = rect.map(f64::from);
    let shape = Ellipse::from_rect(Rect::new(x0, y0, x1, y1));
    let mut elements = Vec::new();
    for element in shape.path_elements(ARC_TOLERANCE) {
        if elements.len() >= MAX_SHADOW_FLATTEN_SEGMENTS {
            return Err(shadow_flatten_limit(
                (elements.len() + 1) as u64,
                MAX_SHADOW_FLATTEN_SEGMENTS as u64,
            ));
        }
        elements.push(to_canvas * element);
    }
    Ok(elements)
}

fn round_elements(rounded: &RoundedOutline, to_canvas: Affine) -> DesignResult<Vec<PathEl>> {
    const ARC_TOLERANCE: f64 = 1e-5;
    if rounded.rect.iter().any(|v| !v.is_finite())
        || rounded.radii.iter().any(|v| !v.is_finite())
        || rounded.radii_down.iter().any(|v| !v.is_finite())
        || to_canvas.as_coeffs().iter().any(|v| !v.is_finite())
    {
        return Err(DesignError::InvalidParams(
            "shadow rounded outline has non-finite geometry".to_owned(),
        ));
    }
    let [x0, y0, x1, y1] = rounded.rect.map(f64::from);
    let corners = [
        ([x0, y0], [1.0, 1.0], PI),
        ([x1, y0], [-1.0, 1.0], -FRAC_PI_2),
        ([x1, y1], [-1.0, -1.0], 0.0),
        ([x0, y1], [1.0, -1.0], FRAC_PI_2),
    ];
    let mut elements = Vec::new();
    for (at, ([x, y], [right, down], from)) in corners.into_iter().enumerate() {
        let [across, along] = [rounded.radii[at], rounded.radii_down[at]].map(f64::from);
        let centre = Point::new(x + right * across, y + down * along);
        let arc = Arc::new(centre, (across, along), from, FRAC_PI_2, 0.0);
        let start = centre + Vec2::new(across * from.cos(), along * from.sin());
        elements.push(if at == 0 {
            PathEl::MoveTo(start)
        } else {
            PathEl::LineTo(start)
        });
        if across > 0.0 && along > 0.0 {
            for seg in arc.append_iter(ARC_TOLERANCE) {
                if elements.len() >= MAX_SHADOW_FLATTEN_SEGMENTS {
                    return Err(shadow_flatten_limit(
                        (elements.len() + 1) as u64,
                        MAX_SHADOW_FLATTEN_SEGMENTS as u64,
                    ));
                }
                elements.push(seg);
            }
        }
    }
    elements.push(PathEl::ClosePath);
    Ok(elements.into_iter().map(|el| to_canvas * el).collect())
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

fn canvas_lines(elements: Vec<PathEl>) -> DesignResult<Vec<[[f64; 2]; 2]>> {
    canvas_lines_with_limit(elements, MAX_SHADOW_FLATTEN_SEGMENTS)
}

fn canvas_lines_with_limit(
    elements: Vec<PathEl>,
    max_segments: usize,
) -> DesignResult<Vec<[[f64; 2]; 2]>> {
    check_curves(&elements)?;
    let mut lines = Vec::new();
    let (mut start, mut last) = ([0.0; 2], [0.0; 2]);
    let mut emitted = 0_usize;
    let mut outcome: DesignResult<()> = Ok(());
    let stop = Cell::new(false);
    let fed = elements.into_iter().take_while(|_| !stop.get());
    kurbo::flatten(fed, TOLERANCE, |element| {
        if outcome.is_err() {
            return;
        }
        let mut push_seg = |from: [f64; 2], to: [f64; 2]| -> DesignResult<()> {
            if from != to {
                emitted += 1;
                if emitted > max_segments {
                    return Err(shadow_flatten_limit(emitted as u64, max_segments as u64));
                }
                lines.push([from, to]);
            }
            Ok(())
        };
        let mut accept = || {
            match element {
                PathEl::MoveTo(p) => {
                    push_seg(last, start)?;
                    start = grid_point(p)?;
                    last = start;
                }
                PathEl::LineTo(p) => {
                    let next = grid_point(p)?;
                    push_seg(last, next)?;
                    last = next;
                }
                _ => {
                    push_seg(last, start)?;
                    last = start;
                }
            }
            Ok(())
        };
        if let Err(err) = accept() {
            outcome = Err(err);
            stop.set(true);
        }
    });
    outcome?;
    if last != start {
        emitted += 1;
        if emitted > max_segments {
            return Err(shadow_flatten_limit(emitted as u64, max_segments as u64));
        }
        lines.push([last, start]);
    }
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

#[cfg(test)]
#[path = "raster_shadow_tests.rs"]
mod tests;
