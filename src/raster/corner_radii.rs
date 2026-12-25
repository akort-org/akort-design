use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, SQRT_2};

use tiny_skia::PathBuilder;

use crate::ir::CornerRadii;

/// Radii up to this draw a square corner.
pub(crate) const MIN_RADIUS: f32 = 1e-4;
/// Smoothing up to this draws a plain arc.
const MIN_SMOOTHING: f32 = 1e-4;
/// Handle length of the cubic for a quarter circle of radius 1.
const ARC_KAPPA: f64 = 0.552_284_749_8;

/// The radii in the order TL, TR, BR, BL.
pub(crate) fn radii_arr(r: CornerRadii) -> [f32; 4] {
    [r.top_left, r.top_right, r.bottom_right, r.bottom_left]
}

/// Shrinks two radii that do not fit on a side of a `w` by `h` box; the other corners keep their size.
pub(crate) fn clamp_corner_radii(w: f32, h: f32, radii: CornerRadii) -> CornerRadii {
    let given = radii_arr(radii).map(|r| r.max(0.0));
    let factors = corner_fit_factors(w, h, given, given);
    CornerRadii {
        top_left: given[0] * factors[0],
        top_right: given[1] * factors[1],
        bottom_right: given[2] * factors[2],
        bottom_left: given[3] * factors[3],
    }
}

/// The smaller factor of the two sides at each corner; every array is in the order TL, TR, BR, BL, `rx` runs along `w`.
pub(crate) fn corner_fit_factors(w: f32, h: f32, rx: [f32; 4], ry: [f32; 4]) -> [f32; 4] {
    let side = |a: f32, b: f32, len: f32| {
        let (sum, len) = (a + b, len.max(0.0));
        if sum > len { len / sum } else { 1.0 }
    };
    let (top, bottom) = (side(rx[0], rx[1], w), side(rx[3], rx[2], w));
    let (left, right) = (side(ry[0], ry[3], h), side(ry[1], ry[2], h));
    [
        top.min(left),
        top.min(right),
        bottom.min(right),
        bottom.min(left),
    ]
}

/// Limits `smoothing` at each corner to its part of both sides, as Figma publishes it.
///
/// The larger radius chooses first: it gets what its neighbour left of a side, or else a part of the side in proportion to the two radii.
pub(crate) fn fit_smoothing(
    [w, h]: [f32; 2],
    rx: [f32; 4],
    ry: [f32; 4],
    smoothing: [f32; 4],
) -> [f32; 4] {
    let is_round = |i: usize| rx[i] > MIN_RADIUS && ry[i] > MIN_RADIUS;
    let mut order = [0, 1, 2, 3];
    order.sort_by(|a, b| rx[*b].total_cmp(&rx[*a]));
    // Parts of the sides in radii of the corner.
    let mut parts = [None::<f32>; 4];
    for i in order.into_iter().filter(|i| is_round(*i)) {
        let part = |side: f32, radii: [f32; 4], neighbour: usize| {
            let left = match parts[neighbour] {
                Some(taken) => side - taken * radii[neighbour],
                None if is_round(neighbour) => side * radii[i] / (radii[i] + radii[neighbour]),
                None => side,
            };
            left / radii[i]
        };
        parts[i] = Some(part(w, rx, i ^ 1).min(part(h, ry, 3 - i)));
    }
    [0, 1, 2, 3].map(|i| {
        let room = parts[i].map_or(0.0, |part| part - 1.0);
        let fitted = smoothing[i].min(1.0).min(room);
        if smoothing[i].is_finite() && fitted > MIN_SMOOTHING {
            fitted
        } else {
            0.0
        }
    })
}

/// Whether a corner has room for its smoothing; the offset of such a corner is not one of the same form.
pub(crate) fn stays_smooth([w, h]: [f32; 2], radii: CornerRadii, smoothing: f32) -> bool {
    let radii = radii_arr(clamp_corner_radii(w, h, radii));
    let fitted = fit_smoothing([w, h], radii, radii, [smoothing; 4]);
    fitted.iter().any(|&s| s > 0.0)
}

/// A box with elliptical corners that fit on its sides, in the order TL, TR, BR, BL.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RoundedBox {
    /// `[x, y, w, h]`
    pub(crate) rect: [f32; 4],
    pub(crate) rx: [f32; 4],
    pub(crate) ry: [f32; 4],
    /// As given; [`fit_smoothing`] limits it.
    pub(crate) smoothing: [f32; 4],
}

impl RoundedBox {
    /// Adds the closed outline as Figma stores it: one cubic per plain corner, up to three per smooth one.
    pub(crate) fn push_to(self, pb: &mut PathBuilder) {
        let [x, y, w, h] = self.rect;
        let (mut rx, mut ry) = (self.rx, self.ry);
        for (a, b) in rx.iter_mut().zip(ry.iter_mut()) {
            if *a <= MIN_RADIUS || *b <= MIN_RADIUS {
                (*a, *b) = (0.0, 0.0);
            }
        }
        let smoothing = fit_smoothing([w, h], rx, ry, self.smoothing);
        share_side(&mut rx, [0, 1], w);
        share_side(&mut rx, [2, 3], w);
        share_side(&mut ry, [1, 2], h);
        share_side(&mut ry, [3, 0], h);
        let (x1, y1) = (x + w, y + h);
        let corner = |i: usize, vertex, back, ahead| Corner {
            vertex,
            back,
            ahead,
            smoothing: smoothing[i],
        };
        let top_left = corner(0, [x, y], [0.0, ry[0]], [rx[0], 0.0]);
        let others = [
            corner(1, [x1, y], [-rx[1], 0.0], [0.0, ry[1]]),
            corner(2, [x1, y1], [0.0, -ry[2]], [-rx[2], 0.0]),
            corner(3, [x, y1], [rx[3], 0.0], [0.0, -ry[3]]),
        ];
        pb.move_to(top_left.end()[0], top_left.end()[1]);
        for corner in others {
            pb.line_to(corner.start()[0], corner.start()[1]);
            corner.push_to(pb);
        }
        pb.line_to(top_left.start()[0], top_left.start()[1]);
        top_left.push_to(pb);
        pb.close();
    }
}

/// Rounding can leave two fitted radii longer than their side together.
fn share_side(radii: &mut [f32; 4], [a, b]: [usize; 2], side: f32) {
    let sum = radii[a] + radii[b];
    if sum > side && sum > 0.0 {
        let factor = side / sum;
        radii[a] *= factor;
        radii[b] *= factor;
    }
}

/// A corner on the way along an outline: its vertex, and one radius back and ahead along its two sides.
#[derive(Debug, Clone, Copy)]
struct Corner {
    vertex: [f32; 2],
    back: [f32; 2],
    ahead: [f32; 2],
    smoothing: f32,
}

impl Corner {
    fn start(&self) -> [f32; 2] {
        self.on_side(self.back)
    }

    fn end(&self) -> [f32; 2] {
        self.on_side(self.ahead)
    }

    fn on_side(&self, side: [f32; 2]) -> [f32; 2] {
        let reach = 1.0 + self.smoothing;
        [0, 1].map(|axis| self.vertex[axis] + side[axis] * reach)
    }

    fn push_to(&self, pb: &mut PathBuilder) {
        let mut cubic = |[a, b, to]: [[f32; 2]; 3]| {
            pb.cubic_to(a[0], a[1], b[0], b[1], to[0], to[1]);
        };
        if self.back == self.ahead {
            return;
        }
        if self.smoothing <= 0.0 {
            let handle = |side: [f32; 2]| {
                // Rounded once, as Figma does; the last bit decides how a corner is split into triangles.
                [0, 1].map(|axis| {
                    (f64::from(self.vertex[axis]) + f64::from(side[axis]) * (1.0 - ARC_KAPPA))
                        as f32
                })
            };
            cubic([handle(self.back), handle(self.ahead), self.end()]);
            return;
        }
        let shape = SmoothCorner::new(f64::from(self.smoothing));
        let at = |[back, ahead]: [f64; 2]| {
            [0, 1].map(|axis| {
                let offset =
                    f64::from(self.back[axis]) * back + f64::from(self.ahead[axis]) * ahead;
                (f64::from(self.vertex[axis]) + offset) as f32
            })
        };
        let mirrored = |[back, ahead]: [f64; 2]| at([ahead, back]);
        let [entry_a, entry_b, arc_start] = shape.entry;
        cubic([at(entry_a), at(entry_b), at(arc_start)]);
        if let Some(handle) = shape.arc_handle {
            cubic([at(handle), mirrored(handle), mirrored(arc_start)]);
        }
        cubic([mirrored(entry_b), mirrored(entry_a), self.end()]);
    }
}

/// Figma's published smooth corner of radius 1; points are distances from the vertex along the two sides.
struct SmoothCorner {
    /// The cubic that leaves the side at `1 + smoothing`, without that point.
    entry: [[f64; 2]; 3],
    /// First handle of the arc in the middle, which a smoothing of 1 leaves no room for.
    arc_handle: Option<[f64; 2]>,
}

impl SmoothCorner {
    fn new(smoothing: f64) -> Self {
        let reach = 1.0 + smoothing;
        let arc = FRAC_PI_2 * (1.0 - smoothing);
        let (sin, cos) = (FRAC_PI_4 * smoothing).sin_cos();
        let c = ((FRAC_PI_2 - arc) / 4.0).tan() * cos;
        let d = c * (sin / cos);
        let b = (reach - SQRT_2 * (arc / 2.0).sin() - c - d) / 3.0;
        let arc_start = [reach - 3.0 * b - c, d];
        let length = 4.0 / 3.0 * (arc / 4.0).tan();
        let handle = [arc_start[0] - length * cos, arc_start[1] + length * sin];
        Self {
            entry: [[reach - 2.0 * b, 0.0], [reach - 3.0 * b, 0.0], arc_start],
            arc_handle: (1.0 - smoothing > f64::from(MIN_SMOOTHING)).then_some(handle),
        }
    }
}

#[cfg(test)]
mod outline_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(got: &[f32], want: &[f32], case: &str) {
        let close = got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-4);
        assert!(close && got.len() == want.len(), "{case}: {got:?}");
    }

    #[test]
    fn only_the_radii_that_do_not_fit_shrink() {
        for (w, h, [tl, tr, br, bl], want) in [
            (100.0, 50.0, [8.0, 4.0, 2.0, 1.0], [8.0, 4.0, 2.0, 1.0]),
            (100.0, 20.0, [99.0; 4], [10.0; 4]),
            // Node 57998:47173.
            (
                198.0,
                96.0,
                [16.0, 68.0, 68.0, 16.0],
                [16.0, 48.0, 48.0, 16.0],
            ),
            (40.0, 100.0, [60.0, 20.0, 8.0, 0.0], [30.0, 10.0, 8.0, 0.0]),
            // The top asks the top left corner for 1/2, the left side for 1/4.
            (100.0, 50.0, [100.0; 4], [25.0; 4]),
            (
                100.0,
                50.0,
                [100.0, 100.0, 0.0, 100.0],
                [25.0, 50.0, 0.0, 25.0],
            ),
            (100.0, 100.0, [-5.0, 10.0, 0.0, 0.0], [0.0, 10.0, 0.0, 0.0]),
            (0.0, 0.0, [4.0; 4], [0.0; 4]),
            (0.0, 0.0, [0.0; 4], [0.0; 4]),
        ] {
            let given = CornerRadii {
                top_left: tl,
                top_right: tr,
                bottom_right: br,
                bottom_left: bl,
            };
            let got = clamp_corner_radii(w, h, given);
            let got = [
                got.top_left,
                got.top_right,
                got.bottom_right,
                got.bottom_left,
            ];
            assert_close(&got, &want, &format!("{w}x{h} {given:?}"));
        }
    }

    #[test]
    fn elliptical_corners_fit_along_both_axes() {
        let factors = corner_fit_factors(40.0, 30.0, [40.0, 40.0, 5.0, 5.0], [10.0; 4]);
        assert_close(&factors, &[0.5, 0.5, 1.0, 1.0], "wide");
        let factors = corner_fit_factors(40.0, 30.0, [10.0; 4], [10.0, 30.0, 30.0, 10.0]);
        assert_close(&factors, &[1.0, 0.5, 0.5, 1.0], "tall");
    }
}
