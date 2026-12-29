//! Tapered round/square caps and cap-aware bounds for variable-width strokes (`S6-caps`).

use std::f64::consts::{FRAC_1_SQRT_2, PI};

use kurbo::{CubicBez, ParamCurve, Point, Vec2};
use tiny_skia::LineCap;

use super::super::arclen::is_finite_f32_point;
use super::super::offset::side_of;
use super::edges::Edge;
use super::profile::WidthProfile;
use super::{Builder, interp4_cubic};
use crate::error::DesignResult;
use crate::ir::{StrokeCap, WidthPoint};

const ARC_STEP_45_HANDLE: f64 = 0.265_216_489_839_544;

/// Four 45-degree unit semicircle cubic arcs from `(0, -1)` through `(1, 0)` to `(0, +1)`.
fn unit_semicircle_45_arcs() -> [CubicBez; 4] {
    let k = (4.0 / 3.0) * (PI / 16.0).tan();
    debug_assert!((k - ARC_STEP_45_HANDLE).abs() < 1e-12);
    let s = FRAC_1_SQRT_2;
    let ks = k * s;
    [
        CubicBez::new(
            Point::new(0.0, -1.0),
            Point::new(k, -1.0),
            Point::new(s - ks, -s - ks),
            Point::new(s, -s),
        ),
        CubicBez::new(
            Point::new(s, -s),
            Point::new(s + ks, -s + ks),
            Point::new(1.0, -k),
            Point::new(1.0, 0.0),
        ),
        CubicBez::new(
            Point::new(1.0, 0.0),
            Point::new(1.0, k),
            Point::new(s + ks, s - ks),
            Point::new(s, s),
        ),
        CubicBez::new(
            Point::new(s, s),
            Point::new(s - ks, s + ks),
            Point::new(k, 1.0),
            Point::new(0.0, 1.0),
        ),
    ]
}

/// Outward cap protrusion length for endpoint half-width `h` and outward slope `slope_out = dh/ds_out`.
pub(super) fn tapered_cap_reach(h: f64, slope_out: f64) -> f64 {
    if !h.is_finite() || h <= 0.0 {
        return 0.0;
    }
    if slope_out.is_finite() && slope_out < 0.0 {
        // Numerically stable form of h * (sqrt(1 + m^2) + m) for m < 0.
        h / (1.0_f64.hypot(slope_out) - slope_out)
    } else {
        h
    }
}

/// Maximum normal half-extent of a tapered round cap's control points (equals `h` for `slope_out <= 0`).
pub(super) fn tapered_round_cap_peak_half(h: f64, slope_out: f64) -> f64 {
    if !h.is_finite() || h <= 0.0 {
        return 0.0;
    }
    if !slope_out.is_finite() || slope_out <= 0.0 {
        return h;
    }
    let cubics = tapered_round_cap_cubics(Point::ZERO, Vec2::new(1.0, 0.0), h, slope_out);
    cubics
        .into_iter()
        .flat_map(|c| [c.p0.y, c.p1.y, c.p2.y, c.p3.y])
        .fold(h, |acc, y| acc.max(y.abs()))
}

/// Maximum normal half-extent of a tapered square cap (flares to `h + slope_out * reach` when widening).
pub(super) fn tapered_square_cap_peak_half(h: f64, slope_out: f64) -> f64 {
    if !h.is_finite() || h <= 0.0 {
        return 0.0;
    }
    if !slope_out.is_finite() || slope_out <= 0.0 {
        return h;
    }
    h + slope_out * tapered_cap_reach(h, slope_out)
}

/// Maximum radial reach of a tapered round cap's control points from the endpoint in any direction.
pub(super) fn tapered_round_cap_radial_bound(h: f64, slope_out: f64) -> f64 {
    if !h.is_finite() || h <= 0.0 {
        return 0.0;
    }
    let cubics = tapered_round_cap_cubics(Point::ZERO, Vec2::new(1.0, 0.0), h, slope_out);
    cubics
        .into_iter()
        .flat_map(|c| [c.p0, c.p1, c.p2, c.p3])
        .fold(h, |acc, p| acc.max(p.x.hypot(p.y)))
}

/// Maximum radial reach of a tapered square cap's corners from the endpoint in any direction.
pub(super) fn tapered_square_cap_radial_bound(h: f64, slope_out: f64) -> f64 {
    if !h.is_finite() || h <= 0.0 {
        return 0.0;
    }
    let reach = tapered_cap_reach(h, slope_out);
    let h_tip = if slope_out.is_finite() {
        (h + slope_out * reach).max(0.0)
    } else {
        h
    };
    h.max(reach.hypot(h_tip))
}

/// Four cubics tracing a tapered round cap from `at - normal * h` through the tip to `at + normal * h`.
pub(super) fn tapered_round_cap_cubics(
    at: Point,
    outward: Vec2,
    h: f64,
    slope_out: f64,
) -> [CubicBez; 4] {
    let normal = side_of(outward);
    let reach = tapered_cap_reach(h, slope_out);
    let map = |uv: Point| {
        let x = reach * uv.x;
        let y = (h + slope_out * x) * uv.y;
        at + outward * x + normal * y
    };
    unit_semicircle_45_arcs().map(|arc| {
        interp4_cubic(
            map(arc.eval(0.0)),
            map(arc.eval(0.25)),
            map(arc.eval(0.75)),
            map(arc.eval(1.0)),
        )
    })
}

pub(super) fn emit_open_cap(
    builder: &mut Builder<'_>,
    at: Point,
    outward: Vec2,
    h: f64,
    slope_out: f64,
    line_cap: LineCap,
) -> DesignResult<()> {
    if line_cap == LineCap::Round {
        let cubics = tapered_round_cap_cubics(at, outward, h, slope_out);
        let finite = is_finite_f32_point(at)
            && cubics.iter().all(|c| {
                is_finite_f32_point(c.p0)
                    && is_finite_f32_point(c.p1)
                    && is_finite_f32_point(c.p2)
                    && is_finite_f32_point(c.p3)
            });
        if !finite {
            builder.overflowed = true;
            return Ok(());
        }
        builder.reserve_pb(7, 14, 0)?;
        builder.move_to(cubics[0].p0);
        for c in cubics {
            builder.edge(Edge::Cubic(c));
        }
        builder.line_to_if_moved(cubics[3].p3, at);
        builder.pb.close();
        return Ok(());
    }
    if line_cap == LineCap::Square {
        let normal = side_of(outward);
        let reach = tapered_cap_reach(h, slope_out);
        let h_tip = if slope_out.is_finite() {
            (h + slope_out * reach).max(0.0)
        } else {
            h
        };
        let p0 = at - normal * h;
        let p1 = at + outward * reach - normal * h_tip;
        let p2 = at + outward * reach + normal * h_tip;
        let p3 = at + normal * h;
        let finite = is_finite_f32_point(at)
            && is_finite_f32_point(p0)
            && is_finite_f32_point(p1)
            && is_finite_f32_point(p2)
            && is_finite_f32_point(p3);
        if !finite {
            builder.overflowed = true;
            return Ok(());
        }
        builder.reserve_pb(6, 5, 0)?;
        builder.move_to(p0);
        builder.line_to_if_moved(p0, p1);
        builder.line_to_if_moved(p1, p2);
        builder.line_to_if_moved(p2, p3);
        builder.line_to_if_moved(p3, at);
        builder.pb.close();
    }
    Ok(())
}

/// Cap-aware extents `(h_max, reach_start, peak_start, reach_end, peak_end)` for a variable-width line.
pub(crate) fn variable_width_line_cap_extents(
    points: &[WidthPoint],
    weight: f32,
    line_len: f32,
    cap: StrokeCap,
) -> Option<(f32, f32, f32, f32, f32)> {
    if points.is_empty() || !weight.is_finite() || weight <= 0.0 || !line_len.is_finite() {
        return None;
    }
    let (profile, _) = WidthProfile::build(points).ok()?;
    let w = f64::from(weight);
    let len = f64::from(line_len);
    let (a0, da0) = profile.eval_at(0.0);
    let (a1, da1) = profile.eval_at(1.0);
    let (h0, h1, hmax) = (w * a0, w * a1, w * profile.max_ascent);
    let (r0, p0, r1, p1) = if len <= 1e-6 {
        (0.0, 0.0, 0.0, 0.0)
    } else if cap == StrokeCap::Round {
        let m0 = -w * da0 / len;
        let m1 = w * da1 / len;
        (
            tapered_cap_reach(h0, m0),
            tapered_round_cap_peak_half(h0, m0),
            tapered_cap_reach(h1, m1),
            tapered_round_cap_peak_half(h1, m1),
        )
    } else if cap == StrokeCap::Square {
        let m0 = -w * da0 / len;
        let m1 = w * da1 / len;
        (
            tapered_cap_reach(h0, m0),
            tapered_square_cap_peak_half(h0, m0),
            tapered_cap_reach(h1, m1),
            tapered_square_cap_peak_half(h1, m1),
        )
    } else {
        (h0, h0, h1, h1)
    };
    let out = (hmax as f32, r0 as f32, p0 as f32, r1 as f32, p1 as f32);
    (out.0.is_finite()
        && out.1.is_finite()
        && out.2.is_finite()
        && out.3.is_finite()
        && out.4.is_finite())
    .then_some(out)
}

/// Maximum radial reach of a variable-width round or square cap in any direction given span length `span_len`.
pub(crate) fn variable_width_cap_radial_peak(
    points: &[WidthPoint],
    weight: f32,
    span_len: f32,
    cap: StrokeCap,
) -> Option<f32> {
    if points.is_empty()
        || !weight.is_finite()
        || weight <= 0.0
        || !span_len.is_finite()
        || span_len <= 1e-6
    {
        return None;
    }
    let (profile, _) = WidthProfile::build(points).ok()?;
    let w = f64::from(weight);
    let len = f64::from(span_len);
    let (a0, da0) = profile.eval_at(0.0);
    let (a1, da1) = profile.eval_at(1.0);
    let (m0, m1) = (-w * da0 / len, w * da1 / len);
    let (p0, p1) = match cap {
        StrokeCap::Round => (
            tapered_round_cap_radial_bound(w * a0, m0),
            tapered_round_cap_radial_bound(w * a1, m1),
        ),
        StrokeCap::Square => (
            tapered_square_cap_radial_bound(w * a0, m0),
            tapered_square_cap_radial_bound(w * a1, m1),
        ),
        _ => return None,
    };
    let peak = p0.max(p1) as f32;
    peak.is_finite().then_some(peak)
}
