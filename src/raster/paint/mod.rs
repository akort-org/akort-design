mod filters;
mod gradients;
mod strokes;

use tiny_skia::{
    BlendMode as SkiaBlendMode, Color, ColorU8, FillRule, Mask, Path, PathSegment, Pixmap, Point,
    PremultipliedColorU8, Stroke as SkiaStroke, Transform,
};

pub use filters::{
    apply_image_filters, composite_custom_blend, dilate_or_erode_alpha, gaussian_blur_alpha,
    gaussian_blur_pixmap,
};
pub(crate) use gradients::paint_fill;
pub use gradients::{sample_gradient_stops, sample_sorted_gradient_stops, sort_gradient_stops};
pub(crate) use strokes::build_arrow_caps_path_budgeted;
use strokes::{
    build_per_side_stroke_path, build_skia_order_rrect, build_skia_stroke,
    has_distinct_per_side_weights,
};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    BlendMode, CapabilityDiagnostic, ColorRgba, CornerRadii, NodeKind, NodeRecord, Stroke,
    StrokeAlign,
};
use crate::raster::{MemoryReservation, RequestMemoryBudget, alloc_budgeted_mask};

pub fn is_custom_blend_mode(mode: BlendMode) -> bool {
    matches!(mode, BlendMode::LinearBurn | BlendMode::LinearDodge)
}

pub fn map_blend_mode(mode: BlendMode) -> SkiaBlendMode {
    match mode {
        BlendMode::PassThrough | BlendMode::Normal => SkiaBlendMode::SourceOver,
        BlendMode::Darken => SkiaBlendMode::Darken,
        BlendMode::Multiply => SkiaBlendMode::Multiply,
        BlendMode::LinearBurn => SkiaBlendMode::Multiply,
        BlendMode::ColorBurn => SkiaBlendMode::ColorBurn,
        BlendMode::Lighten => SkiaBlendMode::Lighten,
        BlendMode::Screen => SkiaBlendMode::Screen,
        BlendMode::LinearDodge => SkiaBlendMode::Plus,
        BlendMode::ColorDodge => SkiaBlendMode::ColorDodge,
        BlendMode::Overlay => SkiaBlendMode::Overlay,
        BlendMode::SoftLight => SkiaBlendMode::SoftLight,
        BlendMode::HardLight => SkiaBlendMode::HardLight,
        BlendMode::Difference => SkiaBlendMode::Difference,
        BlendMode::Exclusion => SkiaBlendMode::Exclusion,
        BlendMode::Hue => SkiaBlendMode::Hue,
        BlendMode::Saturation => SkiaBlendMode::Saturation,
        BlendMode::Color => SkiaBlendMode::Color,
        BlendMode::Luminosity => SkiaBlendMode::Luminosity,
    }
}

pub fn color_to_skia(color: ColorRgba, opacity: f32) -> Color {
    let r = color.r.clamp(0.0, 1.0);
    let g = color.g.clamp(0.0, 1.0);
    let b = color.b.clamp(0.0, 1.0);
    let a = (color.a * opacity).clamp(0.0, 1.0);
    Color::from_rgba(r, g, b, a).unwrap_or(Color::TRANSPARENT)
}

pub fn color_to_premul_u8(color: ColorRgba, opacity: f32) -> PremultipliedColorU8 {
    let r = (color.r.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (color.g.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (color.b.clamp(0.0, 1.0) * 255.0).round() as u8;
    let a = ((color.a * opacity).clamp(0.0, 1.0) * 255.0).round() as u8;
    ColorU8::from_rgba(r, g, b, a).premultiply()
}

pub(crate) struct FillTarget<'a> {
    pub(crate) pixmap: &'a mut Pixmap,
    pub(crate) path: &'a Path,
    pub(crate) fill_rule: FillRule,
    pub(crate) transform: Transform,
    pub(crate) node_w: f32,
    pub(crate) node_h: f32,
    pub(crate) clip_mask: Option<&'a Mask>,
    pub(crate) budget: &'a RequestMemoryBudget,
}

const MAX_STROKE_DASH_REPEATS: f64 = 1_000_000.0;
const STROKE_SEGMENT_EST_BYTES: usize = 160;
pub(super) const STROKE_PLAIN_SEGMENT_EST_BYTES: usize = 128;

fn estimate_path_upper_length_and_count(path: &Path) -> (f64, usize) {
    let dist = |a: Point, b: Point| -> f64 {
        let dx = f64::from(b.x) - f64::from(a.x);
        let dy = f64::from(b.y) - f64::from(a.y);
        dx.hypot(dy)
    };
    let mut total_len = 0.0_f64;
    let mut seg_count = 0_usize;
    let mut contour_start: Option<Point> = None;
    let mut cur: Option<Point> = None;
    for seg in path.segments() {
        seg_count = seg_count.saturating_add(1);
        match seg {
            PathSegment::MoveTo(p) => {
                contour_start = Some(p);
                cur = Some(p);
            }
            PathSegment::LineTo(p) => {
                if let Some(prev) = cur {
                    total_len += dist(prev, p);
                }
                cur = Some(p);
            }
            PathSegment::QuadTo(c, p) => {
                if let Some(prev) = cur {
                    total_len += dist(prev, c) + dist(c, p);
                }
                cur = Some(p);
            }
            PathSegment::CubicTo(c1, c2, p) => {
                if let Some(prev) = cur {
                    total_len += dist(prev, c1) + dist(c1, c2) + dist(c2, p);
                }
                cur = Some(p);
            }
            PathSegment::Close => {
                if let (Some(prev), Some(start)) = (cur, contour_start) {
                    total_len += dist(prev, start);
                }
                cur = contour_start;
            }
        }
    }
    (total_len, seg_count)
}

pub fn dash_and_stroke_budgeted(
    path: &Path,
    dash_pattern: &[f32],
    skia_stroke: &mut SkiaStroke,
    res_scale: f32,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<(Path, MemoryReservation)>> {
    let (total_len, seg_count) = estimate_path_upper_length_and_count(path);
    if seg_count == 0 {
        return Ok(None);
    }

    if let Some(dash) = skia_stroke.dash.take() {
        if !total_len.is_finite() {
            return Err(DesignError::LimitExceeded {
                limit: "stroke_dash_segments",
                actual: u64::MAX,
                max: MAX_STROKE_DASH_REPEATS as u64,
            });
        }
        if total_len <= 1e-6 {
            return Ok(None);
        }
        let finite_pattern: Vec<f64> = dash_pattern
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(f64::from)
            .collect();
        let raw_period: f64 = finite_pattern.iter().copied().sum();
        let is_odd = finite_pattern.len() & 1 == 1;
        let cycle_entries = if is_odd {
            finite_pattern.len().saturating_mul(2)
        } else {
            finite_pattern.len()
        };
        let dash_period = if is_odd { raw_period * 2.0 } else { raw_period };
        if !dash_period.is_finite() || dash_period <= 0.0 {
            return Err(DesignError::LimitExceeded {
                limit: "stroke_dash_segments",
                actual: u64::MAX,
                max: MAX_STROKE_DASH_REPEATS as u64,
            });
        }
        let repeat_count = (total_len / dash_period).ceil();
        if !repeat_count.is_finite() || repeat_count > MAX_STROKE_DASH_REPEATS {
            return Err(DesignError::LimitExceeded {
                limit: "stroke_dash_segments",
                actual: if repeat_count.is_finite() && repeat_count >= 0.0 {
                    repeat_count as u64
                } else {
                    u64::MAX
                },
                max: MAX_STROKE_DASH_REPEATS as u64,
            });
        }
        let overflow_err = || DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        };
        let est_segments = (repeat_count as usize)
            .checked_mul(cycle_entries.max(1))
            .and_then(|n| n.checked_add(seg_count))
            .ok_or_else(overflow_err)?;
        let dash_est_bytes = est_segments
            .checked_mul(STROKE_SEGMENT_EST_BYTES)
            .ok_or_else(overflow_err)?;
        let dash_scratch_res = budget.try_reserve(dash_est_bytes)?;

        let Some(dashed_path) = path.dash(&dash, res_scale) else {
            return Err(DesignError::LimitExceeded {
                limit: "stroke_dash_expansion",
                actual: est_segments as u64,
                max: budget.limit_bytes() as u64,
            });
        };
        let stroke_est_bytes = dashed_path
            .verbs()
            .len()
            .max(est_segments)
            .checked_mul(STROKE_PLAIN_SEGMENT_EST_BYTES)
            .ok_or_else(overflow_err)?;
        let retained_res = budget.try_reserve(stroke_est_bytes)?;
        let stroked = dashed_path.stroke(skia_stroke, res_scale);
        drop(dashed_path);
        drop(dash_scratch_res);
        Ok(stroked.map(|p| (p, retained_res)))
    } else {
        let est_bytes = seg_count
            .checked_mul(STROKE_PLAIN_SEGMENT_EST_BYTES)
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            })?;
        let retained_res = budget.try_reserve(est_bytes)?;
        let stroked = path.stroke(skia_stroke, res_scale);
        Ok(stroked.map(|p| (p, retained_res)))
    }
}

pub(crate) fn paint_single_stroke(
    target: &mut FillTarget<'_>,
    node: &NodeRecord,
    stroke: &Stroke,
    decoded_image: Option<&Pixmap>,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
) -> DesignResult<()> {
    if !stroke.paint.visible || stroke.paint.opacity <= 0.0 {
        return Ok(());
    }
    let is_open_shape = node.kind == NodeKind::Line;
    let is_rect_like = matches!(
        node.kind,
        NodeKind::Frame
            | NodeKind::Rectangle
            | NodeKind::RoundedRectangle
            | NodeKind::Component
            | NodeKind::ComponentSet
            | NodeKind::Instance
            | NodeKind::Section
            | NodeKind::Image
    );

    if is_rect_like
        && let Some(sw) = node.stroke_weights
        && has_distinct_per_side_weights(sw, stroke.weight)
    {
        if let Some((contour_path, fill_rule)) = build_per_side_stroke_path(
            target.node_w,
            target.node_h,
            node.corner_radii,
            node.corner_smoothing,
            sw,
            stroke.align,
        ) {
            let mut sub_target = FillTarget {
                pixmap: target.pixmap,
                path: &contour_path,
                fill_rule,
                transform: target.transform,
                node_w: target.node_w,
                node_h: target.node_h,
                clip_mask: target.clip_mask,
                budget: target.budget,
            };
            paint_fill(
                &mut sub_target,
                &stroke.paint,
                node.id.as_str(),
                decoded_image,
                diagnostics,
            )?;
        }
        return Ok(());
    }

    if stroke.weight <= 0.0 {
        return Ok(());
    }

    let effective_align = if is_open_shape {
        StrokeAlign::Center
    } else {
        stroke.align
    };

    // Stroke dashed rect-like inside/outside strokes along the true inset/outset centerline.
    if is_rect_like
        && !stroke.dash_pattern.is_empty()
        && matches!(effective_align, StrokeAlign::Inside | StrokeAlign::Outside)
    {
        let half = stroke.weight * 0.5;
        let offset_path = match effective_align {
            StrokeAlign::Inside => {
                let iw = target.node_w - stroke.weight;
                let ih = target.node_h - stroke.weight;
                let ir = CornerRadii {
                    top_left: (node.corner_radii.top_left - half).max(0.0),
                    top_right: (node.corner_radii.top_right - half).max(0.0),
                    bottom_right: (node.corner_radii.bottom_right - half).max(0.0),
                    bottom_left: (node.corner_radii.bottom_left - half).max(0.0),
                };
                build_skia_order_rrect(half, half, iw, ih, ir, node.corner_smoothing)
            }
            StrokeAlign::Outside => {
                let ow = target.node_w + stroke.weight;
                let oh = target.node_h + stroke.weight;
                let adj = |r: f32| if r > 1e-4 { r + half } else { 0.0 };
                let or = CornerRadii {
                    top_left: adj(node.corner_radii.top_left),
                    top_right: adj(node.corner_radii.top_right),
                    bottom_right: adj(node.corner_radii.bottom_right),
                    bottom_left: adj(node.corner_radii.bottom_left),
                };
                build_skia_order_rrect(-half, -half, ow, oh, or, node.corner_smoothing)
            }
            StrokeAlign::Center => None,
        };
        if let Some(centerline) = offset_path {
            let mut skia_stroke = build_skia_stroke(stroke, stroke.weight);
            let (sx, sy) = target.transform.get_scale();
            let res_scale = sx.max(sy).max(1.0);
            if let Some((stroked_path, _stroked_res)) = dash_and_stroke_budgeted(
                &centerline,
                &stroke.dash_pattern,
                &mut skia_stroke,
                res_scale,
                target.budget,
            )? {
                let mut sub_target = FillTarget {
                    pixmap: target.pixmap,
                    path: &stroked_path,
                    fill_rule: FillRule::Winding,
                    transform: target.transform,
                    node_w: target.node_w,
                    node_h: target.node_h,
                    clip_mask: target.clip_mask,
                    budget: target.budget,
                };
                paint_fill(
                    &mut sub_target,
                    &stroke.paint,
                    node.id.as_str(),
                    decoded_image,
                    diagnostics,
                )?;
            }
            return Ok(());
        }
    }
    let stroke_width = match effective_align {
        StrokeAlign::Center => stroke.weight,
        StrokeAlign::Inside | StrokeAlign::Outside => stroke.weight * 2.0,
    };
    let mut skia_stroke = build_skia_stroke(stroke, stroke_width);
    let (sx, sy) = target.transform.get_scale();
    let res_scale = sx.max(sy).max(1.0);
    let Some((stroked_path, _stroked_res)) = dash_and_stroke_budgeted(
        target.path,
        &stroke.dash_pattern,
        &mut skia_stroke,
        res_scale,
        target.budget,
    )?
    else {
        return Ok(());
    };

    match effective_align {
        StrokeAlign::Center => {
            let mut sub_target = FillTarget {
                pixmap: target.pixmap,
                path: &stroked_path,
                fill_rule: FillRule::Winding,
                transform: target.transform,
                node_w: target.node_w,
                node_h: target.node_h,
                clip_mask: target.clip_mask,
                budget: target.budget,
            };
            paint_fill(
                &mut sub_target,
                &stroke.paint,
                node.id.as_str(),
                decoded_image,
                diagnostics,
            )?;
        }
        StrokeAlign::Inside | StrokeAlign::Outside => {
            let (mut align_mask, _res) =
                alloc_budgeted_mask(target.budget, target.pixmap.width(), target.pixmap.height())?;
            align_mask.fill_path(target.path, target.fill_rule, true, target.transform);
            if effective_align == StrokeAlign::Outside {
                align_mask.invert();
            }
            if let Some(existing) = target.clip_mask {
                for (a, b) in align_mask.data_mut().iter_mut().zip(existing.data().iter()) {
                    *a = ((u16::from(*a) * u16::from(*b) + 127) / 255) as u8;
                }
            }
            let mut sub_target = FillTarget {
                pixmap: target.pixmap,
                path: &stroked_path,
                fill_rule: FillRule::Winding,
                transform: target.transform,
                node_w: target.node_w,
                node_h: target.node_h,
                clip_mask: Some(&align_mask),
                budget: target.budget,
            };
            paint_fill(
                &mut sub_target,
                &stroke.paint,
                node.id.as_str(),
                decoded_image,
                diagnostics,
            )?;
        }
    }

    if let Some((arrow_path, _arrow_res)) =
        build_arrow_caps_path_budgeted(target.path, stroke, res_scale, target.budget)?
    {
        let mut arrow_target = FillTarget {
            pixmap: target.pixmap,
            path: &arrow_path,
            fill_rule: FillRule::Winding,
            transform: target.transform,
            node_w: target.node_w,
            node_h: target.node_h,
            clip_mask: target.clip_mask,
            budget: target.budget,
        };
        paint_fill(
            &mut arrow_target,
            &stroke.paint,
            node.id.as_str(),
            decoded_image,
            diagnostics,
        )?;
    }

    Ok(())
}
