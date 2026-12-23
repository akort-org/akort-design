use crate::ir::CornerRadii;

/// Scales all radii by one factor so that no two corners overlap along a side of a `w` by `h` box.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the path builders still scale radii themselves")
)]
pub(crate) fn clamp_corner_radii(w: f32, h: f32, radii: CornerRadii) -> CornerRadii {
    let tl = radii.top_left.max(0.0);
    let tr = radii.top_right.max(0.0);
    let br = radii.bottom_right.max(0.0);
    let bl = radii.bottom_left.max(0.0);
    let mut scale = 1.0_f32;
    if tl + tr > w && tl + tr > 0.0 {
        scale = scale.min(w / (tl + tr));
    }
    if bl + br > w && bl + br > 0.0 {
        scale = scale.min(w / (bl + br));
    }
    if tl + bl > h && tl + bl > 0.0 {
        scale = scale.min(h / (tl + bl));
    }
    if tr + br > h && tr + br > 0.0 {
        scale = scale.min(h / (tr + br));
    }
    CornerRadii {
        top_left: tl * scale,
        top_right: tr * scale,
        bottom_right: br * scale,
        bottom_left: bl * scale,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn radii(top_left: f32, top_right: f32, bottom_right: f32, bottom_left: f32) -> CornerRadii {
        CornerRadii {
            top_left,
            top_right,
            bottom_right,
            bottom_left,
        }
    }

    #[test]
    fn the_tightest_side_scales_every_corner() {
        for (w, h, given, expected) in [
            (
                100.0,
                50.0,
                radii(8.0, 4.0, 2.0, 1.0),
                radii(8.0, 4.0, 2.0, 1.0),
            ),
            (
                100.0,
                20.0,
                radii(99.0, 99.0, 99.0, 99.0),
                radii(10.0, 10.0, 10.0, 10.0),
            ),
            (
                40.0,
                100.0,
                radii(60.0, 20.0, 8.0, 0.0),
                radii(30.0, 10.0, 4.0, 0.0),
            ),
            (
                100.0,
                100.0,
                radii(-5.0, 10.0, 0.0, 0.0),
                radii(0.0, 10.0, 0.0, 0.0),
            ),
            (
                0.0,
                0.0,
                radii(4.0, 4.0, 4.0, 4.0),
                radii(0.0, 0.0, 0.0, 0.0),
            ),
        ] {
            assert_eq!(
                clamp_corner_radii(w, h, given),
                expected,
                "{w}x{h} {given:?}"
            );
        }
    }
}
