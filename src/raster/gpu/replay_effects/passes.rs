//! Passes behind the effects: regions, blurs, spreads, 1x post passes and the draws that write their results into a frame.

use std::ops::Range;

use wgpu::BindingResource::{Sampler, TextureView as View};

use super::super::EXACT_BLUR_SIGMA;
use super::super::device::{PoolTextureFormat, PooledTexture, TextureKey};
use super::super::flatten::{FlattenedPath, RG16_FLOAT_CHUNK_TRIANGLES, WindingRoute};
use super::super::pack::{
    BLUR_MODE_DELTA_EXACT, BLUR_MODE_DOWNSAMPLE, BLUR_MODE_EXACT, BLUR_MODE_UPSAMPLE, BlurUniform,
    ByteWriter, COMPOSITE_MODE_BG_BLUR_LERP, COMPOSITE_MODE_BOOLEAN_COMBINE,
    COMPOSITE_MODE_SHADOW_TINT_KNOCKOUT, CompositeUniform, MORPH_OP_DILATE, MORPH_OP_ERODE,
    MorphUniform, PAINT_BLEND_SHIFT, PAINT_FLAG_NEAREST, PAINT_KIND_IMAGE, PaintUniform, PosVertex,
    blend_mode_id,
};
use super::super::pipelines::{MSAA_SAMPLES, paint_uniform_binding};
use super::super::replay_state::{GpuCost, GpuReplaySession, UploadKind, UploadSlice, internal};
use crate::error::DesignResult;
use crate::ir::{BlendMode, CapabilityDiagnostic, ImageFilters, Transform2D};
use crate::limits::{MAX_RENDER_EDGE, MAX_RENDER_PIXELS};
use crate::raster::display_list::{EffectSource, PathFillRule};
use crate::raster::{push_diagnostic_dedup_into, transform2d_to_skia};

/// Blurs at or below this sigma change nothing, as on the CPU.
pub(super) const MIN_SIGMA: f32 = 0.05;
/// Reach at which the CPU truncates every Gaussian kernel.
const MAX_KERNEL_RADIUS: u32 = 256;
const MAX_PYRAMID_LEVELS: f32 = 4.0;
/// Larger spreads are split so that no single pass runs for too long.
const MAX_MORPH_PASS_RADIUS: u32 = 256;
/// Subtract operator of `fs_boolean_combine`.
const COMBINE_SUBTRACT: u32 = 2;

/// Non-empty half-open pixel rectangle of the current frame; only Boolean inner shadows leave the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Region {
    pub(super) min: [i64; 2],
    pub(super) max: [i64; 2],
}

impl Region {
    pub(super) fn full(size: [u32; 2]) -> Self {
        Self {
            min: [0; 2],
            max: size.map(i64::from),
        }
    }

    /// The CPU's `PixelRegion::around`: moved, rounded outwards, padded and cut at the frame.
    pub(super) fn around(
        bounds: [f32; 4],
        offset: [f64; 2],
        pad: i64,
        size: [u32; 2],
    ) -> Option<Self> {
        let edge = |index: usize| f64::from(bounds[index]) + offset[index % 2];
        let to_px = |v: f64| v.clamp(-1e9, 1e9) as i64;
        let low = |axis: usize| (to_px(edge(axis).floor()) - pad).max(0);
        let high = |axis: usize| (to_px(edge(axis + 2).ceil()) + pad).min(i64::from(size[axis]));
        let region = Self {
            min: [low(0), low(1)],
            max: [high(0), high(1)],
        };
        let non_empty = region.min[0] < region.max[0] && region.min[1] < region.max[1];
        non_empty.then_some(region)
    }

    pub(super) fn union(self, other: Self) -> Self {
        let ([ax, ay], [bx, by]) = (self.min, other.min);
        let ([cx, cy], [dx, dy]) = (self.max, other.max);
        Self {
            min: [ax.min(bx), ay.min(by)],
            max: [cx.max(dx), cy.max(dy)],
        }
    }

    pub(super) fn origin(self) -> [i32; 2] {
        self.min.map(|v| v as i32)
    }

    pub(super) fn size(self) -> [u32; 2] {
        let ([x0, y0], [x1, y1]) = (self.min, self.max);
        [(x1 - x0) as u32, (y1 - y0) as u32]
    }
}

/// Part of the current frame a layer needs; the whole frame when its bounds are unknown.
pub(super) fn layer_region(
    session: &GpuReplaySession<'_>,
    scene_bounds: Option<[f32; 4]>,
    pad: u32,
) -> DesignResult<Option<Region>> {
    let size = session.current_frame()?.size;
    let full = Some(Region::full(size));
    let ts = transform2d_to_skia(session.canvas_ts(Transform2D::identity())?);
    let Some([left, top, right, bottom]) = scene_bounds.filter(|_| ts.invert().is_some()) else {
        return Ok(full);
    };
    let [mut min, mut max] = [[f32::INFINITY; 2], [f32::NEG_INFINITY; 2]];
    for (x, y) in [(left, top), (right, top), (right, bottom), (left, bottom)] {
        let mut point = tiny_skia::Point::from_xy(x, y);
        ts.map_point(&mut point);
        if !point.x.is_finite() || !point.y.is_finite() {
            return Ok(full);
        }
        min = [min[0].min(point.x), min[1].min(point.y)];
        max = [max[0].max(point.x), max[1].max(point.y)];
    }
    let bounds = [min[0], min[1], max[0], max[1]];
    Ok(Region::around(bounds, [0.0; 2], i64::from(pad), size))
}

/// Shape bounds plus one uncovered pixel; like the CPU, only Booleans keep it beyond the frame's edges.
pub(super) fn inner_shadow_region(
    source: &EffectSource,
    bounds: [f32; 4],
    size: [u32; 2],
) -> Option<Region> {
    if matches!(source, EffectSource::Path { .. }) {
        return Region::around(bounds, [0.0; 2], 1, size);
    }
    let covered = Region::around(bounds, [0.0; 2], 0, size)?;
    let mut region = covered;
    for axis in 0..2 {
        if covered.max[axis] - covered.min[axis] + 2 <= i64::from(MAX_RENDER_EDGE) {
            region.min[axis] -= 1;
            region.max[axis] += 1;
        }
    }
    let fits = texel_count(region.size()) <= MAX_RENDER_PIXELS;
    Some(if fits { region } else { covered })
}

fn texel_count([width, height]: [u32; 2]) -> u64 {
    u64::from(width) * u64::from(height)
}

/// Cost of `draws` draws over `size` pixels of the current frame that together take `ops` texel operations per sample.
fn covers_cost(draws: u64, ops: u64, size: [u32; 2]) -> GpuCost {
    let samples = texel_count(size).saturating_mul(u64::from(MSAA_SAMPLES));
    GpuCost::new(draws, samples.saturating_mul(ops))
}

fn to_f32(size: [u32; 2]) -> [f32; 2] {
    size.map(|side| side as f32)
}

pub(super) fn view_of(texture: &PooledTexture) -> wgpu::TextureView {
    texture.texture().create_view(&Default::default())
}

fn size_of_texture(texture: &PooledTexture) -> [u32; 2] {
    let key = texture.key();
    [key.width, key.height]
}

/// Shares its usage with a frame's `resolve_1x`, so that the pool can exchange them.
pub(super) fn acquire_1x(
    session: &mut GpuReplaySession<'_>,
    format: PoolTextureFormat,
    [width, height]: [u32; 2],
) -> DesignResult<PooledTexture> {
    use wgpu::TextureUsages as Usage;

    let sampled = Usage::RENDER_ATTACHMENT | Usage::TEXTURE_BINDING;
    session.acquire_texture(TextureKey {
        width,
        height,
        format,
        sample_count: 1,
        usage: sampled | Usage::COPY_SRC | Usage::COPY_DST,
    })
}

/// Copies `region` out of the current frame, which must have been resolved since its last draw.
pub(super) fn copy_resolved(
    session: &mut GpuReplaySession<'_>,
    region: Region,
) -> DesignResult<PooledTexture> {
    let size = region.size();
    session.charge(GpuCost::new(0, texel_count(size)))?;
    let copy = acquire_1x(session, PoolTextureFormat::Rgba8Unorm, size)?;
    let resolved = session.current_frame()?.resolve_1x.texture().clone();
    let [x, y] = region.min.map(|v| v as u32);
    let source = wgpu::TexelCopyTextureInfo {
        origin: wgpu::Origin3d { x, y, z: 0 },
        ..resolved.as_image_copy()
    };
    let target = copy.texture();
    session
        .encoder
        .copy_texture_to_texture(source, target.as_image_copy(), target.size());
    Ok(copy)
}

fn begin_cleared_pass<'e>(
    encoder: &'e mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    clear: wgpu::Color,
) -> wgpu::RenderPass<'e> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("effect"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(clear),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    })
}

fn bind_group(
    session: &GpuReplaySession<'_>,
    layout: &wgpu::BindGroupLayout,
    resources: &[wgpu::BindingResource<'_>],
) -> wgpu::BindGroup {
    let entries: Vec<_> = (0..)
        .zip(resources)
        .map(|(binding, resource)| wgpu::BindGroupEntry {
            binding,
            resource: resource.clone(),
        })
        .collect();
    let device = &session.ctx.device;
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("effect"),
        layout,
        entries: &entries,
    })
}

fn upload_uniform(
    session: &mut GpuReplaySession<'_>,
    bytes: usize,
    write: impl Fn(&mut ByteWriter) -> DesignResult<()>,
) -> DesignResult<UploadSlice> {
    let align = session.default_alignment(UploadKind::Uniform);
    session.upload_records(UploadKind::Uniform, align, bytes, write)
}

/// Bind groups of one fullscreen draw; the slice keeps the uniform charged until they are recorded.
struct PassGroups {
    params: wgpu::BindGroup,
    inputs: wgpu::BindGroup,
    _uniform: UploadSlice,
}

impl PassGroups {
    /// `layouts` and `textures` follow the WGSL order; `weights` is the second binding of group 0, if any.
    fn new(
        session: &GpuReplaySession<'_>,
        layouts: [&wgpu::BindGroupLayout; 2],
        uniform: UploadSlice,
        weights: Option<wgpu::BindingResource<'_>>,
        textures: &[wgpu::BindingResource<'_>],
    ) -> Self {
        let params = match weights {
            Some(weights) => bind_group(session, layouts[0], &[uniform.binding(), weights]),
            None => bind_group(session, layouts[0], &[uniform.binding()]),
        };
        Self {
            params,
            inputs: bind_group(session, layouts[1], textures),
            _uniform: uniform,
        }
    }

    fn draw(&self, pass: &mut wgpu::RenderPass<'_>, pipeline: &wgpu::RenderPipeline) {
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.params, &[]);
        pass.set_bind_group(1, &self.inputs, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// Runs one fullscreen pass, charged at `taps` texel reads per pixel, into a new `size` texture.
fn post_pass(
    session: &mut GpuReplaySession<'_>,
    pipeline: &wgpu::RenderPipeline,
    format: PoolTextureFormat,
    size: [u32; 2],
    taps: u32,
    groups: &PassGroups,
) -> DesignResult<PooledTexture> {
    session.charge_post_pass(size[0], size[1], taps)?;
    let target = acquire_1x(session, format, size)?;
    let view = view_of(&target);
    let clear = wgpu::Color::TRANSPARENT;
    let mut pass = begin_cleared_pass(&mut session.encoder, &view, clear);
    groups.draw(&mut pass, pipeline);
    drop(pass);
    Ok(target)
}

/// Opaque composite of a `size` texture at `origin` of a `target`-sized surface.
pub(super) fn region_uniform(
    mode: u32,
    origin: [i32; 2],
    size: [u32; 2],
    target: [u32; 2],
) -> CompositeUniform {
    CompositeUniform {
        color: [0.0; 4],
        opacity: 1.0,
        offset: origin.map(|v| v as f32),
        src_size: to_f32(size),
        dst_size: to_f32(target),
        mode,
        blend_mode: BlendMode::Normal,
        flags: 0,
    }
}

/// Binds `[tex_a, tex_b, tex_c_msaa]` of `composite.wgsl`, with dummies for what the entry point does not read.
fn composite_groups(
    session: &mut GpuReplaySession<'_>,
    uniform: CompositeUniform,
    [tex_a, tex_b, msaa]: [Option<&wgpu::TextureView>; 3],
) -> DesignResult<PassGroups> {
    let pipes = session.pipes;
    let (layouts, dummies) = (&pipes.layouts, &pipes.dummies);
    let params = upload_uniform(session, CompositeUniform::SIZE, |out| uniform.write(out))?;
    let textures = [
        View(tex_a.unwrap_or(&dummies.dummy_rgba_1x)),
        View(tex_b.unwrap_or(&dummies.dummy_r8_1x)),
        View(msaa.unwrap_or(&dummies.dummy_msaa_4x_rgba)),
        Sampler(&pipes.linear_clamp_sampler),
    ];
    let layouts = [&layouts.composite_bg0_bgl, &layouts.composite_bg1_bgl];
    Ok(PassGroups::new(session, layouts, params, None, &textures))
}

/// Runs one 1x `composite.wgsl` entry point over `size` pixels.
pub(super) fn composite_pass(
    session: &mut GpuReplaySession<'_>,
    pipeline: &wgpu::RenderPipeline,
    format: PoolTextureFormat,
    size: [u32; 2],
    uniform: CompositeUniform,
    textures: [Option<&wgpu::TextureView>; 3],
) -> DesignResult<PooledTexture> {
    let samples = |slot: usize, reads: u32| textures[slot].map_or(0, |_| reads);
    // The shadow shader loads its shape slot even when only a dummy is bound.
    let second = samples(1, 1).max(u32::from(
        uniform.mode == COMPOSITE_MODE_SHADOW_TINT_KNOCKOUT,
    ));
    let taps = samples(0, 1) + second + samples(2, MSAA_SAMPLES);
    let groups = composite_groups(session, uniform, textures)?;
    post_pass(session, pipeline, format, size, taps, &groups)
}

/// Kernel reach in pixels, rounded in f64 like the CPU's paddings and its pass-through kernel.
pub(in crate::raster::gpu) fn blur_reach(sigma: f32) -> u32 {
    let reach = (f64::from(sigma) * 3.0).ceil();
    reach.clamp(0.0, f64::from(MAX_KERNEL_RADIUS)) as u32
}

/// The CPU's normalized kernel from its center outwards, summed in the CPU's order.
fn gaussian_weights(sigma: f32, radius: u32) -> Vec<f32> {
    let denom = 2.0 * sigma * sigma;
    let weight = |distance: u32| {
        let d = distance as f32;
        (-(d * d) / denom).exp()
    };
    let half: Vec<f32> = (0..=radius).map(weight).collect();
    let sum: f32 = half.iter().rev().chain(half.iter().skip(1)).sum();
    half.iter().map(|weight| weight / sum).collect()
}

fn upload_weights(
    session: &mut GpuReplaySession<'_>,
    sigma: f32,
    radius: u32,
) -> DesignResult<UploadSlice> {
    let weights = gaussian_weights(sigma, radius);
    let (kind, bytes) = (UploadKind::Storage, weights.len() * size_of::<f32>());
    let align = session.default_alignment(kind);
    session.upload_records(kind, align, bytes, |out| {
        weights.iter().try_for_each(|&weight| out.write_f32(weight))
    })
}

/// Binds `[source, original, delta]` of `blur.wgsl`, with dummies for what the entry point does not read.
fn blur_groups(
    session: &mut GpuReplaySession<'_>,
    uniform: BlurUniform,
    weights: Option<&UploadSlice>,
    [source, original, delta]: [Option<&PooledTexture>; 3],
) -> DesignResult<PassGroups> {
    let pipes = session.pipes;
    let (layouts, dummies) = (&pipes.layouts, &pipes.dummies);
    let params = upload_uniform(session, BlurUniform::SIZE, |out| uniform.write(out))?;
    let source = source.map_or_else(|| dummies.dummy_rgba_1x.clone(), view_of);
    let original = original.map_or_else(|| dummies.dummy_rgba_1x.clone(), view_of);
    let delta = delta.map_or_else(|| dummies.dummy_rgba16sint_1x.clone(), view_of);
    let weights = match weights {
        Some(weights) => weights.binding(),
        None => dummies.dummy_storage.as_entire_binding(),
    };
    let textures = [
        View(&source),
        View(&original),
        View(&delta),
        Sampler(&pipes.linear_clamp_sampler),
    ];
    let layouts = [&layouts.blur_bg0_bgl, &layouts.blur_bg1_bgl];
    let weights = Some(weights);
    Ok(PassGroups::new(
        session, layouts, params, weights, &textures,
    ))
}

/// Blurs a whole 1x `Rgba8Unorm` or `R8Unorm` texture with clamped edges and `sigma` in pixels; a blur without effect returns `source` itself.
pub fn run_exact_or_pyramid_blur(
    session: &mut GpuReplaySession<'_>,
    source: PooledTexture,
    sigma: f32,
) -> DesignResult<PooledTexture> {
    if !sigma.is_finite() || sigma <= MIN_SIGMA {
        return Ok(source);
    }
    let pipes = session.pipes;
    let (exact, down, up) = match source.key().format {
        PoolTextureFormat::Rgba8Unorm => (
            &pipes.blur_rgba_1x,
            &pipes.blur_downsample_2x_rgba,
            &pipes.blur_upsample_linear_rgba,
        ),
        PoolTextureFormat::R8Unorm => (
            &pipes.blur_alpha_1x,
            &pipes.blur_downsample_2x_alpha,
            &pipes.blur_upsample_linear_alpha,
        ),
        other => return Err(internal(format!("cannot blur a {other:?} texture"))),
    };
    let size = size_of_texture(&source);
    let radius = (sigma * 3.0).ceil().min(MAX_KERNEL_RADIUS as f32) as u32;
    let work = &session.work;
    let left = work.max_texel_ops().saturating_sub(work.texel_ops());
    let cost = (2 * texel_count(size)).saturating_mul(u64::from(2 * radius + 1));
    let forced = work.pyramid_large_blurs;
    if sigma <= EXACT_BLUR_SIGMA || (cost <= left && !forced) {
        return exact_blur(session, exact, source, sigma, radius);
    }

    let levels = (sigma / EXACT_BLUR_SIGMA).log2().ceil();
    let levels = levels.clamp(1.0, MAX_PYRAMID_LEVELS) as u32;
    let [width, height] = size;
    let reason = if forced {
        "would use up the GPU work cap of the 2x frame"
    } else {
        "exceeds the remaining GPU work cap"
    };
    let diagnostic = CapabilityDiagnostic {
        code: "GpuBlurApproximation".to_owned(),
        node_id: None,
        message: format!(
            "a {width}x{height} px Gaussian blur of sigma {sigma} {reason} and was approximated by a {levels}-level pyramid"
        ),
    };
    push_diagnostic_dedup_into(session.diagnostics, diagnostic);
    let mut texture = source;
    let mut sizes = vec![size];
    for level in 1..=levels {
        let half = size.map(|side| side.div_ceil(1 << level));
        texture = resample(session, down, BLUR_MODE_DOWNSAMPLE, texture, half)?;
        sizes.push(half);
    }
    let shrink = 1_u32 << levels;
    let (sigma, radius) = (sigma / shrink as f32, radius.div_ceil(shrink));
    texture = exact_blur(session, exact, texture, sigma, radius)?;
    for size in sizes.into_iter().rev().skip(1) {
        texture = resample(session, up, BLUR_MODE_UPSAMPLE, texture, size)?;
    }
    Ok(texture)
}

fn exact_blur(
    session: &mut GpuReplaySession<'_>,
    pipeline: &wgpu::RenderPipeline,
    mut texture: PooledTexture,
    sigma: f32,
    radius: u32,
) -> DesignResult<PooledTexture> {
    let (format, size) = (texture.key().format, size_of_texture(&texture));
    let weights = upload_weights(session, sigma, radius)?;
    for dir in [[1, 0], [0, 1]] {
        let uniform = BlurUniform {
            dir,
            radius,
            mode: BLUR_MODE_EXACT,
            src_size: to_f32(size),
            sigma,
            scale: 1.0,
        };
        let textures = [Some(&texture), None, None];
        let groups = blur_groups(session, uniform, Some(&weights), textures)?;
        texture = post_pass(session, pipeline, format, size, 2 * radius + 1, &groups)?;
    }
    Ok(texture)
}

/// One pyramid step between `source` and a `size` twice as small or twice as large.
fn resample(
    session: &mut GpuReplaySession<'_>,
    pipeline: &wgpu::RenderPipeline,
    mode: u32,
    source: PooledTexture,
    size: [u32; 2],
) -> DesignResult<PooledTexture> {
    let uniform = BlurUniform {
        dir: [0; 2],
        radius: 0,
        mode,
        src_size: to_f32(size_of_texture(&source)),
        sigma: 0.0,
        scale: 2.0,
    };
    let groups = blur_groups(session, uniform, None, [Some(&source), None, None])?;
    post_pass(session, pipeline, source.key().format, size, 4, &groups)
}

/// Adds the blurred difference between `layer` and `snapshot`, scaled by `opacity`, to `snapshot`.
pub(super) fn add_blurred_delta(
    session: &mut GpuReplaySession<'_>,
    layer: &PooledTexture,
    snapshot: &PooledTexture,
    sigma: f32,
    opacity: f32,
) -> DesignResult<PooledTexture> {
    let (pipes, size, radius) = (session.pipes, size_of_texture(layer), blur_reach(sigma));
    let taps = 2 * radius + 1;
    let weights = upload_weights(session, sigma, radius)?;
    let horizontal = BlurUniform {
        dir: [1, 0],
        radius,
        mode: BLUR_MODE_DELTA_EXACT,
        src_size: to_f32(size),
        sigma,
        scale: 1.0,
    };
    let textures = [Some(layer), Some(snapshot), None];
    let groups = blur_groups(session, horizontal, Some(&weights), textures)?;
    let (pipeline, format) = (
        &pipes.blur_passthrough_delta_h_1x,
        PoolTextureFormat::Rgba16Sint,
    );
    // Every horizontal tap reads both the layer and the snapshot.
    let delta = post_pass(session, pipeline, format, size, 2 * taps, &groups)?;

    // The vertical entry point reads the effective opacity from the scale slot.
    let vertical = BlurUniform {
        dir: [0, 1],
        scale: opacity,
        ..horizontal
    };
    let textures = [None, Some(snapshot), Some(&delta)];
    let groups = blur_groups(session, vertical, Some(&weights), textures)?;
    let (pipeline, format) = (
        &pipes.blur_passthrough_delta_v_1x,
        PoolTextureFormat::Rgba8Unorm,
    );
    post_pass(session, pipeline, format, size, taps + 1, &groups)
}

/// Dilates `R8Unorm` coverage by a positive and erodes it by a negative `spread`, first along x and then along y.
pub(super) fn spread_mask(
    session: &mut GpuReplaySession<'_>,
    mut mask: PooledTexture,
    spread: i32,
) -> DesignResult<PooledTexture> {
    let (pipes, size) = (session.pipes, size_of_texture(&mask));
    let (op, pipelines) = if spread > 0 {
        let pipelines = [&pipes.morph_dilate_h, &pipes.morph_dilate_v];
        (MORPH_OP_DILATE, pipelines)
    } else {
        let pipelines = [&pipes.morph_erode_h, &pipes.morph_erode_v];
        (MORPH_OP_ERODE, pipelines)
    };
    let layouts = [&pipes.layouts.morph_bg0_bgl, &pipes.layouts.morph_bg1_bgl];
    for (axis, pipeline) in pipelines.into_iter().enumerate() {
        // Flat windows compose, so passes whose radii add up equal one wide pass.
        let mut left = spread.unsigned_abs().min(size[axis] - 1);
        while left > 0 {
            let radius = left.min(MAX_MORPH_PASS_RADIUS);
            left -= radius;
            let uniform = MorphUniform {
                dir: [u32::from(axis == 0), u32::from(axis == 1)],
                radius,
                op,
                src_size: to_f32(size),
            };
            let params = upload_uniform(session, MorphUniform::SIZE, |out| uniform.write(out))?;
            let source = view_of(&mask);
            let groups = PassGroups::new(session, layouts, params, None, &[View(&source)]);
            let taps = (2 * radius + 1).min(size[axis]);
            let format = PoolTextureFormat::R8Unorm;
            mask = post_pass(session, pipeline, format, size, taps, &groups)?;
        }
    }
    Ok(mask)
}

/// `255 - mask` as `R8Unorm`; opaque everywhere without a mask.
pub(super) fn inverted_mask(
    session: &mut GpuReplaySession<'_>,
    size: [u32; 2],
    mask: Option<PooledTexture>,
) -> DesignResult<PooledTexture> {
    let (pipes, format) = (session.pipes, PoolTextureFormat::R8Unorm);
    session.charge_post_pass(size[0], size[1], 1)?;
    let opaque = acquire_1x(session, format, size)?;
    let view = view_of(&opaque);
    drop(begin_cleared_pass(
        &mut session.encoder,
        &view,
        wgpu::Color::WHITE,
    ));
    let Some(mask) = mask else {
        return Ok(opaque);
    };
    let uniform = CompositeUniform {
        flags: COMBINE_SUBTRACT,
        ..region_uniform(COMPOSITE_MODE_BOOLEAN_COMBINE, [0; 2], size, size)
    };
    let mask = view_of(&mask);
    let textures = [Some(&view), Some(&mask), None];
    let pipeline = &pipes.boolean_combine_r8_1x;
    composite_pass(session, pipeline, format, size, uniform, textures)
}

/// Replaces `region` of the current frame by the 1x `image`, under the active clips; `base` is the region as last resolved.
pub(super) fn overwrite_region(
    session: &mut GpuReplaySession<'_>,
    region: Region,
    base: &wgpu::TextureView,
    image: &wgpu::TextureView,
) -> DesignResult<()> {
    let (pipes, target) = (session.pipes, session.current_frame()?.size);
    let Some(visible) = session.visible_area(region.min, region.max)? else {
        return Ok(());
    };
    let clipped = session.sync_clips(visible)?;
    // Each sample loads the MSAA slot and the image.
    let draws = 1 + u64::from(clipped);
    session.charge(covers_cost(draws, 2 * draws, visible.size()))?;
    // At opacity 1 the MSAA backdrop has weight 0, so its dummy never shows.
    let mode = COMPOSITE_MODE_BG_BLUR_LERP;
    let uniform = region_uniform(mode, region.origin(), region.size(), target);
    let base = if clipped {
        Some(composite_groups(
            session,
            uniform,
            [Some(base), None, None],
        )?)
    } else {
        None
    };
    let image = composite_groups(session, uniform, [Some(image), None, None])?;

    let pipelines = &pipes.bg_blur_lerp_full_4x;
    let pass = session.frame_pass(visible)?;
    if let Some(base) = &base {
        // Levelling the samples first makes a partly clipped pixel mix old and new by coverage, like the CPU.
        base.draw(pass, &pipelines.unclipped);
    }
    image.draw(pass, pipelines.select(clipped));
    Ok(())
}

/// Uploaded triangles and paint record of one draw; the slices stay charged until it is recorded.
struct Fan {
    vertices: UploadSlice,
    count: u32,
    record: UploadSlice,
    offset: u32,
    params: wgpu::BindGroup,
}

impl Fan {
    fn upload(
        session: &mut GpuReplaySession<'_>,
        vertices: &[PosVertex],
        paint: &PaintUniform,
    ) -> DesignResult<Self> {
        let pipes = session.pipes;
        let count = vertices.len() as u32;
        let vertices = session.upload_vertices(vertices)?;
        let record = session.upload_paint_uniform(paint)?;
        let offset = record.dynamic_offset()?;
        let binding = paint_uniform_binding(record.buffer.buffer());
        let params = bind_group(session, &pipes.layouts.stencil_bg0_bgl, &[binding]);
        Ok(Self {
            vertices,
            count,
            record,
            offset,
            params,
        })
    }

    fn all(&self) -> Range<u32> {
        0..self.count
    }

    fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        pipeline: &wgpu::RenderPipeline,
        vertices: Range<u32>,
    ) {
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.params, &[self.offset]);
        pass.set_vertex_buffer(0, self.vertices.buffer_slice());
        pass.draw(vertices, 0..1);
    }

    fn draw_fullscreen(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        pipeline: &wgpu::RenderPipeline,
        winding: &wgpu::BindGroup,
    ) {
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.params, &[self.offset]);
        pass.set_bind_group(1, winding, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// Paints a premultiplied `size` image pixel for pixel at `origin` of a `target`-sized frame.
fn image_paint(
    target: [u32; 2],
    origin: [i32; 2],
    size: [u32; 2],
    opacity: f32,
    blend_mode: BlendMode,
) -> PaintUniform {
    let [x, y] = origin.map(|v| v as f32);
    PaintUniform {
        color: [0.0; 4],
        inv_ts: Transform2D {
            m02: -x,
            m12: -y,
            ..Transform2D::identity()
        },
        paint_ts: Transform2D::identity(),
        node_size: to_f32(size),
        opacity,
        paint_kind: PAINT_KIND_IMAGE,
        stop_start: 0,
        stop_count: 0,
        flags: PAINT_FLAG_NEAREST | (blend_mode_id(blend_mode) << PAINT_BLEND_SHIFT),
        image_size: to_f32(size),
        viewport_size: to_f32(target),
        filters: ImageFilters::default(),
    }
}

/// Composites a premultiplied 1x `image` at `origin` of the current frame, under the active clips.
pub(super) fn composite_image(
    session: &mut GpuReplaySession<'_>,
    image: &PooledTexture,
    origin: [i32; 2],
    opacity: f32,
    blend_mode: BlendMode,
) -> DesignResult<()> {
    let (pipes, target) = (session.pipes, session.current_frame()?.size);
    let size = size_of_texture(image);
    let min = origin.map(i64::from);
    let max = [0, 1].map(|axis: usize| min[axis] + i64::from(size[axis]));
    let Some(visible) = session.visible_area(min, max)? else {
        return Ok(());
    };
    let source_over = matches!(blend_mode, BlendMode::Normal | BlendMode::PassThrough);
    // The stencil quad writes each sample; a custom blend then loads image and backdrop per sample.
    let ops = if source_over { 2 } else { 3 };
    session.charge(covers_cost(2, ops, visible.size()))?;
    let (covers, backdrop) = if source_over {
        (&pipes.cover_src_over_stencil_4x, None)
    } else {
        let backdrop = session.copy_backdrop_msaa()?;
        (&pipes.cover_blend_stencil_4x, Some(backdrop))
    };
    let paint = image_paint(target, origin, size, opacity, blend_mode);
    let ([x0, y0], [width, height]) = (origin.map(|v| v as f32), to_f32(size));
    let [x1, y1] = [x0 + width, y0 + height];
    let quad = [[x0, y0], [x1, y0], [x1, y1], [x0, y0], [x1, y1], [x0, y1]];
    let fan = Fan::upload(session, &quad.map(|pos| PosVertex { pos }), &paint)?;
    let clipped = session.sync_clips(visible)?;

    let (layouts, dummies) = (&pipes.layouts, &pipes.dummies);
    let record = paint_uniform_binding(fan.record.buffer.buffer());
    let stops = dummies.dummy_storage.as_entire_binding();
    let paint = bind_group(session, &layouts.paint_bg0_bgl, &[record, stops]);
    let image = view_of(image);
    let inputs = [
        View(&image),
        Sampler(&pipes.nearest_clamp_sampler),
        View(&dummies.dummy_r8_1x),
        View(&dummies.dummy_msaa_4x_r16f),
    ];
    let inputs = bind_group(session, &layouts.paint_bg1_bgl, &inputs);
    let blend = backdrop.as_ref().map(|backdrop| {
        let backdrop = view_of(backdrop);
        let views = [View(&backdrop), View(&dummies.dummy_rgba_1x)];
        bind_group(session, &layouts.blend_bg2_bgl, &views)
    });

    let pass = session.frame_pass(visible)?;
    fan.draw(pass, &pipes.stencil_nonzero_4x, fan.all());
    pass.set_pipeline(covers.select(clipped));
    pass.set_bind_group(0, &paint, &[fan.offset]);
    pass.set_bind_group(1, &inputs, &[]);
    if let Some(blend) = &blend {
        pass.set_bind_group(2, blend, &[]);
    }
    pass.draw(fan.all(), 0..1);
    Ok(())
}

/// Lerps the samples inside `flat`, under the active clips, towards the 1x `blurred` pixels of `region`.
pub(super) fn lerp_into_path(
    session: &mut GpuReplaySession<'_>,
    flat: &FlattenedPath,
    rule: PathFillRule,
    region: Region,
    blurred: &PooledTexture,
    opacity: f32,
) -> DesignResult<()> {
    let (pipes, target) = (session.pipes, session.current_frame()?.size);
    let Some(visible) = session.visible_area(region.min, region.max)? else {
        return Ok(());
    };
    let converts = flat.route != WindingRoute::Stencil8;
    session.charge_flattened_draw(flat, 0)?;
    // Each sample of the lerp loads backdrop and blur, and the conversion loads the winding.
    let draws = 1 + u64::from(converts);
    session.charge(covers_cost(draws, draws + 1, visible.size()))?;
    let backdrop = session.copy_backdrop_msaa()?;
    let paint = image_paint(target, [0; 2], target, 1.0, BlendMode::Normal);
    let fan = Fan::upload(session, flat.vertices(), &paint)?;
    let mode = COMPOSITE_MODE_BG_BLUR_LERP;
    let uniform = CompositeUniform {
        opacity,
        ..region_uniform(mode, region.origin(), region.size(), target)
    };
    let (blurred, backdrop_view) = (view_of(blurred), view_of(&backdrop));
    let textures = [Some(&blurred), None, Some(&backdrop_view)];
    let lerp = composite_groups(session, uniform, textures)?;
    let clipped = session.sync_clips(visible)?;
    let winding = accumulate_winding(session, flat, &fan)?;
    let winding = winding.as_ref().map(|total| {
        let total = view_of(total);
        let views = [View(&total), View(&pipes.dummies.dummy_msaa_4x_rg16f)];
        bind_group(session, &pipes.layouts.stencil_bg1_winding_bgl, &views)
    });
    let stencil_fan = match rule {
        PathFillRule::NonZero => &pipes.stencil_nonzero_4x,
        PathFillRule::EvenOdd => &pipes.stencil_evenodd_4x,
    };

    let pass = session.frame_pass(visible)?;
    match &winding {
        Some(winding) => {
            fan.draw_fullscreen(pass, &pipes.high_winding_to_stencil_4x, winding);
        }
        None => fan.draw(pass, stencil_fan, fan.all()),
    }
    lerp.draw(pass, pipes.bg_blur_lerp_msaa_4x.select(clipped));
    Ok(())
}

/// Counts a high-winding fan, already charged with its path, in a float texture; `None` when the stencil can count it.
fn accumulate_winding(
    session: &mut GpuReplaySession<'_>,
    flat: &FlattenedPath,
    fan: &Fan,
) -> DesignResult<Option<PooledTexture>> {
    if flat.route == WindingRoute::Stencil8 {
        return Ok(None);
    }
    let (pipes, clear) = (session.pipes, wgpu::Color::TRANSPARENT);
    let count = &pipes.high_winding_r16f_4x;
    let chunk = session.acquire_high_winding_r16f()?;
    let chunk_view = view_of(&chunk);
    if flat.route == WindingRoute::HighWindingR16Float {
        let mut pass = begin_cleared_pass(&mut session.encoder, &chunk_view, clear);
        fan.draw(&mut pass, count, fan.all());
        drop(pass);
        return Ok(Some(chunk));
    }
    let [mut total, mut next] = session.acquire_high_winding_rg16f_pair()?;
    let total_view = view_of(&total);
    drop(begin_cleared_pass(&mut session.encoder, &total_view, clear));
    let layout = &pipes.layouts.stencil_bg1_winding_bgl;
    let chunk_vertices = 3 * RG16_FLOAT_CHUNK_TRIANGLES as u32;
    for start in fan.all().step_by(chunk_vertices as usize) {
        let end = fan.count.min(start + chunk_vertices);
        let mut pass = begin_cleared_pass(&mut session.encoder, &chunk_view, clear);
        fan.draw(&mut pass, count, start..end);
        drop(pass);
        let (total_view, next_view) = (view_of(&total), view_of(&next));
        let inputs = [View(&chunk_view), View(&total_view)];
        let inputs = bind_group(session, layout, &inputs);
        let mut pass = begin_cleared_pass(&mut session.encoder, &next_view, clear);
        fan.draw_fullscreen(&mut pass, &pipes.high_winding_carry_rg16f_4x, &inputs);
        drop(pass);
        std::mem::swap(&mut total, &mut next);
    }
    Ok(Some(total))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::RequestMemoryBudget;
    use crate::raster::paint::gaussian_blur_alpha;

    #[test]
    fn kernel_reproduces_the_cpu_impulse_response() {
        for sigma in [0.06_f32, 0.8, 4.0, 24.0, 85.0, 300.0] {
            let radius = (sigma * 3.0).ceil().min(256.0) as u32;
            let mut row = vec![0_u8; 2 * radius as usize + 1];
            row[radius as usize] = 255;
            let (width, budget) = (row.len() as u32, RequestMemoryBudget::new(1024 * 1024));
            gaussian_blur_alpha(&mut row, width, 1, sigma, &budget).unwrap();
            let weights = gaussian_weights(sigma, radius);
            assert_eq!(weights.len(), radius as usize + 1);
            let right = weights.iter().map(|weight| (255.0 * weight).round() as u8);
            assert!(right.eq(row[radius as usize..].iter().copied()), "{sigma}");
        }
    }
}
