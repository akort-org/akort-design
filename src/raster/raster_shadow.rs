//! Which drop shadows are drawn from the lattice of `exact::lattice`, on both backends.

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
/// Of one curve, whose lines are reserved at once. A circle over the largest canvas needs about 9,000.
const MAX_CURVE_SEGMENTS: usize = 1_000_000;
/// Of a whole outline. The estimate is high, about 50 for a curve of 5 texels, so this still allows 300,000 of those.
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

fn shadow_flatten_limit(actual: u64) -> DesignError {
    DesignError::LimitExceeded {
        limit: "SHADOW_FLATTEN_SEGMENTS",
        actual,
        max: MAX_SHADOW_FLATTEN_SEGMENTS as u64,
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

fn quad_subdiv_upper_bound(q: QuadBez, tol: f64) -> DesignResult<usize> {
    let len = (q.p1 - q.p0).hypot() + (q.p2 - q.p1).hypot();
    if !len.is_finite() {
        return Err(curve_limit());
    }
    let est = (len / tol).sqrt().ceil();
    if !est.is_finite() || est > MAX_CURVE_SEGMENTS as f64 {
        return Err(curve_limit());
    }
    Ok((est as usize).max(1))
}

fn check_flatten_work(elements: &[PathEl]) -> DesignResult<()> {
    const TO_QUAD_TOL: f64 = 0.1;
    let mut total = 0_usize;
    let mut last_pt: Option<Point> = None;
    let mut add = |count: usize| -> DesignResult<()> {
        total = total
            .checked_add(count)
            .ok_or_else(|| shadow_flatten_limit(u64::MAX))?;
        if total > MAX_SHADOW_FLATTEN_SEGMENTS {
            return Err(shadow_flatten_limit(total as u64));
        }
        Ok(())
    };

    for &el in elements {
        match el {
            PathEl::MoveTo(p) | PathEl::LineTo(p) => {
                check_finite_point(p)?;
                add(1)?;
                last_pt = Some(p);
            }
            PathEl::QuadTo(p1, p2) => {
                check_finite_point(p1)?;
                check_finite_point(p2)?;
                if let Some(p0) = last_pt {
                    add(quad_subdiv_upper_bound(
                        QuadBez::new(p0, p1, p2),
                        TOLERANCE,
                    )?)?;
                }
                last_pt = Some(p2);
            }
            PathEl::CurveTo(p1, p2, p3) => {
                check_finite_point(p1)?;
                check_finite_point(p2)?;
                check_finite_point(p3)?;
                if let Some(p0) = last_pt {
                    let chord = (p1 - p0).hypot() + (p2 - p1).hypot() + (p3 - p2).hypot();
                    if !chord.is_finite() {
                        return Err(shadow_flatten_limit(u64::MAX));
                    }
                    let cubic = CubicBez::new(p0, p1, p2, p3);
                    let iter = cubic.to_quads(TOLERANCE * TO_QUAD_TOL);
                    let n_quads = iter.size_hint().0;
                    if n_quads > MAX_CURVE_SEGMENTS {
                        return Err(curve_limit());
                    }
                    let remain_tol = TOLERANCE * (1.0 - TO_QUAD_TOL);
                    for (_, _, q) in iter {
                        add(quad_subdiv_upper_bound(q, remain_tol)?)?;
                    }
                }
                last_pt = Some(p3);
            }
            PathEl::ClosePath => {
                add(1)?;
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
            return Err(shadow_flatten_limit((elements.len() + 1) as u64));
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
                    return Err(shadow_flatten_limit((elements.len() + 1) as u64));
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
    check_flatten_work(&elements)?;
    let mut lines = Vec::new();
    let (mut start, mut last) = ([0.0; 2], [0.0; 2]);
    let mut outcome: DesignResult<()> = Ok(());
    kurbo::flatten(elements, TOLERANCE, |element| {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::RequestMemoryBudget;
    use crate::raster::display_list::DisplayListBuilder;

    #[test]
    fn an_ellipse_is_no_four_cubics() {
        let shift = Affine::translate((5.0, 7.0));
        let ellipse = ellipse_elements([0.0, 0.0, 1440.0, 1280.0], shift).unwrap();
        let lines = canvas_lines(ellipse).unwrap();
        // Four cubics would lie up to 0.19 texels outside.
        for [x, y] in lines.iter().flatten() {
            let (u, v) = ((x - 725.0) / 720.0, (y - 647.0) / 640.0);
            assert!((u.hypot(v) - 1.0).abs() * 720.0 < 1e-3, "{x}, {y}");
        }
        assert!(lines.windows(2).all(|two| two[0][1] == two[1][0]));
        assert_eq!(lines[0][0], lines[lines.len() - 1][1]);
    }

    /// `ck-*` and `noclip-stroke` in Figma's oracle, and `mixed` in `SH7`.
    #[test]
    fn only_even_corners_without_a_stroke_are_cut_from_a_box() {
        let budget = RequestMemoryBudget::default();
        let mut builder = DisplayListBuilder::new([0.0, 0.0, 40.0, 30.0], None, budget).unwrap();
        let mut push = |radii: [f32; 4], is_stroked: bool| {
            let rounded = RoundedOutline {
                rect: [0.0, 0.0, 40.0, 30.0],
                radii,
                radii_down: radii,
                has_cubic_corners: false,
                is_stroked,
            };
            let path = PathData::from_tiny_skia_path(&rounded.path().unwrap());
            builder.push_rounded_path(path, Some(rounded)).unwrap()
        };
        let cases = [
            (push([8.0; 4], false), true),
            (push([8.0; 4], true), false),
            (push([8.0, 8.0, 0.0, 8.0], false), false),
        ];
        let dl = builder.finish();
        for (path, is_cut) in cases {
            let mut outlines = Outlines::new(&dl, Affine::IDENTITY);
            let found = outlines.outline(path, PathFillRule::NonZero, Transform2D::identity());
            let found = found.unwrap().unwrap();
            assert_eq!(matches!(found, Silhouette::Rounded(_)), is_cut);
            assert_eq!(outlines.bounds, [0.0, 0.0, 40.0, 30.0]);
        }
    }

    /// Read from the buttons of material3 57998:43095, the circles of 57998:42888 and the clips of 58650:9294: Figma's card rounds the sides of a shape to its grid, and those of a clip are not.
    #[test]
    fn round_corners_hold_the_samples_of_true_circles() {
        #[derive(Debug, Clone, Copy, PartialEq)]
        enum Kind {
            Rect,
            Ellipse,
            Clip,
        }
        for (kind, size, radius) in [
            (Kind::Rect, [167.0_f32, 96.0], 28.0_f32),
            (Kind::Rect, [240.0, 130.0], 65.0),
            (Kind::Ellipse, [56.0, 56.0], 28.0),
            (Kind::Ellipse, [133.0, 64.0], 0.0),
            (Kind::Clip, [262.0, 136.0], 28.0),
            (Kind::Clip, [130.0, 130.0], 65.0),
        ] {
            let [w, h] = size;
            let (across, along) = match kind {
                Kind::Ellipse => (w / 2.0, h / 2.0),
                Kind::Rect | Kind::Clip => (radius, radius),
            };
            let rounded = RoundedOutline {
                rect: [0.0, 0.0, w, h],
                radii: [across; 4],
                radii_down: [along; 4],
                has_cubic_corners: false,
                is_stroked: false,
            };
            let budget = RequestMemoryBudget::default();
            let mut builder = DisplayListBuilder::new([0.0, 0.0, w, h], None, budget).unwrap();
            let path = PathData::from_tiny_skia_path(&rounded.path().unwrap());
            let path = builder.push_rounded_path(path, Some(rounded)).unwrap();
            let all = builder
                .push_path(PathData::rect([-9.0, -9.0, w + 9.0, h + 9.0]))
                .unwrap();
            let dl = builder.finish();
            let leaf = |path| BooleanExpr::Leaf {
                path,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
            };
            // Of the canvas and of the picture, whose texels are larger.
            for (at, place) in [
                // 16, 63 and 65 are the sides of a right triangle, so some samples lie on the circle.
                ([8.0, 5.0], [1.0, 2.5]),
                // Sides halfway to a sample, as in the menus of 54061:36963, and nearer to it, as in 53977:34279.
                ([8.0, 5.0], [1.0, 2.5 + 0.5 / 256.0]),
                ([8.0, 5.0], [1.0, 2.5 - 0.5 / 256.0]),
                ([8.0, 5.0], [1.0, 2.5 + 0.375 / 256.0]),
                ([8.0, 5.0], [1.0, 2.5 - 0.375 / 256.0]),
                ([4.375, 6.8125], [0.75, 2.303]),
                ([9.0, 7.5], [0.484375, 1.1015625]),
            ] {
                let mut outlines = Outlines::new(&dl, Affine::translate((at[0], at[1])));
                let found = if kind == Kind::Clip {
                    let children = vec![leaf(path), leaf(all)];
                    let op = BooleanOp::Intersect;
                    outlines.boolean(&BooleanExpr::Combine { op, children }, 0)
                } else {
                    outlines.outline(path, PathFillRule::NonZero, Transform2D::identity())
                };
                let found = found.unwrap().unwrap().rows([place; 2], 0..280);
                let [scale, shift] = place;
                let true_side = |axis: usize, length: f32| {
                    let ends = [at[axis], at[axis] + f64::from(length)];
                    ends.map(|v| v * scale + shift)
                };
                let side = |axis: usize, length: f32| {
                    let nearest = |v: f64| (v * 256.0).round_ties_even() / 256.0;
                    let ends = true_side(axis, length);
                    if kind == Kind::Clip {
                        ends
                    } else {
                        ends.map(nearest)
                    }
                };
                // Of the straight sides alone those halfway between two places move inwards.
                let is_in_sides = |axis: usize, length: f32, v: f64| {
                    let [low, high] = true_side(axis, length).map(|v| v * 256.0);
                    let inner = [(low + 0.5).floor(), (high - 0.5).ceil()];
                    kind != Kind::Rect || (inner[0] <= v * 256.0 && v * 256.0 < inner[1])
                };
                let ([x0, x1], [y0, y1]) = (side(0, w), side(1, h));
                let [rx, ry] = match kind {
                    Kind::Ellipse => [(x1 - x0) / 2.0, (y1 - y0) / 2.0],
                    Kind::Rect | Kind::Clip => [f64::from(radius) * scale; 2],
                };
                let holds = |x: f64, y: f64| {
                    let (dx, dy) = (
                        (x0 + rx - x).max(x - x1 + rx),
                        (y0 + ry - y).max(y - y1 + ry),
                    );
                    let is_cut = dx > 0.0
                        && dy > 0.0
                        && (dx * ry).powi(2) + (dy * rx).powi(2) > (rx * ry).powi(2);
                    let is_in_box = x0 <= x && x < x1 && y0 <= y && y < y1;
                    is_in_box && !is_cut && is_in_sides(0, w, x) && is_in_sides(1, h, y)
                };
                let mut wrong = 0;
                for (row, spans) in found.iter().enumerate() {
                    for column in 0..280 {
                        let expected = holds(column as f64 + 0.5, row as f64 + 0.5);
                        wrong += i32::from(spans.iter().any(|s| s.contains(&column)) != expected);
                    }
                }
                assert_eq!(wrong, 0, "{kind:?} {size:?} at {at:?} in {place:?}");
            }
        }
    }

    #[test]
    fn extreme_shadow_flatten_returns_limit_exceeded_instead_of_oom() {
        let budget = RequestMemoryBudget::default();
        let mut b = DisplayListBuilder::new([0.0, 0.0, 32.0, 32.0], None, budget).unwrap();
        let path = b.push_path(PathData::rect([0.0, 0.0, 10.0, 10.0])).unwrap();
        let dl = b.finish();
        let huge_scale = Transform2D {
            m00: 1.0e30,
            m01: 1.0e30,
            m02: 0.0,
            m10: -1.0e30,
            m11: 1.0e30,
            m12: 0.0,
        };
        let caster = Caster {
            source: EffectSource::RoundRect {
                path,
                rect: [0.0, 0.0, 12.0, 10.0],
                radius: 3.0,
                is_circle: false,
                fill_rule: PathFillRule::NonZero,
                transform: huge_scale,
            },
            offset: [0.0, 0.0],
            radius: 3.0,
            spread: 1.0,
            color: ColorRgba::new(0.0, 0.0, 0.0, 0.5),
            is_inner: false,
            is_layered: false,
        };
        let scale = CanvasScale {
            viewport: tiny_skia::Transform::identity(),
            shift: [0.0, 0.0],
            eff_scale: 1.0,
        };
        let err = raster_shadow(
            &dl,
            caster,
            scale,
            (FigmaRounding::Export, BlurLook::default()),
        )
        .expect_err("extreme shadow coordinates must return LimitExceeded");
        assert!(
            matches!(
                err,
                DesignError::LimitExceeded {
                    limit: "SHADOW_CURVE_SEGMENTS",
                    ..
                }
            ),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn an_outline_of_many_small_curves_is_not_refused() {
        let mut elements = Vec::new();
        for at in 0..100_000 {
            let x = f64::from(at % 1000) * 8.0;
            let y = f64::from(at / 1000) * 8.0;
            elements.push(PathEl::MoveTo(Point::new(x, y)));
            elements.push(PathEl::QuadTo(
                Point::new(x + 2.5, y + 2.5),
                Point::new(x + 5.0, y),
            ));
            elements.push(PathEl::ClosePath);
        }
        assert!(canvas_lines(elements).unwrap().len() >= 100_000);
    }
}
