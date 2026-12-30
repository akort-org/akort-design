//! The rules in exact.wgsl against the Rust functions they stand for, on the adapter `VK_ICD_FILENAMES` selects.

use super::super::super::final_resolve::tests::adapter;
use super::super::super::pipelines::{
    LazyShader, Program, Target, bind_group_layout, texture_type,
};
use super::*;
use crate::raster::exact::gradient::turn_of;
use crate::raster::exact::{SAMPLE_OFFSETS_SIXTEENTHS, over, store};

const SIDE: u32 = 256;
pub(super) const PIXELS: usize = (SIDE * SIDE) as usize;
const THRESHOLDS: usize = 255;
/// Inputs around each threshold of `store`; one more run of this length holds special values.
const NEIGHBOURS: usize = PIXELS * 4 / (THRESHOLDS + 1);

const SOURCE: &str = concat!(
    include_str!("../exact.wgsl"),
    "
@group(0) @binding(0) var bits: texture_2d<u32>;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

@fragment
fn fs_store(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let value = bitcast<vec4<f32>>(textureLoad(bits, vec2<i32>(pos.xy), 0));
    return vec4<f32>(store(value)) / 255.0;
}

@fragment
fn fs_over(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<u32>(pos.xy);
    return vec4<f32>(over(vec4<u32>(0u, at.y / 2u, 255u, at.y), vec4<u32>(at.x))) / 255.0;
}

@fragment
fn fs_turn(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let point = bitcast<vec4<f32>>(textureLoad(bits, vec2<i32>(pos.xy), 0)).xy;
    let turn = bitcast<u32>(turn_of(point));
    let bytes = (vec4<u32>(turn) >> vec4<u32>(0u, 8u, 16u, 24u)) & vec4<u32>(255u);
    return vec4<f32>(bytes) / 255.0;
}

@fragment
fn fs_sample_offset(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(sample_offset(u32(pos.x) & 3u) * 16.0, 0.0, 0.0) / 255.0;
}
"
);

/// Draws one `SIDE`x`SIDE` image per entry point; `inputs` holds the bits of four floats per pixel.
pub(super) fn drawn<const N: usize>(
    ctx: &GpuContext,
    source: &str,
    inputs: &[u32],
    entries: [&'static str; N],
) -> [Vec<u8>; N] {
    let device = &ctx.device;
    let texture = |format, usage| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: SIDE,
                height: SIDE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
    };
    let (_, messages) = compile(ctx, "exact.wgsl", source);
    assert!(messages.is_empty(), "{messages:#?}");
    let bits = texture(
        TextureFormat::Rgba32Uint,
        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
    );
    let bytes: Vec<u8> = inputs.iter().flat_map(|bits| bits.to_le_bytes()).collect();
    let rows = wgpu::TexelCopyBufferLayout {
        offset: 0,
        bytes_per_row: Some(SIDE * 16),
        rows_per_image: None,
    };
    ctx.queue
        .write_texture(bits.as_image_copy(), &bytes, rows, bits.size());
    let layout = bind_group_layout(
        device,
        "exact",
        &[texture_type(wgpu::TextureSampleType::Uint, false)],
    );
    let view = bits.create_view(&Default::default());
    let group = bind(ctx, &layout, &[BindingResource::TextureView(&view)]);
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let program = Program::fullscreen(
        &LazyShader::new(device, "exact.wgsl", source.to_owned()),
        &layout,
        "vs_fullscreen",
    );
    entries.map(|entry| {
        let target = texture(
            COLOR_FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        checked(ctx, entry, || {
            let pipeline = program.pipeline(entry, entry, Target::single(COLOR_FORMAT));
            let mut encoder = device.create_command_encoder(&Default::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.create_view(&Default::default()),
                    depth_slice: None,
                    resolve_target: None,
                    ops: cleared(Color::TRANSPARENT),
                })],
                ..Default::default()
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.draw(0..3, 0..1);
            drop(pass);
            ctx.queue.submit([encoder.finish()]);
        });
        let budget = RequestMemoryBudget::new(MIB);
        let vram = ctx.vram_budget();
        let read = readback_texture_rgba_blocking(ctx, vram, &budget, &target, SIDE, SIDE, None);
        assert_healthy(ctx);
        read.unwrap().0
    })
}

/// The smallest value that `store` turns into each byte above 0.
fn thresholds() -> Vec<f32> {
    let levels = (1..=4096).map(|level| level as f32 / 4096.0);
    levels
        .filter(|&level| store(level) != store(level.next_down()))
        .collect()
}

fn special_values() -> Vec<f32> {
    let mut values = vec![
        0.0,
        f32::from_bits(1),
        f32::MIN_POSITIVE,
        f32::MIN_POSITIVE.next_down(),
        f32::EPSILON,
        0.5,
        1.0_f32.next_down(),
        1.0,
        1.0_f32.next_up(),
        2.0,
        1e6,
        1048576.0,
        f32::MAX,
        f32::INFINITY,
        f32::NAN,
        f32::from_bits(0x7f80_0001),
        f32::from_bits(0x7fff_ffff),
    ];
    values.extend(values.clone().into_iter().map(|value| -value));
    values.extend((0..=255_u8).map(|byte| f32::from(byte) / 255.0));
    values.extend((0..=510_u16).map(|half| f32::from(half) / 510.0));
    values
}

pub(super) fn assert_bytes<T: std::fmt::Debug>(
    what: &str,
    cases: &[T],
    actual: &[u8],
    expected: &[u8],
) {
    assert_eq!(actual.len(), expected.len(), "{what}");
    let per_case = expected.len() / cases.len();
    let wrong: Vec<_> = (0..expected.len())
        .filter(|&at| actual[at] != expected[at])
        .map(|at| {
            (
                &cases[at / per_case],
                at % per_case,
                actual[at],
                expected[at],
            )
        })
        .collect();
    let first = &wrong[..wrong.len().min(8)];
    assert!(wrong.is_empty(), "{what}: {} wrong, {first:?}", wrong.len());
}

#[test]
fn wgsl_store_over_and_sample_offsets_equal_the_rust_rules() {
    let name = "wgsl_store_over_and_sample_offsets";
    let ctx = gpu_or_skip(name);
    if !adapter::check(name, ctx.as_ref().map(|ctx| &ctx.adapter_info)) {
        return;
    }
    let ctx = ctx.unwrap();

    let thresholds = thresholds();
    assert_eq!(thresholds.len(), THRESHOLDS);
    let mut inputs: Vec<u32> = thresholds
        .iter()
        .flat_map(|value| {
            let first = value.to_bits() - NEIGHBOURS as u32 / 2;
            first..first + NEIGHBOURS as u32
        })
        .collect();
    let specials = special_values();
    assert!(specials.len() <= NEIGHBOURS);
    inputs.extend(
        specials
            .iter()
            .cycle()
            .take(NEIGHBOURS)
            .map(|v| v.to_bits()),
    );
    let entries = ["fs_store", "fs_over", "fs_sample_offset"];
    let [stored, blended, offsets] = drawn(&ctx, SOURCE, &inputs, entries);

    let values: Vec<f32> = inputs.iter().map(|bits| f32::from_bits(*bits)).collect();
    let expected: Vec<u8> = values.iter().map(|value| store(*value)).collect();
    assert_bytes("store", &values, &stored, &expected);

    let pairs: Vec<[u8; 2]> = (0..=255)
        .flat_map(|alpha| (0..=255).map(move |destination| [destination, alpha]))
        .collect();
    let expected: Vec<u8> = pairs
        .iter()
        .flat_map(|&[destination, alpha]| over([0, alpha / 2, 255, alpha], [destination; 4]))
        .collect();
    assert_bytes("over (destination, alpha)", &pairs, &blended, &expected);

    let expected = SAMPLE_OFFSETS_SIXTEENTHS.map(|[x, y]| [x, y, 0, 0]);
    let cases: Vec<usize> = (0..PIXELS).map(|pixel| pixel % 4).collect();
    let expected: Vec<u8> = cases.iter().flat_map(|sample| expected[*sample]).collect();
    assert_bytes("sample offset", &cases, &offsets, &expected);
}

#[test]
fn wgsl_turns_equal_the_rust_rule_bit_for_bit() {
    let name = "wgsl_turns";
    let ctx = gpu_or_skip(name);
    if !adapter::check(name, ctx.as_ref().map(|ctx| &ctx.adapter_info)) {
        return;
    }
    let ctx = ctx.unwrap();
    let special = [
        0.0, -0.0, 1.0, -1.0, 0.5, 1e-3, -1e-3, 3.0, 1e-20, -1e-20, 1e-31, 7e5,
    ];
    let mut points: Vec<[f32; 2]> = special
        .iter()
        .flat_map(|x| special.map(|y| [*x, y]))
        .collect();
    let mut state = 0x9e37_79b9_u32;
    let mut random = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    // Points of a gradient, between eighths of a texel around the centre of 100 to 500 of them.
    points.resize_with(PIXELS, || {
        let side = 100 + random() % 400;
        [(); 2].map(|()| {
            let at = (random() % (8 * side)) as f32 + 0.5;
            (at / (8 * side) as f32 - 0.5) * 2.0
        })
    });
    let inputs: Vec<u32> = points
        .iter()
        .flat_map(|[x, y]| [x.to_bits(), y.to_bits(), 0, 0])
        .collect();
    let [actual] = drawn(&ctx, SOURCE, &inputs, ["fs_turn"]);
    let expected: Vec<u8> = points
        .iter()
        .flat_map(|point| turn_of(*point).to_le_bytes())
        .collect();
    assert_bytes("turn", &points, &actual, &expected);
}
