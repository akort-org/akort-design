use std::fmt::Debug;
use std::str::FromStr;

use super::super::noise::NoiseTile;
use super::*;

const MODES: [FigmaRounding; 2] = [FigmaRounding::Export, FigmaRounding::Plugin];

/// Printed by the reference script of the rule: a list of stops, its opacity, then its samples as
/// `t`, noise units, sampled colour, export texel and plugin texel.
const REFERENCE: &str = include_str!("reference.txt");

fn color([r, g, b, a]: [f32; 4]) -> ColorRgba {
    ColorRgba::new(r, g, b, a)
}

fn table(stops: &[(f32, [f32; 4])]) -> GradientTable {
    table_of(GradientShape::Linear, stops)
}

fn table_of(shape: GradientShape, stops: &[(f32, [f32; 4])]) -> GradientTable {
    let stops = stops.iter().map(|&(at, channels)| (at, color(channels)));
    GradientTable::new(shape, stops).unwrap()
}

fn position_of(t: f32) -> u32 {
    (f64::from(t) * f64::from(POSITION_ONE) + 0.5).floor() as u32
}

/// xorshift32.
struct Random(u32);

impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    fn below(&mut self, end: u32) -> u32 {
        self.next() % end
    }
}

fn numbers<T: FromStr<Err: Debug>>(text: &str) -> Vec<T> {
    let words = text.split_whitespace();
    words.map(|word| word.parse().unwrap()).collect()
}

fn parsed_stops(text: &str) -> Vec<(f32, [f32; 4])> {
    let values: Vec<f32> = numbers(text);
    let stops = values.as_chunks::<5>().0.iter();
    stops.map(|&[at, r, g, b, a]| (at, [r, g, b, a])).collect()
}

#[test]
fn texels_equal_the_reference_script() {
    let (mut lists, mut samples, mut differing_modes) = (0, 0, 0);
    let mut current = table(&[(0.0, [0.0; 4])]);
    let mut opacity = 1.0;
    for line in REFERENCE.lines() {
        if let Some(stops) = line.strip_prefix("stops ") {
            current = table(&parsed_stops(stops));
            lists += 1;
        } else if let Some(value) = line.strip_prefix("opacity ") {
            opacity = value.parse().unwrap();
        } else {
            let (t, rest) = line.split_once(' ').unwrap();
            let values: Vec<u32> = numbers(rest);
            let sampled = current.sample(position_of(t.parse().unwrap()));
            assert_eq!(sampled, values[1..5], "{line}");
            for (mode, expected) in MODES.into_iter().zip([&values[5..9], &values[9..13]]) {
                let texel = dithered_texel(sampled, opacity, values[0], mode).map(u32::from);
                // The script also dithers an opaque alpha, unlike Figma.
                let is_opaque = sampled[3] == OPAQUE && opacity >= 1.0;
                let alpha = if is_opaque { 255 } else { expected[3] };
                assert_eq!(texel[..3], expected[..3], "{mode:?} {line}");
                assert_eq!(texel[3], alpha, "{mode:?} {line}");
            }
            samples += 1;
            differing_modes += u32::from(values[5..9] != values[9..13]);
        }
    }
    assert_eq!((lists, samples), (40, 160));
    assert!(differing_modes >= 5, "{differing_modes}");
}

#[test]
fn stops_are_clamped_and_sorted_and_the_later_of_equal_positions_wins() {
    let [red, green, blue, white] = [
        [1.0, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 1.0],
        [0.0, 0.0, 1.0, 1.0],
        [1.0; 4],
    ];
    let sorted = table(&[(0.0, red), (0.4, green), (0.4, blue), (1.0, white)]);
    let shuffled = table(&[(7.0, white), (0.4, green), (-3.0, red), (0.4, blue)]);
    assert_eq!(sorted, shuffled);
    assert_eq!(
        table(&[(f32::NAN, red), (1.0, white)]),
        table(&[(0.0, red), (1.0, white)])
    );

    let hard = table(&[(0.0, red), (0.0, green), (1.0, blue), (1.0, white)]);
    assert_eq!(hard.sample(0), [0, 65_535, 0, 65_535]);
    assert_eq!(hard.sample(POSITION_ONE), [65_535; 4]);

    let vivid = table(&[(0.5, [2.0, -1.0, 0.5, 9.0])]);
    assert_eq!(vivid, table(&[(0.5, [1.0, 0.0, 0.5, 1.0])]));
    assert!(GradientTable::new(GradientShape::Linear, []).is_none());
}

/// The oracle's cell angular-inner: black at 0.2 and white at 0.7.
#[test]
fn an_angular_gradient_runs_on_around_the_circle() {
    let (black, white) = ([0.0, 0.0, 0.0, 1.0], [1.0; 4]);
    let stops = [(0.2, black), (0.7, white)];
    let circle = table_of(GradientShape::Angular, &stops);
    for (at, grey) in [
        (0.0, 0.4),
        (0.1, 0.2),
        (0.45, 0.5),
        (0.7, 1.0),
        (0.95, 0.5),
        (1.0, 0.4),
    ] {
        let found = f64::from(circle.sample(position_of(at))[0]) / 65_535.0;
        assert!((found - grey).abs() < 1e-3, "{at}: {found} is not {grey}");
    }
    assert_eq!(table(&stops).sample(0), [0, 0, 0, 65_535]);
    let whole = [(0.0, black), (0.6, white), (1.0, white)];
    assert_eq!(table_of(GradientShape::Angular, &whole), table(&whole));
    let one = [(0.5, white)];
    assert_eq!(table_of(GradientShape::Angular, &one), table(&one));
}

#[test]
fn storage_words_hold_two_channels_each() {
    let table = table(&[(0.0, [0.1, 0.2, 0.3, 0.9]), (1.0, [0.8, 0.7, 0.6, 0.4])]);
    let bytes = table.to_storage_bytes();
    assert_eq!(bytes.len(), TABLE_ENTRIES * 8);
    let words: Vec<u32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| u32::from_le_bytes(*word))
        .collect();
    for (words, entry) in words.as_chunks::<2>().0.iter().zip(&table.entries) {
        let unpacked = [
            words[0] & 0xffff,
            words[0] >> 16,
            words[1] & 0xffff,
            words[1] >> 16,
        ];
        assert_eq!(unpacked, entry.map(u32::from));
    }
}

/// Nearest half float of an f32 from 2^-24 to 1, ties to even.
fn real_half_float(value: f32) -> f64 {
    let exponent = (value.to_bits() >> 23) as i32 - 127;
    let unit = 2_f64.powi(exponent.max(-14) - 10);
    (f64::from(value) / unit).round_ties_even() * unit
}

#[test]
fn integer_half_floats_equal_real_ones_for_every_input() {
    for sampled in 0..=65_535 {
        let expected = real_half_float(sampled as f32 / 65_535.0);
        let found = f64::from(unit_color(sampled, FigmaRounding::Export));
        assert_eq!(found, expected, "{sampled}");
        assert_eq!(f64::from(half_float(sampled)), expected * 65_536.0);
    }
}

#[test]
fn three_exact_products_give_the_correctly_rounded_quotient() {
    for sampled in 0..=65_535 {
        let expected = sampled as f32 / 65_535.0;
        assert_eq!(unit_color(sampled, FigmaRounding::Plugin), expected);
    }
}

/// `floor(4096 * |sum|)` of a colour and its dither in whole numbers of 2^-80, at most 4096.
fn rational_level(color: f32, noise: u32, mode: FigmaRounding, opacity: f32) -> u32 {
    let units = |value: f32| {
        let scaled = f64::from(value) * 2_f64.powi(80);
        assert_eq!(scaled.fract(), 0.0);
        scaled as i128
    };
    let dither = (2 * i128::from(noise) - i128::from(NOISE_ONE)) * 257;
    let sum = if mode == FigmaRounding::Export && opacity == 1.0 {
        units(color) + (dither << 44)
    } else {
        let offset = (dither as f64 / 2_f64.powi(36)) as f32;
        units((f64::from(color) + f64::from(offset)) as f32)
    };
    (sum.unsigned_abs() >> 68).min(4096) as u32
}

/// The byte nearest to `level / 4096`; an exact half goes down.
fn rational_store(level: u32) -> u8 {
    let error = |byte: u8| (level * 255).abs_diff(u32::from(byte) * 4096);
    (0..=255).min_by_key(|&byte| error(byte)).unwrap()
}

#[test]
fn dithered_store_equals_the_rational_reference_on_random_inputs() {
    let mut random = Random(0x9e37_79b9);
    let stored: Vec<u8> = (0..=4096).map(rational_store).collect();
    for index in 0..400_000 {
        // Every other colour is dark, where the dither can make the sum negative.
        let end = if index % 2 == 0 { 65_536 } else { 400 };
        let sampled = std::array::from_fn(|_| random.below(end));
        let noise = random.below(NOISE_ONE);
        let opacity = match index % 3 {
            0 => 1.0,
            _ => random.below(1 << 24) as f32 / (1 << 24) as f32,
        };
        for mode in MODES {
            let texel = dithered_texel(sampled, opacity, noise, mode);
            let color = sampled.map(|channel| unit_color(channel, mode) * opacity);
            let mut expected = if color[3] == 0.0 {
                [0; 4]
            } else {
                color.map(|channel| stored[rational_level(channel, noise, mode, opacity) as usize])
            };
            if sampled[3] == OPAQUE && opacity >= 1.0 {
                expected[3] = 255;
            }
            assert_eq!(texel, expected, "{sampled:?} {opacity} {noise} {mode:?}");
        }
    }
}

#[test]
fn opaque_paint_follows_the_integer_dither_of_the_rule() {
    let mut random = Random(0x1234_5678);
    for sampled in 0..=65_535 {
        let color = half_float(sampled);
        for _ in 0..16 {
            let noise = random.below(NOISE_ONE);
            let dither = i64::from(2 * noise) * 257 - (257 << 20);
            let (whole, rest) = (dither >> 20, i64::from(dither & 0xf_ffff != 0));
            let sum = i64::from(color) + whole;
            let level = if sum >= 0 {
                sum >> 4
            } else {
                (-sum - rest) >> 4
            };
            let found = dithered_level(color, noise);
            assert_eq!(i64::from(found), level, "{color} {noise}");
        }
    }
}

#[test]
fn transparent_colours_get_no_dither() {
    for mode in MODES {
        for noise in [0, NOISE_ONE / 2, NOISE_ONE - 1] {
            assert_eq!(dithered_texel([0; 4], 1.0, noise, mode), [0; 4]);
            assert_eq!(dithered_texel([65_535; 4], 0.0, noise, mode), [0; 4]);
        }
        assert_eq!(dithered_texel([0, 0, 0, 1], 1.0, 0, mode), [1; 4]);
        assert_eq!(
            dithered_texel([65_535; 4], 1.0, 0, mode),
            [254, 254, 254, 255]
        );
    }
}

#[test]
fn only_an_opaque_colour_under_a_full_opacity_keeps_its_alpha() {
    for mode in MODES {
        for (alpha, opacity, stored) in
            [(65_535, 1.0, 255), (65_534, 1.0, 254), (65_535, 0.999, 254)]
        {
            let texel = dithered_texel([0, 0, 0, alpha], opacity, 0, mode);
            assert_eq!(texel[3], stored, "{mode:?} {alpha} {opacity}");
        }
    }
}

#[test]
fn dither_offsets_equal_those_of_the_tile() {
    let tile = NoiseTile::get().unwrap();
    for (&units, &offset) in tile.units().iter().zip(tile.offsets()) {
        assert_eq!(dither_offset(units), offset, "{units}");
    }
}
