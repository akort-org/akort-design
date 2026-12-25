use super::*;
use crate::ir::Transform2D;
use crate::raster::exact::SAMPLE_OFFSETS_SIXTEENTHS;
use crate::raster::transforms::transform2d_to_affine;

const fn affine([m00, m01, m02, m10, m11, m12]: [f32; 6]) -> Transform2D {
    Transform2D {
        m00,
        m01,
        m02,
        m10,
        m11,
        m12,
    }
}

const NODE: Transform2D = affine([2.0, 0.0, 37.3, 0.0, 2.0, 81.123]);
const SIZE: [f32; 2] = [211.4, 97.7];
const PAINTS: [Transform2D; 4] = [
    affine([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
    affine([0.0, 1.0, 0.0, -1.0, 0.0, 1.0]),
    affine([0.62, 0.41, -0.1, -0.35, 0.8, 0.23]),
    affine([2.5, -1.25, 0.2, 0.5, 3.0, -1.1]),
];

fn space_of(
    shape: GradientShape,
    node: Transform2D,
    size: [f32; 2],
    paint: Transform2D,
) -> Option<GradientSpace> {
    let [node, paint] = [node, paint].map(transform2d_to_affine);
    GradientSpace::new(shape, node, size, paint)
}

/// The rule in f64: `u` and `v` in the node's box, then the paint transform.
fn exact_t(shape: GradientShape, [u, v]: [f64; 2], paint: Transform2D) -> f64 {
    let row = |a: f32, b: f32, c: f32| f64::from(a) * u + f64::from(b) * v + f64::from(c);
    let x = row(paint.m00, paint.m01, paint.m02);
    let y = row(paint.m10, paint.m11, paint.m12);
    match shape {
        GradientShape::Linear => x,
        GradientShape::Radial => 2.0 * (x - 0.5).hypot(y - 0.5),
        GradientShape::Angular => {
            (y - 0.5).atan2(x - 0.5).rem_euclid(std::f64::consts::TAU) / std::f64::consts::TAU
        }
        GradientShape::Diamond => 2.0 * ((x - 0.5).abs() + (y - 0.5).abs()),
    }
}

fn assert_follows(node: Transform2D, size: [f32; 2], unit_point: impl Fn([f64; 2]) -> [f64; 2]) {
    for shape in [
        GradientShape::Linear,
        GradientShape::Radial,
        GradientShape::Angular,
        GradientShape::Diamond,
    ] {
        for paint in PAINTS {
            let space = space_of(shape, node, size, paint).unwrap();
            for row in (0..320).step_by(7) {
                for column in (0..520).step_by(11) {
                    let [dx, dy] = SAMPLE_OFFSETS_SIXTEENTHS[(row + column) % 4];
                    let point = [
                        column as f32 + f32::from(dx) / 16.0,
                        row as f32 + f32::from(dy) / 16.0,
                    ];
                    let unit = unit_point(point.map(f64::from));
                    // Close to the centre an angle magnifies the rounding of its point.
                    let radius = exact_t(GradientShape::Radial, unit, paint);
                    if shape == GradientShape::Angular && radius < 0.1 {
                        continue;
                    }
                    let t = exact_t(shape, unit, paint);
                    let expected = (t.clamp(0.0, 1.0) * f64::from(POSITION_ONE) + 0.5) as u32;
                    let found = space.position(point);
                    assert!(
                        found.abs_diff(expected) <= 1,
                        "{point:?}: {found} {expected}"
                    );
                }
            }
        }
    }
}

#[test]
fn positions_follow_the_corners_snapped_to_a_256th_of_a_texel() {
    let snap = |value: f64| (value * 256.0).round_ties_even() / 256.0;
    let end = |start: f32, side: f32| snap(f64::from(start) + 2.0 * f64::from(side));
    let (left, top) = (snap(NODE.m02.into()), snap(NODE.m12.into()));
    let (right, bottom) = (end(NODE.m02, SIZE[0]), end(NODE.m12, SIZE[1]));
    assert_follows(NODE, SIZE, |[x, y]| {
        [(x - left) / (right - left), (y - top) / (bottom - top)]
    });
}

#[test]
fn rotated_nodes_lie_between_three_snapped_corners() {
    // A 3-4-5 rotation at scale 2.
    let node = affine([1.6, -1.2, 201.37, 1.2, 1.6, 20.61]);
    let snap = |value: f64| (value * 256.0).round_ties_even() / 256.0;
    let corner = |across: f32, down: f32| {
        let at = |x: f32, y: f32, start: f32| {
            f64::from(x) * f64::from(across) + f64::from(y) * f64::from(down) + f64::from(start)
        };
        [
            snap(at(node.m00, node.m01, node.m02)),
            snap(at(node.m10, node.m11, node.m12)),
        ]
    };
    let [start, right, below] = [corner(0.0, 0.0), corner(SIZE[0], 0.0), corner(0.0, SIZE[1])];
    let from_start = |[x, y]: [f64; 2]| [x - start[0], y - start[1]];
    let cross = |a: [f64; 2], b: [f64; 2]| a[0] * b[1] - a[1] * b[0];
    let (across, down) = (from_start(right), from_start(below));
    assert_follows(node, SIZE, |point| {
        let point = from_start(point);
        let area = cross(across, down);
        [cross(point, down) / area, cross(across, point) / area]
    });
}

#[test]
fn corners_that_snap_together_give_the_same_space() {
    let space = |x: f32| {
        let node = affine([2.0, 0.0, x, 0.0, 2.0, 8.0]);
        space_of(GradientShape::Linear, node, [64.0; 2], PAINTS[2]).unwrap()
    };
    let step = 1.0 / 256.0;
    assert_eq!(space(10.0), space(10.0 + 0.49 * step));
    // Halves go to the even step.
    assert_eq!(space(10.0), space(10.0 + 0.5 * step));
    assert_eq!(space(10.0 + 2.0 * step), space(10.0 + 1.5 * step));
    assert_ne!(space(10.0), space(10.0 + step));
}

#[test]
fn a_line_keeps_its_height_and_a_node_without_area_has_no_space() {
    let shape = GradientShape::Linear;
    let node = affine([2.0, 0.0, 37.0, 0.0, 2.0, 81.0]);
    let line = space_of(shape, node, [100.0, 0.0], PAINTS[0]).unwrap();
    assert_eq!(line.position([137.0, 80.0]), POSITION_ONE / 2);
    let flat = affine([0.0, 0.0, 5.0, 0.0, 2.0, 5.0]);
    assert!(space_of(shape, flat, SIZE, PAINTS[0]).is_none());
}

#[test]
fn positions_stop_at_both_ends() {
    let node = affine([1.0, 0.0, 100.0, 0.0, 1.0, 100.0]);
    let space = |shape| space_of(shape, node, [50.0; 2], PAINTS[0]).unwrap();
    let linear = space(GradientShape::Linear);
    for (x, expected) in [
        (-900.0, 0),
        (100.0, 0),
        (125.0, POSITION_ONE / 2),
        (150.0, POSITION_ONE),
        (9000.0, POSITION_ONE),
    ] {
        assert_eq!(linear.position([x, 3.0]), expected, "{x}");
    }
    let radial = space(GradientShape::Radial);
    for (point, expected) in [
        ([125.0, 125.0], 0),
        ([125.0, 112.5], POSITION_ONE / 2),
        ([132.5, 135.0], POSITION_ONE / 2),
        ([100.0, 125.0], POSITION_ONE),
        ([-900.0, 9000.0], POSITION_ONE),
    ] {
        assert_eq!(radial.position(point), expected, "{point:?}");
    }
}

/// `floor(2^19 * sqrt(square))` by the integer square root of the exact square.
fn integer_root(square: f32) -> u32 {
    let scaled = f64::from(square) * (1_u64 << 38) as f64;
    (scaled as u64).isqrt() as u32
}

#[test]
fn roots_are_exact_next_to_every_step() {
    for root in 0..=2 * POSITION_ONE {
        let edge = (f64::from(root) / f64::from(2 * POSITION_ONE)).powi(2) as f32;
        for square in [edge.next_down().max(0.0), edge, edge.next_up()] {
            assert_eq!(
                root_in_half_steps(square),
                integer_root(square).min(2 * POSITION_ONE),
                "{square}"
            );
        }
    }
}

#[test]
fn the_correction_removes_an_estimate_error_of_one() {
    for root in (1..2 * POSITION_ONE).step_by(37) {
        let edge = (f64::from(root) / f64::from(2 * POSITION_ONE)).powi(2) as f32;
        for square in [edge.next_down(), edge, edge.next_up()] {
            if square < MIN_SQUARE {
                continue;
            }
            let exact = integer_root(square);
            for estimate in [exact - 1, exact, exact + 1] {
                assert_eq!(
                    corrected_root(square, estimate),
                    exact,
                    "{square} {estimate}"
                );
            }
        }
    }
}

#[test]
fn a_turn_is_near_the_angle_and_right_on_the_axes() {
    for (point, turn) in [
        ([1.0, 0.0], 0.0),
        ([0.0, 0.3], 0.25),
        ([-2.0, 0.0], 0.5),
        ([0.0, -1.0], 0.75),
        ([0.0, 0.0], 0.0),
    ] {
        assert_eq!(turn_of(point), turn, "{point:?}");
    }
    for step in 0..100_000 {
        let angle = f64::from(step) / 100_000.0 * std::f64::consts::TAU;
        let length = 0.01 + f64::from(step % 97) / 70.0;
        let [x, y] = [angle.cos(), angle.sin()].map(|part| (part * length) as f32);
        let exact = f64::from(y).atan2(f64::from(x)) / std::f64::consts::TAU;
        let error = (f64::from(turn_of([x, y])) - exact.rem_euclid(1.0)).abs();
        // A turn a hair below the first axis is a whole one.
        assert!(error.min(1.0 - error) < 1e-7, "{x} {y}: {error}");
    }
}
