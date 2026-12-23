//! Gaussian blurs of whole textures: exact, by pyramid, and of the difference a pass-through layer makes.

use wgpu::BindingResource::{Sampler, TextureView as View};

use super::super::EXACT_BLUR_SIGMA;
use super::super::device::{PoolTextureFormat, PooledTexture};
use super::super::pack::{
    BLUR_MODE_DELTA_EXACT, BLUR_MODE_DOWNSAMPLE, BLUR_MODE_EXACT, BLUR_MODE_UPSAMPLE, BlurUniform,
};
use super::super::replay_state::{FrameArea, GpuReplaySession, UploadKind, UploadSlice, internal};
use super::passes::{
    PassGroups, pass_texels, post_pass, post_pass_in, size_of_texture, to_f32, upload_uniform,
    view_of,
};
use crate::error::DesignResult;
use crate::ir::CapabilityDiagnostic;
use crate::raster::push_diagnostic_dedup_into;

/// Blurs at or below this sigma change nothing, as on the CPU.
pub(super) const MIN_SIGMA: f32 = 0.05;
/// Reach at which the CPU truncates every Gaussian kernel.
const MAX_KERNEL_RADIUS: u32 = 256;
const MAX_PYRAMID_LEVELS: f32 = 4.0;
/// Part of the texel cap, 2 G of the default one, that an exact large blur leaves to the rest of the frame.
const RESERVED_WORK_SHARE: u64 = 4;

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
    blur_around(session, source, sigma, None)
}

/// [`run_exact_or_pyramid_blur`] whose pixels in `unseen` may have any value, which saves most of an exact blur.
pub(super) fn blur_around(
    session: &mut GpuReplaySession<'_>,
    source: PooledTexture,
    sigma: f32,
    unseen: Option<FrameArea>,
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
    let usable = work.max_texel_ops() - work.max_texel_ops() / RESERVED_WORK_SHARE;
    let left = usable.saturating_sub(work.texel_ops());
    let areas = exact_blur_areas(size, radius, unseen);
    let [horizontal, vertical] = areas
        .each_ref()
        .map(|areas| pass_texels(areas, 2 * radius + 1));
    let cost = horizontal.saturating_add(vertical);
    let forced = work.pyramid_large_blurs;
    if sigma <= EXACT_BLUR_SIGMA || (cost <= left && !forced) {
        return exact_blur(session, exact, source, sigma, radius, &areas);
    }

    let levels = (sigma / EXACT_BLUR_SIGMA).log2().ceil();
    let levels = levels.clamp(1.0, MAX_PYRAMID_LEVELS) as u32;
    let [width, height] = size;
    let reason = if forced {
        "would use up the GPU work cap of the 2x frame"
    } else {
        "exceeds what the GPU work cap leaves for large blurs"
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
    let areas = exact_blur_areas(size_of_texture(&texture), radius, None);
    texture = exact_blur(session, exact, texture, sigma, radius, &areas)?;
    for size in sizes.into_iter().rev().skip(1) {
        texture = resample(session, up, BLUR_MODE_UPSAMPLE, texture, size)?;
    }
    Ok(texture)
}

/// Pixels that the horizontal and the vertical pass must compute for a result that is right outside `unseen`.
fn exact_blur_areas(size: [u32; 2], radius: u32, unseen: Option<FrameArea>) -> [Vec<FrameArea>; 2] {
    let full = FrameArea::full(size);
    let around = |hole: Option<FrameArea>| match hole.filter(|hole| !hole.is_empty()) {
        Some(hole) => full.around(hole),
        None => vec![full],
    };
    // A seen pixel reads `radius` rows above and below itself.
    let unread = unseen.map(|FrameArea { min, max }| FrameArea {
        min: [min[0], min[1].saturating_add(radius)],
        max: [max[0], max[1].saturating_sub(radius)],
    });
    [around(unread), around(unseen)]
}

fn exact_blur(
    session: &mut GpuReplaySession<'_>,
    pipeline: &wgpu::RenderPipeline,
    mut texture: PooledTexture,
    sigma: f32,
    radius: u32,
    areas: &[Vec<FrameArea>; 2],
) -> DesignResult<PooledTexture> {
    let (format, size) = (texture.key().format, size_of_texture(&texture));
    let weights = upload_weights(session, sigma, radius)?;
    for (dir, areas) in [[1, 0], [0, 1]].into_iter().zip(areas) {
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
        let taps = 2 * radius + 1;
        texture = post_pass_in(session, pipeline, format, size, areas, taps, &groups)?;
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

    #[test]
    fn a_hidden_core_leaves_only_what_seen_pixels_read() {
        let area = |[x0, y0, x1, y1]: [u32; 4]| FrameArea {
            min: [x0, y0],
            max: [x1, y1],
        };
        let texels = |areas: &[FrameArea]| pass_texels(areas, 1);
        let size = [100, 200];
        let [across, down] = exact_blur_areas(size, 30, Some(area([10, 20, 90, 180])));
        assert_eq!(texels(&down), 100 * 200 - 80 * 160);
        assert_eq!(texels(&across), 100 * 200 - 80 * 100);
        // No row is far enough inside to go unread.
        let [across, down] = exact_blur_areas(size, 80, Some(area([10, 20, 90, 180])));
        assert_eq!(across, [area([0, 0, 100, 200])]);
        assert_eq!(texels(&down), 100 * 200 - 80 * 160);
        assert_eq!(exact_blur_areas(size, 3, None), [across.clone(), across]);
    }
}
