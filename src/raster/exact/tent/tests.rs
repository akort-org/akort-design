use super::*;

/// One sample whose coverage was computed by the reference script `field6.py`.
struct Case {
    caster: TentCaster,
    spread: f64,
    blur_radius: f64,
    texel: [i32; 2],
    pass: usize,
    coverage: f64,
}

const fn case(
    x: [f64; 2],
    y: [f64; 2],
    [corner_radius, spread, blur_radius]: [f64; 3],
    texel: [i32; 2],
    pass: usize,
    coverage: f64,
) -> Case {
    Case {
        caster: TentCaster {
            x,
            y,
            corner_radius,
        },
        spread,
        blur_radius,
        texel,
        pass,
        coverage,
    }
}

const CASES: [Case; 32] = [
    case(
        [-249.5, 231.0],
        [-250.0, -6.0],
        [59.5, 3.75, 146.75],
        [-189, 16],
        0,
        0.3066264987526595,
    ),
    case(
        [-249.5, 231.0],
        [-250.0, -6.0],
        [59.5, 3.75, 146.75],
        [115, -372],
        0,
        0.017073724402757992,
    ),
    case(
        [202.75, 781.5],
        [212.25, 215.3125],
        [1.0, -0.765625, 4.5],
        [208, 210],
        0,
        0.06380208333333331,
    ),
    case(
        [-292.0, -224.25],
        [-251.75, -117.25],
        [33.875, 3.5, 73.5],
        [-172, -99],
        1,
        0.008960176810939803,
    ),
    case(
        [-292.0, -224.25],
        [-251.75, -117.25],
        [33.875, 3.5, 73.5],
        [-243, -83],
        1,
        0.0880150684986383,
    ),
    case(
        [258.75, 664.0],
        [213.25, 618.5],
        [61.375, 0.0, 60.5],
        [648, 564],
        0,
        0.6557380748842347,
    ),
    case(
        [258.75, 664.0],
        [213.25, 618.5],
        [61.375, 0.0, 60.5],
        [523, 174],
        3,
        0.06686915169728842,
    ),
    case(
        [-266.06259124235703, -165.9850597520168],
        [-128.48311452323702, 136.79264737447005],
        [16.061460416313672, 10.175, 115.30836494559306],
        [-187, -114],
        2,
        0.4866253715578572,
    ),
    case(
        [103.5, 1284.75],
        [283.0, 5702.25],
        [316.0, 10.75, 168.0],
        [125, 816],
        0,
        0.6753403021364797,
    ),
    case(
        [-154.75, 88.75],
        [-134.75, 287.5],
        [121.125, -7.5, 187.0],
        [-292, -202],
        3,
        0.0011204227370752858,
    ),
    case(
        [-154.75, 88.75],
        [-134.75, 287.5],
        [121.125, -7.5, 187.0],
        [145, 209],
        0,
        0.1445914550432421,
    ),
    case(
        [31.5, 284.5],
        [57.25, 438.0],
        [126.5, -8.25, 141.75],
        [174, 333],
        3,
        0.8623228744724418,
    ),
    case(
        [31.5, 284.5],
        [57.25, 438.0],
        [126.5, -8.25, 141.75],
        [-92, 150],
        0,
        0.0011143709278830752,
    ),
    case(
        [83.5, 92.75],
        [-144.0, -134.75],
        [4.5, 5.25, 133.0],
        [50, -196],
        3,
        0.007542828103127211,
    ),
    case(
        [83.5, 92.75],
        [-144.0, -134.75],
        [4.5, 5.25, 133.0],
        [-62, -161],
        2,
        0.0,
    ),
    case(
        [-228.79745057487298, -109.34538893783278],
        [-70.68374372028205, 74.79059681440188],
        [46.53314037207494, 12.100000000000001, 103.47619670744234],
        [-38, -116],
        3,
        0.010192994641917256,
    ),
    case(
        [267.75, 2983.75],
        [-206.0, 1584.75],
        [606.75, 1.0, 106.25],
        [161, 1627],
        0,
        0.0,
    ),
    case(
        [-17.75, -14.1875],
        [236.5, 719.25],
        [1.625, 0.0, 34.25],
        [4, 650],
        2,
        0.04299143534551653,
    ),
    case(
        [9.75, 509.25],
        [194.75, 609.75],
        [207.5, 0.0, 197.5],
        [345, 381],
        1,
        0.9514654206556095,
    ),
    case(
        [179.0, 584.5],
        [55.5, 461.0],
        [57.75, -4.75, 37.25],
        [228, 105],
        1,
        0.9983485863827068,
    ),
    case(
        [-3.25, 254.25],
        [-145.0, 421.25],
        [42.125, -6.25, 1.8125],
        [208, -138],
        3,
        0.9946492271105827,
    ),
    case(
        [-221.25, 200.75],
        [32.75, 548.5],
        [0.0, 9.25, 38.0],
        [214, 550],
        1,
        0.2509900825999032,
    ),
    case(
        [-221.25, 200.75],
        [32.75, 548.5],
        [0.0, 9.25, 38.0],
        [209, 121],
        0,
        0.5163121104570637,
    ),
    case(
        [115.5, 1667.75],
        [-120.25, 1999.0],
        [102.875, -3.25, 183.75],
        [608, -229],
        1,
        0.07703480031468368,
    ),
    case(
        [115.5, 1667.75],
        [-120.25, 1999.0],
        [102.875, -3.25, 183.75],
        [1836, -6],
        1,
        0.00132842651369951,
    ),
    case(
        [-154.75, -114.25],
        [-16.25, -13.1875],
        [0.375, 0.0, 9.0],
        [-156, -18],
        0,
        0.09003563491223587,
    ),
    case(
        [-293.75, 97.0],
        [-279.75, 274.5],
        [0.0, -5.5, 39.75],
        [56, 152],
        0,
        0.9932310826312251,
    ),
    case(
        [-293.75, 97.0],
        [-279.75, 274.5],
        [0.0, -5.5, 39.75],
        [-300, 93],
        0,
        0.25478125865274315,
    ),
    case(
        [299.75, 301.5],
        [-179.5, 120.5],
        [0.75, -0.4375, 229.75],
        [313, -69],
        1,
        0.0030471841617018326,
    ),
    case(
        [-93.0, 117.75],
        [299.0, 546.5],
        [105.375, 0.0, 104.0],
        [-71, 239],
        3,
        0.023254655201633345,
    ),
    case(
        [-49.0, 386.0],
        [-220.25, 214.75],
        [114.5, -4.25, 140.75],
        [27, -144],
        3,
        0.7319366708374861,
    ),
    case(
        [-258.75, -45.0],
        [-189.0, -187.0],
        [0.5, 11.75, 8.5],
        [-42, -185],
        3,
        0.9684612654331942,
    ),
];

const KINDS: [TentKind; 2] = [TentKind::Drop, TentKind::Inner];

fn caster(x: [f64; 2], y: [f64; 2], corner_radius: f64) -> TentCaster {
    TentCaster {
        x,
        y,
        corner_radius,
    }
}

impl Case {
    /// Both kinds see the same rect: an inner shadow's spread has the opposite sign.
    fn shadow(&self, kind: TentKind) -> TentShadow {
        let spread = match kind {
            TentKind::Drop => self.spread,
            TentKind::Inner => -self.spread,
        };
        TentShadow::new(kind, self.caster, spread, self.blur_radius).unwrap()
    }
}

/// Each add on lengths in blur radii may lose half an ulp of 1 + corner / blur, each other step half an ulp of 1.
fn table_error_bound(shadow: &TentShadow) -> f64 {
    let ulp = f64::from(f32::EPSILON) / 2.0;
    ulp * (6.0 * (2.0 + shadow.corner_radius / shadow.blur_radius) + 8.0)
}

/// Compares every sample of a window and returns the largest difference.
fn table_error(shadow: &TentShadow, columns: Range<i32>, rows: Range<i32>) -> f64 {
    let tables = shadow.tables(columns.clone(), rows.clone());
    let mut largest: f64 = 0.0;
    for row in rows {
        for column in columns.clone() {
            for pass in 0..PASS_COUNT {
                let exact = shadow.reference(column, row, pass);
                let value = tables.evaluate(column, row, pass);
                let at = (column, row, pass);
                assert!(value.is_finite(), "{shadow:?} {at:?}");
                assert!(exact != 0.0 || value == 0.0, "{shadow:?} {at:?}: {value}");
                largest = largest.max((f64::from(value) - exact).abs());
            }
        }
    }
    largest
}

#[test]
fn reference_equals_field6_bit_for_bit() {
    for (index, case) in CASES.iter().enumerate() {
        let [column, row] = case.texel;
        let drop = case
            .shadow(TentKind::Drop)
            .reference(column, row, case.pass);
        assert_eq!(drop.to_bits(), case.coverage.to_bits(), "case {index}");
        let inner = case
            .shadow(TentKind::Inner)
            .reference(column, row, case.pass);
        assert_eq!(
            inner.to_bits(),
            (1.0 - case.coverage).to_bits(),
            "case {index}"
        );
    }
}

#[test]
fn tables_agree_with_the_reference() {
    for case in &CASES {
        let [column, row] = case.texel;
        for kind in KINDS {
            let shadow = case.shadow(kind);
            let error = table_error(&shadow, column - 6..column + 6, row - 6..row + 6);
            assert!(error <= table_error_bound(&shadow), "{shadow:?}: {error}");
        }
    }
}

#[test]
fn nothing_is_left_outside_the_reach() {
    // The reach ends at -10 and 60, exactly on samples of pass 0 or 3 for the fractional offsets.
    for (dx, dy) in [(0.0, 0.0), (0.375, 0.125), (0.625, 0.875)] {
        for (corner_radius, blur_radius) in [(0.0, 20.0), (6.0, 20.0), (15.0, 20.0)] {
            let shape = caster(
                [10.0 + dx, 40.0 + dx],
                [10.0 + dy, 40.0 + dy],
                corner_radius,
            );
            let shadow = TentShadow::new(TentKind::Drop, shape, 0.0, blur_radius).unwrap();
            let tables = shadow.tables(-16..66, -16..66);
            for (column, row) in (-16..66).flat_map(|c| (-16..66).map(move |r| (c, r))) {
                for pass in 0..PASS_COUNT {
                    let [x, y] = [
                        sample_position(column, pass, 0) - dx,
                        sample_position(row, pass, 1) - dy,
                    ];
                    let is_outside = [x, y].iter().any(|v| *v <= -10.0 || *v >= 60.0);
                    if is_outside {
                        assert_eq!(shadow.reference(column, row, pass), 0.0, "{x} {y}");
                        assert_eq!(tables.evaluate(column, row, pass), 0.0, "{x} {y}");
                    } else if corner_radius == 0.0 {
                        assert!(shadow.reference(column, row, pass) > 0.0, "{x} {y}");
                        assert!(tables.evaluate(column, row, pass) > 0.0, "{x} {y}");
                    }
                }
            }
        }
    }
}

#[test]
fn inner_shadow_leaves_the_covered_middle_empty() {
    let shape = caster([0.0, 100.0], [0.0, 80.0], 12.0);
    // Spread 3 and the remaining corner radius of 9 keep the kernel's box clear of the arcs.
    for blur_radius in [9.5, 13.0, 17.0, 23.7] {
        let shadow = TentShadow::new(TentKind::Inner, shape, 3.0, blur_radius).unwrap();
        let tables = shadow.tables(0..100, 0..80);
        let reach = 3 + 9 + blur_radius.ceil() as i32;
        for (column, row) in
            (reach..100 - reach).flat_map(|c| (reach..80 - reach).map(move |r| (c, r)))
        {
            for pass in 0..PASS_COUNT {
                assert_eq!(shadow.reference(column, row, pass), 0.0, "{blur_radius}");
                assert_eq!(tables.evaluate(column, row, pass), 0.0, "{blur_radius}");
            }
        }
        assert!(tables.evaluate(reach - 11, 40, 0) > 0.0);
        assert!(tables.evaluate(0, 0, 0) > 0.8);
    }
}

#[test]
fn faintest_inner_strengths_survive() {
    let shape = caster([0.0, 2000.0], [0.0, 2000.0], 0.0);
    let shadow = TentShadow::new(TentKind::Inner, shape, 0.0, 700.0).unwrap();
    let tables = shadow.tables(699..701, 1000..1001);
    // The sample is 1/8 texel inside the reach.
    let value = f64::from(tables.evaluate(699, 1000, 1));
    let expected = (0.125_f64 / 700.0).powi(2) / 2.0;
    assert!((value / expected - 1.0).abs() < 1e-2, "{value}");
    assert_eq!(tables.evaluate(700, 1000, 0), 0.0);
}

#[test]
fn rounding_never_makes_a_strength_negative() {
    // Both halves of each term cancel, up to the rounding of the f32 lengths.
    for step in 1..1000 {
        let (distance, inset) = (f64::from(step) / 1000.0, f64::from(step) * 1e-10);
        let line = rounded(TentLine {
            centre_distance: 1.0,
            near_edge: inset - distance,
            far_edge: distance + inset,
            gain: 1.0,
            weights: [0.25; TENT_POINTS],
            reach: [1.0 - inset; TENT_POINTS],
        });
        let value = evaluate_lines(TentKind::Drop, &line, &line);
        assert!((0.0..=1e-6).contains(&value), "step {step}: {value}");
    }
}

#[test]
fn full_corner_radius_is_finite() {
    let shapes = [
        caster([0.0, 28.0], [0.0, 28.0], 14.0),
        caster([0.3, 90.3], [0.1, 28.1], 14.0),
        caster([5.0, 6.0], [0.0, 40.0], 0.5),
    ];
    for shape in shapes {
        for (kind, spread) in KINDS
            .into_iter()
            .flat_map(|k| [(k, -3.0), (k, 0.0), (k, 3.0)])
        {
            let shadow = TentShadow::new(kind, shape, spread, 9.0).unwrap();
            let error = table_error(&shadow, -14..104, -14..64);
            assert!(error <= table_error_bound(&shadow), "{shadow:?}: {error}");
        }
    }
}

#[test]
fn spread_past_the_middle_closes_the_rect() {
    let shape = caster([0.0, 10.0], [0.0, 40.0], 4.0);
    let drop = TentShadow::new(TentKind::Drop, shape, -6.0, 8.0).unwrap();
    let inner = TentShadow::new(TentKind::Inner, shape, 6.0, 8.0).unwrap();
    assert_eq!(table_error(&drop, -10..20, -10..50), 0.0);
    assert!(table_error(&inner, -10..20, -10..50) <= table_error_bound(&inner));
    assert_eq!(drop.reference(5, 20, 0), 0.0);
    assert_eq!(inner.reference(5, 20, 0), 1.0);
}

#[test]
fn lines_depend_on_the_position_alone() {
    let shape = caster([3.25, 60.0], [-7.0, 31.5], 8.0);
    let shadow = TentShadow::new(TentKind::Drop, shape, 2.0, 11.5).unwrap();
    let all = shadow.tables(-20..80, -30..50);
    let part = shadow.tables(7..19, -5..5);
    assert_eq!((part.first_column, part.first_row), (7, -5));
    assert_eq!(part.columns[..], all.columns[27..39]);
    assert_eq!(part.rows[..], all.rows[25..35]);
    let empty = shadow.tables(4..4, 0..3);
    assert_eq!((empty.columns.len(), empty.rows.len()), (0, 3));
}

#[test]
fn a_turned_shape_is_the_same_in_every_window() {
    let (sin, cos) = 0.4_f64.sin_cos();
    let shape = caster([169.97, 453.7], [-25.3, 262.1], 0.0);
    for kind in KINDS {
        let shadow = TentShadow::new(kind, shape, 2.0, 34.1).unwrap();
        let shadow = shadow.turned([cos, sin]);
        let all = shadow.tables(0..580, 0..660);
        let part = shadow.tables(255..300, 512..660);
        for (column, row) in [(255, 512), (272, 604), (299, 659)] {
            for pass in 0..PASS_COUNT {
                let [all, part] = [&all, &part].map(|table| table.evaluate(column, row, pass));
                assert_eq!(all.to_bits(), part.to_bits(), "{kind:?} at {column}, {row}");
            }
        }
    }
}

#[test]
fn invalid_input_is_refused() {
    let shape = caster([0.0, 28.0], [0.0, 60.0], 14.0);
    let refused = |shape: TentCaster, spread: f64, blur_radius: f64| {
        KINDS
            .iter()
            .all(|kind| TentShadow::new(*kind, shape, spread, blur_radius).is_err())
    };
    assert!(!refused(shape, 0.0, f64::MIN_POSITIVE));
    for blur_radius in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert!(refused(shape, 0.0, blur_radius), "{blur_radius}");
    }
    for corner_radius in [-1.0, 14_f64.next_up(), 999.0, f64::NAN] {
        let shape = TentCaster {
            corner_radius,
            ..shape
        };
        assert!(refused(shape, 0.0, 4.0), "{corner_radius}");
    }
    assert!(refused(shape, f64::NAN, 4.0));
    assert!(refused(caster([1.0, 0.0], [0.0, 1.0], 0.0), 0.0, 4.0));
    assert!(refused(
        caster([0.0, f64::INFINITY], [0.0, 1.0], 0.0),
        0.0,
        4.0
    ));
}

#[test]
fn full_coverage_keeps_a_full_alpha_under_the_dither() {
    let mut inside = 0;
    for (size, corner_radius) in [
        ([70.0, 70.0], 0.0),
        ([131.7, 96.3], 0.0),
        ([140.2, 120.6], 16.0),
        ([210.0, 97.0], 31.4),
    ] {
        for blur_radius in [1.5, 6.0, 12.0, 32.0] {
            let caster = caster([3.3, 3.3 + size[0]], [7.0, 7.0 + size[1]], corner_radius);
            let shadow = TentShadow::new(TentKind::Drop, caster, 0.0, blur_radius).unwrap();
            let (columns, rows) = (0..size[0] as i32 + 8, 0..size[1] as i32 + 8);
            let tables = shadow.tables(columns.clone(), rows.clone());
            for (column, row) in columns.flat_map(|x| rows.clone().map(move |y| (x, y))) {
                for pass in 0..PASS_COUNT {
                    let is_full = shadow.reference(column, row, pass) >= 1.0 - 1e-12;
                    let strength = tables.evaluate(column, row, pass);
                    let [.., alpha] = crate::raster::exact::dithered([strength; 4], -0.003);
                    if is_full {
                        assert_eq!(
                            alpha, 1.0,
                            "{size:?} {corner_radius} {blur_radius} at {column}, {row}: {strength}"
                        );
                        inside += 1;
                    }
                }
            }
        }
    }
    assert!(inside > 10_000, "{inside}");
}

#[test]
fn a_turned_shape_has_the_shadow_of_the_upright_one_in_its_own_axes() {
    for (corner_radius, blur) in [(0.0, 9.0), (6.0, 14.0), (11.0, 3.0)] {
        let caster = TentCaster {
            x: [20.0, 60.0],
            y: [30.0, 52.0],
            corner_radius,
        };
        let upright = TentShadow::new(TentKind::Drop, caster, 0.0, blur).unwrap();
        let (sin, cos) = 0.7_f64.sin_cos();
        let turned = upright.turned([cos, sin]);
        for (x, y) in [(40.0, 41.0), (21.5, 30.0), (63.0, 55.5), (15.0, 40.0)] {
            let (dx, dy) = (x - 40.0, y - 41.0);
            let at = [40.0 + dx * cos - dy * sin, 41.0 + dx * sin + dy * cos];
            let expected = upright.strength_at(x, y);
            assert!((turned.strength_at(at[0], at[1]) - expected).abs() < 1e-12);
        }
        let tables = turned.tables(5..80, 10..75);
        for (column, row) in [(5, 10), (30, 30), (44, 40), (60, 70), (79, 74), (20, 47)] {
            for pass in 0..PASS_COUNT {
                let found = f64::from(tables.evaluate(column, row, pass));
                let expected = turned.reference(column, row, pass);
                assert!(
                    (found - expected).abs() < 1e-5,
                    "{column}, {row}: {found} {expected}"
                );
            }
        }
    }
}

/// Read from Figma's cells `ci-sq90-b6`, `ci-sq20-b6`, `ci-ell64x64-b6` and `ci-ro0-b6`.
#[test]
fn only_circles_and_tilted_holes_have_the_noise_on_the_light() {
    let on_light = |kind, turn: Option<f64>, is_circle| {
        let shadow = TentShadow::new(kind, caster([20.0, 60.0], [30.0, 52.0], 6.0), 0.0, 9.0);
        let shadow = shadow.unwrap().of_circle(is_circle);
        let shadow = match turn {
            Some(degrees) => {
                let (sin, cos) = degrees.to_radians().sin_cos();
                // As a transform in f32 leaves it.
                shadow.turned([cos, sin].map(|part| f64::from(part as f32)))
            }
            None => shadow,
        };
        shadow.tables(0..1, 0..1).is_noise_on_light
    };
    for (turn, is_circle, expected) in [
        (None, false, false),
        (None, true, true),
        (Some(20.0), false, true),
        (Some(90.0), false, false),
        (Some(-90.0), false, false),
        (Some(90.0), true, true),
    ] {
        let found = on_light(TentKind::Inner, turn, is_circle);
        assert_eq!(found, expected, "{turn:?}, {is_circle}");
        assert!(!on_light(TentKind::Drop, turn, is_circle));
    }
}
