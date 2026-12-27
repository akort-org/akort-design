use kurbo::Affine;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    ConstraintAxis, Constraints, EffectKind, LayoutBox, NodeKind, NodeRecord, Stroke, StrokeAlign,
    StrokeCap, StrokeJoin, Transform2D, normalize_f32,
};
use crate::raster::transform2d_to_affine;
use crate::raster::vector_outline::heads_bounds;

fn sanitize_non_neg(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

fn sanitize_coord(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

fn sanitize_scale(v: f32) -> f32 {
    if v.is_finite() { v } else { 1.0 }
}

pub fn compose_transform2d(parent: Transform2D, child: Transform2D) -> Transform2D {
    let mut out = Transform2D {
        m00: parent.m00 * child.m00 + parent.m01 * child.m10,
        m01: parent.m00 * child.m01 + parent.m01 * child.m11,
        m02: parent.m00 * child.m02 + parent.m01 * child.m12 + parent.m02,
        m10: parent.m10 * child.m00 + parent.m11 * child.m10,
        m11: parent.m10 * child.m01 + parent.m11 * child.m11,
        m12: parent.m10 * child.m02 + parent.m11 * child.m12 + parent.m12,
    };
    out.normalize();
    out
}

pub fn transform_point_2d(t: Transform2D, x: f32, y: f32) -> (f32, f32) {
    (
        normalize_f32(t.m00 * x + t.m01 * y + t.m02),
        normalize_f32(t.m10 * x + t.m11 * y + t.m12),
    )
}

/// Matches `tiny_skia::Transform::invert` (`SCALAR_NEARLY_ZERO^3`) so small-scale parent transforms still invert.
const INVERT_DET_LIMIT: f64 = (1.0 / 4096.0) * (1.0 / 4096.0) * (1.0 / 4096.0);

pub fn invert_transform2d(t: Transform2D) -> Option<Transform2D> {
    let m00 = f64::from(t.m00);
    let m01 = f64::from(t.m01);
    let m02 = f64::from(t.m02);
    let m10 = f64::from(t.m10);
    let m11 = f64::from(t.m11);
    let m12 = f64::from(t.m12);
    let det = m00 * m11 - m01 * m10;
    if !det.is_finite() || det.abs() <= INVERT_DET_LIMIT {
        return None;
    }
    let inv_det = 1.0 / det;
    let i00 = m11 * inv_det;
    let i01 = -m01 * inv_det;
    let i10 = -m10 * inv_det;
    let i11 = m00 * inv_det;
    let i02 = -(i00 * m02 + i01 * m12);
    let i12 = -(i10 * m02 + i11 * m12);
    let mut out = Transform2D {
        m00: i00 as f32,
        m01: i01 as f32,
        m02: i02 as f32,
        m10: i10 as f32,
        m11: i11 as f32,
        m12: i12 as f32,
    };
    if !(out.m00.is_finite()
        && out.m01.is_finite()
        && out.m02.is_finite()
        && out.m10.is_finite()
        && out.m11.is_finite()
        && out.m12.is_finite())
    {
        return None;
    }
    out.normalize();
    Some(out)
}

/// Resolve a node's world transform (including rotation, flips, and matrix) and world origin.
pub fn resolve_node_world_transform(
    node: &NodeRecord,
    cached_world_ts: Option<Transform2D>,
    layout_box: Option<LayoutBox>,
    parent_world_ts: Transform2D,
    parent_origin: Option<(f32, f32)>,
) -> (Transform2D, (f32, f32)) {
    let origin = if let Some(bx) = layout_box {
        (sanitize_coord(bx.x), sanitize_coord(bx.y))
    } else {
        transform_point_2d(
            parent_world_ts,
            sanitize_coord(node.transform.m02),
            sanitize_coord(node.transform.m12),
        )
    };
    if let Some(world_ts) = cached_world_ts {
        return (world_ts, origin);
    }
    let (local_x, local_y, w, h) = if let Some(bx) = layout_box {
        let (ox, oy) = origin;
        let (lx, ly) = match parent_origin {
            Some((px, py)) => invert_transform2d(parent_world_ts)
                .map(|inv| transform_point_2d(inv, ox, oy))
                .unwrap_or((ox - px, oy - py)),
            None => (ox, oy),
        };
        (
            lx,
            ly,
            sanitize_non_neg(bx.width),
            sanitize_non_neg(bx.height),
        )
    } else {
        (
            sanitize_coord(node.transform.m02),
            sanitize_coord(node.transform.m12),
            sanitize_non_neg(node.width),
            sanitize_non_neg(node.height),
        )
    };
    let local_ts = build_local_transform2d(local_x, local_y, w, h, node);
    (compose_transform2d(parent_world_ts, local_ts), origin)
}

pub fn build_local_transform2d(
    local_x: f32,
    local_y: f32,
    width: f32,
    height: f32,
    node: &NodeRecord,
) -> Transform2D {
    let lx = sanitize_coord(local_x);
    let ly = sanitize_coord(local_y);
    let w = sanitize_non_neg(width);
    let h = sanitize_non_neg(height);
    let m00 = sanitize_scale(node.transform.m00);
    let m01 = sanitize_coord(node.transform.m01);
    let m10 = sanitize_coord(node.transform.m10);
    let m11 = sanitize_scale(node.transform.m11);
    let has_linear = (m00 - 1.0).abs() > 1e-4
        || m01.abs() > 1e-4
        || m10.abs() > 1e-4
        || (m11 - 1.0).abs() > 1e-4;

    let base = if has_linear {
        Transform2D {
            m00,
            m01,
            m02: lx,
            m10,
            m11,
            m12: ly,
        }
    } else {
        Transform2D {
            m02: lx,
            m12: ly,
            ..Transform2D::identity()
        }
    };
    let turn = box_turn([w, h], node.rotation, [node.flip_x, node.flip_y]);
    let turned = to_transform2d(transform2d_to_affine(base) * turn);
    node.matrix.map_or(turned, |stated| settled(turned, stated))
}

/// The turn of a box about its middle and its flips, in double precision.
pub(crate) fn box_turn([w, h]: [f32; 2], rotation: f32, [flip_x, flip_y]: [bool; 2]) -> Affine {
    let [w, h] = [w, h].map(f64::from);
    let mut turn = Affine::IDENTITY;
    if rotation.is_finite() && rotation.abs() > 1e-4 {
        turn = Affine::rotate_about(f64::from(rotation).to_radians(), (w * 0.5, h * 0.5));
    }
    if flip_x || flip_y {
        let axis = |flips: bool, side: f64| if flips { (-1.0, side) } else { (1.0, 0.0) };
        let ((sx, tx), (sy, ty)) = (axis(flip_x, w), axis(flip_y, h));
        turn *= Affine::new([sx, 0.0, 0.0, sy, tx, ty]);
    }
    turn
}

pub(crate) fn to_transform2d(affine: Affine) -> Transform2D {
    let [m00, m10, m01, m11, m02, m12] = affine.as_coeffs().map(|v| v as f32);
    let mut out = Transform2D {
        m00,
        m01,
        m02,
        m10,
        m11,
        m12,
    };
    out.normalize();
    out
}

/// Whether two placements turn and flip alike but for their last digits.
fn is_same_turn(a: Transform2D, b: Transform2D) -> bool {
    [
        (a.m00, b.m00),
        (a.m01, b.m01),
        (a.m10, b.m10),
        (a.m11, b.m11),
    ]
    .iter()
    .all(|(a, b)| (a - b).abs() < 1e-4)
}

pub(crate) fn normalize_angle_deg(deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    let r = normalize_f32(deg);
    if (r + 180.0).abs() < 1e-4 { 180.0 } else { r }
}

/// The angle and the flips that give the linear part of a placement back; `None` for one that scales or skews.
pub(crate) fn turn_of(t: Transform2D) -> Option<(f32, [bool; 2])> {
    let angle = |y: f32, x: f32| {
        let degrees = f64::from(y).atan2(f64::from(x)).to_degrees();
        normalize_angle_deg(degrees as f32)
    };
    let upright = angle(t.m10, t.m00);
    let (rotation, flips) = if t.m00 * t.m11 - t.m01 * t.m10 < 0.0 {
        let mirrored = angle(-t.m10, -t.m00);
        if upright.abs() < mirrored.abs() {
            (upright, [false, true])
        } else {
            (mirrored, [true, false])
        }
    } else {
        (upright, [false, false])
    };
    let turned = to_transform2d(box_turn([0.0; 2], rotation, flips));
    is_same_turn(turned, t).then_some((rotation, flips))
}

/// Top left corner before rotating and flipping around the centre, which is what a `LayoutBox` states.
///
/// Splits a matrix like the import does with the node: without an angle or a flip, one that scales or skews keeps its own offset.
pub(super) fn unrotated_origin(
    node: &NodeRecord,
    t: Transform2D,
    width: f32,
    height: f32,
) -> (f32, f32) {
    let states_turn = node.rotation != 0.0 || node.flip_x || node.flip_y;
    let is_plain = t.m00 == 1.0 && t.m01 == 0.0 && t.m10 == 0.0 && t.m11 == 1.0;
    if is_plain || (!states_turn && turn_of(t).is_none()) {
        return (t.m02, t.m12);
    }
    let (half_w, half_h) = (width * 0.5, height * 0.5);
    let (center_x, center_y) = transform_point_2d(t, half_w, half_h);
    (center_x - half_w, center_y - half_h)
}

/// The stated digits for a computed placement; a node that was moved keeps those of its turn alone.
fn settled(turned: Transform2D, stated: Transform2D) -> Transform2D {
    if !is_same_turn(turned, stated) {
        return turned;
    }
    let is_near = |a: f32, b: f32| (a - b).abs() <= 1e-3 + a.abs() * 1e-6;
    if is_near(turned.m02, stated.m02) && is_near(turned.m12, stated.m12) {
        return stated;
    }
    Transform2D {
        m02: turned.m02,
        m12: turned.m12,
        ..stated
    }
}

/// Whether `matrix` turns like the angle and the flips of `node`, so that it may state their digits.
pub(crate) fn is_stated_matrix(node: &NodeRecord, matrix: Transform2D) -> bool {
    let without = NodeRecord {
        matrix: None,
        ..node.clone()
    };
    let turned = build_local_transform2d(0.0, 0.0, node.width, node.height, &without);
    is_same_turn(turned, matrix)
}

/// A stated `matrix` that turns otherwise than the angle and the flips would be ignored, so it is an error.
pub(crate) fn check_stated_matrix(node: &NodeRecord) -> DesignResult<()> {
    let Some(stated) = node.matrix else {
        return Ok(());
    };
    if is_stated_matrix(node, stated) {
        return Ok(());
    }
    Err(DesignError::Validation(format!(
        "node `{}` ({}): `matrix` does not fit `rotation` and the flips; remove it, or state both alike",
        node.name, node.id
    )))
}

pub fn transformed_rect_aabb(
    t: Transform2D,
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
) -> (f32, f32, f32, f32) {
    let corners = [
        (min_x, min_y),
        (max_x, min_y),
        (max_x, max_y),
        (min_x, max_y),
    ];
    let mut out_min_x = f32::INFINITY;
    let mut out_min_y = f32::INFINITY;
    let mut out_max_x = f32::NEG_INFINITY;
    let mut out_max_y = f32::NEG_INFINITY;
    for (px, py) in corners {
        let (rx, ry) = transform_point_2d(t, px, py);
        if rx.is_finite() && ry.is_finite() {
            out_min_x = out_min_x.min(rx);
            out_min_y = out_min_y.min(ry);
            out_max_x = out_max_x.max(rx);
            out_max_y = out_max_y.max(ry);
        }
    }
    if !out_min_x.is_finite() || !out_min_y.is_finite() {
        return (0.0, 0.0, 0.0, 0.0);
    }
    (
        normalize_f32(out_min_x),
        normalize_f32(out_min_y),
        normalize_f32(out_max_x),
        normalize_f32(out_max_y),
    )
}

pub fn layout_border_weights(node: &NodeRecord) -> (f32, f32, f32, f32) {
    if !node.strokes.is_empty() && !node.strokes.iter().any(|s| s.paint.visible) {
        return (0.0, 0.0, 0.0, 0.0);
    }
    if let Some(w) = node.stroke_weights {
        return (
            sanitize_non_neg(w.top),
            sanitize_non_neg(w.right),
            sanitize_non_neg(w.bottom),
            sanitize_non_neg(w.left),
        );
    }
    let max_w = node
        .strokes
        .iter()
        .filter(|s| s.paint.visible)
        .map(|s| sanitize_non_neg(s.weight))
        .fold(0.0_f32, f32::max);
    (max_w, max_w, max_w, max_w)
}

pub fn rotated_aabb(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    rotation_deg: f32,
) -> (f32, f32, f32, f32) {
    let w = sanitize_non_neg(width);
    let h = sanitize_non_neg(height);
    rotated_rect_around(x, y, x + w, y + h, x + w * 0.5, y + h * 0.5, rotation_deg)
}

fn rotated_rect_around(
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    cx: f32,
    cy: f32,
    rotation_deg: f32,
) -> (f32, f32, f32, f32) {
    if !rotation_deg.is_finite() || rotation_deg == 0.0 {
        return (min_x, min_y, max_x, max_y);
    }
    let (sin, cos) = rotation_deg.to_radians().sin_cos();
    let corners = [
        (min_x, min_y),
        (max_x, min_y),
        (max_x, max_y),
        (min_x, max_y),
    ];
    let mut out_min_x = f32::INFINITY;
    let mut out_min_y = f32::INFINITY;
    let mut out_max_x = f32::NEG_INFINITY;
    let mut out_max_y = f32::NEG_INFINITY;
    for (px, py) in corners {
        let dx = px - cx;
        let dy = py - cy;
        let rx = cx + dx * cos - dy * sin;
        let ry = cy + dx * sin + dy * cos;
        out_min_x = out_min_x.min(rx);
        out_min_y = out_min_y.min(ry);
        out_max_x = out_max_x.max(rx);
        out_max_y = out_max_y.max(ry);
    }
    (out_min_x, out_min_y, out_max_x, out_max_y)
}

fn is_open_stroked_path(node: &NodeRecord, width: f32, height: f32) -> bool {
    match node.kind {
        NodeKind::Vector => {
            width <= 0.0
                || height <= 0.0
                || node.vector.as_ref().is_some_and(|v| {
                    !v.path_commands.is_empty()
                        && v.path_commands.iter().any(|cmd| !cmd.contains(['Z', 'z']))
                })
        }
        _ => false,
    }
}

/// Ink of a `LINE` stroke outside its box as (top, right, bottom, left), from the same centre line and width profile as the outline.
fn line_stroke_expansion(
    node: &NodeRecord,
    stroke: &Stroke,
    w: f32,
    h: f32,
) -> (f32, f32, f32, f32) {
    let weight = sanitize_non_neg(stroke.weight);
    let len = w.hypot(h);
    if weight <= 0.0 || !len.is_finite() || len <= 1e-6 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let Some([p0, p1]) = crate::raster::line_stroke_ends(w, h, stroke) else {
        return (0.0, 0.0, 0.0, 0.0);
    };
    let (ux, uy) = (w / len, h / len);
    let (nx, ny) = (-uy, ux);
    let plain_half = weight * 0.5;
    let use_var =
        stroke.dash_pattern.is_empty() && !crate::raster::paint::CapShape::is_head(stroke.cap);
    let (h_start, h_end, h_max) = node
        .stroke_look
        .as_deref()
        .filter(|_| use_var)
        .and_then(|look| {
            crate::raster::paint::variable_width_half_extents(&look.width_points, weight)
        })
        .unwrap_or((plain_half, plain_half, plain_half));

    let (mut min_x, mut min_y, mut max_x, mut max_y) = (0.0_f32, 0.0_f32, w, h);
    let mut include = |x: f32, y: f32| {
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    };
    for p in [p0, p1] {
        include(p.x + nx * h_max, p.y + ny * h_max);
        include(p.x - nx * h_max, p.y - ny * h_max);
    }
    for (tip, ox, oy, radius) in [(p0, -ux, -uy, h_start), (p1, ux, uy, h_end)] {
        if radius <= 0.0 {
            continue;
        }
        match stroke.cap {
            StrokeCap::Round => {
                include(tip.x - radius, tip.y - radius);
                include(tip.x + radius, tip.y + radius);
            }
            StrokeCap::Square => {
                for s in [-1.0_f32, 1.0] {
                    include(tip.x + nx * (s * radius), tip.y + ny * (s * radius));
                    include(
                        tip.x + ox * radius + nx * (s * radius),
                        tip.y + oy * radius + ny * (s * radius),
                    );
                }
            }
            _ => {}
        }
    }
    (
        (-min_y).max(0.0),
        (max_x - w).max(0.0),
        (max_y - h).max(0.0),
        (-min_x).max(0.0),
    )
}

fn may_have_acute_miter_joins(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Polygon | NodeKind::Star | NodeKind::Vector | NodeKind::BooleanOperation
    )
}

pub fn compute_transformed_render_bounds(
    node: &NodeRecord,
    world_transform: Transform2D,
    width: f32,
    height: f32,
    child_render_bounds: &[(f32, f32, f32, f32)],
) -> (f32, f32, f32, f32) {
    let layout_box = [0.0, 0.0, sanitize_non_neg(width), sanitize_non_neg(height)];
    compute_ink_render_bounds(node, world_transform, layout_box, child_render_bounds)
}

/// Like [`compute_transformed_render_bounds`] for a layer that fills `ink` (left, top, right, bottom in node space) instead of its box.
pub(crate) fn compute_ink_render_bounds(
    node: &NodeRecord,
    world_transform: Transform2D,
    ink: [f32; 4],
    child_render_bounds: &[(f32, f32, f32, f32)],
) -> (f32, f32, f32, f32) {
    let acute_miter = may_have_acute_miter_joins(node.kind);
    let [left, top, right, bottom] = stroked_box(node, ink, acute_miter);
    let (base_min_x, base_min_y, base_max_x, base_max_y) =
        transformed_rect_aabb(world_transform, left, top, right, bottom);

    let mut r_min_x = base_min_x;
    let mut r_min_y = base_min_y;
    let mut r_max_x = base_max_x;
    let mut r_max_y = base_max_y;

    let mut max_layer_blur = 0.0_f32;
    let mut tex_reach_x = 0.0_f64;
    let mut tex_reach_y = 0.0_f64;
    for effect in node.effects.iter().filter(|e| e.visible) {
        match &effect.kind {
            EffectKind::DropShadow {
                offset_x,
                offset_y,
                radius,
                spread,
                ..
            } => {
                let ox = if offset_x.is_finite() { *offset_x } else { 0.0 };
                let oy = if offset_y.is_finite() { *offset_y } else { 0.0 };
                let sp = if spread.is_finite() { *spread } else { 0.0 };
                let pad = (sanitize_non_neg(*radius) + sp).max(0.0);
                r_min_x = r_min_x.min(base_min_x + ox - pad);
                r_min_y = r_min_y.min(base_min_y + oy - pad);
                r_max_x = r_max_x.max(base_max_x + ox + pad);
                r_max_y = r_max_y.max(base_max_y + oy + pad);
            }
            EffectKind::LayerBlur { radius } => {
                max_layer_blur = max_layer_blur.max(sanitize_non_neg(*radius));
            }
            EffectKind::Exotic { .. } => {
                if let Some(pb) = crate::ir::ProgressiveBlur::of(&effect.kind)
                    && !pb.is_background
                {
                    max_layer_blur = max_layer_blur.max(sanitize_non_neg(pb.max_radius()));
                }
                let [tx, ty] =
                    crate::ir::active_texture_output_reach_xy(&effect.kind, world_transform);
                tex_reach_x += tx;
                tex_reach_y += ty;
            }
            EffectKind::InnerShadow { .. } | EffectKind::BackgroundBlur { .. } => {}
        }
    }

    if !node.clips_content {
        for &(cx, cy, cw, ch) in child_render_bounds {
            if cx.is_finite() && cy.is_finite() && cw.is_finite() && ch.is_finite() {
                r_min_x = r_min_x.min(cx);
                r_min_y = r_min_y.min(cy);
                r_max_x = r_max_x.max(cx + cw.max(0.0));
                r_max_y = r_max_y.max(cy + ch.max(0.0));
            }
        }
    }

    let pad_x = max_layer_blur + tex_reach_x as f32;
    let pad_y = max_layer_blur + tex_reach_y as f32;
    if pad_x > 0.0 {
        r_min_x -= pad_x;
        r_max_x += pad_x;
    }
    if pad_y > 0.0 {
        r_min_y -= pad_y;
        r_max_y += pad_y;
    }

    (
        normalize_f32(r_min_x),
        normalize_f32(r_min_y),
        normalize_f32((r_max_x - r_min_x).max(0.0)),
        normalize_f32((r_max_y - r_min_y).max(0.0)),
    )
}

/// `ink` (left, top, right, bottom in node space) and what the strokes add around it, with or without the tips of their corners.
pub(crate) fn stroked_box(node: &NodeRecord, ink: [f32; 4], acute_miter: bool) -> [f32; 4] {
    let [left, top, right, bottom] = ink;
    let w = sanitize_non_neg(right - left);
    let h = sanitize_non_neg(bottom - top);
    let is_open_path = is_open_stroked_path(node, w, h);

    let mut expand_top = 0.0_f32;
    let mut expand_right = 0.0_f32;
    let mut expand_bottom = 0.0_f32;
    let mut expand_left = 0.0_f32;

    let width_scale = node
        .stroke_look
        .as_deref()
        .map_or(1.0, crate::ir::StrokeLook::max_width_scale);
    let wave_wiggle = crate::raster::paint::active_wave_wiggle(node.stroke_look.as_deref());

    for stroke in node.strokes.iter().filter(|s| s.paint.visible) {
        if let Some([head_left, head_top, head_right, head_bottom]) =
            heads_bounds(node, stroke, w, h)
        {
            expand_top = expand_top.max(top - head_top);
            expand_right = expand_right.max(head_right - right);
            expand_bottom = expand_bottom.max(head_bottom - bottom);
            expand_left = expand_left.max(left - head_left);
        }
        if node.kind == NodeKind::Line {
            let (top, right, bottom, left) = line_stroke_expansion(node, stroke, w, h);
            let wave_pad = crate::raster::paint::wave_stroke_reach(
                stroke.weight,
                width_scale,
                wave_wiggle,
                StrokeAlign::Center,
                true,
            );
            expand_top = expand_top.max(top).max(wave_pad);
            expand_right = expand_right.max(right).max(wave_pad);
            expand_bottom = expand_bottom.max(bottom).max(wave_pad);
            expand_left = expand_left.max(left).max(wave_pad);
            continue;
        }
        let effective_align = if stroke.align == StrokeAlign::Inside && is_open_path {
            StrokeAlign::Center
        } else {
            stroke.align
        };
        let mult = match effective_align {
            StrokeAlign::Outside => 1.0,
            StrokeAlign::Center => 0.5,
            StrokeAlign::Inside => 0.0,
        };
        let (wt, wr, wb, wl) = if let Some(sw) = node.stroke_weights {
            (
                sanitize_non_neg(sw.top),
                sanitize_non_neg(sw.right),
                sanitize_non_neg(sw.bottom),
                sanitize_non_neg(sw.left),
            )
        } else {
            let sw = sanitize_non_neg(stroke.weight) * width_scale;
            (sw, sw, sw, sw)
        };
        let max_sw = wt.max(wr).max(wb).max(wl);
        if max_sw <= 0.0 {
            continue;
        }
        if mult > 0.0 {
            expand_top = expand_top.max(wt * mult);
            expand_right = expand_right.max(wr * mult);
            expand_bottom = expand_bottom.max(wb * mult);
            expand_left = expand_left.max(wl * mult);

            if acute_miter && stroke.join == StrokeJoin::Miter {
                let miter = if stroke.miter_limit.is_finite() {
                    stroke.miter_limit.max(1.0)
                } else {
                    1.0
                };
                if miter > 1.0 {
                    let miter_pad = max_sw * mult * miter;
                    expand_top = expand_top.max(miter_pad);
                    expand_right = expand_right.max(miter_pad);
                    expand_bottom = expand_bottom.max(miter_pad);
                    expand_left = expand_left.max(miter_pad);
                }
            }
        }
        if wave_wiggle > 0.0 && node.stroke_weights.is_none() {
            let wave_pad = crate::raster::paint::wave_stroke_reach(
                stroke.weight,
                width_scale,
                wave_wiggle,
                effective_align,
                is_open_path,
            );
            expand_top = expand_top.max(wave_pad);
            expand_right = expand_right.max(wave_pad);
            expand_bottom = expand_bottom.max(wave_pad);
            expand_left = expand_left.max(wave_pad);
        }
        if is_open_path || node.kind == NodeKind::Vector {
            let pad = |cap: StrokeCap| match cap {
                StrokeCap::None => 0.0,
                StrokeCap::Round | StrokeCap::Square if is_open_path => max_sw * 0.5,
                StrokeCap::Round | StrokeCap::Square => 0.0,
                // The heads of a line add their own bounds.
                _ => 0.0,
            };
            let styles = node.vector.iter().flat_map(|data| &data.vertex_styles);
            let caps = styles.filter_map(|style| style.cap);
            let cap_pad = caps.map(pad).fold(pad(stroke.cap), f32::max);
            if cap_pad > 0.0 {
                expand_top = expand_top.max(cap_pad);
                expand_right = expand_right.max(cap_pad);
                expand_bottom = expand_bottom.max(cap_pad);
                expand_left = expand_left.max(cap_pad);
            }
        }
    }

    [
        left - expand_left,
        top - expand_top,
        right + expand_right,
        bottom + expand_bottom,
    ]
}

/// Bounds of a group, which draws nothing itself: those of its children, and `None` without any.
pub(crate) fn compute_group_render_bounds(
    group: &NodeRecord,
    child_render_bounds: &[(f32, f32, f32, f32)],
) -> Option<(f32, f32, f32, f32)> {
    let ink = child_render_bounds
        .iter()
        .filter(|(x, y, w, h)| [x, y, w, h].iter().all(|v| v.is_finite()))
        .map(|&(x, y, w, h)| [x, y, x + w.max(0.0), y + h.max(0.0)])
        .reduce(|a, b| {
            [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]
        })?;
    Some(compute_ink_render_bounds(
        group,
        Transform2D::identity(),
        ink,
        &[],
    ))
}

pub fn compute_render_bounds(
    node: &NodeRecord,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    child_render_bounds: &[(f32, f32, f32, f32)],
) -> (f32, f32, f32, f32) {
    let world_transform = build_local_transform2d(x, y, width, height, node);
    compute_transformed_render_bounds(node, world_transform, width, height, child_render_bounds)
}

fn apply_constraint_axis(
    pos: f32,
    size: f32,
    orig_parent: f32,
    new_parent: f32,
    axis: ConstraintAxis,
) -> (f32, f32) {
    let safe_pos = if pos.is_finite() { pos } else { 0.0 };
    let safe_size = sanitize_non_neg(size);
    if !orig_parent.is_finite() || !new_parent.is_finite() || orig_parent <= 0.0 {
        return (normalize_f32(safe_pos), normalize_f32(safe_size));
    }
    let delta = new_parent - orig_parent;
    let (new_pos, new_size) = match axis {
        ConstraintAxis::Min => (safe_pos, safe_size),
        ConstraintAxis::Max => (safe_pos + delta, safe_size),
        ConstraintAxis::Center => (safe_pos + delta * 0.5, safe_size),
        ConstraintAxis::Stretch => (safe_pos, (safe_size + delta).max(0.0)),
        ConstraintAxis::Scale => {
            let ratio = new_parent / orig_parent;
            (safe_pos * ratio, (safe_size * ratio).max(0.0))
        }
    };
    (normalize_f32(new_pos), normalize_f32(new_size))
}

#[allow(clippy::too_many_arguments)]
pub fn apply_constraints(
    child_x: f32,
    child_y: f32,
    child_w: f32,
    child_h: f32,
    orig_parent_w: f32,
    orig_parent_h: f32,
    new_parent_w: f32,
    new_parent_h: f32,
    constraints: Constraints,
) -> (f32, f32, f32, f32) {
    let (nx, nw) = apply_constraint_axis(
        child_x,
        child_w,
        orig_parent_w,
        new_parent_w,
        constraints.horizontal,
    );
    let (ny, nh) = apply_constraint_axis(
        child_y,
        child_h,
        orig_parent_h,
        new_parent_h,
        constraints.vertical,
    );
    (nx, ny, nw, nh)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{BlendMode, ColorRgba, Effect};

    fn node(kind: NodeKind) -> NodeRecord {
        NodeRecord {
            kind,
            ..NodeRecord::default()
        }
    }

    fn with_shadow(mut node: NodeRecord) -> NodeRecord {
        node.effects.push(Effect {
            visible: true,
            kind: EffectKind::DropShadow {
                color: ColorRgba::default(),
                offset_x: 0.0,
                offset_y: 4.0,
                radius: 2.0,
                spread: 0.0,
                show_shadow_behind_node: false,
            },
            blend_mode: BlendMode::Normal,
        });
        node
    }

    fn at(x: f32, y: f32) -> Transform2D {
        Transform2D {
            m02: x,
            m12: y,
            ..Transform2D::identity()
        }
    }

    #[test]
    fn ink_replaces_the_layout_box_and_keeps_its_fraction() {
        let text = node(NodeKind::Text);
        let boxed = compute_transformed_render_bounds(&text, at(-1.0, 0.0), 106.0, 16.0, &[]);
        assert_eq!(boxed, (-1.0, 0.0, 106.0, 16.0));
        let ink = [0.75, 3.0, 105.5, 14.0];
        let inked = compute_ink_render_bounds(&text, at(-1.0, 0.0), ink, &[]);
        assert_eq!(inked, (-0.25, 3.0, 104.75, 11.0));
        let shadowed = compute_ink_render_bounds(&with_shadow(text), at(-1.0, 0.0), ink, &[]);
        assert_eq!(shadowed, (-2.25, 3.0, 108.75, 17.0));
    }

    #[test]
    fn a_group_is_as_large_as_its_children() {
        let group = node(NodeKind::Group);
        assert_eq!(compute_group_render_bounds(&group, &[]), None);
        let children = [
            (-0.25, 3.0, 100.0, 11.0),
            (f32::NAN, 0.0, 1.0, 1.0),
            (1.0, 20.0, 50.0, 8.0),
        ];
        let hugged = compute_group_render_bounds(&group, &children);
        assert_eq!(hugged, Some((-0.25, 3.0, 100.0, 25.0)));
        let shadowed = compute_group_render_bounds(&with_shadow(group), &children);
        assert_eq!(shadowed, Some((-2.25, 3.0, 104.0, 31.0)));
    }

    fn matrix(values: [f32; 6]) -> Transform2D {
        let [m00, m01, m02, m10, m11, m12] = values;
        Transform2D {
            m00,
            m01,
            m02,
            m10,
            m11,
            m12,
        }
    }

    #[test]
    fn the_origin_ignores_rotation_and_flips() {
        let plain = NodeRecord::default();
        // 40 x 20 at 10, 30: a quarter turn, a horizontal flip, a vertical flip, and none.
        for values in [
            [0.0, -1.0, 40.0, 1.0, 0.0, 20.0],
            [-1.0, 0.0, 50.0, 0.0, 1.0, 30.0],
            [1.0, 0.0, 10.0, 0.0, -1.0, 50.0],
            [1.0, 0.0, 10.0, 0.0, 1.0, 30.0],
        ] {
            let origin = unrotated_origin(&plain, matrix(values), 40.0, 20.0);
            assert_eq!(origin, (10.0, 30.0), "{values:?}");
        }
        let scaled = matrix([2.0, 0.0, 7.0, 0.0, 2.0, 8.0]);
        assert_eq!(unrotated_origin(&plain, scaled, 40.0, 20.0), (7.0, 8.0));

        // An instance can skew a layer by a little that is itself a clean quarter turn.
        let skewed = matrix([0.0, -1.0, 40.0, 1.0, 1.2e-4, 20.0]);
        assert_eq!(unrotated_origin(&plain, skewed, 40.0, 20.0), (40.0, 20.0));
        let turned = NodeRecord {
            rotation: 90.0,
            ..NodeRecord::default()
        };
        let (x, y) = unrotated_origin(&turned, skewed, 40.0, 20.0);
        assert!(
            (x - 10.0).abs() < 0.01 && (y - 30.0).abs() < 0.01,
            "{x} {y}"
        );
    }

    #[test]
    fn invert_and_resolve_small_scale_parent_without_cached_world_transform() {
        let parent_world = matrix([0.0005, 0.0, 0.0, 0.0, 0.0005, 0.0]);
        let inv = invert_transform2d(parent_world)
            .expect("det 2.5e-7 exceeds tiny_skia (1/4096)^3 limit");
        assert!((inv.m00 - 2000.0).abs() < 1e-2, "{inv:?}");
        assert!((inv.m11 - 2000.0).abs() < 1e-2, "{inv:?}");

        let child = node(NodeKind::Rectangle);
        let bx = LayoutBox {
            x: 10.0,
            y: 20.0,
            width: 30.0,
            height: 40.0,
            ..LayoutBox::default()
        };
        let (world, origin) =
            resolve_node_world_transform(&child, None, Some(bx), parent_world, Some((0.0, 0.0)));
        assert_eq!(origin, (10.0, 20.0));
        assert!(
            (world.m02 - 10.0).abs() < 1e-3 && (world.m12 - 20.0).abs() < 1e-3,
            "child landed at ({}, {}) instead of (10, 20)",
            world.m02,
            world.m12
        );

        // Singular and below-(1/4096)^3 determinants are still refused.
        assert_eq!(invert_transform2d(matrix([0.0; 6])), None);
        assert_eq!(
            invert_transform2d(matrix([1e-6, 0.0, 0.0, 0.0, 1e-6, 0.0])),
            None
        );
        // Finite check still rejects overflowing inverse translation.
        assert_eq!(
            invert_transform2d(matrix([1e-4, 0.0, 1e35, 0.0, 1e-4, 0.0])),
            None
        );
    }
}
