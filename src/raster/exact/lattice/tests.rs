use super::*;

const MODE: FigmaRounding = FigmaRounding::Plugin;
use crate::ir::BooleanOp;

/// Box `[x0, y0, x1, y1]` with round corners, in canvas texels.
const PLUGIN: FigmaRounding = FigmaRounding::Plugin;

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
                [x + radius * cos, y + radius * sin]
            })
        })
        .collect();
    let next = points.iter().cycle().skip(1);
    let lines: Vec<_> = points.iter().zip(next).map(|(a, b)| [*a, *b]).collect();
    Silhouette::outline(&lines, false)
}

fn alpha(shadow: &LatticeShadow, [x, y]: [i32; 2]) -> [f32; PASS_COUNT] {
    let tables = shadow.tables(x..x + 1, y..y + 1);
    std::array::from_fn(|pass| tables.evaluate(0, 0, pass, PLUGIN)[3] * 255.0)
}

/// `vectors.txt` of the measured rule: two texels per card and their level in each pass.
#[test]
fn texels_equal_the_reference_that_was_scored_on_the_goldens() {
    type Card = ([f64; 4], f64, f64, f32);
    let blur_54: Card = ([16.0, 200.0, 2608.0, 1040.0], 28.0, 108.0, 255.0);
    let blur_16: Card = ([864.0, 490.0, 1184.0, 682.0], 28.0, 32.0, 255.0);
    let blur_6: Card = ([276.0, 706.0, 980.0, 1086.0], 4.0, 12.0, 76.5);
    let blur_2: Card = ([128.0, 128.0, 448.0, 448.0], 28.0, 4.0, 255.0);
    let blur_2_double: Card = ([1280.5, 256.5, 1920.5, 896.5], 56.0, 8.0, 255.0);
    let blur_3: Card = ([128.0, 1152.0, 448.0, 1472.0], 28.0, 6.0, 255.0);
    let blur_48: Card = ([2328.0, 1304.0, 2792.0, 1768.0], 28.0, 96.0, 255.0);
    let two = |a: f32, b: f32| [a, b, a, b];
    let cases = [
        (blur_54, [600, 130], [15.726_562; 4]),
        (blur_54, [700, 140], [25.632_812; 4]),
        (blur_16, [856, 550], two(70.921_875, 77.832_03)),
        (
            blur_16,
            [858, 484],
            [13.164_062, 14.367_386, 13.367_386, 14.367_386],
        ),
        (blur_6, [980, 900], [35.796_875; 4]),
        (
            blur_6,
            [976, 700],
            [6.872_086, 6.872_086, 7.818_39, 9.017_609],
        ),
        (blur_2, [125, 300], [16.25; 4]),
        (blur_2, [126, 132], [0.0; 4]),
        (
            blur_2_double,
            [1277, 600],
            [41.5625, 60.164_062, 42.5625, 60.164_062],
        ),
        (blur_2_double, [1282, 262], [0.0; 4]),
        (blur_3, [125, 1300], [46.648_438; 4]),
        (blur_48, [2300, 1500], [64.992_19; 4]),
        (
            blur_48,
            [2330, 1290],
            [46.078_125, 46.080_87, 46.078_125, 46.085_938],
        ),
    ];
    for ((rect, corner, radius, level), at, expected) in cases {
        let shadow = LatticeShadow::new(
            card(rect, corner),
            [0.0, 0.0, 0.0, level / 255.0],
            (BlurKernel::Tent, radius),
            MODE,
        );
        let found = alpha(&shadow, at);
        // The reference has no rounding to 16 bits, half a step of which is 1/514 level.
        let near = found
            .iter()
            .zip(expected)
            .all(|(a, b)| (a - b).abs() < 2.1e-3);
        assert!(near, "{radius} {at:?}: {found:?} for {expected:?}");
    }
}

#[test]
fn lattices_have_the_measured_sizes() {
    for (radius, cells, inside, per_cell) in [
        (2, 512, 508, 1),
        (4, 512, 504, 1),
        (8, 256, 248, 2),
        (12, 256, 245, 2),
        (32, 256, 228, 2),
        (64, 256, 205, 2),
        (96, 256, 171, 2),
        (108, 256, 152, 2),
        (170, 256, 96, 2),
        (216, 256, 76, 2),
        (16_384, 256, 1, 2),
    ] {
        let lattice = Lattice::new(f64::from(radius));
        let found = (lattice.cells, lattice.inside, lattice.per_cell);
        assert_eq!(found, (cells, inside, per_cell), "{radius}");
    }
}

#[test]
fn halves_lean_only_where_the_jitter_is_a_tie_in_a_full_picture() {
    let (even, left, right) = ([256, 256], [258, 254], [254, 258]);
    for (radius, expected) in [
        (8.0, [right, left, right, left]),
        (48.0, [right, left, right, left]),
        (12.0, [even; 4]),
        (108.0, [even; 4]),
        (4.0, [even; 4]),
    ] {
        let lattice = Lattice::new(radius);
        assert_eq!(
            [2, 6, 10, 14].map(|at| lattice.halves(at)),
            expected,
            "{radius}"
        );
    }
}

#[test]
fn the_mean_behind_a_glass_does_not_lean() {
    let glass = Lattice::of_glass(BlurKernel::Tent, 8.0, false, false);
    assert_eq!(glass.per_cell, 2);
    assert_eq!([2, 6, 10, 14].map(|at| glass.halves(at)), [[256, 256]; 4]);
    assert_ne!(Lattice::new(8.0).halves(2), [256, 256]);
}

#[test]
fn any_part_of_the_canvas_reads_the_same_values() {
    let color = [5.0, 9.0, 5.0, 40.0].map(|v: f32| v / 255.0);
    let shadow = LatticeShadow::new(
        card([484.0, 336.0, 1668.0, 1040.0], 56.0),
        color,
        (BlurKernel::Tent, 24.0),
        MODE,
    );
    let whole = shadow.tables(300..1100, 100..1200);
    assert_eq!(whole.planes, [0, 1, 0, 2]);
    let part = shadow.tables(500..530, 300..600);
    for pass in 0..PASS_COUNT {
        for (column, row) in [(0, 0), (11, 27), (12, 28), (29, 299), (13, 211), (12, 212)] {
            let expected = whole.evaluate(column + 200, row + 200, pass, PLUGIN);
            assert_eq!(
                part.evaluate(column, row, pass, PLUGIN),
                expected,
                "{column}, {row}"
            );
        }
    }
}

#[test]
fn deep_inside_a_shape_the_shadow_has_its_own_colour() {
    let color = [255, 128, 0, 255_u8];
    let shadow = LatticeShadow::new(
        card([0.0, 0.0, 900.0, 900.0], 8.0),
        color.map(|v| f32::from(v) / 255.0),
        (BlurKernel::Tent, 24.0),
        MODE,
    );
    let tables = shadow.tables(400..401, 500..501);
    let shown = tables
        .evaluate(0, 0, 2, PLUGIN)
        .map(|v| (v * 255.0).round() as u8);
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
        let found: Vec<f64> = tent.shares().collect();
        let ends = found.iter().rev().take(2);
        let expected = first.iter().chain(&last);
        for (found, expected) in found.iter().take(4).chain(ends).zip(expected) {
            assert!(
                (found - expected).abs() < 2e-8,
                "{radius}: {found} {expected}"
            );
        }
        let sum = 2.0 * found.iter().sum::<f64>() - found[0];
        assert!((sum - 1.0).abs() < 1e-12, "{radius}: {sum}");
    }
}

#[test]
fn equal_columns_blur_like_all_of_them() {
    let tent = Lattice::new(6.25).tent();
    let (rows, width) = (2 * tent.reach() + 9, 40);
    let value = |at: usize| ((at / width) * 37 + (at % width) / 13 * 91) as u8;
    let values: Vec<u8> = (0..rows * width).map(value).collect();
    assert_eq!(
        tent.blur_down(&values, width, 1.0, PLUGIN),
        tent.blur_columns(&values, width, 1.0, PLUGIN)
    );
    // One value stays what it is, also as a half float.
    for (value, mode) in
        (0..=255).flat_map(|value| [PLUGIN, FigmaRounding::Export].map(|mode| (value, mode)))
    {
        let flat = vec![value; rows * 2];
        let blurred = tent.blur_columns(&flat, 2, 1.0, mode);
        assert!(blurred.iter().all(|v| *v == value), "{value} {mode:?}");
    }
}

fn square(corner: f64, side: f64) -> Silhouette {
    let [near, far] = [corner, corner + side];
    let corners = [[near, 0.0], [far, 0.0], [far, side], [near, side]];
    let lines: Vec<_> = (0..4).map(|i| [corners[i], corners[(i + 1) % 4]]).collect();
    Silhouette::outline(&lines, false)
}

fn spans(shape: &Silhouette, shift: [f64; 2], row: i64) -> Vec<(i64, i64)> {
    let places = shift.map(|shift| [1.0, shift]);
    let found = RowScan::new(
        shape,
        places,
        row..row + 1,
        -1024..1024,
        FigmaRounding::Export,
    )
    .spans(row);
    found.iter().map(|span| (span.start, span.end)).collect()
}

#[test]
fn samples_on_an_edge_belong_to_the_shape_on_the_right_and_below() {
    let shape = square(0.0, 10.0);
    // The edges run through the middles of texels.
    let through = [0.5; 2];
    assert!(spans(&shape, through, -1).is_empty());
    for row in [0, 9] {
        assert_eq!(spans(&shape, through, row), [(0, 10)], "{row}");
    }
    assert!(spans(&shape, through, 10).is_empty());
}

#[test]
fn ends_of_lines_snap_to_a_256th_of_a_texel_and_halves_to_the_even_one() {
    let part = 1.0 / 256.0;
    for (shift, expected) in [
        (0.5 + 0.5 * part, (0, 10)),
        (0.5 + 0.51 * part, (1, 11)),
        (0.5 - 0.5 * part, (0, 10)),
        (0.5 + 1.5 * part, (1, 11)),
        (0.5 - 0.51 * part, (0, 10)),
        (0.5 - 1.5 * part, (0, 10)),
    ] {
        assert_eq!(
            spans(&square(0.0, 10.0), [shift, 0.0], 3),
            [expected],
            "{shift}"
        );
    }
}

/// The menus of material3 54061:36963 have a left edge at such a half, and a card of 52350:28281 a right one.
#[test]
fn an_exact_outline_does_not_snap_and_cuts_a_box_that_does() {
    let half = [0.5 + 0.5 / 256.0, 0.0];
    let exact = square(0.0, 10.0).exact();
    assert_eq!(spans(&exact, half, 3), [(1, 11)]);
    let shape = Silhouette::Combined {
        op: BooleanOp::Intersect,
        parts: vec![square(0.0, 10.0), exact],
    };
    assert_eq!(spans(&shape, half, 3), [(1, 10)]);
}

#[test]
fn booleans_combine_samples() {
    for (op, expected) in [
        (BooleanOp::Union, &[(0, 6)][..]),
        (BooleanOp::Intersect, &[(2, 4)]),
        (BooleanOp::Subtract, &[(0, 2)]),
        (BooleanOp::Exclude, &[(0, 2), (4, 6)]),
    ] {
        let parts = vec![square(0.0, 4.0), square(2.0, 4.0)];
        let shape = Silhouette::Combined { op, parts };
        assert_eq!(spans(&shape, [0.0; 2], 1), expected, "{op:?}");
    }
}

/// Step 3 of the measured rule: cell `k` of large-1 has its middle at `256 + (k + 1/2 - n/2) h`.
#[test]
fn a_position_finds_its_cell_in_the_picture_of_a_tile() {
    let lattice = Lattice::new(108.0);
    let (cell, cells) = (70.0, lattice.cells() as f64);
    let at = 512.0 + 256.0 + (cell + 0.5 - cells / 2.0) * (512.0 / 152.0) - 2.0 / 16.0;
    for per_cell in [1, 2] {
        let [scale, shift] = lattice.placement(1, 6, per_cell);
        let found = (at * scale + shift) / per_cell as f64;
        assert!((found - cell - 0.5).abs() < 1e-9, "{found}");
    }
}

#[test]
fn the_estimate_covers_the_tables_and_not_much_more() {
    let color = [5.0, 9.0, 5.0, 40.0].map(|v: f32| v / 255.0);
    for radius in [8.0, 32.0, 432.0] {
        let shadow = LatticeShadow::new(
            card([84.0, 36.0, 1668.0, 1040.0], 56.0),
            color,
            (BlurKernel::Tent, radius),
            MODE,
        );
        for (columns, rows) in [
            (0..1400, 0..1000),
            (511..513, 1023..1025),
            (700..1100, 0..90),
        ] {
            let tables = shadow.tables(columns.clone(), rows.clone());
            let returned = tables.cells.len() * PASS_COUNT
                + (columns.len() + rows.len()) * size_of::<LatticeStep>();
            let estimate = shadow.table_bytes(columns.len() as u32, rows.len() as u32);
            assert!(returned < estimate, "{radius}: {returned} of {estimate}");
            if columns.len() == 1400 {
                assert!(
                    estimate < 2 * returned + 2_000_000,
                    "{returned} of {estimate}"
                );
            }
        }
    }
}

/// Figma's cells `dim` and `dark` in `SH5` have colours of 1.2 to 4.5 levels.
#[test]
fn one_shape_is_drawn_in_a_stored_ink_and_a_picture_gets_its_colour_later() {
    let mut differ = 0;
    for (level, stored) in [(76.5, 76), (2.9, 3), (12.75, 13)] {
        let ink = |level: f32| [0.0, 0.0, 0.0, level / 255.0];
        for (radius, rounding) in [(4.0, FigmaRounding::Plugin), (32.0, FigmaRounding::Export)] {
            let blur = (BlurKernel::Tent, radius);
            let tables = |level| {
                let shape = card([40.0, 40.0, 200.0, 160.0], 14.0);
                LatticeShadow::new(shape, ink(level), blur, rounding).tables(0..260, 0..220)
            };
            assert_eq!(tables(level), tables(stored as f32), "{level}, {radius}");
            let shape = card([40.0, 40.0, 200.0, 160.0], 14.0);
            let picture = LatticeShadow::of_picture(shape, ink(level), blur, rounding);
            differ += usize::from(picture.tables(0..260, 0..220) != tables(level));
        }
    }
    assert!(differ > 0);
}

#[test]
fn a_gaussian_has_a_sigma_of_half_the_radius_and_ends_at_three_of_them() {
    for radius in [1.0, 6.0, 48.0, 300.0, 5000.0] {
        let lattice = Lattice::of(BlurKernel::Gaussian, radius);
        let cell = lattice.cell_texels();
        let shares: Vec<f64> = lattice.tent().shares().collect();
        let both = |at: usize| if at == 0 { 1.0 } else { 2.0 };
        let sum: f64 = (0..).zip(&shares).map(|(at, share)| both(at) * share).sum();
        assert!((sum - 1.0).abs() < 1e-9, "{radius}: {sum}");
        let variance = (0..).zip(&shares).map(|(at, share)| {
            let away = at as f64 * cell;
            both(at) * share * away * away
        });
        let sigma = variance.sum::<f64>().sqrt();
        // The tail that is missing makes it a little smaller, and few cells are coarse.
        assert!(
            (sigma / (radius / 2.0) - 0.985).abs() < 0.07,
            "{radius}: {sigma}"
        );
        let end = shares.len() as f64 * cell;
        assert!(
            end >= 1.5 * radius && end < 1.5 * radius + cell + 0.1,
            "{radius}: {end}"
        );
    }
}

#[test]
fn a_gaussian_shadow_is_the_same_flat_ink_in_the_middle_and_fades_monotonically() {
    let blur = (BlurKernel::Gaussian, 300.0);
    let shape = card([0.0, 0.0, 4000.0, 4000.0], 0.0);
    let shadow = LatticeShadow::new(shape, [0.0, 0.0, 0.0, 1.0], blur, MODE);
    let tables = shadow.tables(-512..2048, 2000..2001);
    let alpha: Vec<f32> = (0..2560)
        .map(|column| tables.evaluate(column, 0, 0, MODE)[3])
        .collect();
    assert_eq!((alpha[0], alpha[2559]), (0.0, 1.0));
    assert!((alpha[512] - 0.5).abs() < 0.01, "{}", alpha[512]);
    // One sigma from the edge; a kernel of 256 texels would end before two of them.
    assert!((alpha[512 - 150] - 0.158).abs() < 0.01, "{}", alpha[362]);
    assert!((alpha[512 - 300] - 0.022).abs() < 0.006, "{}", alpha[212]);
    assert!(alpha.windows(2).all(|two| two[0] <= two[1] + 0.005));
}

/// The glasses of sds and of carbon 57561:3504 @1x.
#[test]
fn whole_edges_tie_at_a_blur_of_8_texels_but_not_at_170() {
    let glass = |radius| Lattice::of_glass(BlurKernel::Tent, radius, true, true);
    for edge in [24.0, 806.0, 1093.0, 1648.0] {
        assert!(glass(8.0).ties_at(edge), "{edge}");
        assert!(!glass(8.0).ties_at(edge + 0.3), "{edge}");
        assert!(!glass(170.0).ties_at(edge), "{edge}");
    }
}

#[test]
fn a_blur_much_wider_than_a_tile_keeps_a_cell_for_each() {
    for radius in [100_000.0, 131_000.0, 1e6, 1e30, f64::INFINITY] {
        for kernel in [BlurKernel::Tent, BlurKernel::Gaussian] {
            let lattice = Lattice::of(kernel, radius);
            assert!(lattice.cell_texels() <= 512.0, "{kernel} {radius}");
            let sum: f64 = lattice.tent().shares().skip(1).sum();
            let sum = 2.0 * sum + lattice.tent().middle;
            assert!((sum - 1.0).abs() < 1e-2, "{kernel} {radius}: {sum}");
        }
    }
}

#[test]
fn transparent_image_mask_and_cutout_follow_binary_alpha() {
    use super::super::image_levels::{ImagePlacement, QuarterTurns};
    use kurbo::Affine;

    // Image with no alpha == 0 texel (even with partial alpha 128) keeps closed form.
    let budget = crate::limits::RequestMemoryBudget::default();
    let translucent = [0, 0, 0, 128].repeat(16);
    assert!(
        ImageAlphaMask::from_rgba([4, 4], &translucent, &budget)
            .unwrap()
            .is_none()
    );

    // Left half alpha == 0, right half alpha == 3 (any non-zero alpha casts and cuts out).
    let mut half = vec![0_u8; 4 * 4 * 4];
    for y in 0..4 {
        for x in 2..4 {
            half[(y * 4 + x) * 4 + 3] = 3;
        }
    }
    let mask = ImageAlphaMask::from_rgba([4, 4], &half, &budget)
        .unwrap()
        .expect("clear texels present");
    assert!(!mask.shows(0, 0) && !mask.shows(1, 3));
    assert!(mask.shows(2, 0) && mask.shows(3, 3));

    let img = FadingImage {
        mask,
        node_to_canvas: Affine::IDENTITY,
        node_size: [4.0, 4.0],
        placement: ImagePlacement::Fill,
        turns: QuarterTurns::default(),
    };
    let cutout = ImageCutout::new(vec![img.clone()]).expect("valid cutout");
    for pass in 0..4 {
        assert!(!cutout.cuts([0, 1], pass));
        assert!(!cutout.cuts([1, 1], pass));
        assert!(cutout.cuts([2, 1], pass));
        assert!(cutout.cuts([3, 1], pass));
    }

    let masked = Silhouette::Masked {
        inner: Box::new(square(0.0, 4.0)),
        mask: SilhouetteMask::Images(vec![img]),
    };
    assert_eq!(spans(&masked, [0.0; 2], 1), [(2, 4)]);
}
