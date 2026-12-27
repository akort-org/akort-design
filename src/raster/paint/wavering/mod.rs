//! Outline builder for wavering strokes (`dynamicStrokeSettings`).

use std::borrow::Cow;

use kurbo::Point;
use tiny_skia::{LineCap, LineJoin, Path, PathBuilder, Stroke as SkiaStroke};

use super::arclen::{
    ContourSeg, is_finite_f32, is_finite_f32_point, is_real_corner, prepare_contours,
    sample_contour,
};
use super::caps::{CapShape, line_between_heads};
use super::dashes::dashes_of;
use super::offset::{side_of, stroke_outline};
use super::strokes::build_arrow_caps_path_budgeted;
use super::variable_width::{VariableWidthResult, variable_width_stroke_outline};
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    DynamicStroke, MAX_WAVE_VERTICES, MAX_WAVE_WIGGLE, NodeRecord, Stroke, StrokeAlign, StrokeCap,
    StrokeJoin, StrokeLook,
};
use crate::raster::RequestMemoryBudget;

pub(crate) mod sequence;

#[doc(hidden)]
pub use sequence::with_test_wavering_sequence;

/// Miter limit used on the wiggled centreline (matches Figma's `wv-sharp`).
pub(crate) const WAVERING_MITER_LIMIT: f32 = 4.0;
const START_STUB_RATIO: f64 = 0.05;
const WAVE_VERTEX_EST_BYTES: usize = 256;
const POS_EPS: f64 = 1e-7;
const DEG_EPS: f64 = 1e-9;

/// Whether a stroke-look outline was drawn or deferred to the plain stroker.
pub(crate) enum StrokeLookResult {
    Drawn(Option<Path>),
    FallbackEven,
}

/// Result of building a stroke-look outline (`variableWidthPoints` and/or `dynamicStrokeSettings`).
pub(crate) struct StrokeLookOutcome {
    pub(crate) outline: StrokeLookResult,
    pub(crate) diagnostics: Vec<(&'static str, String)>,
}

/// Whether `sequence::u(1)` currently provides a wavering sequence.
pub(crate) fn has_wavering_sequence() -> bool {
    sequence::has_sequence()
}

/// Whether `node` has active wavering strokes (dynamic settings with non-zero wiggle and a sequence).
pub(crate) fn node_has_active_wavering(node: &NodeRecord) -> bool {
    has_wavering_sequence()
        && node
            .stroke_look
            .as_deref()
            .is_some_and(StrokeLook::has_wavering)
}

/// Active clamped wiggle factor in stroke weights (`0.0` when no sequence is loaded or not wavering).
pub(crate) fn active_wave_wiggle(look: Option<&StrokeLook>) -> f32 {
    if has_wavering_sequence() {
        look.map_or(0.0, StrokeLook::max_wave_wiggle)
    } else {
        0.0
    }
}

/// Outward perpendicular reach of an active wavering stroke in local coordinates (`0.0` if inactive).
pub(crate) fn wave_stroke_reach(
    weight: f32,
    width_scale: f32,
    wave_wiggle: f32,
    align: StrokeAlign,
    is_open: bool,
) -> f32 {
    if wave_wiggle <= 0.0 || !weight.is_finite() || weight <= 0.0 {
        return 0.0;
    }
    if !is_open && align == StrokeAlign::Inside {
        return 0.0;
    }
    let scale = if width_scale.is_finite() {
        width_scale.max(1.0)
    } else {
        1.0
    };
    let half = if is_open || align == StrokeAlign::Center {
        0.5 * weight * scale
    } else {
        weight * scale
    };
    let reach = wave_wiggle * weight + WAVERING_MITER_LIMIT * half;
    if reach.is_finite() { reach } else { 0.0 }
}

#[derive(Default)]
struct WaveNotes {
    had_curve: bool,
    had_closed: bool,
    had_corner: bool,
    past_sequence: bool,
    clamped_wiggle: bool,
    clamped_smoothen: bool,
    has_dashes: bool,
    has_heads: bool,
    has_caps: bool,
    non_center_align: bool,
    custom_join_or_miter: bool,
    multi_subpath: bool,
}

impl WaveNotes {
    fn push_diagnostics(&self, diagnostics: &mut Vec<(&'static str, String)>) {
        let items = [
            (
                self.past_sequence,
                "this wavering stroke is longer than the known wave sequence; the rest runs straight",
            ),
            (
                self.had_curve,
                "the wavering of this stroke on curves is approximated",
            ),
            (
                self.had_closed,
                "the wavering of a closed stroke is approximated",
            ),
            (
                self.had_corner,
                "the wavering of this stroke is approximated at its corners",
            ),
            (
                self.has_dashes,
                "the wavering of a dashed stroke is approximated",
            ),
            (
                self.has_heads,
                "the wavering of this stroke with line heads is approximated",
            ),
            (
                self.has_caps,
                "the wavering of this stroke is approximated at its round or square caps",
            ),
            (
                self.non_center_align,
                "the wavering of an inside or outside stroke is approximated",
            ),
            (
                self.custom_join_or_miter,
                "the wavering of this stroke uses miter joins with limit 4",
            ),
            (
                self.multi_subpath,
                "the wavering of a stroke with several subpaths is applied to each subpath separately",
            ),
            (
                self.clamped_wiggle,
                "the wiggle of this wavering stroke exceeds the supported limit and was clamped",
            ),
            (
                self.clamped_smoothen,
                "the smoothen value of this wavering stroke was out of range and was clamped",
            ),
        ];
        for (flag, msg) in items {
            if flag {
                diagnostics.push(("WaveringStrokeApproximated", msg.to_owned()));
            }
        }
    }
}

struct ValidWaveParams {
    d: f64,
    amp: f64,
    sm: f64,
    w: f64,
    stroke_width: f64,
    line_cap: LineCap,
}

enum CenterlineOutcome {
    Built(Option<Path>),
    FallbackEven,
}

fn validate_params(
    stroke: &Stroke,
    open_shape: bool,
    dynamic: DynamicStroke,
    notes: &mut WaveNotes,
    diagnostics: &mut Vec<(&'static str, String)>,
) -> Option<ValidWaveParams> {
    if !dynamic.frequency.is_finite()
        || !dynamic.wiggle.is_finite()
        || !dynamic.smoothen.is_finite()
    {
        diagnostics.push((
            "StrokeLookNotDrawn",
            "the wavering of this stroke has non-finite settings; it is an even line".to_owned(),
        ));
        return None;
    }
    if dynamic.wiggle == 0.0 {
        return None;
    }
    if dynamic.wiggle < 0.0 {
        diagnostics.push((
            "StrokeLookNotDrawn",
            "the wavering of this stroke has negative wiggle; it is an even line".to_owned(),
        ));
        return None;
    }
    if dynamic.frequency <= 0.0 {
        diagnostics.push((
            "StrokeLookNotDrawn",
            "the wavering of this stroke has non-positive frequency; it is an even line".to_owned(),
        ));
        return None;
    }
    let wig = if dynamic.wiggle > MAX_WAVE_WIGGLE {
        notes.clamped_wiggle = true;
        f64::from(MAX_WAVE_WIGGLE)
    } else {
        f64::from(dynamic.wiggle)
    };
    let sm = if dynamic.smoothen < 0.0 || dynamic.smoothen > 1.0 {
        notes.clamped_smoothen = true;
        f64::from(dynamic.smoothen).clamp(0.0, 1.0)
    } else {
        f64::from(dynamic.smoothen)
    };

    let effective_align = if open_shape {
        StrokeAlign::Center
    } else {
        stroke.align
    };
    let w = f64::from(stroke.weight);
    let stroke_width = if effective_align == StrokeAlign::Center {
        w
    } else {
        w * 2.0
    };
    let d = f64::from(dynamic.frequency) * w;
    let amp = wig * w;
    let miter_reach = stroke_width * 0.5 * f64::from(WAVERING_MITER_LIMIT);
    if !d.is_finite()
        || d <= 0.0
        || !is_finite_f32(amp)
        || !is_finite_f32(stroke_width)
        || !is_finite_f32(amp + miter_reach)
    {
        diagnostics.push((
            "StrokeLookNotDrawn",
            "the wavering of this stroke overflows finite coordinates; it is an even line"
                .to_owned(),
        ));
        return None;
    }

    let line_cap = match stroke.cap {
        StrokeCap::Round => LineCap::Round,
        StrokeCap::Square => LineCap::Square,
        _ => LineCap::Butt,
    };
    if effective_align != StrokeAlign::Center {
        notes.non_center_align = true;
    }
    if stroke.join != StrokeJoin::Miter || (stroke.miter_limit - WAVERING_MITER_LIMIT).abs() > 1e-3
    {
        notes.custom_join_or_miter = true;
    }
    Some(ValidWaveParams {
        d,
        amp,
        sm,
        w,
        stroke_width,
        line_cap,
    })
}

fn next_u(k: usize, notes: &mut WaveNotes) -> f64 {
    match sequence::u(k) {
        Some(v) => v,
        None => match sequence::past_end(k) {
            Some(v) => v,
            None => {
                notes.past_sequence = true;
                0.0
            }
        },
    }
}

fn emit_original_contour(pb: &mut PathBuilder, segs: &[ContourSeg], is_closed: bool) {
    let Some(first) = segs.first() else {
        return;
    };
    pb.move_to(first.curve.p0.x as f32, first.curve.p0.y as f32);
    for seg in segs {
        if seg.is_straight {
            pb.line_to(seg.curve.p3.x as f32, seg.curve.p3.y as f32);
        } else {
            pb.cubic_to(
                seg.curve.p1.x as f32,
                seg.curve.p1.y as f32,
                seg.curve.p2.x as f32,
                seg.curve.p2.y as f32,
                seg.curve.p3.x as f32,
                seg.curve.p3.y as f32,
            );
        }
    }
    if is_closed {
        pb.close();
    }
}

fn push_line_if_moved(pb: &mut PathBuilder, cur: &mut Point, to: Point) {
    if (to - *cur).hypot() > DEG_EPS {
        pb.line_to(to.x as f32, to.y as f32);
        *cur = to;
    }
}

fn push_corner_quad(pb: &mut PathBuilder, cur: &mut Point, a: Point, ctrl: Point, b: Point) {
    push_line_if_moved(pb, cur, a);
    let d1 = (ctrl - a).hypot();
    let d2 = (b - ctrl).hypot();
    if d1 <= DEG_EPS && d2 <= DEG_EPS {
        return;
    }
    if d1 <= DEG_EPS || d2 <= DEG_EPS {
        push_line_if_moved(pb, cur, b);
    } else {
        pb.quad_to(ctrl.x as f32, ctrl.y as f32, b.x as f32, b.y as f32);
        *cur = b;
    }
}

fn build_open_contour(
    pb: &mut PathBuilder,
    segs: &[ContourSeg],
    total_len: f64,
    params: &ValidWaveParams,
    n: usize,
    notes: &mut WaveNotes,
) -> bool {
    if n == 0 {
        emit_original_contour(pb, segs, false);
        return true;
    }
    let eps = (START_STUB_RATIO * params.w)
        .min(0.5 * params.d)
        .min(0.25 * total_len);
    let (p_start, _) = sample_contour(segs, false, 0.0);
    let (p_stub, _) = sample_contour(segs, false, eps);
    let (p_end, _) = sample_contour(segs, false, total_len);
    if !is_finite_f32_point(p_start) || !is_finite_f32_point(p_stub) || !is_finite_f32_point(p_end)
    {
        return false;
    }

    let mut pts = Vec::with_capacity(n + 2);
    pts.push(p_stub);
    for k in 1..=n {
        let s = (k as f64 * params.d).min(total_len);
        let (pt, tan) = sample_contour(segs, false, s);
        let uk = next_u(k, notes);
        let displaced = pt + side_of(tan) * (params.amp * uk);
        if !is_finite_f32_point(displaced) {
            return false;
        }
        pts.push(displaced);
    }

    pb.move_to(p_start.x as f32, p_start.y as f32);
    let mut cur = p_start;
    push_line_if_moved(pb, &mut cur, p_stub);

    if params.sm <= 0.0 {
        for &p in &pts[1..] {
            push_line_if_moved(pb, &mut cur, p);
        }
        if params.line_cap != LineCap::Butt {
            let (p_end_stub, _) = sample_contour(segs, false, total_len - eps);
            push_line_if_moved(pb, &mut cur, p_end_stub);
        }
        push_line_if_moved(pb, &mut cur, p_end);
        return true;
    }

    let (p_end_stub, _) = sample_contour(segs, false, total_len - eps);
    pts.push(p_end_stub);
    let r = params.sm * 0.5;
    let last_interior = pts.len() - 2;
    for i in 1..=last_interior {
        let r_prev = if i == 1 { params.sm } else { r };
        let r_next = if i == last_interior { params.sm } else { r };
        let a = pts[i] + (pts[i - 1] - pts[i]) * r_prev;
        let b = pts[i] + (pts[i + 1] - pts[i]) * r_next;
        push_corner_quad(pb, &mut cur, a, pts[i], b);
    }
    push_line_if_moved(pb, &mut cur, p_end_stub);
    push_line_if_moved(pb, &mut cur, p_end);
    true
}

fn build_closed_contour(
    pb: &mut PathBuilder,
    segs: &[ContourSeg],
    total_len: f64,
    params: &ValidWaveParams,
    n: usize,
    notes: &mut WaveNotes,
) -> bool {
    if n < 3 {
        emit_original_contour(pb, segs, true);
        return true;
    }
    let mut pts = Vec::with_capacity(n);
    for i in 0..n {
        let s = (i as f64 * params.d).min(total_len);
        let (pt, tan) = sample_contour(segs, true, s);
        let uk = next_u(i + 1, notes);
        let displaced = pt + side_of(tan) * (params.amp * uk);
        if !is_finite_f32_point(displaced) {
            return false;
        }
        pts.push(displaced);
    }

    if params.sm <= 0.0 {
        pb.move_to(pts[0].x as f32, pts[0].y as f32);
        let mut cur = pts[0];
        for &p in &pts[1..] {
            push_line_if_moved(pb, &mut cur, p);
        }
        pb.close();
        return true;
    }

    let r = params.sm * 0.5;
    let start = pts[0] + (pts[n - 1] - pts[0]) * r;
    pb.move_to(start.x as f32, start.y as f32);
    let mut cur = start;
    for i in 0..n {
        let prev = pts[(i + n - 1) % n];
        let curr = pts[i];
        let next = pts[(i + 1) % n];
        let a = curr + (prev - curr) * r;
        let b = curr + (next - curr) * r;
        push_corner_quad(pb, &mut cur, a, curr, b);
    }
    pb.close();
    true
}

fn build_wavering_centerline(
    base_path: &Path,
    params: &ValidWaveParams,
    notes: &mut WaveNotes,
    diagnostics: &mut Vec<(&'static str, String)>,
    budget: &RequestMemoryBudget,
) -> DesignResult<CenterlineOutcome> {
    let (prepared_contours, _contour_res) = prepare_contours(base_path, budget)?;
    let prep_bytes = prepared_contours
        .len()
        .checked_mul(std::mem::size_of::<(&[ContourSeg], bool, f64, usize)>())
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        })?;
    let _prep_res = budget.try_reserve(prep_bytes)?;
    let mut prepared: Vec<(&[ContourSeg], bool, f64, usize)> =
        Vec::with_capacity(prepared_contours.len());
    let mut total_verts: usize = 0;

    for contour in &prepared_contours {
        if contour.segs.is_empty() || contour.total_len <= POS_EPS {
            continue;
        }
        let n_f = if contour.is_closed {
            (contour.total_len / params.d).floor()
        } else {
            (contour.total_len / params.d + 1e-5).floor()
        };
        if !n_f.is_finite() || n_f > MAX_WAVE_VERTICES as f64 {
            diagnostics.push((
                "StrokeLookNotDrawn",
                format!(
                    "the wavering of this stroke needs too many vertices (limit {MAX_WAVE_VERTICES}); it is an even line"
                ),
            ));
            return Ok(CenterlineOutcome::FallbackEven);
        }
        let n = n_f as usize;
        total_verts = total_verts.saturating_add(n);
        if total_verts > MAX_WAVE_VERTICES {
            diagnostics.push((
                "StrokeLookNotDrawn",
                format!(
                    "the wavering of this stroke needs too many vertices (limit {MAX_WAVE_VERTICES}); it is an even line"
                ),
            ));
            return Ok(CenterlineOutcome::FallbackEven);
        }
        prepared.push((&contour.segs, contour.is_closed, contour.total_len, n));
    }

    if prepared.is_empty() {
        if params.line_cap != LineCap::Butt {
            diagnostics.push((
                "StrokeLookNotDrawn",
                "the wavering of this zero-length stroke is ignored; it is an even line".to_owned(),
            ));
            return Ok(CenterlineOutcome::FallbackEven);
        }
        return Ok(CenterlineOutcome::Built(None));
    }

    let est_bytes = total_verts
        .max(1)
        .checked_mul(WAVE_VERTEX_EST_BYTES)
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        })?;
    let _wave_res = budget.try_reserve(est_bytes)?;

    if prepared.len() > 1 {
        notes.multi_subpath = true;
    }
    if params.line_cap != LineCap::Butt {
        notes.has_caps = true;
    }

    let mut pb = PathBuilder::new();
    for (segs, is_closed, total_len, n) in &prepared {
        notes.had_closed |= *is_closed;
        notes.had_curve |= segs.iter().any(|seg| !seg.is_straight);
        let count = segs.len();
        for i in 0..count {
            let next = (i + 1) % count;
            if (*is_closed || i + 1 < count) && is_real_corner(segs[i].ends[1], segs[next].ends[0])
            {
                notes.had_corner = true;
                break;
            }
        }
        let ok = if *is_closed {
            build_closed_contour(&mut pb, segs, *total_len, params, *n, notes)
        } else {
            build_open_contour(&mut pb, segs, *total_len, params, *n, notes)
        };
        if !ok {
            diagnostics.push((
                "StrokeLookNotDrawn",
                "the wavering of this stroke overflows finite coordinates; it is an even line"
                    .to_owned(),
            ));
            return Ok(CenterlineOutcome::FallbackEven);
        }
    }

    Ok(CenterlineOutcome::Built(pb.finish()))
}

fn stroke_wiggled_centerline(
    centerline: Option<Path>,
    heads: Option<Path>,
    params: &ValidWaveParams,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<Path>> {
    let skia_stroke = SkiaStroke {
        width: params.stroke_width as f32,
        line_cap: params.line_cap,
        line_join: LineJoin::Miter,
        miter_limit: WAVERING_MITER_LIMIT,
        ..SkiaStroke::default()
    };
    let body = match centerline {
        Some(path) => stroke_outline(&path, &skia_stroke, budget)?.map(|(p, _)| p),
        None => None,
    };
    match (body, heads) {
        (Some(body), Some(heads)) => {
            let mut pb = PathBuilder::new();
            pb.push_path(&body);
            pb.push_path(&heads);
            Ok(pb.finish())
        }
        (Some(body), None) => Ok(Some(body)),
        (None, Some(heads)) => Ok(Some(heads)),
        (None, None) => Ok(None),
    }
}

/// Builds the filled outline of a wavering stroke (`dynamicStrokeSettings`).
pub(crate) fn wavering_stroke_outline(
    path: &Path,
    stroke: &Stroke,
    open_shape: bool,
    dynamic: DynamicStroke,
    budget: &RequestMemoryBudget,
) -> DesignResult<StrokeLookOutcome> {
    let mut diagnostics = Vec::new();
    if !stroke.weight.is_finite() || stroke.weight <= 0.0 {
        return Ok(StrokeLookOutcome {
            outline: StrokeLookResult::Drawn(None),
            diagnostics,
        });
    }
    if !sequence::has_sequence() {
        return Ok(StrokeLookOutcome {
            outline: StrokeLookResult::FallbackEven,
            diagnostics,
        });
    }
    let mut notes = WaveNotes::default();
    let Some(params) = validate_params(stroke, open_shape, dynamic, &mut notes, &mut diagnostics)
    else {
        return Ok(StrokeLookOutcome {
            outline: StrokeLookResult::FallbackEven,
            diagnostics,
        });
    };

    let has_heads = CapShape::is_head(stroke.cap);
    let heads = if has_heads {
        notes.has_heads = true;
        build_arrow_caps_path_budgeted(path, stroke, budget)?.map(|(p, _)| p)
    } else {
        None
    };
    let trimmed = if has_heads {
        line_between_heads(path, stroke.cap, stroke.weight)
    } else {
        Some(Cow::Borrowed(path))
    };
    let Some(trimmed) = trimmed else {
        notes.push_diagnostics(&mut diagnostics);
        return Ok(StrokeLookOutcome {
            outline: StrokeLookResult::Drawn(heads),
            diagnostics,
        });
    };
    let base_path = if !stroke.dash_pattern.is_empty() {
        match dashes_of(&trimmed, &stroke.dash_pattern, budget)? {
            Some((dashed, _res)) => {
                if matches!(dashed, Cow::Owned(_)) {
                    notes.has_dashes = true;
                }
                dashed
            }
            None => {
                notes.has_dashes = true;
                notes.push_diagnostics(&mut diagnostics);
                return Ok(StrokeLookOutcome {
                    outline: StrokeLookResult::Drawn(heads),
                    diagnostics,
                });
            }
        }
    } else {
        trimmed
    };

    let centerline =
        match build_wavering_centerline(&base_path, &params, &mut notes, &mut diagnostics, budget)?
        {
            CenterlineOutcome::Built(path) => path,
            CenterlineOutcome::FallbackEven => {
                return Ok(StrokeLookOutcome {
                    outline: StrokeLookResult::FallbackEven,
                    diagnostics,
                });
            }
        };

    let outlined = stroke_wiggled_centerline(centerline, heads, &params, budget)?;
    notes.push_diagnostics(&mut diagnostics);
    Ok(StrokeLookOutcome {
        outline: StrokeLookResult::Drawn(outlined),
        diagnostics,
    })
}

/// Unified outline builder for `StrokeLook` (`variableWidthPoints`, active `dynamicStrokeSettings`, or both).
pub(crate) fn stroke_look_outline(
    path: &Path,
    stroke: &Stroke,
    open_shape: bool,
    look: &StrokeLook,
    budget: &RequestMemoryBudget,
) -> DesignResult<StrokeLookOutcome> {
    let has_var = look.has_variable_width();
    let active_dynamic = look
        .dynamic
        .filter(|_| has_wavering_sequence() && look.has_wavering());

    match (has_var, active_dynamic) {
        (false, None) => Ok(StrokeLookOutcome {
            outline: StrokeLookResult::FallbackEven,
            diagnostics: Vec::new(),
        }),
        (true, None) => {
            let outcome = variable_width_stroke_outline(
                path,
                stroke,
                open_shape,
                &look.width_points,
                budget,
            )?;
            Ok(StrokeLookOutcome {
                outline: match outcome.outline {
                    VariableWidthResult::Drawn(p) => StrokeLookResult::Drawn(p),
                    VariableWidthResult::FallbackEven => StrokeLookResult::FallbackEven,
                },
                diagnostics: outcome.diagnostics,
            })
        }
        (false, Some(dynamic)) => {
            wavering_stroke_outline(path, stroke, open_shape, dynamic, budget)
        }
        (true, Some(dynamic)) => {
            if !stroke.weight.is_finite() || stroke.weight <= 0.0 {
                return Ok(StrokeLookOutcome {
                    outline: StrokeLookResult::Drawn(None),
                    diagnostics: Vec::new(),
                });
            }
            // Variable width ignores dashes and heads; let wavering draw them while reporting the ignored width.
            if !stroke.dash_pattern.is_empty() || CapShape::is_head(stroke.cap) {
                let mut outcome =
                    wavering_stroke_outline(path, stroke, open_shape, dynamic, budget)?;
                let reason = if !stroke.dash_pattern.is_empty() {
                    "the changing width of this stroke is ignored on dashed strokes; it is an even line"
                } else {
                    "the changing width of this stroke is ignored with line heads; it is an even line"
                };
                outcome
                    .diagnostics
                    .push(("StrokeLookNotDrawn", reason.to_owned()));
                return Ok(outcome);
            }

            let mut diagnostics = Vec::new();
            let mut notes = WaveNotes::default();
            let Some(params) =
                validate_params(stroke, open_shape, dynamic, &mut notes, &mut diagnostics)
            else {
                let var = variable_width_stroke_outline(
                    path,
                    stroke,
                    open_shape,
                    &look.width_points,
                    budget,
                )?;
                diagnostics.extend(var.diagnostics);
                return Ok(StrokeLookOutcome {
                    outline: match var.outline {
                        VariableWidthResult::Drawn(p) => StrokeLookResult::Drawn(p),
                        VariableWidthResult::FallbackEven => StrokeLookResult::FallbackEven,
                    },
                    diagnostics,
                });
            };

            let centerline = match build_wavering_centerline(
                path,
                &params,
                &mut notes,
                &mut diagnostics,
                budget,
            )? {
                CenterlineOutcome::Built(Some(centerline)) => centerline,
                CenterlineOutcome::Built(None) => {
                    return Ok(StrokeLookOutcome {
                        outline: StrokeLookResult::Drawn(None),
                        diagnostics,
                    });
                }
                CenterlineOutcome::FallbackEven => {
                    let var = variable_width_stroke_outline(
                        path,
                        stroke,
                        open_shape,
                        &look.width_points,
                        budget,
                    )?;
                    diagnostics.extend(var.diagnostics);
                    return Ok(StrokeLookOutcome {
                        outline: match var.outline {
                            VariableWidthResult::Drawn(p) => StrokeLookResult::Drawn(p),
                            VariableWidthResult::FallbackEven => StrokeLookResult::FallbackEven,
                        },
                        diagnostics,
                    });
                }
            };

            notes.push_diagnostics(&mut diagnostics);
            diagnostics.push((
                "WaveringStrokeApproximated",
                "the combination of wavering and changing width on this stroke is approximated"
                    .to_owned(),
            ));
            let var = variable_width_stroke_outline(
                &centerline,
                stroke,
                open_shape,
                &look.width_points,
                budget,
            )?;
            diagnostics.extend(var.diagnostics);
            match var.outline {
                VariableWidthResult::Drawn(outline) => Ok(StrokeLookOutcome {
                    outline: StrokeLookResult::Drawn(outline),
                    diagnostics,
                }),
                VariableWidthResult::FallbackEven => {
                    let outline =
                        stroke_wiggled_centerline(Some(centerline), None, &params, budget)?;
                    Ok(StrokeLookOutcome {
                        outline: StrokeLookResult::Drawn(outline),
                        diagnostics,
                    })
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
