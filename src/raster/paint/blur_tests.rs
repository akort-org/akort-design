use super::*;
use tiny_skia::PremultipliedColorU8;

const MIB: usize = 1024 * 1024;

/// The original per-sample loops: the byte-exact definition of the blur.
fn reference<const C: usize>(data: &mut [u8], w: usize, h: usize, sigma: f32) {
    let kernel = build_gaussian_kernel(sigma);
    let radius = (kernel.len() / 2) as isize;
    if radius == 0 {
        return;
    }
    let mut pass = |vertical: bool| {
        let src = data.to_vec();
        for y in 0..h {
            for x in 0..w {
                let mut acc = [0.0_f32; C];
                for (ki, &weight) in kernel.iter().enumerate() {
                    let d = ki as isize - radius;
                    let (sx, sy) = if vertical {
                        (x, (y as isize + d).clamp(0, h as isize - 1) as usize)
                    } else {
                        ((x as isize + d).clamp(0, w as isize - 1) as usize, y)
                    };
                    for (c, sum) in acc.iter_mut().enumerate() {
                        *sum += f32::from(src[(sy * w + sx) * C + c]) * weight;
                    }
                }
                let a = acc[C - 1].round().clamp(0.0, 255.0) as u8;
                for (c, sum) in acc.iter().enumerate() {
                    data[(y * w + x) * C + c] = sum.round().clamp(0.0, f32::from(a)) as u8;
                }
                data[(y * w + x) * C + C - 1] = a;
            }
        }
    };
    pass(false);
    pass(true);
}

fn noise(seed: u32) -> impl FnMut() -> u8 {
    let mut state = seed.wrapping_mul(0x9E37_79B9) | 1;
    move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        (state >> 24) as u8
    }
}

fn premultiply(data: &mut [u8]) {
    for px in data.as_chunks_mut::<4>().0 {
        let a = px[3];
        px[..3].iter_mut().for_each(|c| *c = (*c).min(a));
    }
}

fn patterns<const C: usize>(w: usize, h: usize) -> Vec<(&'static str, Vec<u8>)> {
    let len = w * h * C;
    let shape = |inside: &dyn Fn(usize, usize) -> bool| -> Vec<u8> {
        (0..len)
            .map(|i| {
                let px = i / C;
                let c = i % C;
                if inside(px % w, px / w) {
                    [90, 200, 17, 255][c + 4 - C]
                } else {
                    0
                }
            })
            .collect()
    };
    let mut rng = noise((w * 31 + h) as u32);
    let mut dense: Vec<u8> = (0..len).map(|_| rng()).collect();
    let mut sparse: Vec<u8> = (0..len)
        .map(|i| if i % 97 < C { rng() } else { 0 })
        .collect();
    let mut flat = vec![255_u8; len];
    if C == 4 {
        premultiply(&mut dense);
        premultiply(&mut sparse);
        flat.as_chunks_mut::<4>().0.fill([3, 128, 254, 254]);
    }
    vec![
        ("dense", dense),
        ("sparse", sparse),
        ("flat", flat),
        ("zero", vec![0; len]),
        (
            "rect",
            shape(&|x, y| x >= w / 4 && x < w - w / 4 && y >= h / 4 && y < h - h / 4),
        ),
        ("left edge", shape(&|x, _| x == 0)),
        ("right edge", shape(&|x, _| x == w - 1)),
        ("top edge", shape(&|_, y| y == 0)),
        ("bottom edge", shape(&|_, y| y == h - 1)),
        (
            "hole",
            shape(&|x, y| x.abs_diff(w / 2) > 5 || y.abs_diff(h / 2) > 5),
        ),
    ]
}

fn check<const C: usize>(w: usize, h: usize, sigma: f32, worker_counts: &[usize]) {
    for (name, input) in patterns::<C>(w, h) {
        let mut want = input.clone();
        reference::<C>(&mut want, w, h, sigma);
        for &workers in worker_counts {
            let mut got = input.clone();
            let budget = RequestMemoryBudget::new(64 * MIB);
            blur_plane::<C>(&mut got, w, h, sigma, &budget, |_| workers).unwrap();
            assert!(
                got == want,
                "{name} {w}x{h}x{C} sigma={sigma} workers={workers}"
            );
            assert_eq!(budget.current_bytes(), 0);
        }
    }
}

#[test]
fn blur_matches_the_reference_loops_byte_for_byte() {
    let sizes = [
        (1, 1),
        (1, 90),
        (90, 1),
        (2, 3),
        (31, 33),
        (32, 64),
        (65, 130),
        (257, 40),
        (300, 21),
    ];
    for (w, h) in sizes {
        for sigma in [0.06, 0.4, 1.0, 2.7, 9.5, 24.0] {
            check::<1>(w, h, sigma, &[1, 3]);
            check::<4>(w, h, sigma, &[1, 3]);
        }
    }
}

#[test]
fn blur_matches_the_reference_at_the_radius_cap() {
    for sigma in [85.0, 85.4, 400.0, 4096.0] {
        check::<1>(150, 70, sigma, &[1, 2]);
        check::<4>(70, 90, sigma, &[1, 2]);
    }
}

#[test]
fn blur_is_independent_of_the_worker_count() {
    check::<1>(140, 67, 6.0, &[1, 2, 5, 12, 67, 500]);
    check::<4>(40, 67, 6.0, &[1, 2, 5, 12, 67, 500]);
}

#[test]
fn quantize_equals_round_and_clamp() {
    let mut probes = vec![
        0.499_999_97_f32,
        0.5,
        254.499_98,
        254.5,
        255.0,
        255.01,
        256.7,
    ];
    for whole in 0_u16..256 {
        let half = f32::from(whole) + 0.5;
        probes.extend([f32::from(whole), half, half.next_up(), half.next_down()]);
    }
    for chunk in probes.chunks(LANES) {
        let mut sums = [0.0; LANES];
        sums[..chunk.len()].copy_from_slice(chunk);
        let mut got = [0_u8; LANES];
        quantize(&sums, &mut got);
        assert_eq!(got, sums.map(|s| s.round().clamp(0.0, 255.0) as u8));
    }
}

#[test]
fn a_tight_budget_blurs_with_fewer_workers_and_still_enforces_the_plane() {
    let (w, h) = (64, 64);
    let (_, input) = patterns::<1>(w, h).remove(0);
    let mut want = input.clone();
    reference::<1>(&mut want, w, h, 4.0);

    let mut got = input.clone();
    let exact = RequestMemoryBudget::new(w * h);
    blur_plane::<1>(&mut got, w, h, 4.0, &exact, |_| 8).unwrap();
    assert_eq!(got, want);
    assert_eq!(exact.peak_bytes(), w * h);

    let short = RequestMemoryBudget::new(w * h - 1);
    let mut untouched = input.clone();
    assert!(blur_plane::<1>(&mut untouched, w, h, 4.0, &short, |_| 8).is_err());
    assert_eq!(untouched, input);
}

#[test]
fn blurred_pixmaps_stay_premultiplied() {
    let mut pixmap = Pixmap::new(48, 48).unwrap();
    let ink = PremultipliedColorU8::from_rgba(200, 10, 90, 201).unwrap();
    pixmap.pixels_mut()[48 * 20 + 11] = ink;
    pixmap.pixels_mut()[48 * 21 + 12] = ink;
    gaussian_blur_pixmap(&mut pixmap, 1.5, &RequestMemoryBudget::new(MIB)).unwrap();
    assert!(pixmap.pixels().iter().any(|px| px.alpha() > 0));
    assert!(
        pixmap
            .pixels()
            .iter()
            .all(|px| px.red().max(px.green()).max(px.blue()) <= px.alpha())
    );
}

/// The rule itself: every tap that lies inside, weighed and divided at once.
fn direct(pixels: &[[u8; 4]], cover: &[u8], [w, h]: [i32; 2], sigma: f32) -> Vec<[f32; 4]> {
    let reach = (sigma * 3.0).ceil() as i32;
    let weight = |d: i32| (-(d * d) as f32 / (2.0 * sigma * sigma)).exp();
    let mut out = Vec::new();
    for (y, x) in (0..h).flat_map(|y| (0..w).map(move |x| (y, x))) {
        let (mut sum, mut all) = ([0.0_f32; 4], 0.0_f32);
        for v in (y - reach).max(0)..=(y + reach).min(h - 1) {
            for u in (x - reach).max(0)..=(x + reach).min(w - 1) {
                let at = (v * w + u) as usize;
                let weight = weight(v - y) * weight(u - x);
                all += weight * f32::from(cover[at]) / 255.0;
                for (sum, byte) in sum.iter_mut().zip(pixels[at]) {
                    *sum += weight * f32::from(byte);
                }
            }
        }
        out.push(sum.map(|sum| if all > 0.0 { sum / all } else { 0.0 }));
    }
    out
}

#[test]
fn a_covered_blur_weighs_only_what_is_there_in_every_strip() {
    let budget = RequestMemoryBudget::new(16 * 1024 * 1024);
    // One strip and three, with a reach below and above the width of a strip.
    for ([w, h], sigma) in [
        ([40_u32, 30_u32], 4.0),
        ([300, 20], 5.0),
        ([290, 12], 50.0),
        ([150, 200], 3.0),
    ] {
        let at = |index: usize| (index as u32 % w, index as u32 / w);
        // The lower half is flat, so that the shortcuts take part.
        let ink = |index: usize| {
            let (x, y) = at(index);
            if y > h / 2 {
                return [90, 200, 10, 255];
            }
            [
                (x * 7 % 256) as u8,
                (y * 11 % 256) as u8,
                (x * y % 256) as u8,
                255,
            ]
        };
        let count = (w * h) as usize;
        for is_cut in [false, true] {
            let cover: Vec<u8> = (0..count)
                .map(|index| {
                    if is_cut && at(index).0 > w / 2 + at(index).1 {
                        0
                    } else {
                        255
                    }
                })
                .collect();
            let ink: Vec<[u8; 4]> = (0..count)
                .map(|index| if cover[index] > 0 { ink(index) } else { [0; 4] })
                .collect();
            let expected = direct(&ink, &cover, [w as i32, h as i32], sigma);
            let mut modes = vec![Coverage::Alpha, Coverage::Plane(&cover)];
            if !is_cut {
                modes.push(Coverage::Full);
            }
            for coverage in modes {
                let mut pixmap = Pixmap::new(w, h).unwrap();
                pixmap.data_mut().copy_from_slice(ink.as_flattened());
                blur_covered_pixmap(&mut pixmap, coverage, sigma, &budget).unwrap();
                let found = pixmap.data().as_chunks::<4>().0;
                for (index, (found, expected)) in found.iter().zip(&expected).enumerate() {
                    // Nothing shows where the whole kernel is cut off.
                    let off = found
                        .iter()
                        .zip(expected)
                        .map(|(a, b)| (f32::from(*a) - b).abs());
                    let off = off.fold(0.0, f32::max);
                    assert!(off <= 0.6, "{w}x{h}, cut {is_cut}, {:?}: {off}", at(index));
                }
            }
        }
    }
    assert_eq!(budget.current_bytes(), 0);
}
