use std::fmt::Debug;
use std::str::FromStr;

use kurbo::Affine;
use tiny_skia::ColorU8;

use super::*;
use crate::raster::exact::{FigmaRounding, PASS_COUNT, blend_passes, pass_store};

/// Width, height, straight texels and the halved image, by lane D's `im13.py`; odd sizes with their edge repeated.
const LEVELS: &str = include_str!("levels.txt");
/// An opacity and the store of the bytes 0 to 255, by lane D's `NV` in f64.
const STORES: &str = include_str!("stores.txt");
/// Pixels of the pattern images in export and plugin rounding, by lane D's `calib_d.py`.
const PIXELS: &str = include_str!("pixels.txt");

fn bytes(text: &str) -> Vec<u8> {
    hex::decode(text).unwrap()
}

fn numbers<T: FromStr<Err: Debug>>(text: &str) -> Vec<T> {
    let words = text.split_whitespace();
    words.map(|word| word.parse().unwrap()).collect()
}

fn levels(size: [u32; 2]) -> ImageLevels {
    ImageLevels::new(size).unwrap()
}

fn row_bytes(size: [u32; 2]) -> usize {
    size[0] as usize * TEXEL_BYTES
}

fn halve(size: [u32; 2], image: &[u8]) -> Vec<u8> {
    let mut halving = Halving::new(size);
    let rows = image.chunks_exact(row_bytes(size));
    rows.filter_map(|row| halving.push_row(row).map(<[u8]>::to_vec))
        .flatten()
        .collect()
}

/// The test pattern of the calibration images: every texel tells where it lies.
fn pattern([x, y]: [u32; 2]) -> [u8; 4] {
    let blue = 16 * ((x >> 8) & 15) + ((y >> 8) & 15);
    [x as u8, y as u8, blue as u8, 255]
}

fn build(levels: ImageLevels, level: u32, texel: impl Fn([u32; 2]) -> [u8; 4]) -> Vec<u8> {
    let [width, height] = levels.size(0);
    let mut builder = LevelBuilder::new(levels, level).unwrap();
    let mut out = Vec::new();
    for y in 0..height {
        let row: Vec<u8> = (0..width).flat_map(|x| texel([x, y])).collect();
        let mut emit = |row: &[u8]| {
            out.extend_from_slice(row);
            Ok(())
        };
        builder.push_row(&row, &mut emit).unwrap();
    }
    out
}

#[test]
fn halved_images_equal_the_reference_script() {
    assert_eq!(LEVELS.lines().count(), 24);
    for line in LEVELS.lines() {
        let words: Vec<&str> = line.split(' ').collect();
        let size = [words[0], words[1]].map(|side| side.parse().unwrap());
        let half = halve(size, &bytes(words[2]));
        assert_eq!(half, bytes(words[3]), "{line}");
    }
}

#[test]
fn stores_equal_the_reference_script() {
    assert_eq!(STORES.lines().count(), 8);
    for line in STORES.lines() {
        let (opacity, expected) = line.split_once(' ').unwrap();
        let opacity: f32 = opacity.parse().unwrap();
        for (byte, expected) in (0..=255).zip(bytes(expected)) {
            assert_eq!(
                stored([byte; 4], opacity),
                [expected; 4],
                "{byte} {opacity}"
            );
        }
    }
}

#[test]
fn an_opaque_paint_stores_texels_unchanged() {
    for byte in 0..=255 {
        assert_eq!(stored([byte; 4], 1.0), [byte; 4]);
        assert_eq!(stored([byte; 4], 0.0), [0; 4]);
    }
}

#[test]
fn a_product_is_stored_and_an_export_reads_both_bytes_as_half_floats() {
    let [export, plugin] = [FigmaRounding::Export, FigmaRounding::Plugin].map(Premultiply::Stored);
    let mut others = [0; 2];
    for alpha in 0..=255 {
        for colour in 0..=255 {
            let texel = [colour, 0, 255, alpha];
            let product = f32::from(colour) / 255.0 * (f32::from(alpha) / 255.0);
            assert_eq!(plugin.texel(texel), [store(product), 0, alpha, alpha]);
            let decoded = ColorU8::from_rgba(colour, 0, 255, alpha).premultiply();
            let rounded = Premultiply::Rounded.texel(texel);
            assert_eq!(rounded, [decoded.red(), 0, decoded.blue(), alpha]);
            let [found, _, white, _] = export.texel(texel);
            assert_eq!(white, alpha);
            assert!(alpha < 255 || found == colour, "{colour}");
            others[0] += u32::from(found != rounded[0]);
            others[1] += u32::from(found != store(product));
        }
    }
    // Counted with half floats of numpy.
    assert_eq!(others, [2274, 922]);
}

#[test]
fn pattern_images_give_the_pixels_of_the_reference_script() {
    assert_eq!(PIXELS.lines().count(), 8);
    for line in PIXELS.lines() {
        let (head, pixels) = line.split_once(" | ").unwrap();
        let &[side, node, x, y, level] = numbers::<u32>(head).as_slice() else {
            panic!("{head}");
        };
        let image = levels([side; 2]);
        let node_to_canvas =
            Affine::new([2.0, 0.0, 0.0, 2.0, 2.0 * f64::from(x), 2.0 * f64::from(y)]);
        let space = ImageSpace::new(
            node_to_canvas,
            [node as f32; 2],
            image,
            ImagePlacement::Fill,
        )
        .unwrap();
        assert_eq!(space.level, level, "{head}");
        let texels = build(image, level, pattern);
        let sample = |canvas_texel: [i32; 2], pass: usize| {
            let [x, y] = space.texel(canvas_texel, pass).unwrap();
            let at = (y * space.size[0] + x) as usize * TEXEL_BYTES;
            let texel = [0, 1, 2, 3].map(|channel| texels[at + channel]);
            stored(Premultiply::Stored(FigmaRounding::Plugin).texel(texel), 1.0)
        };
        for pixel in pixels.split(" , ") {
            let words: Vec<&str> = pixel.split(' ').collect();
            let [x, y] = [words[0], words[1]].map(|v| 2 * v.parse::<i32>().unwrap());
            let corners = [[x, y], [x + 1, y], [x, y + 1], [x + 1, y + 1]];
            let modes = [FigmaRounding::Export, FigmaRounding::Plugin];
            // Lane D calls the plugin's rounding A and prints it first.
            for (mode, expected) in modes.into_iter().zip([words[3], words[2]]) {
                let found: [u8; 3] = std::array::from_fn(|channel| {
                    let passes: [u8; PASS_COUNT] = std::array::from_fn(|pass| {
                        pass_store(corners.map(|at| sample(at, pass)[channel]), mode)
                    });
                    blend_passes(passes)
                });
                assert_eq!(found.to_vec(), bytes(expected), "{head} {pixel} {mode:?}");
            }
        }
    }
}

#[test]
fn halving_stops_before_the_longer_side_is_256_or_less() {
    for (size, expected) in [
        ([512, 512], vec![]),
        ([511, 511], vec![]),
        ([513, 513], vec![[257, 257]]),
        ([991, 1801], vec![[496, 901], [248, 451]]),
        ([700, 700], vec![[350, 350]]),
        ([1080, 1080], vec![[540, 540], [270, 270]]),
        ([1031, 1031], vec![[516, 516], [258, 258]]),
        ([1200, 300], vec![[600, 150], [300, 75]]),
        ([1, 2000], vec![[1, 1000], [1, 500]]),
        ([1, 1], vec![]),
    ] {
        let image = levels(size);
        let sizes: Vec<_> = (1..=image.last()).map(|level| image.size(level)).collect();
        assert_eq!(sizes, expected, "{size:?}");
    }
    assert_eq!(ImageLevels::new([0, 5]), None);
    assert_eq!(levels([u32::MAX; 2]).last(), 23);
}

#[test]
fn the_level_is_the_whole_part_of_the_logarithm() {
    let image = levels([4096, 4096]);
    for (reduction, level) in [
        (0.0, 0),
        (1.999_999, 0),
        (2.0, 1),
        (3.999_999, 1),
        (4.0, 2),
        (8.0, 3),
        (1e9, 3),
        (f64::INFINITY, 3),
        (f64::NAN, 0),
        (-4.0, 0),
    ] {
        assert_eq!(image.level_for(reduction), level, "{reduction}");
    }
}

#[test]
fn the_colour_of_transparent_texels_never_shows() {
    let red = [255, 0, 0, 0];
    let green = [0, 200, 0, 255];
    assert_eq!(mean_texel([red, green, red, red]), [0, 200, 0, 64]);
    assert_eq!(mean_texel([red; 4]), [0; 4]);
    // An alpha that rounds to 0 leaves its colour without any weight in the next level.
    let faint = mean_texel([[90, 80, 70, 1], red, red, red]);
    assert_eq!(faint, [90, 80, 70, 0]);
    assert_eq!(mean_texel([faint, green, faint, faint]), [0, 200, 0, 64]);

    let image = levels([1100, 1100]);
    let checks = |[x, y]: [u32; 2]| {
        if (x / 3 + y / 5).is_multiple_of(2) {
            red
        } else {
            green
        }
    };
    let level = build(image, image.last(), checks);
    assert!(level.as_chunks::<4>().0.iter().all(|texel| texel[0] == 0));
}

#[test]
fn a_side_of_one_texel_is_halved_with_itself() {
    let texels = [10, 20, 30, 255, 20, 40, 61, 255];
    let expected = [15, 30, 46, 255];
    assert_eq!(halve([2, 1], &texels), expected);
    assert_eq!(halve([1, 2], &texels), expected);
    assert_eq!(halve([1, 1], &texels[..4]), texels[..4]);
}

/// Figma's plugin export of material3 59445:3251 shows it on an image of 991 x 1801 texels.
#[test]
fn the_last_row_and_column_of_an_odd_size_are_halved_with_themselves() {
    let texel = |[x, y]: [u32; 2]| [(10 * x) as u8, (10 * y) as u8, 0, 255];
    let image: Vec<u8> = (0..3)
        .flat_map(|y| (0..3).flat_map(move |x| texel([x, y])))
        .collect();
    let expected = [
        [5, 5, 0, 255],
        [20, 5, 0, 255],
        [5, 20, 0, 255],
        [20, 20, 0, 255],
    ];
    assert_eq!(halve([3, 3], &image), expected.concat());
}

#[test]
fn every_level_equals_the_halved_level_before() {
    for size in [[1111, 37], [530, 1063], [2050, 1], [1, 1040]] {
        let image = levels(size);
        let noise = |[x, y]: [u32; 2]| {
            (x * 7919 + y * 104_729)
                .wrapping_mul(0x9e37_79b1)
                .to_le_bytes()
        };
        assert!(image.last() >= 1);
        for level in 1..=image.last() {
            let before = build(image, level - 1, noise);
            assert_eq!(
                build(image, level, noise),
                halve(image.size(level - 1), &before),
                "{size:?} {level}"
            );
        }
    }
}

fn used_bytes(builder: &LevelBuilder) -> usize {
    let rows = builder.halvings.iter();
    let held: usize = rows
        .map(|one| one.waiting.capacity() + one.halved.capacity())
        .sum();
    held + builder.halvings.capacity() * size_of::<Halving>()
}

#[test]
fn a_builder_uses_the_memory_it_states() {
    // Sides up to four times the limit of a texture, which is 16,384.
    for size in [
        [65_536, 9],
        [40_000, 2],
        [70_000, 1],
        [700, 700],
        [1, 3000],
        [9, 9],
    ] {
        let image = levels(size);
        for level in 0..=image.last() {
            let stated = LevelBuilder::bytes(image, level);
            let mut builder = LevelBuilder::new(image, level).unwrap();
            assert_eq!(used_bytes(&builder), stated, "{size:?} {level}");
            let row = vec![7; row_bytes(size)];
            let mut rows = 0;
            for _ in 0..size[1] {
                let mut emit = |row: &[u8]| {
                    assert_eq!(row.len(), row_bytes(image.size(level)));
                    rows += 1;
                    Ok(())
                };
                builder.push_row(&row, &mut emit).unwrap();
            }
            assert_eq!(rows, image.size(level)[1], "{size:?} {level}");
            assert_eq!(used_bytes(&builder), stated, "{size:?} {level}");
            let per_halving = 8 + size_of::<Halving>();
            assert!(stated <= 12 * size[0] as usize + level as usize * per_halving);
        }
    }
}

#[test]
fn a_builder_refuses_wrong_rows_and_missing_levels() {
    let image = levels([700, 700]);
    assert!(LevelBuilder::new(image, 2).is_none());
    let mut builder = LevelBuilder::new(image, 1).unwrap();
    assert!(builder.push_row(&[0; 4], &mut |_| Ok(())).is_err());
    let row = [0; 700 * 4];
    let mut refuse = |_: &[u8]| Err(DesignError::Internal("full".to_owned()));
    assert!(builder.push_row(&row, &mut refuse).is_ok());
    assert!(builder.push_row(&row, &mut refuse).is_err());
}
