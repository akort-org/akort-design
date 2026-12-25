mod blur;
mod caps;
mod dashes;
mod fill;
mod filters;
mod gradients;
mod strokes;
pub(crate) mod undrawn;

use tiny_skia::{
    BlendMode as SkiaBlendMode, Color, ColorU8, Path, PathSegment, Pixmap, Point,
    PremultipliedColorU8, Stroke as SkiaStroke, StrokeDash,
};

pub use blur::{gaussian_blur_alpha, gaussian_blur_pixmap};
pub(crate) use caps::{CapShape, line_between_heads, line_ends, push_cap, trim_ends};
pub(crate) use dashes::{dashes_of, fit_and_stroke_budgeted};
pub(crate) use fill::{FillTarget, covered_by, mixed};
pub(crate) use filters::{Empty, composite_layer, composite_pixels};
pub(crate) use filters::{FilterKey, filter_texels};
pub use filters::{composite_custom_blend, dilate_or_erode_alpha};
pub(crate) use gradients::close_angular_stops;
pub(crate) use gradients::{PaintImage, paint_fill};
#[cfg(feature = "gpu")]
pub(crate) use gradients::{has_no_gradient_space, samples_nearest, unplaced_gradient_diagnostic};
pub use gradients::{sample_gradient_stops, sample_sorted_gradient_stops, sort_gradient_stops};
pub(crate) use strokes::{build_arrow_caps_path_budgeted, build_skia_stroke};

use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, ColorRgba};
use crate::raster::display_list::ResolvedPaint;
use crate::raster::exact::store;
use crate::raster::{MemoryReservation, RequestMemoryBudget};

/// Modes that tiny-skia lacks or blends unlike Figma.
pub fn is_custom_blend_mode(mode: BlendMode) -> bool {
    matches!(
        mode,
        BlendMode::LinearBurn
            | BlendMode::LinearDodge
            | BlendMode::SoftLight
            | BlendMode::Screen
            | BlendMode::Exclusion
    )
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

/// S1 of a straight colour under an opacity, as premultiplied bytes.
pub(crate) fn straight_bytes(color: ColorRgba, opacity: f32) -> [u8; 4] {
    let c = color_to_skia(color, opacity).premultiply();
    [c.red(), c.green(), c.blue(), c.alpha()].map(store)
}

/// What a paint of one colour stores everywhere; `None` for the others.
pub(crate) fn solid_bytes(paint: &ResolvedPaint, opacity: f32) -> Option<[u8; 4]> {
    match *paint {
        ResolvedPaint::Solid(color) => Some(straight_bytes(color, opacity)),
        // Premultiplied already, and a detour by the straight colour would round it.
        ResolvedPaint::Constant(color) => {
            Some(color.map(|channel| store(channel.clamp(0.0, 1.0) * opacity)))
        }
        _ => None,
    }
}

/// The premultiplied bytes that both backends start from.
pub(crate) fn background_bytes(background: Option<ColorRgba>) -> [u8; 4] {
    background.map_or([0; 4], |color| straight_bytes(color, 1.0))
}

pub(crate) fn fill_background(target: &mut Pixmap, background: Option<ColorRgba>) {
    let bytes = background_bytes(background);
    target.data_mut().as_chunks_mut::<4>().0.fill(bytes);
}

pub fn color_to_premul_u8(color: ColorRgba, opacity: f32) -> PremultipliedColorU8 {
    let r = (color.r.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (color.g.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (color.b.clamp(0.0, 1.0) * 255.0).round() as u8;
    let a = ((color.a * opacity).clamp(0.0, 1.0) * 255.0).round() as u8;
    ColorU8::from_rgba(r, g, b, a).premultiply()
}

const MAX_STROKE_DASH_REPEATS: f64 = 1_000_000.0;
const STROKE_SEGMENT_EST_BYTES: usize = 160;
pub(super) const STROKE_PLAIN_SEGMENT_EST_BYTES: usize = 128;

fn estimate_path_upper_length_and_count(path: &Path) -> (f64, usize, bool, f64) {
    let mut total_len = 0.0_f64;
    let mut seg_count = 0_usize;
    let mut dist_f32_overflow = false;
    let mut max_abs_coord = 0.0_f64;
    let mut track_pt = |p: Point| {
        max_abs_coord = max_abs_coord
            .max(f64::from(p.x).abs())
            .max(f64::from(p.y).abs());
    };
    let mut add_edge = |a: Point, b: Point| {
        let dx_f32 = b.x - a.x;
        let dy_f32 = b.y - a.y;
        if !(dx_f32 * dx_f32 + dy_f32 * dy_f32).is_finite() {
            dist_f32_overflow = true;
        }
        let dx = f64::from(b.x) - f64::from(a.x);
        let dy = f64::from(b.y) - f64::from(a.y);
        total_len += dx.hypot(dy);
    };
    let mut contour_start: Option<Point> = None;
    let mut cur: Option<Point> = None;
    for seg in path.segments() {
        seg_count = seg_count.saturating_add(1);
        match seg {
            PathSegment::MoveTo(p) => {
                track_pt(p);
                contour_start = Some(p);
                cur = Some(p);
            }
            PathSegment::LineTo(p) => {
                track_pt(p);
                if let Some(prev) = cur {
                    add_edge(prev, p);
                }
                cur = Some(p);
            }
            PathSegment::QuadTo(c, p) => {
                track_pt(c);
                track_pt(p);
                if let Some(prev) = cur {
                    add_edge(prev, c);
                    add_edge(c, p);
                }
                cur = Some(p);
            }
            PathSegment::CubicTo(c1, c2, p) => {
                track_pt(c1);
                track_pt(c2);
                track_pt(p);
                if let Some(prev) = cur {
                    add_edge(prev, c1);
                    add_edge(c1, c2);
                    add_edge(c2, p);
                }
                cur = Some(p);
            }
            PathSegment::Close => {
                if let (Some(prev), Some(start)) = (cur, contour_start) {
                    add_edge(prev, start);
                }
                cur = contour_start;
            }
        }
    }
    let bounds = path.bounds();
    let (bw, bh) = (bounds.width(), bounds.height());
    if !(bw * bw + bh * bh).is_finite() {
        dist_f32_overflow = true;
    }
    (total_len, seg_count, dist_f32_overflow, max_abs_coord)
}

pub(crate) fn dash_path_budgeted(
    path: &Path,
    dash_pattern: &[f32],
    dash: &StrokeDash,
    res_scale: f32,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<(Path, MemoryReservation, usize)>> {
    let (total_len, seg_count, dist_f32_overflow, max_abs_coord) =
        estimate_path_upper_length_and_count(path);
    if seg_count == 0 {
        return Ok(None);
    }
    if !total_len.is_finite()
        || total_len > 1.0e37
        || !(total_len as f32).is_finite()
        || dist_f32_overflow
        || !max_abs_coord.is_finite()
        || max_abs_coord > f64::from(f32::MAX) * 0.25
        || !res_scale.is_finite()
        || res_scale <= 0.0
        || !(0.5_f32 / res_scale).is_finite()
    {
        return Err(DesignError::LimitExceeded {
            limit: "stroke_dash_overflow",
            actual: u64::MAX,
            max: MAX_STROKE_DASH_REPEATS as u64,
        });
    }
    if total_len <= 1e-6 {
        return Ok(None);
    }
    let mut dash_array_f32: Vec<f32> = dash_pattern
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .collect();
    if dash_array_f32.len() & 1 == 1 {
        dash_array_f32.extend_from_within(..);
    }
    let cycle_entries = dash_array_f32.len();
    let pairs = cycle_entries >> 1;
    let dash_period_f64: f64 = dash_array_f32.iter().copied().map(f64::from).sum();
    let dash_period_f32: f32 = dash_array_f32.iter().copied().sum();
    if pairs == 0
        || !dash_period_f64.is_finite()
        || dash_period_f64 <= 0.0
        || !dash_period_f32.is_finite()
        || dash_period_f32 <= 0.0
    {
        return Err(DesignError::LimitExceeded {
            limit: "stroke_dash_segments",
            actual: u64::MAX,
            max: MAX_STROKE_DASH_REPEATS as u64,
        });
    }
    let total_len_f32 = total_len as f32;
    let repeat_count = (total_len / dash_period_f64).ceil();
    let est_dash_count_f64 = (total_len / dash_period_f64) * (pairs as f64);
    let f32_scaled_len = total_len_f32 * (pairs as f32);
    let est_dash_count_f32 = f32_scaled_len / dash_period_f32;
    if !f32_scaled_len.is_finite() || !est_dash_count_f32.is_finite() {
        return Err(DesignError::LimitExceeded {
            limit: "stroke_dash_overflow",
            actual: u64::MAX,
            max: MAX_STROKE_DASH_REPEATS as u64,
        });
    }
    if !repeat_count.is_finite()
        || !est_dash_count_f64.is_finite()
        || est_dash_count_f64 > MAX_STROKE_DASH_REPEATS
        || est_dash_count_f32 > MAX_STROKE_DASH_REPEATS as f32
    {
        return Err(DesignError::LimitExceeded {
            limit: "stroke_dash_segments",
            actual: if est_dash_count_f64.is_finite() && est_dash_count_f64 >= 0.0 {
                est_dash_count_f64.ceil() as u64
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
    let mut dash_scratch_res = budget.try_reserve(dash_est_bytes)?;

    let Some(dashed_path) = path.dash(dash, res_scale) else {
        // Exact two-probe oracle matching tiny-skia's f32 dash_count formula:
        // 1) `same_cap_all_on` has the bit-for-bit identical pair count and interval_len as `dash`
        //    with 0 off-gaps, so it returns Some iff tiny-skia measured non-zero geometry AND did
        //    not hit its 1,000,000-dash cap (proving a genuine empty-gap / zero-on no-op).
        // 2) If `same_cap_all_on` returns None, `unbounded_all_on` (1 pair, interval = f32::MAX/4)
        //    distinguishes zero measured geometry (None -> genuine no-op, e.g. subpixel curve) from
        //    a tiny-skia dash-cap refusal on real geometry (Some -> LimitExceeded).
        let mut same_cap_arr = vec![0.0_f32; cycle_entries];
        same_cap_arr[0] = dash_period_f32;
        let same_cap_ok = StrokeDash::new(same_cap_arr, 0.0)
            .and_then(|probe| path.dash(&probe, res_scale))
            .is_some();
        if same_cap_ok {
            return Ok(None);
        }
        let has_measured_geometry = StrokeDash::new(vec![f32::MAX * 0.25, 0.0], 0.0)
            .and_then(|probe| path.dash(&probe, res_scale))
            .is_some();
        if has_measured_geometry {
            return Err(DesignError::LimitExceeded {
                limit: "stroke_dash_expansion",
                actual: est_dash_count_f64.ceil() as u64,
                max: MAX_STROKE_DASH_REPEATS as u64,
            });
        }
        return Ok(None);
    };
    let actual_bytes = dashed_path
        .verbs()
        .len()
        .checked_add(
            dashed_path
                .points()
                .len()
                .checked_mul(std::mem::size_of::<Point>())
                .ok_or_else(overflow_err)?,
        )
        .ok_or_else(overflow_err)?;
    if actual_bytes > dash_scratch_res.bytes() {
        dash_scratch_res.resize(actual_bytes)?;
    }
    Ok(Some((dashed_path, dash_scratch_res, est_segments)))
}

pub fn dash_and_stroke_budgeted(
    path: &Path,
    dash_pattern: &[f32],
    skia_stroke: &mut SkiaStroke,
    res_scale: f32,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<(Path, MemoryReservation)>> {
    let (_, seg_count, _, _) = estimate_path_upper_length_and_count(path);
    if seg_count == 0 {
        return Ok(None);
    }

    if let Some(dash) = skia_stroke.dash.take() {
        let Some((dashed_path, dash_scratch_res, est_segments)) =
            dash_path_budgeted(path, dash_pattern, &dash, res_scale, budget)?
        else {
            return Ok(None);
        };
        let overflow_err = || DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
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
