//! The export rounding written out a second time in floats, so that expected images do not come from the crate under test.

/// Nearest half float of a value from 0 to 1, ties to even; exact down to 2^-14.
fn half(value: f64) -> f64 {
    if value == 0.0 {
        return 0.0;
    }
    let unit = 2.0_f64.powi(value.log2().floor() as i32 - 10);
    (value / unit).round_ties_even() * unit
}

fn stored(value: f64) -> u8 {
    let level = (value.min(1.0) * 4096.0).floor() as u32;
    ((level * 255 + 2047) >> 12) as u8
}

/// Byte of a 2x2 block with this sum.
pub(crate) fn stored_mean(sum: u16) -> u8 {
    stored(half(f64::from(sum) / 1020.0 + 1.0 / 131_072.0))
}

fn straight(colour: u8, alpha: u8) -> u8 {
    let unit = |byte: u8| half(f64::from(f32::from(byte) / 255.0)) as f32;
    match alpha {
        0 if colour > 0 => 255,
        0 | 255 => colour,
        _ => stored(f64::from(unit(colour) * (1.0 / unit(alpha)))),
    }
}

/// The PNG pixels of a premultiplied pixmap.
pub(crate) fn png_pixels(pixmap: tiny_skia::Pixmap) -> Vec<u8> {
    let mut pixels = pixmap.take();
    for [r, g, b, a] in pixels.as_chunks_mut::<4>().0 {
        [*r, *g, *b] = [*r, *g, *b].map(|colour| straight(colour, *a));
    }
    pixels
}

/// Printed by the Python reference (`final_rule.py`, `unprem3.py`).
#[test]
fn the_second_form_gives_the_bytes_of_the_reference() {
    for (sum, byte) in [
        (0, 0),
        (2, 0),
        (58, 15),
        (246, 62),
        (278, 69),
        (286, 72),
        (482, 121),
        (510, 127),
        (602, 151),
        (990, 248),
        (1020, 255),
    ] {
        assert_eq!(stored_mean(sum), byte, "sum {sum}");
    }
    for (colour, alpha, byte) in [
        (0, 0, 0),
        (1, 0, 255),
        (1, 3, 85),
        (5, 40, 32),
        (31, 51, 155),
        (59, 64, 235),
        (1, 128, 2),
        (117, 177, 168),
        (105, 224, 120),
        (113, 241, 119),
        (253, 254, 254),
        (200, 255, 200),
    ] {
        assert_eq!(straight(colour, alpha), byte, "{colour} over {alpha}");
    }
}
