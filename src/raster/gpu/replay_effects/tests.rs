use crate::raster::coverage::Passes;
use tiny_skia::{PathBuilder, Pixmap, Rect, Transform};

use super::super::GpuWorkTracker;
use super::super::device::{GpuContext, TexturePool};
use super::super::images::GpuImageCache;
use super::super::pipelines::GpuPipelines;
use super::super::readback::{ensure_healthy, gpu_or_skip, readback_texture_rgba_blocking};
use super::super::replay::{
    GpuReplayResources, GpuReplayTarget, render_display_list_to_rgba_blocking,
};
use super::super::replay_state::{FrameArea, GpuReplayInputs};
use super::cells::{MAX_SAMPLE_CELLS, MAX_SAMPLE_LEAVES};
use super::passes::{HoleSpread, inner_shadow_region};
use super::*;
use crate::ir::{BlurLook, BooleanOp, CapabilityDiagnostic, FigmaRounding};
use crate::limits::RequestMemoryBudget;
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
/// `LEFT` and `RIGHT`, which overlap.
const UNION: EffectSource = EffectSource::Boolean(BooleanId(1));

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
            rounding: FigmaRounding::DEFAULT,
        })?;
        session.work = GpuWorkTracker::with_caps(100, cap);
        let (width, height) = (source.width(), source.height());
        let texture = session.acquire_1x(RGBA8, [width, height])?;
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
            readback_texture_rgba_blocking(&self.ctx, vram, budget, texture, width, height, None);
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
            rounding: FigmaRounding::DEFAULT,
            look: BlurLook::DEFAULT,
        };
        let mut found = Vec::new();
        let pixels = render_display_list_to_rgba_blocking(resources, dl, target, &mut found);
        (pixels.unwrap().0, found)
    }
}

fn cpu_render(dl: &DisplayList) -> Vec<u8> {
    cpu_render_at(dl, 1)
}

/// The average of `factor` canvas pixels along each side of a pixel.
fn cpu_render_at(dl: &DisplayList, factor: u32) -> Vec<u8> {
    let [width, height] = SIZE.map(|side| side * factor);
    let mut target = Pixmap::new(width, height).unwrap();
    target.fill(color_to_skia(WHITE, 1.0));
    let params = CpuReplayParams {
        viewport_ts: Transform::from_scale(factor as f32, factor as f32),
        eff_scale: factor as f32,
        passes: Passes::Mean,
        band_cull_active: false,
        band_cull_pad_px: 0.0,
    };
    let budget = RequestMemoryBudget::new(8 * MIB);
    CpuTinySkiaBackend::new(&NoAssets, budget)
        .replay_into_pixmap(dl, &mut target, params, &mut Vec::new())
        .unwrap();
    let pixels = target.data().as_chunks::<4>().0;
    let average = |at: u32| {
        let corner = [at % SIZE[0] * factor, at / SIZE[0] * factor];
        std::array::from_fn::<u8, 4, _>(|channel| {
            let inside = (0..factor * factor).map(|k| {
                let [x, y] = [corner[0] + k % factor, corner[1] + k / factor];
                u32::from(pixels[(y * width + x) as usize][channel])
            });
            ((inside.sum::<u32>() + factor * factor / 2) / (factor * factor)) as u8
        })
    };
    (0..SIZE[0] * SIZE[1]).flat_map(average).collect()
}

fn max_diff(actual: &[u8], expected: &[u8]) -> u8 {
    assert_eq!(actual.len(), expected.len());
    let diffs = actual.iter().zip(expected).map(|(a, b)| a.abs_diff(*b));
    diffs.max().unwrap()
}

/// Red channel of the pixel at `[x, y]`.
fn red_at(pixels: &[u8], [x, y]: [usize; 2]) -> u8 {
    pixels[4 * (y * SIZE[0] as usize + x)]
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
    for op in [BooleanOp::Subtract, BooleanOp::Union] {
        let children = vec![leaf(RIGHT), leaf(LEFT)];
        let expr = BooleanExpr::Combine { op, children };
        builder.push_boolean(expr).unwrap();
    }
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
        is_rect: true,
        is_in_round_clip: false,
        cut: None,
        ink: None,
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
        is_layered: false,
    }
}

fn inner_shadow(source: EffectSource, offset: [f32; 2], spread: f32) -> PaintCmd {
    PaintCmd::InnerShadow {
        source,
        color: BLUE,
        offset,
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
    let (normal, multiply, near) = (BlendMode::Normal, BlendMode::Multiply, [3.0, 2.0]);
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
        ("inner shadow", vec![inner_shadow(path, near, 1.0)]),
        (
            "Boolean inner shadow",
            vec![inner_shadow(boolean, near, -1.0)],
        ),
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
        // The cells of a blur depend on the scale of the canvas, which is 2x on the GPU.
        let has_cells = dl.commands.iter().any(|cmd| match cmd {
            PaintCmd::BackgroundBlur { .. } => true,
            PaintCmd::PushIsolatedLayer {
                bg_blurs,
                layer_blur_radius,
                ..
            } => !bg_blurs.is_empty() || layer_blur_radius.is_some(),
            _ => false,
        });
        let cpu = cpu_render_at(&dl, if has_cells { 2 } else { 1 });
        let diff = max_diff(&pixels, &cpu);
        assert!(diff <= 3, "{name} differs from the CPU by {diff}");
        assert!(found.is_empty(), "{name}: {found:?}");
        assert_eq!(pixels == plain, name == "empty vector mask", "{name}");
        ensure_healthy(&rig.ctx).unwrap();
    }
}

/// Also holds the hole that is spread and then inverted against the CPU, which inverts and then spreads.
#[test]
fn gpu_inner_shadows_see_holes_beyond_their_shape() {
    let Some(mut rig) = Rig::new("gpu_inner_shadows_see_holes") else {
        return;
    };
    let [path, boolean] = sources();
    let cases = [
        // Leaves upwards and grows back into the shape.
        ([0.0, -30.0], -12.0, [[40, 16], [40, 37]]),
        // Leaves to the left and shrinks.
        ([-20.0, 0.0], 4.0, [[21, 30], [45, 30]]),
    ];
    for (offset, spread, probes) in cases {
        for source in [path, boolean, UNION] {
            let dl = scene(vec![inner_shadow(source, offset, spread)]);
            let (pixels, found) = rig.render(&dl);
            let diff = max_diff(&pixels, &cpu_render(&dl));
            assert!(diff <= 3, "{source:?}, {offset:?}: off by {diff}");
            assert!(found.is_empty(), "{source:?}, {offset:?}: {found:?}");
            let [near, far] = probes.map(|at| red_at(&pixels, at));
            assert!(near > far + 60, "{source:?}, {offset:?}: {near} {far}");
        }
    }
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn gpu_inner_shadows_hide_the_content_at_soft_edges() {
    let Some(mut rig) = Rig::new("gpu_inner_shadows_hide_the_content") else {
        return;
    };
    let shade = ColorRgba { a: 1.0, ..BLUE };
    let rects = [[10.4, 10.0, 20.0, 20.0], [20.3, 14.6, 20.0, 20.0]];
    for count in [1, 2] {
        // The shapes themselves in `color`, and optionally a shadow whose hole is far above them.
        let mut render = |color: ColorRgba, shadowed: bool| {
            let budget = RequestMemoryBudget::new(MIB);
            let mut builder = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
            let mut paths = Vec::new();
            for [x, y, w, h] in &rects[..count] {
                let rect = PathBuilder::from_rect(Rect::from_xywh(*x, *y, *w, *h).unwrap());
                let path = builder.push_tiny_skia_path(&rect).unwrap();
                builder.push_cmd(fill(path, color)).unwrap();
                paths.push(path);
            }
            let transform = Transform2D::identity();
            let source = if let [path] = paths[..] {
                EffectSource::Path {
                    path,
                    fill_rule: RULE,
                    transform,
                }
            } else {
                let leaves = paths.iter().map(|&path| BooleanExpr::Leaf {
                    path,
                    fill_rule: RULE,
                    transform,
                });
                let expr = BooleanExpr::Combine {
                    op: BooleanOp::Union,
                    children: leaves.collect(),
                };
                EffectSource::Boolean(builder.push_boolean(expr).unwrap())
            };
            if shadowed {
                let shadow = PaintCmd::InnerShadow {
                    source,
                    color: shade,
                    offset: [0.0, -40.0],
                    radius: 0.0,
                    spread: 0.0,
                    blend_mode: BlendMode::Normal,
                };
                builder.push_cmd(shadow).unwrap();
            }
            rig.render(&builder.finish()).0
        };
        let (shaded, plain) = (render(RED, true), render(shade, false));
        let edge = red_at(&plain, [10, 20]);
        assert!((60..220).contains(&edge), "{edge} is not a soft edge");
        let diff = max_diff(&shaded, &plain);
        assert!(diff <= 2, "{count} shapes: content shows through by {diff}");
    }
    ensure_healthy(&rig.ctx).unwrap();
}

fn combine(op: BooleanOp, children: Vec<BooleanExpr>) -> BooleanExpr {
    BooleanExpr::Combine { op, children }
}

fn leaf(path: u32) -> BooleanExpr {
    BooleanExpr::Leaf {
        path: PathId(path),
        fill_rule: RULE,
        transform: Transform2D::identity(),
    }
}

/// List with one path for each `[x, y, w, h]`, `expr` as its only Boolean and then `commands`.
fn boolean_list(rects: &[[f32; 4]], expr: BooleanExpr, commands: Vec<PaintCmd>) -> DisplayList {
    let budget = RequestMemoryBudget::new(MIB);
    let mut builder = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
    for &[x, y, w, h] in rects {
        let rect = PathBuilder::from_rect(Rect::from_xywh(x, y, w, h).unwrap());
        builder.push_tiny_skia_path(&rect).unwrap();
    }
    builder.push_boolean(expr).unwrap();
    for cmd in commands {
        builder.push_cmd(cmd).unwrap();
    }
    builder.finish()
}

/// Two overlapping shapes cast the unblurred shadow of the one outline around both, sample by sample.
#[test]
fn gpu_unblurred_shadows_of_a_boolean_are_those_of_its_outline() {
    let Some(mut rig) = Rig::new("gpu_unblurred_shadows_of_a_boolean") else {
        return;
    };
    let mut outline = PathBuilder::new();
    outline.move_to(10.4, 10.0);
    for (x, y) in [
        (30.4, 10.0),
        (30.4, 14.6),
        (40.3, 14.6),
        (40.3, 34.6),
        (20.3, 34.6),
        (20.3, 30.0),
        (10.4, 30.0),
    ] {
        outline.line_to(x, y);
    }
    outline.close();
    let outline = outline.finish().unwrap();
    let mut render = |is_boolean: bool, is_inner: bool, behind: bool, offset: [f32; 2]| {
        let budget = RequestMemoryBudget::new(MIB);
        let mut builder = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
        builder.push_tiny_skia_path(&outline).unwrap();
        for [x, y, w, h] in [[10.4, 10.0, 20.0, 20.0], [20.3, 14.6, 20.0, 20.0]] {
            let rect = PathBuilder::from_rect(Rect::from_xywh(x, y, w, h).unwrap());
            builder.push_tiny_skia_path(&rect).unwrap();
        }
        let both = combine(BooleanOp::Union, vec![leaf(1), leaf(2)]);
        let source = if is_boolean {
            EffectSource::Boolean(builder.push_boolean(both).unwrap())
        } else {
            EffectSource::Path {
                path: PathId(0),
                fill_rule: RULE,
                transform: Transform2D::identity(),
            }
        };
        let ink = ColorRgba { a: 0.25, ..RED };
        let shadow = if is_inner {
            let mut shadow = inner_shadow(source, offset, 0.0);
            if let PaintCmd::InnerShadow { radius, .. } = &mut shadow {
                *radius = 0.0;
            }
            shadow
        } else {
            let mut shadow = drop_shadow(source, 0.0, behind, BlendMode::Normal);
            if let PaintCmd::DropShadow {
                radius, offset: at, ..
            } = &mut shadow
            {
                (*radius, *at) = (0.0, offset);
            }
            shadow
        };
        for cmd in [fill(PathId(0), ink), shadow] {
            builder.push_cmd(cmd).unwrap();
        }
        rig.render(&builder.finish())
    };
    for offset in [[0.0, -1.0], [1.3, -2.6], [-60.0, 0.0], [0.0, 0.0]] {
        for (is_inner, behind) in [(true, false), (false, false), (false, true)] {
            let (found, notes) = render(true, is_inner, behind, offset);
            let (expected, _) = render(false, is_inner, behind, offset);
            assert!(notes.is_empty(), "{notes:?}");
            assert!(
                found == expected,
                "{offset:?}, inner {is_inner}, behind {behind}"
            );
        }
    }
    ensure_healthy(&rig.ctx).unwrap();
}

/// Per sample every operation shades exactly what the same shapes leave of content that they clip.
#[test]
fn gpu_inner_shadows_of_booleans_hide_the_content_at_soft_edges() {
    use BooleanOp::{Exclude, Intersect, Subtract, Union};

    let Some(mut rig) = Rig::new("gpu_inner_shadows_of_booleans_hide_the_content") else {
        return;
    };
    let shade = ColorRgba { a: 1.0, ..BLUE };
    // A clip and two overlapping shapes, all with soft edges.
    let rects = [
        [14.4, 12.3, 20.0, 16.0],
        [10.4, 10.0, 20.0, 20.0],
        [20.3, 14.6, 20.0, 20.0],
    ];
    let glyphs = || combine(Union, vec![leaf(1), leaf(2)]);
    // Each fill is a path with its clips, of which `true` ones are inverted.
    let cases = [
        (
            combine(Intersect, vec![leaf(0), glyphs()]),
            vec![(1, vec![(0, false)]), (2, vec![(0, false)])],
        ),
        (
            combine(
                Union,
                vec![combine(Intersect, vec![leaf(0), leaf(1)]), leaf(2)],
            ),
            vec![(1, vec![(0, false)]), (2, vec![])],
        ),
        (
            combine(Subtract, vec![glyphs(), leaf(0)]),
            vec![(1, vec![(0, true)]), (2, vec![(0, true)])],
        ),
        (
            combine(Exclude, vec![leaf(1), leaf(2)]),
            vec![(1, vec![(2, true)]), (2, vec![(1, true)])],
        ),
    ];
    for (expr, fills) in cases {
        let mut render = |color: ColorRgba, shadowed: bool| {
            let mut commands = Vec::new();
            for (path, clips) in &fills {
                commands.extend(clips.iter().map(|&(clip, inverted)| PaintCmd::PushClip {
                    path: PathId(clip),
                    fill_rule: RULE,
                    transform: Transform2D::identity(),
                    inverted,
                }));
                commands.push(fill(PathId(*path), color));
                commands.extend(clips.iter().map(|_| PaintCmd::PopClip));
            }
            if shadowed {
                commands.push(PaintCmd::InnerShadow {
                    source: EffectSource::Boolean(BooleanId(0)),
                    color: shade,
                    // The hole ends up far above the shapes.
                    offset: [0.0, -40.0],
                    radius: 0.0,
                    spread: 0.0,
                    blend_mode: BlendMode::Normal,
                });
            }
            rig.render(&boolean_list(&rects, expr.clone(), commands))
        };
        let ((shaded, found), (plain, _)) = (render(RED, true), render(shade, false));
        assert!(found.is_empty(), "{expr:?}: {found:?}");
        let mut reds = plain.iter().step_by(4);
        assert!(reds.any(|red| (60..220).contains(red)), "no soft edge");
        let diff = max_diff(&shaded, &plain);
        assert!(diff <= 2, "{expr:?}: content shows through by {diff}");
    }
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn gpu_inner_shadows_report_booleans_over_the_sample_clip_caps() {
    let Some(mut rig) = Rig::new("gpu_inner_shadows_report_booleans_over_the_caps") else {
        return;
    };
    let strips: Vec<_> = (0..=MAX_SAMPLE_LEAVES)
        .map(|index| [2.0 + 5.0 * index as f32, 10.0, 4.0, 20.0])
        .collect();
    for (op, count, reported) in [
        (BooleanOp::Union, MAX_SAMPLE_CELLS, false),
        (BooleanOp::Union, MAX_SAMPLE_CELLS + 1, true),
        (BooleanOp::Subtract, MAX_SAMPLE_LEAVES, false),
        (BooleanOp::Subtract, MAX_SAMPLE_LEAVES + 1, true),
    ] {
        let expr = combine(op, (0..count as u32).map(leaf).collect());
        let source = EffectSource::Boolean(BooleanId(0));
        // A spread keeps the Gaussian; the lattice needs no clips.
        let commands = vec![fill(PathId(0), RED), inner_shadow(source, [1.0, 2.0], 1.0)];
        let dl = boolean_list(&strips, expr, commands);
        let (pixels, found) = rig.render(&dl);
        let codes: Vec<_> = found.iter().map(|d| d.code.as_str()).collect();
        let expected: &[&str] = if reported {
            &["InnerShadowSampleClipFallback"]
        } else {
            &[]
        };
        assert_eq!(codes, expected, "{op:?} of {count}");
        let diff = max_diff(&pixels, &cpu_render(&dl));
        assert!(diff <= 3, "{op:?} of {count}: off by {diff}");
    }
    ensure_healthy(&rig.ctx).unwrap();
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

/// A frame that clips casts what its content and its clip share; that part has hard samples too.
#[test]
fn a_clipped_shape_casts_a_hard_shadow_like_a_whole_one_under_a_clip() {
    let Some(mut rig) = Rig::new("a_clipped_shape_casts_a_hard_shadow") else {
        return;
    };
    let mut letter = PathBuilder::new();
    letter.move_to(5.3, 3.1);
    letter.quad_to(40.2, 6.4, 30.7, 40.9);
    letter.line_to(24.1, 39.3);
    letter.quad_to(28.6, 12.2, 5.3, 9.8);
    letter.close();
    let letter = letter.finish().unwrap();
    // Cuts the letter across, and the shadow only moves along the cut.
    let band = PathBuilder::from_rect(Rect::from_xywh(-20.0, 0.0, 100.0, 22.3).unwrap());
    let half = ColorRgba::new(0.0, 0.0, 1.0, 0.5);
    for (offset, is_inner) in [(-1.0, true), (2.6, true), (-3.0, false), (4.4, false)] {
        let mut render = |is_boolean: bool| {
            let budget = RequestMemoryBudget::new(MIB);
            let mut builder = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
            let [path, clip] = [&letter, &band].map(|p| builder.push_tiny_skia_path(p).unwrap());
            let transform = Transform2D::identity();
            let leaf = |path| BooleanExpr::Leaf {
                path,
                fill_rule: RULE,
                transform,
            };
            let push = PaintCmd::PushClip {
                path: clip,
                fill_rule: RULE,
                transform,
                inverted: false,
            };
            let source = if is_boolean {
                let expr = BooleanExpr::Combine {
                    op: BooleanOp::Intersect,
                    children: vec![leaf(clip), leaf(path)],
                };
                EffectSource::Boolean(builder.push_boolean(expr).unwrap())
            } else {
                EffectSource::Path {
                    path,
                    fill_rule: RULE,
                    transform,
                }
            };
            let offset = [offset, 0.0];
            let shadow = if is_inner {
                PaintCmd::InnerShadow {
                    source,
                    color: half,
                    offset,
                    radius: 0.0,
                    spread: 0.0,
                    blend_mode: BlendMode::Normal,
                }
            } else {
                PaintCmd::DropShadow {
                    source,
                    color: half,
                    offset,
                    radius: 0.0,
                    spread: 0.0,
                    show_behind_node: false,
                    is_layered: false,
                    blend_mode: BlendMode::Normal,
                }
            };
            let mut commands = vec![push.clone(), fill(path, RED), PaintCmd::PopClip];
            if is_boolean {
                commands.push(shadow);
            } else {
                commands.extend([push, shadow, PaintCmd::PopClip]);
            }
            for cmd in commands {
                builder.push_cmd(cmd).unwrap();
            }
            rig.render(&builder.finish()).0
        };
        let (shared, whole) = (render(true), render(false));
        let first = (0..shared.len()).find(|at| shared[*at] != whole[*at]);
        let found = first.map(|at| (at, shared[at], whole[at]));
        assert_eq!(found, None, "{offset}, inner {is_inner}");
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
fn inner_shadows_are_computed_as_far_as_hole_and_blur_reach() {
    // Each box is `[x0, y0, x1, y1]`.
    let region = |[x0, y0, x1, y1]: [i64; 4]| Region {
        min: [x0, y0],
        max: [x1, y1],
    };
    let (card, square) = ([0, 0, 640, 84], [0, 0, 80, 80]);
    for (own, hole, reach, spread, work) in [
        // A Carbon card and an SDS square, whose holes both leave the box.
        (card, [0, -160, 640, -76], 211, -130, [-131, -211, 771, 84]),
        (square, [0, 16, 80, 96], 49, -8, [-9, 0, 89, 105]),
        (square, square, 49, 0, [-1, -1, 81, 81]),
        (square, [5, -7, 85, 73], 0, 0, square),
        // Of a hole out of reach only the empty pixels towards it are kept.
        (square, [900, 0, 980, 80], 49, 0, [0, -1, 129, 81]),
    ] {
        let found = inner_shadow_region(region(own), Some(region(hole)), reach, spread);
        assert_eq!(found, region(work), "{hole:?}");
    }
    let own = region(square);
    assert_eq!(inner_shadow_region(own, None, 49, -8), own);
}

#[test]
fn a_hole_is_spread_only_where_it_ends_up() {
    let region = |[x0, y0, x1, y1]: [i64; 4]| Region {
        min: [x0, y0],
        max: [x1, y1],
    };
    let area = |[x0, y0, x1, y1]: [u32; 4]| FrameArea {
        min: [x0, y0],
        max: [x1, y1],
    };
    let growing = HoleSpread {
        work: region([-9, 0, 89, 105]),
        hole: region([0, 16, 80, 96]),
        grow: 8,
        // Rounded corners leave four rows at both ends out of it.
        core: Some(area([9, 20, 89, 92])),
    };
    assert_eq!(growing.areas(0, 8), [area([1, 16, 97, 96])]);
    let bands = [area([1, 8, 97, 12]), area([1, 100, 97, 104])];
    assert_eq!(growing.areas(1, 8), bands);
    assert_eq!(growing.opaque(), Some(area([1, 12, 97, 100])));
    // The first of two passes: the second reads three rows more, which are the first ones outside.
    assert_eq!(growing.areas(0, 5), [area([4, 16, 94, 96])]);
    let bands = [area([1, 11, 97, 15]), area([1, 97, 97, 101])];
    assert_eq!(growing.areas(1, 5), bands);

    let unknown = HoleSpread {
        core: None,
        ..growing
    };
    assert_eq!(unknown.areas(1, 8), [area([1, 8, 97, 104])]);
    assert_eq!(unknown.opaque(), None);
    let shrinking = HoleSpread { grow: 0, ..unknown };
    for axis in [0, 1] {
        assert_eq!(shrinking.areas(axis, 8), [area([9, 16, 89, 96])]);
    }
}

/// Figma blurs what is below a glass anew, and leaves the blur of a lower one out.
#[test]
fn a_glass_sees_the_fill_of_a_lower_one_but_not_its_blur() {
    let Some(mut rig) = Rig::new("a_glass_sees_the_fill_of_a_lower_one") else {
        return;
    };
    let glass = |path| PaintCmd::BackgroundBlur {
        spec: blur_spec(path, 5.0),
        opacity: 1.0,
    };
    let mut shown = |commands: Vec<PaintCmd>| {
        let mut dl = scene(commands);
        let budget = RequestMemoryBudget::new(MIB);
        let page = DisplayListBuilder::new([0.0; 4], Some(WHITE), budget).unwrap();
        dl.underlay = Some(Box::new(page.finish()));
        let (pixels, _) = rig.render(&dl);
        let [x0, y0, w, h] = RECTS[2].map(|v| v as usize);
        let row = |y: usize| {
            let first = 4 * (y * SIZE[0] as usize + x0);
            pixels[first..first + 4 * w].to_vec()
        };
        (y0..y0 + h).flat_map(row).collect::<Vec<u8>>()
    };
    let veil = rgba(1.0, 1.0, 1.0, 0.3);
    let both = shown(vec![glass(ALL), fill(ALL, veil), glass(RIGHT)]);
    let upper = shown(vec![fill(ALL, veil), glass(RIGHT)]);
    assert!(both == upper);
    assert!(both != shown(vec![glass(RIGHT)]));
}

/// A glass that a Boolean cuts reads the box around it, and shows nothing beside the shapes.
#[test]
fn a_boolean_cuts_what_a_glass_shows_sample_by_sample() {
    let Some(mut rig) = Rig::new("a_boolean_cuts_what_a_glass_shows") else {
        return;
    };
    let rects = [
        [4.0, 4.0, 36.0, 30.0],
        [4.0, 4.0, 12.3, 30.0],
        [22.6, 4.0, 17.4, 30.0],
        [0.0, 0.0, 21.0, 40.0],
    ];
    let both = combine(BooleanOp::Union, vec![leaf(1), leaf(2)]);
    let mut shown = |cut: Option<EffectSource>, is_blurred: bool| {
        let spec = BgBlurSpec {
            cut,
            ..blur_spec(PathId(0), 5.0)
        };
        let mut commands = vec![fill(PathId(3), RED)];
        commands.extend(is_blurred.then_some(PaintCmd::BackgroundBlur { spec, opacity: 1.0 }));
        rig.render(&boolean_list(&rects, both.clone(), commands)).0
    };
    let cut = shown(Some(EffectSource::Boolean(BooleanId(0))), true);
    let (whole, none) = (shown(None, true), shown(None, false));
    assert!(whole != none);
    for (at, px) in cut.as_chunks::<4>().0.iter().enumerate() {
        let x = at % SIZE[0] as usize;
        // Columns 16 and 22 are cut within the pixel.
        let expected = match x {
            16 | 22 => continue,
            17..22 => &none,
            _ => &whole,
        };
        assert_eq!(px[..], expected[4 * at..4 * at + 4], "pixel {at}");
    }
}
