//! Gaussian blurs of whole textures: exact, by pyramid, and of the difference a pass-through layer makes.

use wgpu::BindingResource::{Sampler, TextureView as View};

use super::super::device::{PoolTextureFormat, PooledTexture};
use super::super::pack::{
    BLUR_MODE_DELTA_EXACT, BLUR_MODE_DOWNSAMPLE, BLUR_MODE_EXACT, BLUR_MODE_UPSAMPLE, BlurUniform,
};
use super::super::replay_state::{FrameArea, GpuReplaySession, UploadKind, UploadSlice, internal};
use super::super::{EXACT_BLUR_SIGMA, LargeBlurs};
use super::passes::{
    PassGroups, pass_texels, post_pass, post_pass_in, size_of_texture, to_f32, upload_uniform,
    view_of,
};
use crate::error::DesignResult;
use crate::ir::CapabilityDiagnostic;
use crate::raster::push_diagnostic_dedup_into;

/// Blurs at or below this sigma change nothing, as on the CPU.
pub(in crate::raster::gpu) const MIN_SIGMA: f32 = 0.05;
/// Reach at which the CPU truncates every Gaussian kernel.
const MAX_KERNEL_RADIUS: u32 = 256;
const MAX_PYRAMID_LEVELS: u32 = 4;
/// Pixels between the corners of two textures from which every pyramid of the same picture takes the same samples.
pub(super) const PYRAMID_STEP: u32 = 1 << MAX_PYRAMID_LEVELS;
/// Pixels by which the filters of the deepest pyramid read beyond its kernel, and those that moving a corner to its step may cost.
const PYRAMID_SLACK: u32 = 64 + PYRAMID_STEP;

/// Kernel reach in pixels, rounded in f64 like the CPU's paddings and its pass-through kernel.
pub(in crate::raster::gpu) fn blur_reach(sigma: f32) -> u32 {
    let reach = (f64::from(sigma) * 3.0).ceil();
    reach.clamp(0.0, f64::from(MAX_KERNEL_RADIUS)) as u32
}

pub(in crate::raster::gpu) fn is_large_blur(sigma: f32) -> bool {
    sigma > EXACT_BLUR_SIGMA
}

/// Pixels around one that it may depend on, whether the blur is exact or a pyramid.
pub(in crate::raster::gpu) fn blur_support(sigma: f32) -> u32 {
    let slack = if is_large_blur(sigma) {
        PYRAMID_SLACK
    } else {
        0
    };
    blur_reach(sigma) + slack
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
    let seen = FrameArea::full(size_of_texture(&source));
    blur_seen(session, source, sigma, seen, None)
}

/// [`run_exact_or_pyramid_blur`] whose pixels outside of `seen` and in `hidden` may have any value, which saves most of an exact blur.
pub(super) fn blur_seen(
    session: &mut GpuReplaySession<'_>,
    source: PooledTexture,
    sigma: f32,
    seen: FrameArea,
    hidden: Option<FrameArea>,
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
    let radius = kernel_radius(sigma);
    let areas = exact_blur_areas(size, radius, seen, hidden);
    if runs_exactly(session, sigma, &areas, 1) {
        let format = source.key().format;
        return exact_blur(session, (exact, format), source, sigma, radius, &areas);
    }
    pyramid_blur(session, [exact, down, up], source, sigma)
}

fn kernel_radius(sigma: f32) -> u32 {
    (sigma * 3.0).ceil().min(MAX_KERNEL_RADIUS as f32) as u32
}

/// Whether the work cap has room for `count` exact blurs over `areas`.
fn runs_exactly(
    session: &GpuReplaySession<'_>,
    sigma: f32,
    areas: &[Vec<FrameArea>; 2],
    count: u64,
) -> bool {
    let work = &session.work;
    let left = (work.usable_for_large_blurs()).saturating_sub(work.texel_ops());
    let taps = 2 * kernel_radius(sigma) + 1;
    let [horizontal, vertical] = areas.each_ref().map(|areas| pass_texels(areas, taps));
    let cost = horizontal.saturating_add(vertical).saturating_mul(count);
    !is_large_blur(sigma)
        || match work.large_blurs {
            LargeBlurs::AsWorkAllows => cost <= left,
            LargeBlurs::Exact => true,
            LargeBlurs::Pyramid => false,
        }
}

/// Blurs premultiplied `Rgba8Unorm` textures of one size alike, right in `seen`, for a later division of one by another.
///
/// What lies beyond them weighs nothing, and the sums are not rounded. A pyramid, which is reported, repeats their edges instead.
pub(super) fn blur_covered(
    session: &mut GpuReplaySession<'_>,
    sources: Vec<PooledTexture>,
    sigma: f32,
    seen: FrameArea,
) -> DesignResult<Vec<PooledTexture>> {
    let (pipes, radius) = (session.pipes, kernel_radius(sigma));
    let Some(size) = sources.first().map(size_of_texture) else {
        return Ok(sources);
    };
    let areas = exact_blur_areas(size, radius, seen, None);
    let is_exact = runs_exactly(session, sigma, &areas, sources.len() as u64);
    let blurs = sources.into_iter().map(|source| {
        if is_exact {
            let into = (&pipes.blur_covered_1x, PoolTextureFormat::Rgba16Float);
            return exact_blur(session, into, source, sigma, radius, &areas);
        }
        let pyramid = [
            &pipes.blur_rgba_1x,
            &pipes.blur_downsample_2x_rgba,
            &pipes.blur_upsample_linear_rgba,
        ];
        pyramid_blur(session, pyramid, source, sigma)
    });
    blurs.collect()
}

/// Shrinks `source`, blurs it and scales it up again, which is reported.
fn pyramid_blur(
    session: &mut GpuReplaySession<'_>,
    [exact, down, up]: [&wgpu::RenderPipeline; 3],
    source: PooledTexture,
    sigma: f32,
) -> DesignResult<PooledTexture> {
    let (size, radius) = (size_of_texture(&source), kernel_radius(sigma));
    let forced = session.work.large_blurs == LargeBlurs::Pyramid;
    let format = source.key().format;
    let levels = (sigma / EXACT_BLUR_SIGMA).log2().ceil();
    let levels = levels.clamp(1.0, MAX_PYRAMID_LEVELS as f32) as u32;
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
    let small = size_of_texture(&texture);
    let areas = exact_blur_areas(small, radius, FrameArea::full(small), None);
    texture = exact_blur(session, (exact, format), texture, sigma, radius, &areas)?;
    for size in sizes.into_iter().rev().skip(1) {
        texture = resample(session, up, BLUR_MODE_UPSAMPLE, texture, size)?;
    }
    Ok(texture)
}

/// Pixels that the horizontal and the vertical pass must compute for a result that is right in `seen`, except in `hidden`.
fn exact_blur_areas(
    size: [u32; 2],
    radius: u32,
    seen: FrameArea,
    hidden: Option<FrameArea>,
) -> [Vec<FrameArea>; 2] {
    let without = |area: FrameArea, hole: Option<FrameArea>| {
        let hole = hole.map(|hole| hole.intersect(area));
        match hole.filter(|hole| !hole.is_empty()) {
            Some(hole) => area.around(hole),
            None => vec![area],
        }
    };
    // A seen pixel reads `radius` rows above and below itself.
    let read = FrameArea {
        min: [seen.min[0], seen.min[1].saturating_sub(radius)],
        max: [seen.max[0], seen.max[1].saturating_add(radius).min(size[1])],
    };
    let unread = hidden.map(|FrameArea { min, max }| FrameArea {
        min: [min[0], min[1].saturating_add(radius)],
        max: [max[0], max[1].saturating_sub(radius)],
    });
    [without(read, unread), without(seen, hidden)]
}

fn exact_blur(
    session: &mut GpuReplaySession<'_>,
    (pipeline, format): (&wgpu::RenderPipeline, PoolTextureFormat),
    mut texture: PooledTexture,
    sigma: f32,
    radius: u32,
    areas: &[Vec<FrameArea>; 2],
) -> DesignResult<PooledTexture> {
    let size = size_of_texture(&texture);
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
        let (full, hidden) = (FrameArea::full(size), Some(area([10, 20, 90, 180])));
        let [across, down] = exact_blur_areas(size, 30, full, hidden);
        assert_eq!(texels(&down), 100 * 200 - 80 * 160);
        assert_eq!(texels(&across), 100 * 200 - 80 * 100);
        // No row is far enough inside to go unread.
        let [across, down] = exact_blur_areas(size, 80, full, hidden);
        assert_eq!(across, [area([0, 0, 100, 200])]);
        assert_eq!(texels(&down), 100 * 200 - 80 * 160);
        assert_eq!(
            exact_blur_areas(size, 3, full, None),
            [across.clone(), across]
        );
    }

    #[test]
    fn a_blur_computes_only_the_rows_that_its_seen_pixels_read() {
        let area = |[x0, y0, x1, y1]: [u32; 4]| FrameArea {
            min: [x0, y0],
            max: [x1, y1],
        };
        let (size, seen) = ([100, 200], area([10, 20, 90, 60]));
        let expected = [vec![area([10, 0, 90, 90])], vec![seen]];
        assert_eq!(exact_blur_areas(size, 30, seen, None), expected);
        // What is hidden of the seen pixels is left out as well, and what else is hidden costs nothing anyway.
        let hidden = Some(area([0, 30, 50, 200]));
        let [across, down] = exact_blur_areas(size, 5, seen, hidden);
        assert_eq!(pass_texels(&down, 1), 80 * 40 - 40 * 30);
        assert_eq!(pass_texels(&across, 1), 80 * 50 - 40 * 30);
    }
}
