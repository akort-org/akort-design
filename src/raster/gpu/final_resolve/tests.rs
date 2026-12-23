use std::collections::BTreeSet;

use super::super::readback::{ensure_healthy, readback_texture_rgba_blocking};
use super::super::replay_state_tests::{BLACK, MIB, Rig};
use super::*;
use crate::raster::exact::{PASS_COUNT, blend_passes, pass_store};

#[path = "../../../../tests/gpu_exact_tests/adapter.rs"]
pub(in crate::raster::gpu) mod adapter;

/// One byte pair per channel of each texel makes all 65,536 of them.
const CANVAS: [u32; 2] = [256, 64];
const MODES: [FigmaRounding; 2] = [FigmaRounding::Export, FigmaRounding::Plugin];

/// Copies pixel `4 * x + sample` of a plain texture into each sample.
const WRITE_SAMPLES: &str = "
@group(0) @binding(0) var bytes: texture_2d<f32>;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

@fragment
fn fs_write(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let at = vec2<i32>(pos.xy);
    return textureLoad(bytes, vec2<i32>(4 * at.x + i32(s), at.y), 0);
}
";

/// RGBA of every sample of the canvas.
struct Samples(Vec<[u8; 4]>);

impl Samples {
    fn index([x, y]: [u32; 2], sample: usize) -> usize {
        (y * CANVAS[0] + x) as usize * PASS_COUNT + sample
    }

    fn at(&self, texel: [u32; 2], sample: usize, channel: usize) -> u8 {
        self.0[Self::index(texel, sample)][channel]
    }

    /// Unrelated bytes, so that colour above alpha is common.
    fn scattered() -> Self {
        let mut state = 1_u32;
        let mut byte = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        };
        let count = (CANVAS[0] * CANVAS[1]) as usize * PASS_COUNT;
        Self((0..count).map(|_| [(); 4].map(|()| byte())).collect())
    }

    /// Blends every byte of pass 0 onto every byte of pass 3.
    fn with_every_pair() -> Self {
        let mut samples = Self::scattered();
        for (texel, passes) in samples
            .0
            .as_chunks_mut::<PASS_COUNT>()
            .0
            .iter_mut()
            .enumerate()
        {
            for channel in 0..4 {
                let pair = 4 * texel + channel;
                passes[0][channel] = (pair % 256) as u8;
                passes[3][channel] = (pair / 256) as u8;
            }
        }
        samples
    }

    /// Gives every sample and channel each sum of 2x2 texels at least once.
    fn with_every_sum() -> Self {
        let mut samples = Self::scattered();
        for (index, base) in (0..).zip(quads()) {
            for at in 0..PASS_COUNT * 4 {
                let (sample, channel) = (at / 4, at % 4);
                let stride = [1, 5, 7, 11][sample];
                let mut rest = (index * stride + 257 * channel) % PASS_SUM_COUNT;
                for turn in 0..4 {
                    let part = rest.min(255);
                    let texel = quad(base)[(turn + index) % 4];
                    samples.0[Self::index(texel, sample)][channel] = part as u8;
                    rest -= part;
                }
            }
        }
        samples
    }
}

/// Top-left texels of the 2x2 blocks in output order.
fn quads() -> impl Iterator<Item = [u32; 2]> {
    let [width, height] = CANVAS.map(|side| side / 2);
    (0..height).flat_map(move |y| (0..width).map(move |x| [2 * x, 2 * y]))
}

fn quad([x, y]: [u32; 2]) -> [[u32; 2]; 4] {
    [[x, y], [x + 1, y], [x, y + 1], [x + 1, y + 1]]
}

fn output_of(passes: impl Fn(usize, usize) -> u8) -> [u8; 4] {
    std::array::from_fn(|channel| {
        blend_passes(std::array::from_fn(|sample| passes(sample, channel)))
    })
}

/// Draws `samples` into a root frame and runs the production pass on it.
fn resolved(rig: &mut Rig, samples: &Samples, size: [u32; 2], rounding: FigmaRounding) -> Vec<u8> {
    let mut session = rig.session();
    session.push_target_frame(CANVAS, [0, 0], BLACK).unwrap();
    let source_size = [CANVAS[0] * PASS_COUNT as u32, CANVAS[1]];
    let source = session
        .acquire_1x(PoolTextureFormat::Rgba8Unorm, source_size)
        .unwrap();
    let (texture, device) = (source.texture(), &session.ctx.device);
    let layout = wgpu::TexelCopyBufferLayout {
        offset: 0,
        bytes_per_row: Some(4 * source_size[0]),
        rows_per_image: None,
    };
    session.ctx.queue.write_texture(
        texture.as_image_copy(),
        samples.0.as_flattened(),
        layout,
        texture.size(),
    );
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Wgsl(WRITE_SAMPLES.into()),
    });
    let float = wgpu::TextureSampleType::Float { filterable: false };
    let layout = bind_group_layout(device, "samples", &[texture_type(float, false)]);
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let program = Program::fullscreen(&module, &pipeline_layout, "vs_fullscreen");
    let pipeline = program.pipeline(device, "samples", "fs_write", Target::msaa(COLOR_FORMAT));
    let view = texture.create_view(&Default::default());
    let inputs = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(&view),
        }],
    });
    let color_view = session.current_frame().unwrap().color_view.clone();
    let mut pass = session
        .encoder
        .begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &color_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations::default(),
            })],
            ..Default::default()
        });
    pass.set_pipeline(&pipeline);
    pass.set_bind_group(0, &inputs, &[]);
    pass.draw(0..3, 0..1);
    drop(pass);
    let root = session.pop_target_frame().unwrap();
    let output = resolve_root(&mut session, root, size, rounding).unwrap();
    session.finish().unwrap();
    let (vram, [width, height]) = (rig.ctx.vram_budget(), size);
    let texture = output.texture();
    let read =
        readback_texture_rgba_blocking(&rig.ctx, vram, &rig.budget, texture, width, height, None);
    ensure_healthy(&rig.ctx).unwrap();
    read.unwrap().0
}

fn assert_pixels(what: &str, actual: &[u8], expected: &[[u8; 4]]) {
    let actual = actual.as_chunks::<4>().0;
    assert_eq!(actual.len(), expected.len(), "{what}");
    let wrong: Vec<_> = (0..)
        .zip(actual.iter().zip(expected))
        .filter(|(_, (actual, expected))| actual != expected)
        .collect();
    let first: Option<&(usize, _)> = wrong.first();
    assert!(wrong.is_empty(), "{what}: {} wrong, {first:?}", wrong.len());
}

#[test]
fn the_final_pass_equals_the_rust_rule() {
    let name = "the_final_pass_equals_the_rust_rule";
    let mut rig = Rig::new(name, 8 * MIB);
    if !adapter::check(name, rig.as_ref().map(|rig| &rig.ctx.adapter_info)) {
        return;
    }
    let rig = rig.as_mut().unwrap();

    let samples = Samples::with_every_sum();
    for (sample, channel) in (0..PASS_COUNT).flat_map(|s| (0..4).map(move |c| (s, c))) {
        let sum = |base| -> u32 {
            let texels = quad(base).into_iter();
            texels
                .map(|texel| u32::from(samples.at(texel, sample, channel)))
                .sum()
        };
        let sums: BTreeSet<u32> = quads().map(sum).collect();
        assert_eq!(sums.len(), PASS_SUM_COUNT);
    }
    let from_2x = MODES.map(|rounding| {
        let expected: Vec<_> = quads()
            .map(|base| {
                output_of(|sample, channel| {
                    let texels = quad(base).map(|texel| samples.at(texel, sample, channel));
                    pass_store(texels, rounding)
                })
            })
            .collect();
        let actual = resolved(rig, &samples, CANVAS.map(|side| side / 2), rounding);
        assert_pixels(&format!("2x {rounding}"), &actual, &expected);
        actual
    });
    assert_ne!(from_2x[0], from_2x[1], "the modes differ on 107 sums");

    let samples = Samples::with_every_pair();
    let texels = (0..CANVAS[1]).flat_map(|y| (0..CANVAS[0]).map(move |x| [x, y]));
    let expected: Vec<_> = texels
        .map(|texel| output_of(|sample, channel| samples.at(texel, sample, channel)))
        .collect();
    for rounding in MODES {
        let actual = resolved(rig, &samples, CANVAS, rounding);
        assert_pixels(&format!("1x {rounding}"), &actual, &expected);
    }
}

#[test]
fn a_root_of_another_size_is_an_error() {
    let Some(mut rig) = Rig::new("a_root_of_another_size_is_an_error", MIB) else {
        return;
    };
    let mut session = rig.session();
    for size in [[20, 16], [10, 8], [20, 8], [5, 4], [0, 0]] {
        session.push_target_frame([20, 16], [0, 0], BLACK).unwrap();
        let root = session.pop_target_frame().unwrap();
        let output = resolve_root(&mut session, root, size, FigmaRounding::DEFAULT);
        let fits = [[20, 16], [10, 8]].contains(&size);
        assert_eq!(output.is_ok(), fits, "{size:?}");
    }
}
