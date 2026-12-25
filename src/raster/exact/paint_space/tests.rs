use super::*;
use crate::raster::exact::SAMPLE_OFFSETS_SIXTEENTHS;

const SIZE: [f32; 2] = [211.4, 97.7];
const PAINT: Affine = Affine::new([0.62, -0.35, 0.41, 0.8, -0.1, 0.23]);

fn nodes() -> [Affine; 5] {
    let (sin, cos) = 0.7_f64.sin_cos();
    [
        Affine::new([2.0, 0.0, 0.0, 2.0, 1037.3, 2081.123]),
        Affine::new([-0.31, 0.0, 0.0, 5.7, 1700.0 + 1.0 / 3.0, 1999.9]),
        Affine::new([
            2.0 * cos,
            2.0 * sin,
            -2.0 * sin,
            2.0 * cos,
            1601.37,
            1820.61,
        ]),
        Affine::new([3.0 * cos, 0.4 * sin, -3.0 * sin, 0.4 * cos, 1400.7, 2100.01]),
        // Its corner lies beyond what f32 holds in steps, and its box covers the points.
        Affine::new([1e4, 0.0, 0.0, 1e4, -1e6 - 0.3, -9e5 + 0.7]),
    ]
}

fn points() -> impl Iterator<Item = [f32; 2]> {
    (0..4000).step_by(131).flat_map(|y| {
        (0..4000).step_by(97).map(move |x| {
            let [dx, dy] = SAMPLE_OFFSETS_SIXTEENTHS[(x + y) % 4].map(|v| f32::from(v) / 16.0);
            [x as f32 + dx, y as f32 + dy]
        })
    })
}

#[test]
fn a_space_gives_the_same_bits_from_every_origin() {
    for node in nodes() {
        for node in [NodeBox::new(node, SIZE), NodeBox::snapped(node, SIZE)] {
            let space = node.paint_space(PAINT);
            for origin in [[512, 1024], [1, 777], [-300, 3111]] {
                let seen = space.seen_from(origin);
                assert_eq!(seen.rows, space.rows);
                for point in points() {
                    let shifted = [0, 1].map(|axis: usize| point[axis] - origin[axis] as f32);
                    let [found, expected] =
                        [seen.at(shifted), space.at(point)].map(|at| at.map(f32::to_bits));
                    assert_eq!(found, expected, "{node:?} {origin:?} {point:?}");
                }
            }
        }
    }
}

#[test]
fn an_exact_space_is_the_inverse_of_the_node_and_then_the_paint() {
    for node in nodes() {
        let unit = Affine::scale_non_uniform(SIZE[0].into(), SIZE[1].into());
        let to_paint = PAINT * (node * unit).inverse();
        let space = NodeBox::new(node, SIZE).paint_space(PAINT);
        for point in points() {
            let expected = to_paint * Point::new(point[0].into(), point[1].into());
            let found = space.at(point).map(f64::from);
            let scale = 1.0 + expected.x.abs() + expected.y.abs();
            let error = (found[0] - expected.x)
                .abs()
                .max((found[1] - expected.y).abs());
            assert!(
                error < 1e-6 * scale,
                "{node:?} {point:?}: {found:?} {expected:?}"
            );
        }
    }
}

#[test]
fn the_corner_is_a_grid_point_and_the_paint_offset_stays_untouched_there() {
    let [upright, _, rotated, ..] = nodes();
    let snapped = NodeBox::snapped(upright, SIZE).paint_space(PAINT);
    assert_eq!(snapped.corner, [265_549, 532_767]);
    assert_eq!(snapped.rows.map(|row| row[2]), [-0.1, 0.23]);
    assert_ne!(
        NodeBox::new(upright, SIZE).paint_space(PAINT).rows,
        snapped.rows
    );
    let turned = NodeBox::snapped(rotated, SIZE);
    assert_eq!(turned, NodeBox::on_pixels(rotated, SIZE, 1));
    let corners = [turned.across, turned.down].map(|side| turned.corner + side);
    for corner in corners.into_iter().chain([turned.corner]) {
        for v in [corner.x, corner.y] {
            assert_eq!((v * STEPS_PER_TEXEL).fract(), 0.0, "{v}");
        }
    }
}

#[test]
fn a_node_without_area_has_no_finite_space() {
    let flat = Affine::new([0.0, 0.0, 0.0, 2.0, 5.0, 5.0]);
    assert!(!NodeBox::snapped(flat, SIZE).paint_space(PAINT).is_finite());
}

#[test]
fn upright_units_describe_the_box_that_paints_are_measured_from() {
    let [upright, mirrored, rotated, ..] = nodes();
    for node in [upright, mirrored] {
        let node = NodeBox::snapped(node, SIZE);
        let space = node.paint_space(Affine::IDENTITY);
        let [x, y] = node.upright_units().unwrap();
        assert_eq!([x[0], y[0]], space.corner.map(i64::from));
        let factors = [x[1], y[1]].map(|side| (STEPS_PER_TEXEL / side as f64) as f32);
        assert_eq!([space.rows[0][0], space.rows[1][1]], factors);
    }
    assert_eq!(NodeBox::snapped(rotated, SIZE).upright_units(), None);
    assert_eq!(NodeBox::new(upright, SIZE).upright_units(), None);
}

/// The f32 bits of the rows of gradients.
const ROW_BITS: [[[u32; 3]; 2]; 3] = [
    [
        [985_674_908, 990_478_986, 3_184_315_597],
        [3_126_395_288, 998_647_793, 1_047_233_823],
    ],
    [
        [3_155_886_816, 977_338_268, 3_184_315_597],
        [1_001_325_375, 985_418_380, 1_047_233_823],
    ],
    [
        [3_111_213_207, 992_417_308, 3_184_315_597],
        [3_142_998_167, 992_625_774, 1_047_233_823],
    ],
];

#[test]
fn gradient_rows_keep_their_bits() {
    let [upright, mirrored, rotated, ..] = nodes();
    let bits = [upright, mirrored, rotated].map(|node| {
        let space = NodeBox::snapped(node, SIZE).paint_space(PAINT);
        space.rows.map(|row| row.map(f32::to_bits))
    });
    assert_eq!(bits, ROW_BITS);
}

#[test]
fn halves_of_a_grid_step_go_to_the_even_one() {
    let step = 1.0 / STEPS_PER_TEXEL;
    let corner = |steps: f64| {
        let node = Affine::translate((steps * step, 0.0));
        let units = NodeBox::snapped(node, SIZE).upright_units();
        units.unwrap()[0][0]
    };
    assert_eq!([10.5, 11.5, 12.4, -10.5].map(corner), [10, 12, 12, -10]);
}
