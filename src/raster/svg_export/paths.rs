use std::borrow::Cow;
use std::collections::BTreeMap;

use tiny_skia::{Path, PathSegment, Point, Transform};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    BooleanOp, CornerRadii, NodeKind, NodeRecord, Stroke, StrokeAlign, StrokeWeights, Transform2D,
};
use crate::layout::{ResolvedOccurrence, resolve_occurrence, transformed_rect_aabb};
use crate::limits::MAX_AST_DEPTH;
use crate::raster::boolean_operands::operand;
use crate::raster::corner_radii::clamp_corner_radii;
use crate::raster::geometry::{ThinStroke, line_stroke_ends};
use crate::raster::{
    build_node_path, build_rounded_rect_path, path_to_svg_d, resolve_occurrence_box,
};

use super::SvgExportContext;
use super::xml_util::{BudgetedStringBuf, apply_stroke_attrs, fmt_f32, write_indent, write_tag};

impl<'a> SvgExportContext<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn compute_boolean_local_bounds(
        &self,
        occ: &ResolvedOccurrence<'_>,
        abs_origin: (f32, f32),
        parent_world_ts: Transform2D,
        crop_shift: (f32, f32),
        w: f32,
        h: f32,
        bool_depth: usize,
    ) -> DesignResult<(f32, f32, f32, f32)> {
        if bool_depth > MAX_AST_DEPTH {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: bool_depth as u64,
                max: MAX_AST_DEPTH as u64,
            });
        }
        let mut min_x = 0.0_f32;
        let mut min_y = 0.0_f32;
        let mut max_x = w.max(0.0);
        let mut max_y = h.max(0.0);

        for (child_occ_id, child_src_id) in &occ.children {
            let Some(child_occ) =
                resolve_occurrence(self.doc, self.resolved, child_occ_id, child_src_id)
            else {
                continue;
            };
            let child_node = child_occ.node.as_ref();
            if !child_node.visible || child_node.opacity <= 0.0 {
                continue;
            }
            let (cx, cy, cw, ch) = resolve_occurrence_box(
                self.resolved,
                &child_occ.occ_id,
                child_node,
                Some(abs_origin),
            );
            let child_ts = self.resolve_occurrence_transforms(
                &child_occ.occ_id,
                child_node,
                cx,
                cy,
                cw,
                ch,
                Some(abs_origin),
                Some(parent_world_ts),
                crop_shift,
                None,
            );
            let (sub_x, sub_y, sub_w, sub_h) = if child_node.kind == NodeKind::BooleanOperation {
                self.compute_boolean_local_bounds(
                    &child_occ,
                    (cx, cy),
                    child_ts.world_ts,
                    crop_shift,
                    cw,
                    ch,
                    bool_depth + 1,
                )?
            } else {
                let (operand, _) = operand(child_node, [cw, ch], self.budget)?;
                match operand {
                    Cow::Borrowed(_) => (0.0, 0.0, cw, ch),
                    Cow::Owned(area) => {
                        let Some(path) = build_node_path(&area, cw, ch)? else {
                            continue;
                        };
                        let b = path.bounds();
                        (b.left(), b.top(), b.width(), b.height())
                    }
                }
            };
            let (ox0, oy0, ox1, oy1) = transformed_rect_aabb(
                child_ts.local_ts,
                sub_x,
                sub_y,
                sub_x + sub_w,
                sub_y + sub_h,
            );
            if ox0.is_finite() && oy0.is_finite() && ox1.is_finite() && oy1.is_finite() {
                min_x = min_x.min(ox0);
                min_y = min_y.min(oy0);
                max_x = max_x.max(ox1);
                max_y = max_y.max(oy1);
            }
        }
        Ok((
            min_x,
            min_y,
            (max_x - min_x).max(1.0),
            (max_y - min_y).max(1.0),
        ))
    }

    pub(super) fn estimate_boolean_eval_cost(
        &self,
        occ: &ResolvedOccurrence<'_>,
        bool_depth: usize,
    ) -> DesignResult<usize> {
        if bool_depth > MAX_AST_DEPTH {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: bool_depth as u64,
                max: MAX_AST_DEPTH as u64,
            });
        }
        let mut child_costs = Vec::new();
        for (child_occ_id, child_src_id) in &occ.children {
            let Some(child_occ) =
                resolve_occurrence(self.doc, self.resolved, child_occ_id, child_src_id)
            else {
                continue;
            };
            let child_node = child_occ.node.as_ref();
            if !child_node.visible || child_node.opacity <= 0.0 {
                continue;
            }
            let c = if child_node.kind == NodeKind::BooleanOperation {
                self.estimate_boolean_eval_cost(&child_occ, bool_depth + 1)?
            } else {
                1
            };
            child_costs.push(c);
        }
        if child_costs.is_empty() {
            return Ok(0);
        }
        let op = occ.node.boolean_op.unwrap_or(BooleanOp::Union);
        let cost = match op {
            BooleanOp::Union | BooleanOp::Subtract | BooleanOp::Intersect => child_costs
                .into_iter()
                .fold(0usize, |acc, c| acc.saturating_add(c)),
            BooleanOp::Exclude => {
                let mut acc = child_costs[0];
                for rhs in &child_costs[1..] {
                    acc = acc.saturating_mul(2).saturating_add(rhs.saturating_mul(2));
                }
                acc
            }
        };
        Ok(cost)
    }
}

pub(super) fn build_per_side_stroke_svg_d(
    w: f32,
    h: f32,
    raw_radii: CornerRadii,
    smoothing: f32,
    sw: StrokeWeights,
    align: StrokeAlign,
) -> Option<(String, (f32, f32, f32, f32))> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let t = if sw.top.is_finite() {
        sw.top.max(0.0)
    } else {
        0.0
    };
    let r = if sw.right.is_finite() {
        sw.right.max(0.0)
    } else {
        0.0
    };
    let b = if sw.bottom.is_finite() {
        sw.bottom.max(0.0)
    } else {
        0.0
    };
    let l = if sw.left.is_finite() {
        sw.left.max(0.0)
    } else {
        0.0
    };
    if t <= 0.0 && r <= 0.0 && b <= 0.0 && l <= 0.0 {
        return None;
    }
    let radii = clamp_corner_radii(w, h, raw_radii);
    let (ox, oy, ow, oh, outer_radii, ix, iy, iw, ih, inner_radii) = match align {
        StrokeAlign::Inside => (
            0.0,
            0.0,
            w,
            h,
            radii,
            l,
            t,
            w - l - r,
            h - t - b,
            CornerRadii {
                top_left: (radii.top_left - l.max(t)).max(0.0),
                top_right: (radii.top_right - r.max(t)).max(0.0),
                bottom_right: (radii.bottom_right - r.max(b)).max(0.0),
                bottom_left: (radii.bottom_left - l.max(b)).max(0.0),
            },
        ),
        StrokeAlign::Outside => (
            -l,
            -t,
            w + l + r,
            h + t + b,
            CornerRadii {
                top_left: if radii.top_left > 1e-4 {
                    radii.top_left + l.max(t)
                } else {
                    0.0
                },
                top_right: if radii.top_right > 1e-4 {
                    radii.top_right + r.max(t)
                } else {
                    0.0
                },
                bottom_right: if radii.bottom_right > 1e-4 {
                    radii.bottom_right + r.max(b)
                } else {
                    0.0
                },
                bottom_left: if radii.bottom_left > 1e-4 {
                    radii.bottom_left + l.max(b)
                } else {
                    0.0
                },
            },
            0.0,
            0.0,
            w,
            h,
            radii,
        ),
        StrokeAlign::Center => (
            -l * 0.5,
            -t * 0.5,
            w + (l + r) * 0.5,
            h + (t + b) * 0.5,
            CornerRadii {
                top_left: if radii.top_left > 1e-4 {
                    radii.top_left + l.max(t) * 0.5
                } else {
                    0.0
                },
                top_right: if radii.top_right > 1e-4 {
                    radii.top_right + r.max(t) * 0.5
                } else {
                    0.0
                },
                bottom_right: if radii.bottom_right > 1e-4 {
                    radii.bottom_right + r.max(b) * 0.5
                } else {
                    0.0
                },
                bottom_left: if radii.bottom_left > 1e-4 {
                    radii.bottom_left + l.max(b) * 0.5
                } else {
                    0.0
                },
            },
            l * 0.5,
            t * 0.5,
            w - (l + r) * 0.5,
            h - (t + b) * 0.5,
            CornerRadii {
                top_left: (radii.top_left - l.max(t) * 0.5).max(0.0),
                top_right: (radii.top_right - r.max(t) * 0.5).max(0.0),
                bottom_right: (radii.bottom_right - r.max(b) * 0.5).max(0.0),
                bottom_left: (radii.bottom_left - l.max(b) * 0.5).max(0.0),
            },
        ),
    };

    let outer_path = build_rounded_rect_path(ow, oh, outer_radii, smoothing)?;
    let outer_path = if ox.abs() > 1e-4 || oy.abs() > 1e-4 {
        outer_path.transform(Transform::from_translate(ox, oy))?
    } else {
        outer_path
    };
    let mut d = path_to_svg_d(&outer_path);
    if iw > 1e-4
        && ih > 1e-4
        && let Some(inner_path) = build_rounded_rect_path(iw, ih, inner_radii, smoothing)
    {
        let inner_path = if ix.abs() > 1e-4 || iy.abs() > 1e-4 {
            inner_path.transform(Transform::from_translate(ix, iy))
        } else {
            Some(inner_path)
        };
        if let Some(inner_path) = inner_path {
            let inner_d = path_to_svg_d(&inner_path);
            if !inner_d.is_empty() {
                d.push(' ');
                d.push_str(&inner_d);
            }
        }
    }
    (!d.is_empty()).then_some((d, (ox, oy, ow, oh)))
}

pub(super) fn path_has_closed_subpath(path: &Path) -> bool {
    path.segments().any(|seg| matches!(seg, PathSegment::Close))
}

fn emit_line_element(
    [start, end]: [Point; 2],
    mut attrs: BTreeMap<&str, String>,
    out: &mut BudgetedStringBuf<'_>,
    depth: usize,
) -> DesignResult<()> {
    attrs.insert("x1", fmt_f32(start.x));
    attrs.insert("x2", fmt_f32(end.x));
    attrs.insert("y1", fmt_f32(start.y));
    attrs.insert("y2", fmt_f32(end.y));
    write_indent(out, depth)?;
    write_tag(out, "line", &attrs, true)?;
    out.push('\n')
}

/// Strokes `thin` centred; `attrs` carries the paint.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_thin_stroke(
    node: &NodeRecord,
    w: f32,
    h: f32,
    stroke: &Stroke,
    thin: &ThinStroke,
    mut attrs: BTreeMap<&str, String>,
    out: &mut BudgetedStringBuf<'_>,
    depth: usize,
) -> DesignResult<()> {
    apply_stroke_attrs(&mut attrs, stroke, thin.weight);
    if node.kind == NodeKind::Line
        && let Some(ends) = line_stroke_ends(w, h, stroke)
    {
        return emit_line_element(ends, attrs, out, depth);
    }
    attrs.insert("d", path_to_svg_d(&thin.path));
    write_indent(out, depth)?;
    write_tag(out, "path", &attrs, true)?;
    out.push('\n')
}

pub(super) fn emit_geometry_element(
    node: &NodeRecord,
    w: f32,
    h: f32,
    mut attrs: BTreeMap<&str, String>,
    out: &mut BudgetedStringBuf<'_>,
    depth: usize,
) -> DesignResult<bool> {
    match node.kind {
        NodeKind::Line => {
            let ends = [Point::zero(), Point::from_xy(w, h)];
            emit_line_element(ends, attrs, out, depth)?;
            Ok(true)
        }
        NodeKind::Ellipse if node.ellipse_arc.is_none() => {
            if w <= 0.0 || h <= 0.0 {
                return Ok(false);
            }
            attrs.insert("cx", fmt_f32(w * 0.5));
            attrs.insert("cy", fmt_f32(h * 0.5));
            attrs.insert("rx", fmt_f32(w * 0.5));
            attrs.insert("ry", fmt_f32(h * 0.5));
            write_indent(out, depth)?;
            write_tag(out, "ellipse", &attrs, true)?;
            out.push('\n')?;
            Ok(true)
        }
        NodeKind::Rectangle
        | NodeKind::RoundedRectangle
        | NodeKind::Frame
        | NodeKind::Component
        | NodeKind::ComponentSet
        | NodeKind::Instance
        | NodeKind::Section
        | NodeKind::Image
            if node.corner_smoothing <= 0.0
                && (node.corner_radii.top_left - node.corner_radii.top_right).abs() < 1e-4
                && (node.corner_radii.top_left - node.corner_radii.bottom_right).abs() < 1e-4
                && (node.corner_radii.top_left - node.corner_radii.bottom_left).abs() < 1e-4 =>
        {
            if w <= 0.0 || h <= 0.0 {
                return Ok(false);
            }
            attrs.insert("height", fmt_f32(h));
            if node.corner_radii.top_left > 0.0 {
                let r = node.corner_radii.top_left.min(w * 0.5).min(h * 0.5);
                attrs.insert("rx", fmt_f32(r));
                attrs.insert("ry", fmt_f32(r));
            }
            attrs.insert("width", fmt_f32(w));
            attrs.insert("x", "0".to_owned());
            attrs.insert("y", "0".to_owned());
            write_indent(out, depth)?;
            write_tag(out, "rect", &attrs, true)?;
            out.push('\n')?;
            Ok(true)
        }
        _ => {
            if let Some(path) = build_node_path(node, w, h)? {
                let d = path_to_svg_d(&path);
                if !d.is_empty() {
                    attrs.insert("d", d);
                    write_indent(out, depth)?;
                    write_tag(out, "path", &attrs, true)?;
                    out.push('\n')?;
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }
}
