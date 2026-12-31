use super::*;

const MODES: [FigmaRounding; 2] = [FigmaRounding::Export, FigmaRounding::Plugin];
const HALF_ONE_BITS: u32 = 0x3C00;
const HALF_SCALE: u128 = 1 << 24;

type Rational = (u128, u128);

fn half_in_subnormal_units(bits: u32) -> u128 {
    let (exponent, mantissa) = (bits >> 10, u128::from(bits & 0x3FF));
    match exponent {
        0 => mantissa,
        _ => (1024 + mantissa) << (exponent - 1),
    }
}

/// Searches every half float up to 1 for the nearest one, ties to the even pattern.
fn searched_half((numerator, denominator): Rational) -> Rational {
    let target = numerator * HALF_SCALE;
    let (mut low, mut high) = (0, HALF_ONE_BITS);
    while high - low > 1 {
        let middle = u32::midpoint(low, high);
        if half_in_subnormal_units(middle) * denominator <= target {
            low = middle;
        } else {
            high = middle;
        }
    }
    let below = target.abs_diff(half_in_subnormal_units(low) * denominator);
    let above = target.abs_diff(half_in_subnormal_units(high) * denominator);
    let take_high = above < below || (above == below && high.is_multiple_of(2));
    let nearest = if take_high { high } else { low };
    (half_in_subnormal_units(nearest), HALF_SCALE)
}

/// Rounds a positive rational below 2^24 to 24 significant bits, ties to even.
fn rational_f32((numerator, denominator): Rational) -> Rational {
    let mut shift = 0;
    while (numerator << shift) < (denominator << 23) {
        shift += 1;
    }
    let (floor, rest) = (
        (numerator << shift) / denominator,
        (numerator << shift) % denominator,
    );
    let up = match (2 * rest).cmp(&denominator) {
        std::cmp::Ordering::Less => 0,
        std::cmp::Ordering::Equal => floor % 2,
        std::cmp::Ordering::Greater => 1,
    };
    (floor + up, 1 << shift)
}

fn rational_lin(value: Rational, mode: FigmaRounding) -> Rational {
    match mode {
        FigmaRounding::Export => searched_half(value),
        FigmaRounding::Plugin => value,
    }
}

/// Nearest byte of floor(value * 4096) / 4096, exact halves down.
fn rational_store((numerator, denominator): Rational) -> u8 {
    let level = (numerator * 4096 / denominator).min(4096);
    let twice_error = |byte: u8| (level * 255).abs_diff(u128::from(byte) * 4096);
    (0..=255).min_by_key(|&byte| twice_error(byte)).unwrap()
}

fn is_nearest(rounded: u32, numerator: u32, denominator: u32) -> bool {
    2 * (rounded * denominator).abs_diff(numerator) < denominator
}

fn reference_unpremultiply(colour: u8, alpha: u8, mode: FigmaRounding) -> u8 {
    match (colour, alpha) {
        (_, 255) => return colour,
        (0, _) => return 0,
        _ if colour > alpha => return 255,
        _ => {}
    }
    let unit = |byte: u8| rational_f32(rational_lin((u128::from(byte), 255), mode));
    let (colour, alpha) = (unit(colour), unit(alpha));
    let inverse = rational_f32((alpha.1, alpha.0));
    rational_store(rational_f32((colour.0 * inverse.0, colour.1 * inverse.1)))
}

#[test]
fn store_matches_the_rational_rule_at_every_level_boundary() {
    for level in 0..=4096_u16 {
        let value = f32::from(level) / 4096.0;
        assert_eq!(store(value), rational_store((level.into(), 4096)));
        if level > 0 {
            assert_eq!(
                store(value.next_down()),
                rational_store((u128::from(level) - 1, 4096)),
                "below level {level}"
            );
        }
    }
}

#[test]
fn store_clamps_and_keeps_every_byte() {
    for (value, expected) in [
        (-1.0, 0),
        (f32::NEG_INFINITY, 0),
        (1.0 + 1.0 / 65_536.0, 255),
        (7.0, 255),
        (f32::INFINITY, 255),
    ] {
        assert_eq!(store(value), expected, "{value}");
    }
    for byte in 0..=255 {
        assert_eq!(store(f32::from(byte) / 255.0), byte);
    }
}

#[test]
fn over_matches_the_rational_rule_for_every_destination_and_alpha() {
    for destination in 0..=255 {
        for alpha in 0..=255 {
            let colours = [0, alpha / 2, 255];
            let source = [colours[0], colours[1], colours[2], alpha];
            let out = over(source, [destination; 4]);
            let numerator = u32::from(destination) * (255 - u32::from(alpha));
            let backdrop = (0..=255)
                .find(|&byte| is_nearest(byte, numerator, 255))
                .unwrap();
            for channel in 0..4 {
                let expected = (u32::from(source[channel]) + backdrop).min(255);
                assert_eq!(
                    u32::from(out[channel]),
                    expected,
                    "d {destination} a {alpha} channel {channel}"
                );
            }
        }
    }
}

#[test]
fn the_dither_moves_every_alpha_but_1() {
    const LARGEST: f32 = 257.0 / 65_536.0;
    let stored = |alpha: f32, offset| dithered([0.0, 0.5, 1.0, alpha], offset).map(store);
    assert_eq!(stored(1.0, -LARGEST), [1, 126, 254, 255]);
    assert_eq!(stored(1.0, LARGEST), [1, 128, 255, 255]);
    // Full coverage of a fainter shadow is dithered, as material3 50732:11518 shows for 15%.
    assert_eq!(stored(0.5, -LARGEST)[3], 126);
    assert_eq!(stored(0.5, LARGEST)[3], 128);
    assert_eq!(stored(65_534.0 / 65_535.0, -LARGEST)[3], 254);
}

#[test]
fn masked_stores_the_product_of_every_pair_of_bytes() {
    for mask in 0..=255_u8 {
        for channel in 0..=255_u8 {
            let [out, ..] = masked([channel; 4], mask);
            let product = f64::from(channel) * f64::from(mask) / 65_025.0;
            assert_eq!(out, store(product as f32), "{channel} under {mask}");
        }
        assert_eq!(masked([mask; 4], 255), [mask; 4]);
        assert_eq!(masked([mask; 4], 0), [0; 4]);
    }
}

#[test]
fn a_masked_colour_never_brightens_the_same_colour_below() {
    let mut darker = 0;
    for mask in 0..=255 {
        let [out, ..] = over(masked([244, 244, 244, 255], mask), [244, 244, 244, 255]);
        assert!((243..=244).contains(&out), "{out} under {mask}");
        darker += u32::from(out == 243);
    }
    assert_eq!(darker, 10);
}

#[test]
fn fade_seeded_matches_the_rational_rule() {
    let bytes = || 0..=255_u8;
    for (opacity, layer) in bytes().flat_map(|opacity| bytes().map(move |layer| (opacity, layer))) {
        assert_eq!(fade_seeded([layer; 4], [layer; 4], opacity), [layer; 4]);
        for parent in bytes() {
            let numerator = u32::from(layer) * u32::from(opacity)
                + u32::from(parent) * (255 - u32::from(opacity));
            let [out, ..] = fade_seeded([layer; 4], [parent; 4], opacity);
            assert!(
                is_nearest(out.into(), numerator, 255),
                "l {layer} d {parent} opacity {opacity} gave {out}"
            );
        }
    }
}

#[test]
fn pass_store_matches_the_rational_rule_for_every_sum() {
    for mode in MODES {
        for (sum, &byte) in pass_store_table(mode).iter().enumerate() {
            let mean = (sum as u128 * 131_072 + 1020, 1020 * 131_072);
            let expected = rational_store(rational_lin(mean, mode));
            assert_eq!(byte, expected, "{mode:?} sum {sum}");
        }
    }
}

#[test]
fn modes_differ_on_107_pass_sums() {
    let export = pass_store_table(FigmaRounding::Export);
    let plugin = pass_store_table(FigmaRounding::Plugin);
    let differing = export.iter().zip(plugin).filter(|(a, b)| a != b).count();
    assert_eq!(differing, 107);
}

#[test]
fn pass_store_keeps_four_equal_bytes() {
    for mode in MODES {
        for byte in 0..=255 {
            assert_eq!(pass_store([byte; 4], mode), byte, "{mode:?}");
        }
    }
}

#[test]
fn pass_blend_matches_the_rational_rule_for_every_pair() {
    for PassBlendStep { weight, .. } in PASS_BLEND_STEPS {
        for pass in 0..=255 {
            for accumulated in 0..=255 {
                let out = blend_pass(pass, accumulated, weight);
                let numerator = u32::from(pass) * u32::from(weight)
                    + u32::from(accumulated) * (255 - u32::from(weight));
                assert!(
                    is_nearest(out.into(), numerator, 255),
                    "p {pass} acc {accumulated} q {weight} gave {out}"
                );
            }
        }
    }
}

#[test]
fn passes_blend_in_the_order_3_0_2_1() {
    for (passes, expected) in [
        ([255, 0, 0, 0], 64),
        ([0, 255, 0, 0], 64),
        ([0, 0, 255, 0], 64),
        ([0, 0, 0, 255], 64),
        ([255; 4], 255),
    ] {
        assert_eq!(blend_passes(passes), expected, "{passes:?}");
    }
    let by_hand = blend_pass(20, blend_pass(200, blend_pass(10, 90, 127), 85), 64);
    assert_eq!(blend_passes([10, 20, 200, 90]), by_hand);
}

#[test]
fn unpremultiply_matches_the_rational_rule_for_every_pair() {
    for mode in MODES {
        for alpha in 0..=255 {
            for colour in 0..=255 {
                let expected = reference_unpremultiply(colour, alpha, mode);
                assert_eq!(
                    unpremultiply([colour, 0, colour, alpha], mode),
                    [expected, 0, expected, alpha],
                    "{mode:?} colour {colour} alpha {alpha}"
                );
            }
        }
    }
}

/// Every pair among neighbours that take the fast path and neighbours that do not, at every place of a block.
#[test]
fn unpremultiply_pixels_equals_the_table_for_every_pair() {
    let neighbours = [[0; 4], [9, 200, 0, 255], [3, 2, 1, 7], [5, 0, 0, 0]];
    for mode in MODES {
        let table = unpremultiply_table(mode);
        let straight = |[r, g, b, a]: [u8; 4]| {
            let at = |colour: u8| table[usize::from(a) * 256 + usize::from(colour)];
            [at(r), at(g), at(b), a]
        };
        let pairs = (0..=255).flat_map(|a| (0..=255).map(move |c: u8| [c, 255 - c, 0, a]));
        let pairs: Vec<[u8; 4]> = pairs.collect();
        let check = |pixels: &[[u8; 4]]| {
            let mut fast = pixels.as_flattened().to_vec();
            unpremultiply_pixels(&mut fast, mode);
            let expected: Vec<_> = pixels.iter().copied().map(straight).collect();
            assert_eq!(fast, expected.as_flattened(), "{mode:?}");
        };
        check(&pairs);
        for neighbour in neighbours {
            for place in 0..8 {
                let mut pixels = vec![neighbour; place];
                pixels.extend(pairs.iter().flat_map(|pair| {
                    let mut block = [neighbour; 8];
                    block[0] = *pair;
                    block
                }));
                check(&pixels);
            }
        }
    }
}

#[test]
fn unpremultiply_handles_the_alpha_ends() {
    for mode in MODES {
        assert_eq!(unpremultiply([0; 4], mode), [0; 4]);
        assert_eq!(unpremultiply([1, 0, 255, 0], mode), [255, 0, 255, 0]);
        assert_eq!(unpremultiply([9, 200, 0, 255], mode), [9, 200, 0, 255]);
    }
}

#[test]
fn export_unpremultiply_multiplies_by_the_inverse() {
    let straight = |mode| unpremultiply([113, 0, 0, 241], mode)[0];
    // A direct quotient gives 120.
    assert_eq!(straight(FigmaRounding::Export), 119);
}

/// Byte of the pixel column cut by a left edge `cut` 1/8 px from the column's left.
fn edge_column(fill: u8, cut: u8, mode: FigmaRounding) -> u8 {
    blend_passes(SAMPLE_OFFSETS_SIXTEENTHS.map(|[x, _]| {
        let texel = |index: u8| {
            let inside = index * 16 + x >= cut * 4;
            if inside { fill } else { 0 }
        };
        pass_store([texel(0), texel(1), texel(0), texel(1)], mode)
    }))
}

#[test]
fn export_steps_together_give_the_predicted_calibration_row() {
    for (grey, cut, expected) in [
        (121, 6, [124, 64]),
        (123, 1, [123, 223]),
        (123, 4, [124, 127]),
        (125, 4, [126, 127]),
        (54, 3, [54, 159]),
        (115, 6, [115, 64]),
        (117, 7, [120, 32]),
        (119, 7, [120, 32]),
        (122, 6, [124, 64]),
        (124, 1, [123, 223]),
        (126, 4, [126, 127]),
        (179, 1, [179, 223]),
        (216, 3, [216, 159]),
    ] {
        let mode = FigmaRounding::Export;
        let colour = edge_column(grey, cut, mode);
        let alpha = edge_column(255, cut, mode);
        let [straight, _, _, alpha] = unpremultiply([colour, 0, 0, alpha], mode);
        assert_eq!([straight, alpha], expected, "grey {grey} cut {cut}/8");
    }
}

/// Umcode 4:612: a spread of blue at 16 % over (250, 250, 251) is (214, 222, 246) in Figma's export.
#[test]
fn a_tint_stores_each_channel_of_the_exact_product() {
    let blue = crate::ir::ColorRgba::new(27.0 / 255.0, 78.0 / 255.0, 216.0 / 255.0, 0.16);
    assert_eq!(tinted(blue, 255), [4, 12, 35, 41]);
    assert_eq!(
        over(tinted(blue, 255), [250, 250, 251, 255]),
        [214, 222, 246, 255]
    );
    assert_eq!(tinted(blue, 0), [0; 4]);
    for coverage in 0..=255 {
        let [r, g, b, a] = tinted(blue, coverage);
        assert!(r.max(g).max(b) <= a, "{coverage}");
    }
}

#[test]
fn a_sampler_reads_16_bits_and_an_export_keeps_half_floats_of_them() {
    let read = |byte: u32, mode| sampled(byte * 65_536, mode);
    for byte in 0..=255 {
        let exact = byte as f32 / 255.0;
        assert!((read(byte, FigmaRounding::Plugin) - exact).abs() < 1e-7);
        let half = read(byte, FigmaRounding::Export);
        assert_eq!(half.to_bits() & 0x1fff, 0, "{byte}");
        assert!((half - exact).abs() <= exact / 2048.0, "{byte}");
    }
    assert_eq!(
        [0, 255].map(|byte| read(byte, FigmaRounding::Export)),
        [0.0, 1.0]
    );
    // 238 of 255 are 1911.47 of 2048 parts.
    assert_eq!(read(238, FigmaRounding::Export), 1911.0 / 2048.0);
    // Halfway between two bytes lies halfway between two of the 16 bit steps, and goes up.
    let halfway = sampled(125 * 65_536 + 32_768, FigmaRounding::Plugin);
    assert_eq!(halfway, 32_254.0 / 65_535.0);
}

/// The right end of the shadow of material3 58966:3972, blur 3, whose caster ends at 1212.75 output pixels.
#[test]
fn a_box_holds_the_samples_right_of_its_left_edge_and_left_of_its_right_one() {
    let ends = SampleBox::new([10.0, 0.0, 2431.5, 7.375]);
    let held = |texel| [0, 1, 2, 3].map(|pass| ends.holds(texel, pass));
    assert_eq!(held([2430, 3]), [true; 4]);
    assert_eq!(held([2431, 3]), [true, false, true, false]);
    assert_eq!(held([2432, 3]), [false; 4]);
    // The second sample lies on the lower edge.
    assert_eq!(held([20, 7]), [true, false, false, false]);
    assert_eq!(held([9, 3]), [false; 4]);
    assert_eq!(held([10, 0]), [true; 4]);
    let on_sample = SampleBox::new([0.375, 0.0, 5.0, 5.0]);
    assert!(on_sample.holds([0, 0], 0) && !on_sample.holds([0, 0], 2));
    assert!(SampleBox::ALL.holds([-1 << 20, 1 << 20], 3));
}

#[test]
fn a_row_over_another_equals_its_pixels() {
    for alpha in 0..=255_u8 {
        for below in 0..=255_u8 {
            // Also colours above their alpha, which dither makes.
            let sources: Vec<[u8; 4]> = (0..17)
                .map(|at| [at * 15, alpha, alpha.wrapping_add(at), alpha])
                .collect();
            let mut found = vec![[below, 255 - below, below / 2, below]; sources.len()];
            let want: Vec<_> = (sources.iter().zip(&found))
                .map(|(source, below)| over(*source, *below))
                .collect();
            over_row(&sources, &mut found);
            assert_eq!(found, want, "{alpha} {below}");
        }
    }
}

#[test]
fn a_row_is_dithered_and_stored_as_its_texels() {
    let noise = noise::NoiseTile::get().unwrap();
    let edges = [
        0.0,
        1e-9,
        1.0 - 1e-6,
        1.0 - 1.0 / 4_194_304.0,
        1.0,
        1.000_001,
    ];
    let mut offsets = vec![0.0; 1100];
    for row in 0..200_u32 {
        let start = row.wrapping_mul(97).wrapping_sub(5_000);
        noise.read_row(start, row.wrapping_sub(100), &mut offsets);
        let colors: Vec<[f32; 4]> = (0..1100_u32)
            .map(|at| {
                let unit = |by: u32| (at.wrapping_mul(by) % 65_537) as f32 / 65_536.0;
                let alpha = edges.get(at as usize % 9).copied();
                let alpha = alpha.unwrap_or(unit(7_919 + row));
                [unit(104_729 + row), unit(31 * row + 1), alpha, alpha]
            })
            .collect();
        let mut found = vec![[9; 4]; colors.len()];
        store_dithered(&mut found, &colors, &offsets);
        for (at, (color, found)) in (0..).zip(colors.iter().zip(&found)) {
            let offset = noise.at(start.wrapping_add(at), row.wrapping_sub(100));
            let want = if color[3] <= 0.0 {
                [0; 4]
            } else {
                dithered(*color, offset).map(store)
            };
            assert_eq!(*found, want, "{color:?} {offset}");
        }
    }
}
