//! blend_modes.wgsl against raster/exact/blend.rs, bit for bit, on the adapter `VK_ICD_FILENAMES` selects.

use super::super::super::final_resolve::tests::adapter;
use super::exact::{PIXELS, assert_bytes, drawn};
use super::*;
use crate::ir::FigmaRounding;
use crate::raster::exact::blend;
use crate::raster::gpu::pack::blend_id;

const SOURCE: &str = concat!(
    include_str!("../exact.wgsl"),
    include_str!("../blend_modes.wgsl"),
    "
// Source and destination bytes, then the mode.
@group(0) @binding(0) var cases: texture_2d<u32>;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

fn bytes(word: u32) -> vec4<u32> {
    return (vec4<u32>(word) >> vec4<u32>(0u, 8u, 16u, 24u)) & vec4<u32>(255u);
}

@fragment
fn fs_blend(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = textureLoad(cases, vec2<i32>(pos.xy), 0);
    return blend_over_texel(at.z, units(bytes(at.x)), units(bytes(at.y)));
}
"
);

const ARITHMETIC: &str = concat!(
    include_str!("../exact.wgsl"),
    "
@group(0) @binding(0) var bits: texture_2d<u32>;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

fn shown(value: f32) -> vec4<f32> {
    let word = bitcast<u32>(value);
    return vec4<f32>((vec4<u32>(word) >> vec4<u32>(0u, 8u, 16u, 24u)) & vec4<u32>(255u)) / 255.0;
}

@fragment
fn fs_sqrt(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return shown(sqrt_exact(bitcast<f32>(textureLoad(bits, vec2<i32>(pos.xy), 0).x)));
}

@fragment
fn fs_unit(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return shown(units(vec4<u32>(0u, 255u, 7u, u32(pos.x))).a);
}
"
);

const MODES: [BlendMode; 18] = [
    BlendMode::Normal,
    BlendMode::Darken,
    BlendMode::Multiply,
    BlendMode::LinearBurn,
    BlendMode::ColorBurn,
    BlendMode::Lighten,
    BlendMode::Screen,
    BlendMode::LinearDodge,
    BlendMode::ColorDodge,
    BlendMode::Overlay,
    BlendMode::SoftLight,
    BlendMode::HardLight,
    BlendMode::Difference,
    BlendMode::Exclusion,
    BlendMode::Hue,
    BlendMode::Saturation,
    BlendMode::Color,
    BlendMode::Luminosity,
];

/// xorshift32.
struct Random(u32);

impl Random {
    fn word(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    fn bytes(&mut self) -> [u8; 4] {
        self.word().to_le_bytes()
    }

    fn special(&mut self) -> u8 {
        const LEVELS: [u8; 12] = [0, 1, 2, 63, 64, 85, 127, 128, 170, 253, 254, 255];
        LEVELS[self.word() as usize % LEVELS.len()]
    }
}

type Case = ([u8; 4], [u8; 4]);

fn premultiplied([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    let times = |v: u8| ((u32::from(v) * u32::from(a) + 127) / 255) as u8;
    [times(r), times(g), times(b), a]
}

/// `PIXELS` cases per family; each family stresses other branches of the formulas.
fn families(random: &mut Random) -> [(&'static str, Vec<Case>); 6] {
    let pairs = || (0..=255_u8).flat_map(|a| (0..=255_u8).map(move |b| (a, b)));
    let mut many = |case: fn(&mut Random) -> Case| (0..PIXELS).map(|_| case(random)).collect();
    let translucent = many(|r| (premultiplied(r.bytes()), premultiplied(r.bytes())));
    let special = many(|r| {
        let mut color = || premultiplied(std::array::from_fn(|_| r.special()));
        (color(), color())
    });
    let gray = many(|r| {
        let mut color = || {
            let ([v, a, near, _], alpha) = (r.bytes(), r.special());
            let next = v.saturating_add(near % 2);
            premultiplied([v, next, v, if a % 2 == 0 { 255 } else { alpha }])
        };
        (color(), color())
    });
    // Dither lifts colour above alpha, by little or by all of it.
    let above_alpha = many(|r| {
        let mut lifted = || {
            let ([.., by], color) = (r.bytes(), premultiplied(r.bytes()));
            let [r, g, b, a] = color;
            [r.saturating_add(by % 3), g.saturating_add(by % 2), b, a]
        };
        (lifted(), lifted())
    });
    let every_destination_and_alpha = pairs()
        .map(|(destination, alpha)| {
            let [r, g, b, _] = random.bytes();
            ([r, g, b, alpha], [destination; 4])
        })
        .collect();
    let opaque = pairs()
        .map(|(s, d)| ([s, 255 - s, s / 2, 255], [d, d / 3, 255 - d, 255]))
        .collect();
    [
        ("translucent", translucent),
        ("special levels", special),
        ("gray", gray),
        ("colour above alpha", above_alpha),
        ("every destination and alpha", every_destination_and_alpha),
        ("every opaque pair", opaque),
    ]
}

fn context(name: &str) -> Option<GpuContext> {
    let ctx = gpu_or_skip(name);
    adapter::check(name, ctx.as_ref().map(|ctx| &ctx.adapter_info)).then(|| ctx.unwrap())
}

#[test]
fn wgsl_blends_every_mode_like_the_rust_rule() {
    let Some(ctx) = context("wgsl_blends_every_mode") else {
        return;
    };
    let families = families(&mut Random(0x9e37_79b9));
    for mode in MODES {
        for (family, cases) in &families {
            for rounding in [FigmaRounding::Export, FigmaRounding::Plugin] {
                let id = blend_id(mode, rounding);
                let words = |(s, d): &Case| [u32::from_le_bytes(*s), u32::from_le_bytes(*d), id, 0];
                let inputs: Vec<u32> = cases.iter().flat_map(words).collect();
                let [actual] = drawn(&ctx, SOURCE, &inputs, ["fs_blend"]);
                let blended = |&(s, d): &Case| blend(mode, s, d, rounding);
                let expected: Vec<u8> = cases.iter().flat_map(blended).collect();
                let what = format!("{mode:?}, {rounding:?}, {family}");
                assert_bytes(&what, cases, &actual, &expected);
            }
        }
    }
}

#[test]
fn wgsl_square_roots_and_units_are_correctly_rounded() {
    let Some(ctx) = context("wgsl_square_roots_and_units") else {
        return;
    };
    let mut random = Random(0x2545_f491);
    let mut values: Vec<f32> = (1..=255_u8)
        .flat_map(|d| (1..=d).map(move |n| f32::from(n) / f32::from(d)))
        .chain([f32::MIN_POSITIVE, f32::MAX, 1.0_f32.next_down(), 4.0, 0.0])
        .collect();
    let positive = |word: u32| f32::from_bits(word % 0x7f00_0000 + 0x0080_0000);
    values.resize_with(PIXELS, || positive(random.word()));
    let inputs: Vec<u32> = values.iter().flat_map(|v| [v.to_bits(); 4]).collect();
    let [roots, units] = drawn(&ctx, ARITHMETIC, &inputs, ["fs_sqrt", "fs_unit"]);
    let expected: Vec<u8> = values.iter().flat_map(|v| v.sqrt().to_le_bytes()).collect();
    assert_bytes("square root", &values, &roots, &expected);
    let bytes: Vec<u8> = (0..PIXELS).map(|at| at as u8).collect();
    let unit = |&byte: &u8| (f32::from(byte) / 255.0).to_le_bytes();
    let expected: Vec<u8> = bytes.iter().flat_map(unit).collect();
    assert_bytes("unit", &bytes, &units, &expected);
}
