use super::*;

/// Side and corner of a square quad in a tile, pass, texel, and the bits of the two f32 that an RTX 4090 interpolated there.
const INTERPOLATED: &str = include_str!("interpolated.txt");

fn square(corner: [i64; 2], side: i64) -> CardQuad {
    let axes = corner.map(|corner| [corner * UNITS, side * UNITS]);
    CardQuad::new(axes, [[(0, 1), (1, 1)]; 2]).unwrap()
}

/// What a card reads as f32: the place at the sample of a pass, cut to 24 bits.
fn place(quad: &CardQuad, texel: [i64; 2], pass: usize) -> [f32; 2] {
    let distance = [0, 1].map(|axis: usize| {
        let offset = i64::from(SAMPLE_OFFSETS_SIXTEENTHS[pass][axis]) * (UNITS / 16);
        texel[axis] * UNITS + offset - quad.corner[axis]
    });
    let starts = quad.starts([0, 0])[pass];
    let triangle = quad.triangle(distance);
    [0, 1].map(|axis: usize| {
        let step = quad.steps()[axis].cast_signed();
        let fixed = i128::from(starts[axis][triangle].cast_signed())
            + i128::from(step) * i128::from(distance[axis]);
        let cut = Real {
            digits: fixed,
            exponent: -64,
        }
        .cut();
        cut.digits as f32 * f32::powi(2.0, cut.exponent)
    })
}

#[test]
fn places_are_those_that_the_card_interpolated() {
    let mut count = 0;
    for line in INTERPOLATED.lines() {
        let words: Vec<i64> = line.split(' ').map(|word| word.parse().unwrap()).collect();
        let &[side, left, top, pass, x, y, across, down] = words.as_slice() else {
            panic!("{line}");
        };
        let found = place(&square([left, top], side), [x, y], pass as usize);
        let expected = [across, down].map(|bits| f32::from_bits(bits as u32));
        assert_eq!(found, expected, "{line}");
        count += 1;
    }
    assert!(count > 100, "{count}");
}

#[test]
fn numbers_round_like_f32() {
    for (top, bottom) in [
        (1, 3),
        (1, 6400),
        (16_777_217, 1),
        (16_777_219, 1),
        (-5, 7),
        (65_536, 121_801),
    ] {
        let nearest = Real::nearest(top, bottom);
        let expected = (top as f64 / bottom as f64) as f32;
        assert_eq!(
            nearest.digits as f64 * f64::powi(2.0, nearest.exponent),
            f64::from(expected),
            "{top} / {bottom}"
        );
    }
    let third = Real::nearest(-1, 3);
    assert_eq!(third.aligned(-4).digits, -5);
    assert!(Real::nearest(7, 7).is_one() && !Real::nearest(-1, 1).is_one());
}

#[test]
fn a_mirrored_quad_grows_downwards_by_the_same_step() {
    let quad = square([100, 100], 80);
    let ends = [[(0, 1), (1, 1)]; 2];
    let axes = [[180 * UNITS, -80 * UNITS], [100 * UNITS, 80 * UNITS]];
    let mirrored = CardQuad::new(axes, ends).unwrap();
    assert_eq!(mirrored.growth[0].digits, -quad.growth[0].digits);
    assert_eq!(mirrored.growth[1], quad.growth[1]);
}

#[test]
fn a_side_beyond_any_canvas_has_no_quad() {
    let ends = [[(0, 1), (1, 1)]; 2];
    assert_eq!(CardQuad::new([[0, MAX_SIDE], [0, UNITS]], ends), None);
    assert_eq!(CardQuad::new([[0, 0], [0, UNITS]], ends), None);
}
