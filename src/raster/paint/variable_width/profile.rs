//! Hermite width profile (`a(q)`) for `variableWidthPoints`.

use crate::ir::{MAX_WIDTH_ASCENT, MAX_WIDTH_POINTS, WidthPoint};

pub(super) const POS_EPS: f64 = 1e-9;

#[derive(Debug, Clone, Copy)]
pub(super) struct Knot {
    pub(super) x: f64,
    pub(super) v: f64,
    pub(super) m: f64,
}

pub(super) struct WidthProfile {
    pub(super) knots: Vec<Knot>,
    pub(super) max_ascent: f64,
}

#[derive(Default)]
pub(super) struct ProfileNotes {
    pub(super) larger_descent: bool,
    pub(super) monotonic_inner: bool,
    pub(super) nonzero_segment: bool,
    pub(super) clamped_values: bool,
}

impl WidthProfile {
    pub(super) fn build(
        points: &[WidthPoint],
    ) -> Result<(Self, ProfileNotes), (&'static str, String)> {
        if points.len() > MAX_WIDTH_POINTS {
            return Err((
                "StrokeWidthPointLimit",
                format!(
                    "this stroke has {} width points, above the limit of {MAX_WIDTH_POINTS}; it is an even line",
                    points.len()
                ),
            ));
        }
        let mut notes = ProfileNotes::default();
        let mut clean: Vec<(f64, f64)> = Vec::with_capacity(points.len() + 2);
        for pt in points {
            if !pt.position.is_finite() || !pt.ascent.is_finite() {
                notes.clamped_values = true;
                continue;
            }
            if !pt.descent.is_finite() {
                notes.clamped_values = true;
            } else if pt.descent > pt.ascent {
                notes.larger_descent = true;
            }
            if pt.segment != 0 {
                notes.nonzero_segment = true;
            }
            let pos = if (0.0..=1.0).contains(&pt.position) {
                f64::from(pt.position)
            } else {
                notes.clamped_values = true;
                f64::from(pt.position.clamp(0.0, 1.0))
            };
            let asc = if (0.0..=MAX_WIDTH_ASCENT).contains(&pt.ascent) {
                f64::from(pt.ascent)
            } else {
                notes.clamped_values = true;
                f64::from(pt.ascent.clamp(0.0, MAX_WIDTH_ASCENT))
            };
            clean.push((pos, asc));
        }
        if clean.is_empty() {
            return Err((
                "StrokeLookNotDrawn",
                "the changing width of this stroke has no valid points; it is an even line"
                    .to_owned(),
            ));
        }
        clean.sort_by(|a, b| a.0.total_cmp(&b.0));

        let mut dedup: Vec<(f64, f64)> = Vec::with_capacity(clean.len() + 2);
        for (pos, asc) in clean {
            if let Some(last) = dedup.last_mut()
                && pos - last.0 <= POS_EPS
            {
                notes.clamped_values = true;
                last.1 = asc;
                continue;
            }
            dedup.push((pos, asc));
        }
        if dedup[0].0 > POS_EPS {
            dedup.insert(0, (0.0, 0.5));
        } else {
            dedup[0].0 = 0.0;
        }
        if let Some(last) = dedup.last_mut() {
            if last.0 < 1.0 - POS_EPS {
                dedup.push((1.0, 0.5));
            } else {
                last.0 = 1.0;
            }
        }

        let n = dedup.len();
        let secants: Vec<f64> = dedup
            .windows(2)
            .map(|w| (w[1].1 - w[0].1) / (w[1].0 - w[0].0))
            .collect();
        let mut slopes = vec![0.0_f64; n];
        if n == 2 {
            slopes[0] = secants[0];
            slopes[1] = secants[0];
        } else {
            for i in 1..n - 1 {
                let (d0, d1) = (secants[i - 1], secants[i]);
                if d0 * d1 > 0.0 {
                    notes.monotonic_inner = true;
                    slopes[i] = 2.0 * d0 * d1 / (d0 + d1);
                }
            }
            slopes[0] = 2.0 * secants[0] - slopes[1];
            slopes[n - 1] = 2.0 * secants[n - 2] - slopes[n - 2];
        }
        let max_ascent = dedup.iter().map(|&(_, v)| v).fold(0.0_f64, f64::max);
        let knots = dedup
            .into_iter()
            .zip(slopes)
            .map(|((x, v), m)| Knot { x, v, m })
            .collect();
        Ok((Self { knots, max_ascent }, notes))
    }

    pub(super) fn piece_for(&self, q: f64) -> usize {
        let last = self.knots.len() - 2;
        let idx = self.knots.partition_point(|k| k.x <= q);
        idx.saturating_sub(1).min(last)
    }

    pub(super) fn eval_piece(&self, piece: usize, q: f64) -> (f64, f64) {
        let (k0, k1) = (self.knots[piece], self.knots[piece + 1]);
        let h = k1.x - k0.x;
        let u = ((q - k0.x) / h).clamp(0.0, 1.0);
        let um = 1.0 - u;
        let a = k0.v * (1.0 + 2.0 * u) * um * um
            + k0.m * h * u * um * um
            + k1.v * u * u * (3.0 - 2.0 * u)
            + k1.m * h * u * u * (u - 1.0);
        let da_du = 6.0 * u * (u - 1.0) * (k0.v - k1.v)
            + h * (k0.m * um * (1.0 - 3.0 * u) + k1.m * u * (3.0 * u - 2.0));
        (a.max(0.0), da_du / h)
    }

    pub(super) fn eval(&self, q: f64) -> f64 {
        self.eval_piece(self.piece_for(q), q).0
    }

    pub(super) fn is_piece_linear(&self, piece: usize) -> bool {
        let (k0, k1) = (self.knots[piece], self.knots[piece + 1]);
        let d = (k1.v - k0.v) / (k1.x - k0.x);
        (k0.m - d).abs() <= 1e-11 && (k1.m - d).abs() <= 1e-11
    }

    pub(super) fn is_piece_quadratic(&self, piece: usize) -> bool {
        let (k0, k1) = (self.knots[piece], self.knots[piece + 1]);
        let d = (k1.v - k0.v) / (k1.x - k0.x);
        (k0.m + k1.m - 2.0 * d).abs() <= 1e-11
    }
}
