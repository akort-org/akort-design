use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::fmt::Write as _;

use svgtypes::{PathParser, PathSegment as SvgPathSegment};
use tiny_skia::{Path, PathBuilder, PathSegment, Point, Rect, Transform};

use crate::error::{DesignError, DesignResult};
use crate::ir::{CornerRadii, EllipseArc, NodeKind, NodeRecord, Stroke, StrokeAlign, StrokeCap};
use crate::limits::MAX_POLYGON_SIDES;

use super::svg_export;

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
            build_polygon_path(w, h, node.polygon_sides.unwrap_or(3))?,
            false,
        )),
        NodeKind::Star => Ok((
            build_star_path(
                w,
                h,
                node.polygon_sides.unwrap_or(5),
                node.star_inner_radius.unwrap_or(0.382),
            )?,
            false,
        )),
        NodeKind::Vector => {
            let Some(v) = node.vector.as_ref() else {
                return Ok((None, false));
            };
            let (path, truncated) = build_vector_path_inner(&v.path_commands);
            Ok((
                path.and_then(|p| scale_vector_path_for_node(node, p, w, h)),
                truncated,
            ))
        }
        NodeKind::BooleanOperation | NodeKind::Text | NodeKind::TextPath | NodeKind::Icon => {
            Ok((None, false))
        }
    }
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
    let mut tl = radii.top_left.max(0.0);
    let mut tr = radii.top_right.max(0.0);
    let mut br = radii.bottom_right.max(0.0);
    let mut bl = radii.bottom_left.max(0.0);

    if tl <= 1e-4 && tr <= 1e-4 && br <= 1e-4 && bl <= 1e-4 {
        return Rect::from_xywh(0.0, 0.0, w, h).map(PathBuilder::from_rect);
    }

    let mut scale = 1.0_f32;
    if tl + tr > w {
        scale = scale.min(w / (tl + tr));
    }
    if bl + br > w {
        scale = scale.min(w / (bl + br));
    }
    if tl + bl > h {
        scale = scale.min(h / (tl + bl));
    }
    if tr + br > h {
        scale = scale.min(h / (tr + br));
    }
    tl *= scale;
    tr *= scale;
    br *= scale;
    bl *= scale;

    let s = smoothing.clamp(0.0, 1.0);
    let kappa = 0.552_284_8_f32;
    // Squircle smoothing pulls the tangent handle slightly deeper into the corner while extending the shoulder along each edge.
    let ext_factor = 1.0 + s * 0.52;
    let handle_ratio = kappa + s * 0.12;

    let clamp_edge_shoulders = |r1: f32, r2: f32, edge: f32| -> (f32, f32) {
        let mut e1 = r1 * ext_factor;
        let mut e2 = r2 * ext_factor;
        if e1 + e2 > edge {
            let avail = (edge - r1 - r2).max(0.0);
            let extra1 = (e1 - r1).max(0.0);
            let extra2 = (e2 - r2).max(0.0);
            let extra_sum = extra1 + extra2;
            if extra_sum > avail && extra_sum > 0.0 {
                let k = avail / extra_sum;
                e1 = r1 + extra1 * k;
                e2 = r2 + extra2 * k;
            }
            if e1 + e2 > edge && e1 + e2 > 0.0 {
                let s = edge / (e1 + e2);
                e1 *= s;
                e2 *= s;
            }
        }
        (e1, e2)
    };

    let (tl_x, tr_x) = clamp_edge_shoulders(tl, tr, w);
    let (tr_y, br_y) = clamp_edge_shoulders(tr, br, h);
    let (br_x, bl_x) = clamp_edge_shoulders(br, bl, w);
    let (bl_y, tl_y) = clamp_edge_shoulders(bl, tl, h);

    let mut pb = PathBuilder::new();
    pb.move_to(tl_x, 0.0);
    pb.line_to(w - tr_x, 0.0);
    if tr > 1e-4 {
        pb.cubic_to(
            w - tr_x + tr_x * handle_ratio,
            0.0,
            w,
            tr_y - tr_y * handle_ratio,
            w,
            tr_y,
        );
    }
    pb.line_to(w, h - br_y);
    if br > 1e-4 {
        pb.cubic_to(
            w,
            h - br_y + br_y * handle_ratio,
            w - br_x + br_x * handle_ratio,
            h,
            w - br_x,
            h,
        );
    }
    pb.line_to(bl_x, h);
    if bl > 1e-4 {
        pb.cubic_to(
            bl_x - bl_x * handle_ratio,
            h,
            0.0,
            h - bl_y + bl_y * handle_ratio,
            0.0,
            h - bl_y,
        );
    }
    pb.line_to(0.0, tl_y);
    if tl > 1e-4 {
        pb.cubic_to(
            0.0,
            tl_y - tl_y * handle_ratio,
            tl_x - tl_x * handle_ratio,
            0.0,
            tl_x,
            0.0,
        );
    }
    pb.close();
    pb.finish()
}

fn is_thin_arc(arc: Option<EllipseArc>) -> bool {
    arc.is_some_and(|a| a.inner_radius >= THIN_ARC_INNER_RADIUS)
}

fn is_full_sweep(sweep: f32) -> bool {
    sweep.abs() >= TAU - 1e-4 || sweep.abs() <= 1e-4
}

fn push_arc(pb: &mut PathBuilder, arc: kurbo::Arc, tolerance: f64) {
    arc.to_cubic_beziers(tolerance, |p1, p2, p3| {
        pb.cubic_to(
            p1.x as f32,
            p1.y as f32,
            p2.x as f32,
            p2.y as f32,
            p3.x as f32,
            p3.y as f32,
        );
    });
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
        StrokeCap::Round | StrokeCap::Square => half.min(len * 0.5),
        StrokeCap::None | StrokeCap::LineArrow | StrokeCap::TriangleArrow => 0.0,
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
    let sweep = if is_full { TAU } else { sweep };

    let mut pb = PathBuilder::new();
    pb.move_to(
        cx + rx * arc.start_angle.cos(),
        cy + ry * arc.start_angle.sin(),
    );
    let centreline = kurbo::Arc::new(
        (f64::from(cx), f64::from(cy)),
        (f64::from(rx), f64::from(ry)),
        f64::from(arc.start_angle),
        f64::from(sweep),
        0.0,
    );
    push_arc(&mut pb, centreline, 1e-3);
    if is_full {
        pb.close();
    }
    let path = pb.finish()?;
    Some(ThinStroke { path, weight })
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
        return Rect::from_xywh(0.0, 0.0, w, h).and_then(PathBuilder::from_oval);
    };
    let sweep = arc.end_angle - arc.start_angle;
    let inner_r = arc.inner_radius.clamp(0.0, 1.0);
    let is_full = is_full_sweep(sweep);

    if is_full && inner_r <= 1e-4 {
        return Rect::from_xywh(0.0, 0.0, w, h).and_then(PathBuilder::from_oval);
    }

    let mut pb = PathBuilder::new();
    if is_full {
        if let Some(outer_rect) = Rect::from_xywh(0.0, 0.0, w, h) {
            pb.push_oval(outer_rect);
        }
        let irx = rx * inner_r;
        let iry = ry * inner_r;
        let inner_arc = kurbo::Arc::new(
            (f64::from(cx), f64::from(cy)),
            (f64::from(irx), f64::from(iry)),
            0.0,
            -std::f64::consts::TAU,
            0.0,
        );
        pb.move_to(cx + irx, cy);
        push_arc(&mut pb, inner_arc, 0.1);
        pb.close();
        return pb.finish();
    }

    let start = f64::from(arc.start_angle);
    let sweep_f64 = f64::from(sweep);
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
        push_arc(&mut pb, outer_arc, 0.1);
        pb.line_to(cx + irx * end_angle.cos(), cy + iry * end_angle.sin());
        let inner_arc = kurbo::Arc::new(
            (f64::from(cx), f64::from(cy)),
            (f64::from(irx), f64::from(iry)),
            f64::from(end_angle),
            -sweep_f64,
            0.0,
        );
        push_arc(&mut pb, inner_arc, 0.1);
        pb.close();
    } else {
        pb.move_to(cx, cy);
        pb.line_to(outer_start_x, outer_start_y);
        push_arc(&mut pb, outer_arc, 0.1);
        pb.close();
    }
    pb.finish()
}

pub(crate) fn build_polygon_path(w: f32, h: f32, sides: u32) -> DesignResult<Option<Path>> {
    if sides > MAX_POLYGON_SIDES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_POLYGON_SIDES",
            actual: u64::from(sides),
            max: u64::from(MAX_POLYGON_SIDES),
        });
    }
    if w <= 0.0 || h <= 0.0 {
        return Ok(None);
    }
    let sides = sides.max(3);
    let rx = w * 0.5;
    let ry = h * 0.5;
    let cx = rx;
    let cy = ry;
    let mut pb = PathBuilder::new();
    for i in 0..sides {
        let angle = -FRAC_PI_2 + TAU * (i as f32 / sides as f32);
        let x = cx + rx * angle.cos();
        let y = cy + ry * angle.sin();
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    pb.close();
    Ok(pb.finish())
}

pub(crate) fn build_star_path(
    w: f32,
    h: f32,
    points: u32,
    inner_ratio: f32,
) -> DesignResult<Option<Path>> {
    if points > MAX_POLYGON_SIDES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_POLYGON_SIDES",
            actual: u64::from(points),
            max: u64::from(MAX_POLYGON_SIDES),
        });
    }
    let points = points.max(3);
    let total = points.checked_mul(2).ok_or(DesignError::LimitExceeded {
        limit: "MAX_POLYGON_SIDES",
        actual: u64::from(points),
        max: u64::from(MAX_POLYGON_SIDES),
    })?;
    if w <= 0.0 || h <= 0.0 {
        return Ok(None);
    }
    let inner = inner_ratio.clamp(0.01, 1.0);
    let rx = w * 0.5;
    let ry = h * 0.5;
    let cx = rx;
    let cy = ry;
    let mut pb = PathBuilder::new();
    for i in 0..total {
        let angle = -FRAC_PI_2 + PI * (i as f32 / points as f32);
        let r_scale = if i & 1 == 0 { 1.0 } else { inner };
        let x = cx + rx * r_scale * angle.cos();
        let y = cy + ry * r_scale * angle.sin();
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    pb.close();
    Ok(pb.finish())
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
                        push_arc(&mut pb, arc, 0.1);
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
            (160.0, 0.0, StrokeCap::LineArrow, [0.0, -2.0, 160.0, -2.0]),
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
