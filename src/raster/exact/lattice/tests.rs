use super::*;
use crate::ir::BooleanOp;

/// Box `[x0, y0, x1, y1]` with round corners, in canvas texels.
fn card([x0, y0, x1, y1]: [f64; 4], radius: f64) -> Silhouette {
    let corners = [
        (x1 - radius, y0 + radius, -90.0_f64),
        (x1 - radius, y1 - radius, 0.0),
        (x0 + radius, y1 - radius, 90.0),
        (x0 + radius, y0 + radius, 180.0),
    ];
    let points: Vec<_> = corners
        .into_iter()
        .flat_map(|(x, y, from)| {
            (0..=90).map(move |step| {
                let (sin, cos) = (from + f64::from(step)).to_radians().sin_cos();
                [x + radius * cos, y + radius * sin].map(|v| (v * 256.0).round() as i32)
            })
        })
        .collect();
    let next = points.iter().cycle().skip(1);
    let lines: Vec<_> = points.iter().zip(next).map(|(a, b)| [*a, *b]).collect();
    Silhouette::outline(&lines, false)
}

fn alpha(shadow: &LatticeShadow, [x, y]: [i32; 2]) -> [f32; PASS_COUNT] {
    let tables = shadow.tables(x..x + 1, y..y + 1);
    std::array::from_fn(|pass| tables.evaluate(0, 0, pass)[3] * 255.0)
}

/// `vectors.txt` of the measured rule: two texels per card and their level in each pass.
#[test]
fn texels_equal_the_reference_that_was_scored_on_the_goldens() {
    let card_a = ([16.0, 200.0, 2608.0, 1040.0], 28.0, 108.0, 255);
    let card_b = ([864.0, 490.0, 1184.0, 682.0], 28.0, 32.0, 255);
    let card_c = ([276.0, 706.0, 980.0, 1086.0], 4.0, 12.0, 76);
    let cases = [
        (card_a, [600, 130], [15.726_562; 4]),
        (card_a, [700, 140], [25.632_812; 4]),
        (
            card_b,
            [856, 550],
            [70.921_875, 77.832_03, 70.921_875, 77.832_03],
        ),
        (
            card_b,
            [858, 484],
            [13.164_062, 14.367_386, 13.367_386, 14.367_386],
        ),
        (card_c, [980, 900], [35.785_156; 4]),
        (
            card_c,
            [976, 700],
            [6.876_51, 6.876_51, 7.822_355, 9.022_551],
        ),
    ];
    for ((rect, corner, radius, level), at, expected) in cases {
        let shadow = LatticeShadow::new(card(rect, corner), [0, 0, 0, level], radius);
        let found = alpha(&shadow, at);
        let near = found
            .iter()
            .zip(expected)
            .all(|(a, b)| (a - b).abs() < 0.02);
        assert!(near, "{rect:?} {at:?}: {found:?} for {expected:?}");
    }
}

#[test]
fn lattices_have_the_measured_sizes() {
    for (radius, cells, inside, reach) in
        [(108, 216, 152, 32), (32, 256, 228, 14), (12, 256, 245, 5)]
    {
        let lattice = Lattice::new(f64::from(radius));
        assert_eq!((lattice.cells, lattice.inside), (cells, inside), "{radius}");
        assert_eq!(lattice.tent().reach(), reach, "{radius}");
    }
}

#[test]
fn any_part_of_the_canvas_reads_the_same_values() {
    let color = [5, 9, 5, 40];
    let shadow = LatticeShadow::new(card([484.0, 336.0, 1668.0, 1040.0], 56.0), color, 24.0);
    let whole = shadow.tables(300..1100, 100..1200);
    assert_eq!(whole.planes, [0, 1, 0, 2]);
    let part = shadow.tables(500..530, 300..600);
    for pass in 0..PASS_COUNT {
        for (column, row) in [(0, 0), (11, 27), (12, 28), (29, 299), (13, 211), (12, 212)] {
            let expected = whole.evaluate(column + 200, row + 200, pass);
            assert_eq!(
                part.evaluate(column, row, pass),
                expected,
                "{column}, {row}"
            );
        }
    }
}

#[test]
fn deep_inside_a_shape_the_shadow_has_its_own_colour() {
    let color = [255, 128, 0, 255];
    let shadow = LatticeShadow::new(card([0.0, 0.0, 900.0, 900.0], 8.0), color, 24.0);
    let tables = shadow.tables(400..401, 500..501);
    let shown = tables.evaluate(0, 0, 2).map(|v| (v * 255.0).round() as u8);
    assert_eq!(shown, color);
    assert_eq!(tables.planes, [0, 1, NO_PLANE, 0]);
}

/// The first weights from the middle and the last two, from `vectors.txt`.
#[test]
fn the_tent_reads_pairs_of_cells_with_rounded_taps() {
    for (radius, first, last) in [
        (
            108,
            [0.031_187_31, 0.030_192_75, 0.029_263_75, 0.028_216_95],
            [5.984e-5, 0.001_034_45],
        ),
        (
            32,
            [0.070_110_7, 0.065_181_04, 0.060_280_21, 0.055_369_77],
            [0.001_239_62, 0.006_140_45],
        ),
        (
            12,
            [0.173_144_88, 0.142_905_26, 0.112_925_13, 0.082_926_6],
            [0.022_379_27, 0.052_291_3],
        ),
    ] {
        let tent = Lattice::new(f64::from(radius)).tent();
        let found = tent.weights.iter().map(|weight| weight / tent.sum);
        let ends = found.clone().rev().take(2);
        let expected = first.iter().chain(&last);
        for (found, expected) in found.clone().take(4).chain(ends).zip(expected) {
            assert!(
                (found - expected).abs() < 2e-8,
                "{radius}: {found} {expected}"
            );
        }
        assert_eq!(
            2.0 * tent.weights.iter().sum::<f64>() - tent.weights[0],
            tent.sum
        );
    }
}

#[test]
fn equal_columns_blur_like_all_of_them() {
    let tent = Lattice::new(6.25).tent();
    let (rows, width) = (2 * tent.reach() + 9, 40);
    let value = |at: usize| ((at / width) * 37 + (at % width) / 13 * 91) as u8;
    let values: Vec<u8> = (0..rows * width).map(value).collect();
    assert_eq!(
        tent.blur_down(&values, width),
        tent.blur_columns(&values, width)
    );
    let flat = vec![13; rows * width];
    assert!(tent.blur_columns(&flat, width).iter().all(|v| *v == 13));
}

#[test]
fn samples_on_an_edge_belong_to_the_shape_on_the_right_and_below() {
    let square = [[0, 0], [2560, 0], [2560, 2560], [0, 2560]];
    let lines: Vec<_> = (0..4).map(|i| [square[i], square[(i + 1) % 4]]).collect();
    let square = Silhouette::outline(&lines, true);
    // One sample per texel, at its corner.
    let line = SampleLine {
        first: 0,
        step: 256,
        parts: 1,
    };
    let mut scan = RowScan::new(&square, line, 1);
    assert!(scan.spans(-1).is_empty());
    for row in [0, 100, 2559] {
        assert_eq!(scan.spans(row), std::slice::from_ref(&(0..10)), "{row}");
    }
    assert!(scan.spans(2560).is_empty());
}

#[test]
fn booleans_combine_samples() {
    let square = |x: i32| {
        let corners = [[x, 0], [x + 1024, 0], [x + 1024, 1024], [x, 1024]];
        let lines: Vec<_> = (0..4).map(|i| [corners[i], corners[(i + 1) % 4]]).collect();
        Silhouette::outline(&lines, false)
    };
    let line = SampleLine {
        first: 128,
        step: 256,
        parts: 1,
    };
    for (op, expected) in [
        (BooleanOp::Union, &[(0, 6)][..]),
        (BooleanOp::Intersect, &[(2, 4)]),
        (BooleanOp::Subtract, &[(0, 2)]),
        (BooleanOp::Exclude, &[(0, 2), (4, 6)]),
    ] {
        let parts = vec![square(0), square(512)];
        let shape = Silhouette::Combined { op, parts };
        let found = RowScan::new(&shape, line, 1).spans(128);
        let found: Vec<_> = found.iter().map(|span| (span.start, span.end)).collect();
        assert_eq!(found, expected, "{op:?}");
    }
}
