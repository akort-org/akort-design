use std::f32::consts::TAU;
use std::fmt::Write as _;

use svgtypes::{PathParser, PathSegment as SvgPathSegment};
use tiny_skia::{Path, PathBuilder, PathSegment, Point, Rect, Transform};

use crate::error::DesignResult;
use crate::ir::{CornerRadii, EllipseArc, NodeKind, NodeRecord, Stroke, StrokeAlign, StrokeCap};

use super::corner_radii::{MIN_RADIUS, RoundedBox, clamp_corner_radii, radii_arr};
use super::polygons::{build_polygon_path, build_star_path};
use super::svg_export;
use super::vector_outline::resized_outline;

/// Inner radius ratio from which an ellipse arc counts as a bare outline.
const THIN_ARC_INNER_RADIUS: f32 = 1.0 - 1e-3;

/// Centreline and width that stroke a shape without fill area.
pub(crate) struct ThinStroke {
    pub(crate) path: Path,
    pub(crate) weight: f32,
}

pub(crate) fn build_node_path(node: &NodeRecord, w: f32, h: f32) -> DesignResult<Option<Path>> {
    Ok(build_node_path_checked(node, w, h)?.0)
}

pub(super) fn build_node_path_checked(
    node: &NodeRecord,
    w: f32,
    h: f32,
) -> DesignResult<(Option<Path>, bool)> {
    match node.kind {
        NodeKind::Document | NodeKind::Canvas | NodeKind::Group => {
            if w > 0.0 && h > 0.0 {
                Ok((
                    Rect::from_xywh(0.0, 0.0, w, h).map(PathBuilder::from_rect),
                    false,
                ))
            } else {
                Ok((None, false))
            }
        }
        NodeKind::Frame
        | NodeKind::Section
        | NodeKind::Rectangle
        | NodeKind::RoundedRectangle
        | NodeKind::Component
        | NodeKind::ComponentSet
        | NodeKind::Instance
        | NodeKind::Image => Ok((
            build_rounded_rect_path(w, h, node.corner_radii, node.corner_smoothing),
            false,
        )),
        NodeKind::Ellipse => Ok((build_ellipse_path(w, h, node.ellipse_arc), false)),
        NodeKind::Line => {
            let mut pb = PathBuilder::new();
            pb.move_to(0.0, 0.0);
            pb.line_to(w, h);
            Ok((pb.finish(), false))
        }
        NodeKind::Polygon => Ok((
            build_polygon_path(
                w,
                h,
                node.polygon_sides.unwrap_or(3),
                node.corner_radii.top_left,
            )?,
            false,
        )),
        NodeKind::Star => Ok((
            build_star_path(
                w,
                h,
                node.polygon_sides.unwrap_or(5),
                node.star_inner_radius.unwrap_or(0.382),
                node.corner_radii.top_left,
            )?,
            false,
        )),
        NodeKind::Vector => {
            let Some(v) = node.vector.as_ref() else {
                return Ok((None, false));
            };
            let (path, truncated) = build_vector_path_inner(&v.path_commands);
            Ok((
                match vector_scale_transform(node, w, h) {
                    // Where the radius cannot be rounded anew, `resized_radius_problem` says why.
                    Some(resize) => match resized_outline(node, resize) {
                        Ok(Some(round)) => Some(round),
                        Ok(None) | Err(_) => path.and_then(|p| p.transform(resize)),
                    },
                    None => path,
                },
                truncated,
            ))
        }
        NodeKind::BooleanOperation | NodeKind::Text | NodeKind::TextPath | NodeKind::Icon => {
            Ok((None, false))
        }
    }
}

/// Why the round corners of a stretched vector are stretched too, `None` where they keep their radius.
pub(crate) fn resized_radius_problem(node: &NodeRecord, w: f32, h: f32) -> Option<String> {
    let resize = vector_scale_transform(node, w, h)?;
    let error = resized_outline(node, resize).err()?;
    Some(format!(
        "the round corners of this resized vector are stretched: {error}"
    ))
}

pub(crate) fn vector_scale_transform(node: &NodeRecord, w: f32, h: f32) -> Option<Transform> {
    if !matches!(node.kind, NodeKind::Vector | NodeKind::BooleanOperation)
        || !node.width.is_finite()
        || !node.height.is_finite()
        || !w.is_finite()
        || !h.is_finite()
    {
        return None;
    }
    let scale_x = node.width > 0.0 && w > 0.0 && (w - node.width).abs() > 1e-3;
    let scale_y = node.height > 0.0 && h > 0.0 && (h - node.height).abs() > 1e-3;
    if !scale_x && !scale_y {
        return None;
    }
    let sx = if node.width > 0.0 && w > 0.0 {
        w / node.width
    } else {
        1.0
    };
    let sy = if node.height > 0.0 && h > 0.0 {
        h / node.height
    } else {
        1.0
    };
    Some(Transform::from_scale(sx, sy))
}

pub(crate) fn scale_vector_path_for_node(
    node: &NodeRecord,
    path: Path,
    w: f32,
    h: f32,
) -> Option<Path> {
    match vector_scale_transform(node, w, h) {
        Some(scale_ts) => path.transform(scale_ts),
        None => Some(path),
    }
}

pub(crate) fn build_rounded_rect_path(
    w: f32,
    h: f32,
    radii: CornerRadii,
    smoothing: f32,
) -> Option<Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let radii = radii_arr(clamp_corner_radii(w, h, radii));
    if radii.iter().all(|&r| r <= MIN_RADIUS) {
        return Rect::from_xywh(0.0, 0.0, w, h).map(PathBuilder::from_rect);
    }
    let outline = RoundedBox {
        rect: [0.0, 0.0, w, h],
        rx: radii,
        ry: radii,
        smoothing: [smoothing; 4],
    };
    let mut pb = PathBuilder::new();
    outline.push_to(&mut pb);
    pb.finish()
}

fn is_thin_arc(arc: Option<EllipseArc>) -> bool {
    arc.is_some_and(|a| a.inner_radius >= THIN_ARC_INNER_RADIUS)
}

fn is_full_sweep(sweep: f32) -> bool {
    sweep.abs() >= TAU - 1e-4 || sweep.abs() <= 1e-4
}

/// The angle in double precision: a quarter turn that is stated a little long has twice the pieces.
fn exact_sweep(arc: EllipseArc) -> f64 {
    f64::from(arc.end_angle) - f64::from(arc.start_angle)
}

/// Adds an arc in the pieces that Figma stores: halves of halves until none turns by more than 45 degrees.
fn push_arc(pb: &mut PathBuilder, arc: kurbo::Arc) {
    let mut pieces = 1_u32;
    while arc.sweep_angle.abs() / f64::from(pieces) > std::f64::consts::FRAC_PI_4 {
        pieces *= 2;
    }
    push_pieces(pb, arc, pieces);
}

/// Adds a whole turn as four cubics.
fn push_quarters(pb: &mut PathBuilder, arc: kurbo::Arc) {
    push_pieces(pb, arc, 4);
}

fn push_pieces(pb: &mut PathBuilder, arc: kurbo::Arc, pieces: u32) {
    let step = arc.sweep_angle / f64::from(pieces);
    let reach = 4.0 / 3.0 * (step * 0.25).tan();
    let turn = kurbo::Vec2::from_angle(arc.x_rotation);
    let at = |angle: f64, along: f64| {
        let (sin, cos) = angle.sin_cos();
        let x = arc.radii.x * (cos - along * sin);
        let y = arc.radii.y * (sin + along * cos);
        let p = arc.center + kurbo::Vec2::new(x, y).rotate_scale(turn);
        (p.x as f32, p.y as f32)
    };
    for piece in 0..pieces {
        let from = arc.start_angle + step * f64::from(piece);
        let to = from + step;
        let ((ax, ay), (bx, by), (x, y)) = (at(from, reach), at(to, -reach), at(to, 0.0));
        pb.cubic_to(ax, ay, bx, by, x, y);
    }
}

/// A `LINE`, or an ellipse whose inner radius equals the outer one.
pub(crate) fn is_thin_shape(node: &NodeRecord) -> bool {
    match node.kind {
        NodeKind::Line => true,
        NodeKind::Ellipse => is_thin_arc(node.ellipse_arc),
        _ => false,
    }
}

/// `None` if `node` is not thin, or has no size or stroke weight to draw. Always stroked centred, whatever `stroke.align` says.
pub(crate) fn thin_shape_stroke(
    node: &NodeRecord,
    w: f32,
    h: f32,
    stroke: &Stroke,
) -> Option<ThinStroke> {
    if !is_thin_shape(node) || !stroke.weight.is_finite() || stroke.weight <= 0.0 {
        return None;
    }
    if node.kind == NodeKind::Line {
        let [start, end] = line_stroke_ends(w, h, stroke)?;
        let mut pb = PathBuilder::new();
        pb.move_to(start.x, start.y);
        pb.line_to(end.x, end.y);
        let path = pb.finish()?;
        return Some(ThinStroke {
            path,
            weight: stroke.weight,
        });
    }
    thin_arc_stroke(w, h, node.ellipse_arc?, stroke)
}

/// Centreline ends of a `LINE` stroke: the band lies on one side of the segment and its caps stay within the ends.
pub(crate) fn line_stroke_ends(w: f32, h: f32, stroke: &Stroke) -> Option<[Point; 2]> {
    let len = w.hypot(h);
    if !len.is_finite() || len <= 1e-6 {
        return None;
    }
    let (ux, uy) = (w / len, h / len);
    let half = stroke.weight * 0.5;
    let (nx, ny) = (uy * half, -ux * half);
    let inset = match stroke.cap {
        StrokeCap::None | StrokeCap::TriangleArrow => 0.0,
        StrokeCap::Round
        | StrokeCap::Square
        | StrokeCap::LineArrow
        | StrokeCap::TriangleFilled
        | StrokeCap::Diamond
        | StrokeCap::Circle => half.min(len * 0.5),
    };
    let (ix, iy) = (ux * inset, uy * inset);
    Some([
        Point::from_xy(nx + ix, ny + iy),
        Point::from_xy(w + nx - ix, h + ny - iy),
    ])
}

fn thin_arc_stroke(w: f32, h: f32, arc: EllipseArc, stroke: &Stroke) -> Option<ThinStroke> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let (cx, cy) = (w * 0.5, h * 0.5);
    let (weight, grow) = match stroke.align {
        StrokeAlign::Inside => {
            let weight = stroke.weight.min(cx).min(cy);
            (weight, -weight * 0.5)
        }
        StrokeAlign::Center => (stroke.weight, 0.0),
        StrokeAlign::Outside => (stroke.weight, stroke.weight * 0.5),
    };
    let (rx, ry) = (cx + grow, cy + grow);
    let sweep = arc.end_angle - arc.start_angle;
    let is_full = is_full_sweep(sweep);
    let is_dashed = !stroke.dash_pattern.is_empty();
    let sweep = if is_full && (!is_dashed || sweep.abs() <= 1e-4) {
        std::f64::consts::TAU
    } else {
        exact_sweep(arc)
    };

    let mut pb = PathBuilder::new();
    pb.move_to(
        cx + rx * arc.start_angle.cos(),
        cy + ry * arc.start_angle.sin(),
    );
    let centreline = kurbo::Arc::new(
        (f64::from(cx), f64::from(cy)),
        (f64::from(rx), f64::from(ry)),
        f64::from(arc.start_angle),
        sweep,
        0.0,
    );
    if !is_dashed {
        // Fewer joints than Figma's pieces have leave fewer rounding errors in the edges.
        centreline.to_cubic_beziers(1e-3, |a, b, end| {
            let [a, b, end] = [a, b, end].map(|p| (p.x as f32, p.y as f32));
            pb.cubic_to(a.0, a.1, b.0, b.1, end.0, end.1);
        });
    } else {
        push_arc(&mut pb, centreline);
    }
    if is_full {
        pb.close();
    }
    let path = pb.finish()?;
    Some(ThinStroke { path, weight })
}

/// Whether an `ELLIPSE` is neither partial nor hollow.
pub(crate) fn is_whole_ellipse(node: &NodeRecord) -> bool {
    node.kind == NodeKind::Ellipse && node.ellipse_arc.is_none_or(is_whole)
}

fn is_whole(arc: EllipseArc) -> bool {
    is_full_sweep(arc.end_angle - arc.start_angle) && arc.inner_radius <= 1e-4
}

/// The radius of an `ELLIPSE` that is a whole circle without a hole, which Figma draws like a rounded rect of that radius; no export shows a turned one, which keeps cubics.
pub(crate) fn circle_radius(node: &NodeRecord, w: f32, h: f32) -> Option<f32> {
    let is_ellipse = node.kind == NodeKind::Ellipse && w > 0.0;
    (is_ellipse && is_circle(w, h, node.ellipse_arc)).then_some(w * 0.5)
}

fn is_circle(w: f32, h: f32, arc: Option<EllipseArc>) -> bool {
    w == h && arc.is_none_or(is_whole)
}

/// Four cubics, clockwise from the right, as Figma stores them; dashes fit each of them.
pub(crate) fn build_oval_path(w: f32, h: f32) -> Option<Path> {
    /// How far the handles are from the corners of the box, as a share of the radius.
    const NEAR: f64 = 1.0 - 0.552_284_749_8;
    let (middle_x, middle_y) = (w * 0.5, h * 0.5);
    let near = |middle: f32| f64::from(middle) * NEAR;
    let (near_x, near_y) = (near(middle_x) as f32, near(middle_y) as f32);
    let far = |side: f32, middle: f32| (f64::from(side) - near(middle)) as f32;
    let (far_x, far_y) = (far(w, middle_x), far(h, middle_y));
    let mut pb = PathBuilder::new();
    pb.move_to(w, middle_y);
    pb.cubic_to(w, far_y, far_x, h, middle_x, h);
    pb.cubic_to(near_x, h, 0.0, far_y, 0.0, middle_y);
    pb.cubic_to(0.0, near_y, near_x, 0.0, middle_x, 0.0);
    pb.cubic_to(far_x, 0.0, w, near_y, w, middle_y);
    pb.close();
    pb.finish()
}

/// `None` for a thin arc, which has no fill area.
pub(crate) fn build_ellipse_path(w: f32, h: f32, arc: Option<EllipseArc>) -> Option<Path> {
    if w <= 0.0 || h <= 0.0 || is_thin_arc(arc) {
        return None;
    }
    let rx = w * 0.5;
    let ry = h * 0.5;
    let cx = rx;
    let cy = ry;

    let Some(arc) = arc else {
        return build_oval_path(w, h);
    };
    let sweep = arc.end_angle - arc.start_angle;
    let inner_r = arc.inner_radius.clamp(0.0, 1.0);
    let is_full = is_full_sweep(sweep);

    if is_full && inner_r <= 1e-4 {
        return build_oval_path(w, h);
    }

    let mut pb = PathBuilder::new();
    if is_full {
        pb.push_path(&build_oval_path(w, h)?);
        // The hole starts at the left and runs the other way.
        let hole = kurbo::Arc::new(
            (f64::from(cx), f64::from(cy)),
            (f64::from(rx * inner_r), f64::from(ry * inner_r)),
            std::f64::consts::PI,
            -std::f64::consts::TAU,
            0.0,
        );
        pb.move_to(cx - rx * inner_r, cy);
        push_quarters(&mut pb, hole);
        pb.close();
        return pb.finish();
    }

    let start = f64::from(arc.start_angle);
    let sweep_f64 = exact_sweep(arc);
    let outer_start_x = cx + rx * arc.start_angle.cos();
    let outer_start_y = cy + ry * arc.start_angle.sin();

    let outer_arc = kurbo::Arc::new(
        (f64::from(cx), f64::from(cy)),
        (f64::from(rx), f64::from(ry)),
        start,
        sweep_f64,
        0.0,
    );

    if inner_r > 1e-4 {
        let irx = rx * inner_r;
        let iry = ry * inner_r;
        let end_angle = arc.end_angle;
        pb.move_to(outer_start_x, outer_start_y);
        push_arc(&mut pb, outer_arc);
        pb.line_to(cx + irx * end_angle.cos(), cy + iry * end_angle.sin());
        let inner_arc = kurbo::Arc::new(
            (f64::from(cx), f64::from(cy)),
            (f64::from(irx), f64::from(iry)),
            f64::from(end_angle),
            -sweep_f64,
            0.0,
        );
        push_arc(&mut pb, inner_arc);
        pb.close();
    } else {
        pb.move_to(cx, cy);
        pb.line_to(outer_start_x, outer_start_y);
        push_arc(&mut pb, outer_arc);
        pb.close();
    }
    pb.finish()
}

pub(crate) fn build_vector_path(commands: &[String]) -> Option<Path> {
    build_vector_path_inner(commands).0
}

pub(super) fn build_vector_path_checked(commands: &[String]) -> (Option<Path>, bool) {
    build_vector_path_inner(commands)
}

fn build_vector_path_inner(commands: &[String]) -> (Option<Path>, bool) {
    if commands.is_empty() {
        return (None, false);
    }
    let mut pb = PathBuilder::new();
    let mut truncated = false;
    for cmd_str in commands {
        let mut cur_x = 0.0_f64;
        let mut cur_y = 0.0_f64;
        let mut start_x = 0.0_f64;
        let mut start_y = 0.0_f64;
        let mut last_cubic_ctrl: Option<(f64, f64)> = None;
        let mut last_quad_ctrl: Option<(f64, f64)> = None;

        for seg_res in PathParser::from(cmd_str.as_str()) {
            let Ok(seg) = seg_res else {
                truncated = true;
                break;
            };
            match seg {
                SvgPathSegment::MoveTo { abs, x, y } => {
                    let nx = if abs { x } else { cur_x + x };
                    let ny = if abs { y } else { cur_y + y };
                    pb.move_to(nx as f32, ny as f32);
                    cur_x = nx;
                    cur_y = ny;
                    start_x = nx;
                    start_y = ny;
                    last_cubic_ctrl = None;
                    last_quad_ctrl = None;
                }
                SvgPathSegment::LineTo { abs, x, y } => {
                    let nx = if abs { x } else { cur_x + x };
                    let ny = if abs { y } else { cur_y + y };
                    pb.line_to(nx as f32, ny as f32);
                    cur_x = nx;
                    cur_y = ny;
                    last_cubic_ctrl = None;
                    last_quad_ctrl = None;
                }
                SvgPathSegment::HorizontalLineTo { abs, x } => {
                    let nx = if abs { x } else { cur_x + x };
                    pb.line_to(nx as f32, cur_y as f32);
                    cur_x = nx;
                    last_cubic_ctrl = None;
                    last_quad_ctrl = None;
                }
                SvgPathSegment::VerticalLineTo { abs, y } => {
                    let ny = if abs { y } else { cur_y + y };
                    pb.line_to(cur_x as f32, ny as f32);
                    cur_y = ny;
                    last_cubic_ctrl = None;
                    last_quad_ctrl = None;
                }
                SvgPathSegment::CurveTo {
                    abs,
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                } => {
                    let (cx1, cy1, cx2, cy2, nx, ny) = if abs {
                        (x1, y1, x2, y2, x, y)
                    } else {
                        (
                            cur_x + x1,
                            cur_y + y1,
                            cur_x + x2,
                            cur_y + y2,
                            cur_x + x,
                            cur_y + y,
                        )
                    };
                    pb.cubic_to(
                        cx1 as f32, cy1 as f32, cx2 as f32, cy2 as f32, nx as f32, ny as f32,
                    );
                    last_cubic_ctrl = Some((cx2, cy2));
                    last_quad_ctrl = None;
                    cur_x = nx;
                    cur_y = ny;
                }
                SvgPathSegment::SmoothCurveTo { abs, x2, y2, x, y } => {
                    let (cx1, cy1) = match last_cubic_ctrl {
                        Some((px, py)) => (2.0 * cur_x - px, 2.0 * cur_y - py),
                        None => (cur_x, cur_y),
                    };
                    let (cx2, cy2, nx, ny) = if abs {
                        (x2, y2, x, y)
                    } else {
                        (cur_x + x2, cur_y + y2, cur_x + x, cur_y + y)
                    };
                    pb.cubic_to(
                        cx1 as f32, cy1 as f32, cx2 as f32, cy2 as f32, nx as f32, ny as f32,
                    );
                    last_cubic_ctrl = Some((cx2, cy2));
                    last_quad_ctrl = None;
                    cur_x = nx;
                    cur_y = ny;
                }
                SvgPathSegment::Quadratic { abs, x1, y1, x, y } => {
                    let (cx1, cy1, nx, ny) = if abs {
                        (x1, y1, x, y)
                    } else {
                        (cur_x + x1, cur_y + y1, cur_x + x, cur_y + y)
                    };
                    pb.quad_to(cx1 as f32, cy1 as f32, nx as f32, ny as f32);
                    last_quad_ctrl = Some((cx1, cy1));
                    last_cubic_ctrl = None;
                    cur_x = nx;
                    cur_y = ny;
                }
                SvgPathSegment::SmoothQuadratic { abs, x, y } => {
                    let (cx1, cy1) = match last_quad_ctrl {
                        Some((px, py)) => (2.0 * cur_x - px, 2.0 * cur_y - py),
                        None => (cur_x, cur_y),
                    };
                    let (nx, ny) = if abs { (x, y) } else { (cur_x + x, cur_y + y) };
                    pb.quad_to(cx1 as f32, cy1 as f32, nx as f32, ny as f32);
                    last_quad_ctrl = Some((cx1, cy1));
                    last_cubic_ctrl = None;
                    cur_x = nx;
                    cur_y = ny;
                }
                SvgPathSegment::EllipticalArc {
                    abs,
                    rx,
                    ry,
                    x_axis_rotation,
                    large_arc,
                    sweep,
                    x,
                    y,
                } => {
                    let (nx, ny) = if abs { (x, y) } else { (cur_x + x, cur_y + y) };
                    let svg_arc = kurbo::SvgArc {
                        from: kurbo::Point::new(cur_x, cur_y),
                        to: kurbo::Point::new(nx, ny),
                        radii: kurbo::Vec2::new(rx.abs(), ry.abs()),
                        x_rotation: x_axis_rotation.to_radians(),
                        large_arc,
                        sweep,
                    };
                    if let Some(arc) = kurbo::Arc::from_svg_arc(&svg_arc) {
                        push_arc(&mut pb, arc);
                    } else {
                        pb.line_to(nx as f32, ny as f32);
                    }
                    cur_x = nx;
                    cur_y = ny;
                    last_cubic_ctrl = None;
                    last_quad_ctrl = None;
                }
                SvgPathSegment::ClosePath { .. } => {
                    pb.close();
                    cur_x = start_x;
                    cur_y = start_y;
                    last_cubic_ctrl = None;
                    last_quad_ctrl = None;
                }
            }
        }
    }
    (pb.finish(), truncated)
}

pub(crate) fn path_to_svg_d(path: &Path) -> String {
    let mut d = String::new();
    for seg in path.segments() {
        if !d.is_empty() {
            d.push(' ');
        }
        match seg {
            PathSegment::MoveTo(p) => {
                let _ = write!(
                    &mut d,
                    "M {} {}",
                    svg_export::fmt_f32(p.x),
                    svg_export::fmt_f32(p.y)
                );
            }
            PathSegment::LineTo(p) => {
                let _ = write!(
                    &mut d,
                    "L {} {}",
                    svg_export::fmt_f32(p.x),
                    svg_export::fmt_f32(p.y)
                );
            }
            PathSegment::QuadTo(p0, p1) => {
                let _ = write!(
                    &mut d,
                    "Q {} {} {} {}",
                    svg_export::fmt_f32(p0.x),
                    svg_export::fmt_f32(p0.y),
                    svg_export::fmt_f32(p1.x),
                    svg_export::fmt_f32(p1.y)
                );
            }
            PathSegment::CubicTo(p0, p1, p2) => {
                let _ = write!(
                    &mut d,
                    "C {} {} {} {} {} {}",
                    svg_export::fmt_f32(p0.x),
                    svg_export::fmt_f32(p0.y),
                    svg_export::fmt_f32(p1.x),
                    svg_export::fmt_f32(p1.y),
                    svg_export::fmt_f32(p2.x),
                    svg_export::fmt_f32(p2.y)
                );
            }
            PathSegment::Close => {
                d.push('Z');
            }
        }
    }
    d
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_boolean_paint_rect_path(
    world_ts: Transform,
    w: f32,
    h: f32,
    raw_bounds: (i32, i32, i32, i32),
    cw: u32,
    ch: u32,
    max_stroke_weight: f32,
    scale: f32,
) -> Option<Path> {
    let pad_local = max_stroke_weight.max(0.0);
    let mut min_x = -pad_local;
    let mut min_y = -pad_local;
    let mut max_x = w.max(1.0) + pad_local;
    let mut max_y = h.max(1.0) + pad_local;

    if let Some(inv) = world_ts.invert() {
        let max_pad = f64::from(cw.max(ch)) + 2.0;
        let pad_px = if max_stroke_weight.is_finite() && scale.is_finite() {
            (f64::from(max_stroke_weight.max(0.0)) * f64::from(scale.max(0.0)))
                .ceil()
                .clamp(0.0, max_pad) as f32
                + 2.0
        } else {
            2.0
        };
        let cx0 = (raw_bounds.0 as f32 - pad_px).max(0.0);
        let cy0 = (raw_bounds.1 as f32 - pad_px).max(0.0);
        let cx1 = (raw_bounds.2 as f32 + pad_px).min(cw as f32);
        let cy1 = (raw_bounds.3 as f32 + pad_px).min(ch as f32);
        let corners = [
            Point::from_xy(cx0, cy0),
            Point::from_xy(cx1, cy0),
            Point::from_xy(cx1, cy1),
            Point::from_xy(cx0, cy1),
        ];
        for mut pt in corners {
            inv.map_point(&mut pt);
            if pt.x.is_finite() && pt.y.is_finite() {
                min_x = min_x.min(pt.x);
                min_y = min_y.min(pt.y);
                max_x = max_x.max(pt.x);
                max_y = max_y.max(pt.y);
            }
        }
    }

    Rect::from_xywh(
        min_x,
        min_y,
        (max_x - min_x).max(1.0),
        (max_y - min_y).max(1.0),
    )
    .map(PathBuilder::from_rect)
}

pub(super) enum DecodedGlyphBlob {
    Path(Path),
    Empty,
    Invalid,
}

pub(super) fn decode_glyph_blob_path(raw: &[u8]) -> DecodedGlyphBlob {
    if raw.is_empty() {
        return DecodedGlyphBlob::Empty;
    }
    let mut pos = 0_usize;
    let mut pb = PathBuilder::new();
    let mut valid_binary = true;
    let read_f32 = |buf: &[u8], off: &mut usize| -> Option<f32> {
        let slice = buf.get(*off..(*off + 4))?;
        *off += 4;
        let v = f32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]);
        v.is_finite().then_some(v)
    };
    while pos < raw.len() {
        let cmd = raw[pos];
        pos += 1;
        match cmd {
            0 => pb.close(),
            1 => {
                let (Some(x), Some(y)) = (read_f32(raw, &mut pos), read_f32(raw, &mut pos)) else {
                    valid_binary = false;
                    break;
                };
                pb.move_to(x, y);
            }
            2 => {
                let (Some(x), Some(y)) = (read_f32(raw, &mut pos), read_f32(raw, &mut pos)) else {
                    valid_binary = false;
                    break;
                };
                pb.line_to(x, y);
            }
            3 => {
                let (Some(x1), Some(y1), Some(x), Some(y)) = (
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                ) else {
                    valid_binary = false;
                    break;
                };
                pb.quad_to(x1, y1, x, y);
            }
            4 => {
                let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x), Some(y)) = (
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                ) else {
                    valid_binary = false;
                    break;
                };
                pb.cubic_to(x1, y1, x2, y2, x, y);
            }
            _ => {
                valid_binary = false;
                break;
            }
        }
    }
    if valid_binary {
        return match pb.finish() {
            Some(path) => DecodedGlyphBlob::Path(path),
            None => DecodedGlyphBlob::Empty,
        };
    }
    let Ok(svg_str) = std::str::from_utf8(raw) else {
        return DecodedGlyphBlob::Invalid;
    };
    if svg_str.trim().is_empty() {
        return DecodedGlyphBlob::Empty;
    }
    match build_vector_path(&[svg_str.to_owned()]) {
        Some(path) => DecodedGlyphBlob::Path(path),
        None => DecodedGlyphBlob::Invalid,
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_2;

    use super::*;

    fn node(kind: NodeKind, arc: Option<(f32, f32, f32)>) -> NodeRecord {
        NodeRecord {
            kind,
            ellipse_arc: arc.map(|(start_angle, end_angle, inner_radius)| EllipseArc {
                start_angle,
                end_angle,
                inner_radius,
            }),
            ..NodeRecord::default()
        }
    }

    fn stroke(weight: f32, align: StrokeAlign, cap: StrokeCap) -> Stroke {
        Stroke {
            weight,
            align,
            cap,
            ..Stroke::default()
        }
    }

    fn assert_box(thin: &ThinStroke, want: [f32; 4], case: &str) {
        let b = thin.path.compute_tight_bounds().unwrap();
        let got = [b.left(), b.top(), b.right(), b.bottom()];
        let close = got.iter().zip(want).all(|(g, w)| (g - w).abs() < 0.01);
        assert!(close, "{case}: {got:?} != {want:?}");
    }

    #[test]
    fn line_centreline_is_shifted_and_its_caps_are_inset() {
        let line = node(NodeKind::Line, None);
        let cases = [
            (160.0, 0.0, StrokeCap::None, [0.0, -2.0, 160.0, -2.0]),
            (160.0, 0.0, StrokeCap::Round, [2.0, -2.0, 158.0, -2.0]),
            (160.0, 0.0, StrokeCap::LineArrow, [2.0, -2.0, 158.0, -2.0]),
            (
                160.0,
                0.0,
                StrokeCap::TriangleArrow,
                [0.0, -2.0, 160.0, -2.0],
            ),
            (0.0, 50.0, StrokeCap::Square, [2.0, 2.0, 2.0, 48.0]),
            (3.0, 0.0, StrokeCap::Round, [1.5, -2.0, 1.5, -2.0]),
        ];
        for (w, h, cap, want) in cases {
            for align in [StrokeAlign::Inside, StrokeAlign::Center] {
                let thin = thin_shape_stroke(&line, w, h, &stroke(4.0, align, cap)).unwrap();
                assert_box(&thin, want, &format!("{w}x{h} {cap:?}"));
            }
        }
        let plain = stroke(4.0, StrokeAlign::Center, StrokeCap::None);
        assert!(thin_shape_stroke(&line, 0.0, 0.0, &plain).is_none());
        assert!(thin_shape_stroke(&line, f32::NAN, 0.0, &plain).is_none());
    }

    #[test]
    fn thin_arc_has_no_fill_and_strokes_its_aligned_centreline() {
        let full = node(NodeKind::Ellipse, Some((0.0, TAU, 1.0)));
        assert!(build_node_path(&full, 40.0, 40.0).unwrap().is_none());
        for (align, weight, want_weight, want) in [
            (StrokeAlign::Inside, 4.0, 4.0, [2.0, 2.0, 38.0, 38.0]),
            (StrokeAlign::Inside, 50.0, 20.0, [10.0, 10.0, 30.0, 30.0]),
            (StrokeAlign::Center, 4.0, 4.0, [0.0, 0.0, 40.0, 40.0]),
            (StrokeAlign::Outside, 4.0, 4.0, [-2.0, -2.0, 42.0, 42.0]),
        ] {
            let st = stroke(weight, align, StrokeCap::None);
            let thin = thin_shape_stroke(&full, 40.0, 40.0, &st).unwrap();
            assert_box(&thin, want, &format!("{align:?} {weight}"));
            assert!((thin.weight - want_weight).abs() < 1e-4);
            assert_eq!(thin.path.segments().last(), Some(PathSegment::Close));
        }

        let quarter = node(NodeKind::Ellipse, Some((0.0, FRAC_PI_2, 1.0)));
        let st = stroke(4.0, StrokeAlign::Inside, StrokeCap::None);
        let thin = thin_shape_stroke(&quarter, 40.0, 40.0, &st).unwrap();
        assert_box(&thin, [20.0, 20.0, 38.0, 38.0], "quarter");
        assert_ne!(thin.path.segments().last(), Some(PathSegment::Close));

        let donut = node(NodeKind::Ellipse, Some((0.0, TAU, 0.5)));
        assert!(!is_thin_shape(&donut));
        assert!(thin_shape_stroke(&donut, 40.0, 40.0, &st).is_none());
    }
}
