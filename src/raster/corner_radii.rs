use crate::ir::CornerRadii;

/// Shrinks two radii that do not fit on a side of a `w` by `h` box; the other corners keep their size.
pub(crate) fn clamp_corner_radii(w: f32, h: f32, radii: CornerRadii) -> CornerRadii {
    let given = [
        radii.top_left,
        radii.top_right,
        radii.bottom_right,
        radii.bottom_left,
    ]
    .map(|r| r.max(0.0));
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

/// Where the corners of radius `r1` and `r2` begin on their `edge`: at `ext_factor` radii, or closer if that does not fit.
pub(crate) fn clamp_edge_shoulders(r1: f32, r2: f32, ext_factor: f32, edge: f32) -> (f32, f32) {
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
}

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

    #[test]
    fn shoulders_share_the_room_of_an_edge() {
        for (r1, r2, ext, want) in [
            (64.0, 32.0, 1.0, (64.0, 32.0)),
            (64.0, 32.0, 1.5, (64.0, 32.0)),
            (48.0, 48.0, 1.5, (48.0, 48.0)),
            (10.0, 20.0, 1.5, (15.0, 30.0)),
            (50.0, 30.0, 1.5, (60.0, 36.0)),
            (96.0, 96.0, 1.0, (48.0, 48.0)),
        ] {
            let got = clamp_edge_shoulders(r1, r2, ext, 96.0);
            assert_close(&[got.0, got.1], &[want.0, want.1], &format!("{r1}/{r2}"));
        }
    }
}
