//! Gradient angles as `.akd` writes them, to and from the [`Transform2D`] that the paint stores.
//!
//! An angle counts CSS degrees in the unit box: clockwise from "to top", with y down.

use super::{PaintKind, Transform2D};

/// A gradient kind that looks different at each angle; a radial one does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AngledGradient {
    /// 0 and 1 lie on opposite edges or corners of the box.
    Linear,
    /// Angular and diamond: a rotation about the centre of the box.
    Centered,
}

impl AngledGradient {
    pub(crate) fn of(kind: &PaintKind) -> Option<Self> {
        match kind {
            PaintKind::GradientLinear { .. } => Some(Self::Linear),
            PaintKind::GradientAngular { .. } | PaintKind::GradientDiamond { .. } => {
                Some(Self::Centered)
            }
            _ => None,
        }
    }

    pub(crate) fn transform_at(self, degrees: f32) -> Transform2D {
        let (sin, cos) = sin_cos(whole_turn(degrees));
        let (a, b, c, f) = match self {
            Self::Linear => {
                let length = sin.abs() + cos.abs();
                let (a, b) = (sin / length, -cos / length);
                // With |a| + |b| = 1 these equal the offsets below, without their rounding noise around 0.
                (
                    a,
                    b,
                    (-a).max(0.0) + (-b).max(0.0),
                    (-a).max(0.0) + b.max(0.0),
                )
            }
            Self::Centered => {
                let (a, b) = (sin, -cos);
                (a, b, 0.5 - 0.5 * a - 0.5 * b, 0.5 + 0.5 * b - 0.5 * a)
            }
        };
        let mut transform = Transform2D {
            m00: a as f32,
            m01: b as f32,
            m02: c as f32,
            m10: -b as f32,
            m11: a as f32,
            m12: f as f32,
        };
        transform.normalize();
        transform
    }

    /// The shortest angle in 0..360 whose [`Self::transform_at`] is `transform` to the bit.
    pub(crate) fn angle_of(self, mut transform: Transform2D) -> Option<f32> {
        transform.normalize();
        let wanted = bits(transform);
        if !wanted.iter().all(|own| f32::from_bits(*own).is_finite()) {
            return None;
        }
        let (a, b) = (f64::from(transform.m00), f64::from(transform.m01));
        let estimate = a.atan2(-b).to_degrees().rem_euclid(360.0);
        let rounded = (0..=MAX_DECIMALS).map(|decimals| {
            let scale = 10f64.powi(decimals);
            ((estimate * scale).round() / scale) as f32
        });
        let nearest = estimate as f32;
        let above = std::iter::successors(Some(nearest), |own| Some(own.next_up()));
        let below = std::iter::successors(Some(nearest), |own| Some(own.next_down()));
        let around = above.zip(below).take(MAX_STEPS);
        rounded
            .chain(around.flat_map(|(up, down)| [up, down]))
            .find(|own| (0.0..360.0).contains(own) && bits(self.transform_at(*own)) == wanted)
    }
}

/// An `f32` angle from 1 degree on needs no more decimals to be told from its neighbours.
const MAX_DECIMALS: i32 = 7;
/// How far the estimate is searched, in `f32` steps to each side.
const MAX_STEPS: usize = 4;

/// The same direction in 0..360, as an `f32` so that the formatter can write it.
fn whole_turn(degrees: f32) -> f32 {
    let turned = f64::from(degrees).rem_euclid(360.0) as f32;
    if turned < 360.0 { turned } else { 0.0 }
}

/// Exact at multiples of 90 degrees, and with equal sizes at odd multiples of 45.
fn sin_cos(degrees: f32) -> (f64, f64) {
    let degrees = f64::from(degrees);
    let quadrant = (degrees / 90.0).floor();
    let rest = degrees - 90.0 * quadrant;
    let (sin, cos) = if rest == 45.0 {
        let half = std::f64::consts::FRAC_1_SQRT_2;
        (half, half)
    } else {
        rest.to_radians().sin_cos()
    };
    match quadrant as u8 {
        0 => (sin, cos),
        1 => (cos, -sin),
        2 => (-sin, -cos),
        _ => (-cos, sin),
    }
}

fn bits(transform: Transform2D) -> [u32; 6] {
    let Transform2D {
        m00,
        m01,
        m02,
        m10,
        m11,
        m12,
    } = transform;
    [m00, m01, m02, m10, m11, m12].map(f32::to_bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KINDS: [AngledGradient; 2] = [AngledGradient::Linear, AngledGradient::Centered];

    fn matrix([m00, m01, m02, m10, m11, m12]: [f32; 6]) -> Transform2D {
        Transform2D {
            m00,
            m01,
            m02,
            m10,
            m11,
            m12,
        }
    }

    /// The angles that do not come back as one with the same matrix.
    fn lost(kind: AngledGradient, angles: impl Iterator<Item = f32>) -> Vec<f32> {
        angles
            .filter(|angle| {
                let transform = kind.transform_at(*angle);
                kind.angle_of(transform)
                    .is_none_or(|own| bits(kind.transform_at(own)) != bits(transform))
            })
            .collect()
    }

    #[test]
    fn linear_angles_have_the_exact_matrices() {
        for (angle, expected) in [
            (0.0, [0.0, -1.0, 1.0, 1.0, 0.0, 0.0]),
            (45.0, [0.5, -0.5, 0.5, 0.5, 0.5, 0.0]),
            (90.0, [1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            (135.0, [0.5, 0.5, 0.0, -0.5, 0.5, 0.5]),
            (180.0, [0.0, 1.0, 0.0, -1.0, 0.0, 1.0]),
            (225.0, [-0.5, 0.5, 0.5, -0.5, -0.5, 1.0]),
            (270.0, [-1.0, 0.0, 1.0, 0.0, -1.0, 1.0]),
            (315.0, [-0.5, -0.5, 1.0, 0.5, -0.5, 0.5]),
        ] {
            let got = AngledGradient::Linear.transform_at(angle);
            assert_eq!(bits(got), bits(matrix(expected)), "{angle}: {got:?}");
        }
    }

    #[test]
    fn centered_angles_rotate_about_the_middle() {
        let half = std::f32::consts::FRAC_1_SQRT_2;
        for (angle, expected) in [
            (0.0, [0.0, -1.0, 1.0, 1.0, 0.0, 0.0]),
            (45.0, [half, -half, 0.5, half, half, 0.5 - half]),
            (90.0, [1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            (180.0, [0.0, 1.0, 0.0, -1.0, 0.0, 1.0]),
            (270.0, [-1.0, 0.0, 1.0, 0.0, -1.0, 1.0]),
        ] {
            let got = AngledGradient::Centered.transform_at(angle);
            let (got_bits, expected_bits) = (bits(got), bits(matrix(expected)));
            assert_eq!(got_bits[..5], expected_bits[..5], "{angle}: {got:?}");
            assert!((got.m12 - expected[5]).abs() < 1e-7, "{angle}: {got:?}");
        }
        for angle in 0..360 {
            let own = AngledGradient::Centered.transform_at(angle as f32);
            let x = own.m00 * 0.5 + own.m01 * 0.5 + own.m02;
            let y = own.m10 * 0.5 + own.m11 * 0.5 + own.m12;
            assert!((x - 0.5).abs() < 1e-6 && (y - 0.5).abs() < 1e-6, "{angle}");
        }
    }

    #[test]
    fn linear_offsets_match_the_plain_formula_and_span_the_box() {
        for tenth in 0..3600 {
            let angle = tenth as f32 / 10.0;
            let own = AngledGradient::Linear.transform_at(angle);
            let (a, b) = (f64::from(own.m00), f64::from(own.m01));
            let c = 0.5 - 0.5 * a - 0.5 * b;
            let f = 0.5 + 0.5 * b - 0.5 * a;
            assert!((f64::from(own.m02) - c).abs() < 1e-7, "{angle}");
            assert!((f64::from(own.m12) - f).abs() < 1e-7, "{angle}");
            let corners = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]]
                .map(|[x, y]| a * x + b * y + f64::from(own.m02));
            let least = corners.into_iter().fold(f64::INFINITY, f64::min);
            let most = corners.into_iter().fold(f64::NEG_INFINITY, f64::max);
            assert!(least.abs() < 1e-7 && (most - 1.0).abs() < 1e-7, "{angle}");
        }
    }

    #[test]
    fn whole_degrees_come_back_as_themselves() {
        for kind in KINDS {
            for degree in -720..=720_i16 {
                let transform = kind.transform_at(f32::from(degree));
                let expected = f32::from(degree.rem_euclid(360));
                assert_eq!(kind.angle_of(transform), Some(expected), "{kind:?}");
            }
        }
    }

    #[test]
    fn short_fractions_come_back_as_themselves() {
        for kind in KINDS {
            for hundredth in 0..36_000_u16 {
                let angle = (f64::from(hundredth) / 100.0) as f32;
                let found = kind.angle_of(kind.transform_at(angle));
                assert_eq!(found, Some(angle), "{kind:?}");
            }
        }
    }

    #[test]
    fn dense_fractional_and_negative_angles_keep_their_matrix() {
        for kind in KINDS {
            let steps = (-400_000..=400_000).map(|step| step as f32 * 0.001_234_5);
            assert_eq!(lost(kind, steps), Vec::<f32>::new(), "{kind:?}");
            let every_size = (0..f32::to_bits(1e6)).step_by(4_999).map(f32::from_bits);
            let both_signs = every_size.flat_map(|angle| [angle, -angle]);
            assert_eq!(lost(kind, both_signs), Vec::<f32>::new(), "{kind:?}");
        }
    }

    #[test]
    fn huge_angles_are_finite_directions() {
        for kind in KINDS {
            for angle in [f32::MAX, f32::MIN, 1e20, -1e-40, f32::MIN_POSITIVE] {
                assert!(kind.angle_of(kind.transform_at(angle)).is_some(), "{angle}");
            }
        }
    }

    #[test]
    fn other_matrices_have_no_angle() {
        for kind in KINDS {
            for angle in [0.0, 30.0, 90.0, 135.0, 200.5] {
                let own = kind.transform_at(angle);
                let [m00, m01, m02, m10, m11, m12] = bits(own).map(f32::from_bits);
                let scaled = [m00 * 2.0, m01 * 2.0, m02, m10 * 2.0, m11 * 2.0, m12];
                let sheared = [m00, m01, m02, m10 + 0.25, m11, m12];
                let moved = [m00, m01, m02 + 0.1, m10, m11, m12];
                let nudged = [m00, m01, m02, m10, m11, m12 + 1e-6];
                let mirrored = [m00, m01, m02, -m10, -m11, m12];
                for other in [scaled, sheared, moved, nudged, mirrored] {
                    assert_eq!(kind.angle_of(matrix(other)), None, "{angle}: {other:?}");
                }
            }
            for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                for at in 0..6 {
                    let mut values = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
                    values[at] = bad;
                    assert_eq!(kind.angle_of(matrix(values)), None, "{values:?}");
                }
            }
            assert_eq!(kind.angle_of(matrix([0.0; 6])), None);
        }
    }

    #[test]
    fn the_two_kinds_differ_between_quarter_turns() {
        let linear = AngledGradient::Linear.transform_at(45.0);
        let centered = AngledGradient::Centered.transform_at(45.0);
        assert_eq!(AngledGradient::Centered.angle_of(linear), None);
        assert_eq!(AngledGradient::Linear.angle_of(centered), None);
    }

    #[test]
    fn negative_zeros_do_not_hide_an_angle() {
        let half_turn = matrix([-0.0, 1.0, -0.0, -1.0, -0.0, 1.0]);
        for kind in KINDS {
            assert_eq!(kind.angle_of(half_turn), Some(180.0));
        }
    }
}
