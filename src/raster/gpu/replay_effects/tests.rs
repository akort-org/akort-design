use tiny_skia::{PathBuilder, Pixmap, Rect, Transform};

use super::super::GpuWorkTracker;
use super::super::device::{GpuContext, TexturePool};
use super::super::images::GpuImageCache;
use super::super::pipelines::GpuPipelines;
use super::super::readback::{ensure_healthy, gpu_or_skip, readback_texture_rgba_blocking};
use super::super::replay::{
    GpuReplayResources, GpuReplayTarget, render_display_list_to_rgba_blocking,
};
use super::super::replay_state::GpuReplayInputs;
use super::passes::acquire_1x;
use super::*;
use crate::ir::{BooleanOp, CapabilityDiagnostic};
use crate::limits::{MAX_RENDER_EDGE, RequestMemoryBudget};
use crate::raster::cpu::{CpuReplayParams, CpuTinySkiaBackend};
use crate::raster::display_list::{
    BooleanExpr, BooleanId, DisplayListBuilder, PaintCmd, ResolvedPaint,
};
use crate::raster::paint::{color_to_skia, gaussian_blur_pixmap};
use crate::traits::AssetLookup;

const MIB: usize = 1024 * 1024;
const SIZE: [u32; 2] = [48, 40];
const RULE: PathFillRule = PathFillRule::NonZero;
const WHITE: ColorRgba = rgba(1.0, 1.0, 1.0, 1.0);
const RED: ColorRgba = rgba(0.9, 0.2, 0.1, 1.0);
const BLUE: ColorRgba = rgba(0.1, 0.3, 0.8, 0.6);
/// Pixel-aligned `[x, y, w, h]` of `PathId(0)`, `(1)` and `(2)`, so that both rasterizers cover alike.
const RECTS: [[f32; 4]; 3] = [
    [0.0, 0.0, 48.0, 40.0],
    [6.0, 4.0, 24.0, 20.0],
    [20.0, 14.0, 28.0, 26.0],
];
const ALL: PathId = PathId(0);
const LEFT: PathId = PathId(1);
const RIGHT: PathId = PathId(2);

const fn rgba(r: f32, g: f32, b: f32, a: f32) -> ColorRgba {
    ColorRgba { r, g, b, a }
}

struct NoAssets;

impl AssetLookup for NoAssets {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

struct Rig {
    ctx: GpuContext,
    pipes: GpuPipelines,
    pool: TexturePool,
    images: GpuImageCache,
    budget: RequestMemoryBudget,
}

impl Rig {
    fn new(test: &str) -> Option<Self> {
        let ctx = gpu_or_skip(test)?;
        Some(Self {
            pipes: GpuPipelines::new(&ctx.device),
            pool: TexturePool::new(&ctx),
            images: GpuImageCache::new(&ctx),
            budget: RequestMemoryBudget::new(8 * MIB),
            ctx,
        })
    }

    /// Blurs `source` with at most `cap` texel operations.
    fn blur(
        &mut self,
        source: &Pixmap,
        sigma: f32,
        cap: u64,
    ) -> DesignResult<(Vec<u8>, Vec<CapabilityDiagnostic>)> {
        let (vram, mut found) = (self.ctx.vram_budget(), Vec::new());
        let mut session = GpuReplaySession::new(GpuReplayInputs {
            ctx: &self.ctx,
            pipes: &self.pipes,
            vram,
            pool: &mut self.pool,
            images: &mut self.images,
            assets: &NoAssets,
            budget: &self.budget,
            diagnostics: &mut found,
            viewport_ts: Transform2D::identity(),
            eff_scale: 1.0,
            target_size: SIZE,
        })?;
        session.work = GpuWorkTracker::with_caps(100, cap);
        let (width, height) = (source.width(), source.height());
        let texture = acquire_1x(&mut session, RGBA8, [width, height])?;
        let layout = wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4 * width),
            rows_per_image: None,
        };
        let (target, extent) = (texture.texture().as_image_copy(), texture.texture().size());
        let queue = &session.ctx.queue;
        queue.write_texture(target, source.data(), layout, extent);
        let blurred = run_exact_or_pyramid_blur(&mut session, texture, sigma)?;
        session.finish()?;
        let (texture, budget) = (blurred.texture(), &self.budget);
        let read =
            readback_texture_rgba_blocking(&self.ctx, vram, budget, texture, width, height, false);
        read.map(|(bytes, _)| (bytes, found))
    }

    fn render(&mut self, dl: &DisplayList) -> (Vec<u8>, Vec<CapabilityDiagnostic>) {
        let resources = GpuReplayResources {
            ctx: &self.ctx,
            pipes: &self.pipes,
            pool: &mut self.pool,
            images: &mut self.images,
            assets: &NoAssets,
            budget: &self.budget,
        };
        let target = GpuReplayTarget {
            viewport_ts: Transform2D::identity(),
            eff_scale: 1.0,
            target_size: SIZE,
            background: Some(WHITE),
        };
        let mut found = Vec::new();
        let pixels = render_display_list_to_rgba_blocking(resources, dl, target, &mut found);
        (pixels.unwrap().0, found)
    }
}

fn cpu_render(dl: &DisplayList) -> Vec<u8> {
    let mut target = Pixmap::new(SIZE[0], SIZE[1]).unwrap();
    target.fill(color_to_skia(WHITE, 1.0));
    let params = CpuReplayParams {
        viewport_ts: Transform::identity(),
        eff_scale: 1.0,
        band_cull_active: false,
        band_cull_pad_px: 0.0,
    };
    let budget = RequestMemoryBudget::new(8 * MIB);
    CpuTinySkiaBackend::new(&NoAssets, budget)
        .replay_into_pixmap(dl, &mut target, params, &mut Vec::new())
        .unwrap();
    target.data().to_vec()
}

fn max_diff(actual: &[u8], expected: &[u8]) -> u8 {
    assert_eq!(actual.len(), expected.len());
    let diffs = actual.iter().zip(expected).map(|(a, b)| a.abs_diff(*b));
    diffs.max().unwrap()
}

/// Premultiplied noise with hard edges everywhere.
fn noise(width: u32, height: u32) -> Pixmap {
    let mut pixmap = Pixmap::new(width, height).unwrap();
    let mut state = 0x9E37_79B9_u32;
    for pixel in pixmap.data_mut().as_chunks_mut::<4>().0 {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let [r, g, b, a] = state.to_be_bytes();
        pixel.copy_from_slice(&[r.min(a), g.min(a), b.min(a), a]);
    }
    pixmap
}

fn scene(commands: Vec<PaintCmd>) -> DisplayList {
    let budget = RequestMemoryBudget::new(MIB);
    let mut builder = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
    for [x, y, w, h] in RECTS {
        let rect = PathBuilder::from_rect(Rect::from_xywh(x, y, w, h).unwrap());
        builder.push_tiny_skia_path(&rect).unwrap();
    }
    let leaf = |path| BooleanExpr::Leaf {
        path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
    };
    let expr = BooleanExpr::Combine {
        op: BooleanOp::Subtract,
        children: vec![leaf(RIGHT), leaf(LEFT)],
    };
    builder.push_boolean(expr).unwrap();
    for cmd in [fill(LEFT, RED)].into_iter().chain(commands) {
        builder.push_cmd(cmd).unwrap();
    }
    builder.finish()
}

fn fill(path: PathId, color: ColorRgba) -> PaintCmd {
    PaintCmd::FillPath {
        path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        node_size: [48.0, 40.0],
        paint: ResolvedPaint::Solid(color),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    }
}

fn blur_spec(path: PathId, radius: f32) -> BgBlurSpec {
    BgBlurSpec {
        path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        radius,
    }
}

fn sources() -> [EffectSource; 2] {
    let path = EffectSource::Path {
        path: RIGHT,
        fill_rule: RULE,
        transform: Transform2D::identity(),
    };
    [path, EffectSource::Boolean(BooleanId(0))]
}

fn drop_shadow(source: EffectSource, spread: f32, behind: bool, mode: BlendMode) -> PaintCmd {
    PaintCmd::DropShadow {
        source,
        color: BLUE,
        offset: [-4.0, -3.0],
        radius: 5.0,
        spread,
        show_behind_node: behind,
        blend_mode: mode,
    }
}

fn inner_shadow(source: EffectSource, spread: f32) -> PaintCmd {
    PaintCmd::InnerShadow {
        source,
        color: BLUE,
        offset: [3.0, 2.0],
        radius: 6.0,
        spread,
        blend_mode: BlendMode::Normal,
    }
}

fn isolated(blend_mode: BlendMode, blur: Option<f32>, bg_blurs: Vec<BgBlurSpec>) -> PaintCmd {
    PaintCmd::PushIsolatedLayer {
        opacity: 0.7,
        blend_mode,
        layer_blur_radius: blur,
        bg_blurs,
        bounds_hint: Some([20.0, 14.0, 48.0, 40.0]),
    }
}

fn pass_through(blur: Option<f32>) -> PaintCmd {
    PaintCmd::PushPassThroughLayer {
        opacity: 0.6,
        layer_blur_radius: blur,
        max_bg_blur_radius: 3.0,
        roi_scene_bounds: Some([20.0, 14.0, 48.0, 40.0]),
    }
}

fn masked(kind: MaskKind, vector: Option<PathId>) -> Vec<PaintCmd> {
    let vector_mask = vector.map(|path| (path, RULE, Transform2D::identity()));
    let mut commands = vec![PaintCmd::PushMaskGroup { kind, vector_mask }];
    if kind != MaskKind::Vector {
        commands.push(fill(RIGHT, BLUE));
    }
    commands.extend([
        PaintCmd::BeginMaskContent,
        fill(ALL, RED),
        PaintCmd::PopMaskGroup,
    ]);
    commands
}

#[test]
fn gpu_effects_match_the_cpu_on_pixel_aligned_shapes() {
    let [path, boolean] = sources();
    let (normal, multiply) = (BlendMode::Normal, BlendMode::Multiply);
    let clip = PaintCmd::PushClip {
        path: LEFT,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        inverted: true,
    };
    let layer = |push, pop| vec![push, fill(RIGHT, BLUE), pop];
    let iso = |mode, blur, bg| layer(isolated(mode, blur, bg), PaintCmd::PopIsolatedLayer);
    let pass = |blur| layer(pass_through(blur), PaintCmd::PopPassThroughLayer);
    let bg = || vec![blur_spec(RIGHT, 6.0)];
    let mut clipped = vec![clip];
    clipped.extend(pass(Some(4.0)));
    clipped.extend(iso(normal, None, bg()));
    clipped.push(PaintCmd::PopClip);
    let scenes = [
        ("drop shadow", vec![drop_shadow(path, 2.0, false, normal)]),
        (
            "Boolean drop shadow",
            vec![drop_shadow(boolean, -1.0, true, multiply)],
        ),
        ("inner shadow", vec![inner_shadow(path, 1.0)]),
        ("Boolean inner shadow", vec![inner_shadow(boolean, -1.0)]),
        (
            "background blur",
            vec![PaintCmd::BackgroundBlur {
                spec: blur_spec(RIGHT, 8.0),
                opacity: 0.8,
            }],
        ),
        ("isolated", iso(normal, Some(4.0), Vec::new())),
        ("multiply over blur", iso(multiply, None, bg())),
        ("normal over blur", iso(normal, None, bg())),
        ("pass-through", pass(None)),
        ("blurred pass-through", pass(Some(4.0))),
        ("clipped layers", clipped),
        ("alpha mask", masked(MaskKind::Alpha, None)),
        ("luminance mask", masked(MaskKind::Luminance, None)),
        ("vector mask", masked(MaskKind::Vector, Some(RIGHT))),
        ("empty vector mask", masked(MaskKind::Vector, None)),
    ];
    let Some(mut rig) = Rig::new("gpu_effects_match_the_cpu") else {
        return;
    };
    let plain = rig.render(&scene(Vec::new())).0;
    for (name, commands) in scenes {
        let dl = scene(commands);
        let (pixels, found) = rig.render(&dl);
        let diff = max_diff(&pixels, &cpu_render(&dl));
        assert!(diff <= 3, "{name} differs from the CPU by {diff}");
        assert!(found.is_empty(), "{name}: {found:?}");
        assert_eq!(pixels == plain, name == "empty vector mask", "{name}");
        ensure_healthy(&rig.ctx).unwrap();
    }
}

#[test]
fn hard_inner_shadows_drawn_in_parts_equal_whole_ones() {
    let Some(mut rig) = Rig::new("hard_inner_shadows_drawn_in_parts") else {
        return;
    };
    let rect = PathBuilder::from_rect(Rect::from_xywh(3.0, 4.0, 40.0, 30.0).unwrap());
    let shifted = PathBuilder::from_rect(Rect::from_xywh(2.3, 3.6, 39.5, 31.2).unwrap());
    let mut rounded = PathBuilder::new();
    rounded.move_to(11.0, 3.0);
    rounded.line_to(35.0, 3.0);
    rounded.quad_to(44.0, 3.0, 44.0, 12.0);
    rounded.line_to(44.0, 28.0);
    rounded.quad_to(44.0, 36.0, 35.0, 36.0);
    rounded.line_to(11.0, 36.0);
    rounded.quad_to(2.0, 36.0, 2.0, 28.0);
    rounded.line_to(2.0, 12.0);
    rounded.quad_to(2.0, 3.0, 11.0, 3.0);
    rounded.close();
    for outline in [rect, shifted, rounded.finish().unwrap()] {
        for offset in [[1.0, 0.0], [-1.5, 0.7], [0.0, -2.0], [0.0, 0.0]] {
            for blend_mode in [BlendMode::Normal, BlendMode::Multiply] {
                let mut render = |far_contour: bool| {
                    let mut path = PathBuilder::new();
                    path.push_path(&outline);
                    if far_contour {
                        // Off the canvas; without a single contour no opaque core is known.
                        path.push_rect(Rect::from_xywh(500.0, 500.0, 1.0, 1.0).unwrap());
                    }
                    let budget = RequestMemoryBudget::new(MIB);
                    let mut builder = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
                    let path = builder
                        .push_tiny_skia_path(&path.finish().unwrap())
                        .unwrap();
                    let source = EffectSource::Path {
                        path,
                        fill_rule: RULE,
                        transform: Transform2D::identity(),
                    };
                    let shadow = PaintCmd::InnerShadow {
                        source,
                        color: BLUE,
                        offset,
                        radius: 0.0,
                        spread: 0.0,
                        blend_mode,
                    };
                    for cmd in [fill(path, RED), shadow] {
                        builder.push_cmd(cmd).unwrap();
                    }
                    rig.render(&builder.finish()).0
                };
                let (parts, whole) = (render(false), render(true));
                assert!(parts == whole, "{offset:?} {blend_mode:?}");
            }
        }
    }
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn gpu_blur_is_exact_until_the_cap_and_then_reports_the_approximation() {
    let Some(mut rig) = Rig::new("gpu_blur_is_exact_until_the_cap") else {
        return;
    };
    let source = noise(64, 61);
    let cpu = |sigma| {
        let mut blurred = source.clone();
        let budget = RequestMemoryBudget::new(MIB);
        gaussian_blur_pixmap(&mut blurred, sigma, &budget).unwrap();
        blurred.data().to_vec()
    };
    for sigma in [0.0, 0.3, 2.5, 24.0, 30.0, 100.0] {
        let (pixels, found) = rig.blur(&source, sigma, 10_000_000).unwrap();
        assert!(max_diff(&pixels, &cpu(sigma)) <= 1, "sigma {sigma}");
        assert!(found.is_empty(), "sigma {sigma}: {found:?}");
    }
    let (pixels, found) = rig.blur(&source, 30.0, 1_000_000).unwrap();
    let codes: Vec<_> = found.iter().map(|d| d.code.as_str()).collect();
    assert_eq!(codes, ["GpuBlurApproximation"]);
    assert_eq!(pixels.len(), cpu(30.0).len());
    // On a uniform-border shape (without 0-vs-255 random noise at clamped corners), the
    // 1-level 2x pyramid stays within <= 3 of exact CPU Gaussian blur at sigma 30.
    let mut shape = Pixmap::new(64, 61).unwrap();
    for y in 16..45 {
        for x in 16..48 {
            let i = (y * 64 + x) * 4;
            shape.data_mut()[i..i + 4].copy_from_slice(&[200, 120, 40, 255]);
        }
    }
    let mut cpu_shape = shape.clone();
    gaussian_blur_pixmap(&mut cpu_shape, 30.0, &RequestMemoryBudget::new(MIB)).unwrap();
    let (gpu_shape, shape_found) = rig.blur(&shape, 30.0, 1_000_000).unwrap();
    assert!(max_diff(&gpu_shape, cpu_shape.data()) <= 3);
    let shape_codes: Vec<_> = shape_found.iter().map(|d| d.code.as_str()).collect();
    assert_eq!(shape_codes, ["GpuBlurApproximation"]);
    assert!(matches!(
        rig.blur(&source, 24.0, 1_000_000),
        Err(DesignError::LimitExceeded {
            limit: "MAX_GPU_TEXEL_OPS",
            ..
        })
    ));
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn inner_shadow_regions_keep_the_border_the_cpu_keeps() {
    let ([path, boolean], size) = (sources(), [48, 40]);
    let region = |source, bounds, size| {
        inner_shadow_region(source, bounds, size).map(|r| (r.origin(), r.size()))
    };
    let inside = [5.5, 6.0, 10.0, 12.5];
    assert_eq!(region(&path, inside, size), Some(([4, 5], [7, 9])));
    assert_eq!(region(&boolean, inside, size), Some(([4, 5], [7, 9])));
    let edge = [0.0, 0.0, 48.0, 40.0];
    assert_eq!(region(&path, edge, size), Some(([0, 0], [48, 40])));
    assert_eq!(region(&boolean, edge, size), Some(([-1, -1], [50, 42])));
    let outside = [60.0, 0.0, 70.0, 5.0];
    assert_eq!(region(&boolean, outside, size), None);
    let wide = MAX_RENDER_EDGE;
    let bounds = [0.0, 0.0, wide as f32, 4.0];
    let kept = Some(([0, -1], [wide, 6]));
    assert_eq!(region(&boolean, bounds, [wide, 40]), kept);
}
