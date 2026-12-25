//! adjust.wgsl against `Adjustments::color`, to the bit.

use super::exact::{PIXELS, drawn};
use super::*;
use crate::ir::ImageFilters;
use crate::raster::exact::image_levels::Adjustments;

const AMOUNTS: [f32; 4] = [-1.0, -0.5, 0.25, 0.5];

const SOURCE: &str = concat!(
    include_str!("../exact.wgsl"),
    include_str!("../adjust.wgsl"),
    "
@group(0) @binding(0) var bits: texture_2d<u32>;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

fn channel(pos: vec4<f32>, c: u32) -> vec4<f32> {
    let texel = textureLoad(bits, vec2<i32>(pos.xy), 0);
    var amounts = array<f32, 4>(-1.0, -0.5, 0.25, 0.5);
    let amount = amounts[texel.w & 3u];
    var by = array<f32, 7>();
    for (var i = 0u; i < 7u; i++) {
        if (((texel.w >> (2u + i)) & 1u) != 0u) {
            by[i] = amount;
        }
    }
    by[1] = unfused1(by[1] * 0.3);
    let settings = Adjustments(by[0], by[1], by[2], by[3], by[4], by[5], by[6]);
    let found = bitcast<u32>(adjusted(bitcast<vec3<f32>>(texel.xyz), settings)[c]);
    let bytes = (vec4<u32>(found) >> vec4<u32>(0u, 8u, 16u, 24u)) & vec4<u32>(255u);
    return vec4<f32>(bytes) / 255.0;
}

@fragment
fn fs_red(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return channel(pos, 0u);
}

@fragment
fn fs_green(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return channel(pos, 1u);
}

@fragment
fn fs_blue(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return channel(pos, 2u);
}
"
);

#[test]
fn the_shader_adjusts_colours_as_the_rust_rule_does() {
    let Some(ctx) = hardware_or_skip("the_shader_adjusts_colours") else {
        return;
    };
    let mut state = 1_u32;
    let mut next = || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        state >> 8
    };
    let special = [0.0, 1.0, 0.5, 1e-13, 1.0 / 255.0];
    let mut inputs = Vec::with_capacity(PIXELS * 4);
    for pixel in 0..PIXELS {
        for _ in 0..3 {
            let value = match next() % 8 {
                0 => special[next() as usize % special.len()],
                _ => next() as f32 / (1 << 24) as f32,
            };
            inputs.push(value.to_bits());
        }
        // Each adjustment alone for most pixels, else any set of them.
        let used = if pixel % 4 < 3 {
            1 << (pixel / 4 % 7)
        } else {
            next() & 127
        };
        inputs.push(used << 2 | next() & 3);
    }
    let found = drawn(&ctx, SOURCE, &inputs, ["fs_red", "fs_green", "fs_blue"]);
    for (pixel, input) in inputs.as_chunks::<4>().0.iter().enumerate() {
        let color = [0, 1, 2].map(|c: usize| f32::from_bits(input[c]));
        let amount = AMOUNTS[input[3] as usize & 3];
        let at = |index: u32| {
            if input[3] >> (2 + index) & 1 == 1 {
                amount
            } else {
                0.0
            }
        };
        let filters = ImageFilters {
            exposure: at(0),
            contrast: at(1),
            saturation: at(2),
            temperature: at(3),
            tint: at(4),
            highlights: at(5),
            shadows: at(6),
        };
        let expected = match Adjustments::new(filters) {
            Some(adjustments) => adjustments.color(color),
            None => continue,
        };
        let found = [0, 1, 2].map(|c: usize| {
            let bytes = found[c].as_chunks::<4>().0[pixel];
            f32::from_bits(u32::from_le_bytes(bytes))
        });
        let bits = |color: [f32; 3]| color.map(f32::to_bits);
        assert_eq!(
            bits(found),
            bits(expected),
            "{color:?} {filters:?}: {found:?} {expected:?}"
        );
    }
}
