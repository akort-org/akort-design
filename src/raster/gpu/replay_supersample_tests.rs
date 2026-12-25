use crate::raster::coverage::Passes;
use tiny_skia::{PathBuilder, Pixmap, Rect, Transform};

use super::super::WASM_VRAM_BUDGET_BYTES;
use super::super::device::VramReservation;
use super::super::readback::{ensure_healthy, readback_texture_rgba_blocking, wait_for_submission};
use super::super::replay::tests::{MIB, NoAssets, Rig, SIZE, clip, fill, list, list_of};
use super::super::replay::{
    GpuReplayTarget, render_display_list_to_rgba_blocking, render_display_list_to_texture,
};
use super::*;
use crate::error::DesignError;
use crate::ir::{
    BlendMode, BooleanOp, ColorRgba, FigmaRounding, MaskKind, StrokeAlign, Transform2D,
};
use crate::limits::RequestMemoryBudget;
use crate::raster::cpu::{CpuReplayParams, CpuTinySkiaBackend};
use crate::raster::display_list::{
    BgBlurSpec, BooleanExpr, EffectSource, InlineImage, PathFillRule, PathId, ResolvedPaint,
};
use crate::raster::supersample::downsample_2x_band_into_canvas;

/// The first scale above the supersampled range.
const PLAIN_SCALE: f32 = f32::from_bits(2.0_f32.to_bits() + 1);

fn target(ts: [f32; 3], eff_scale: f32, target_size: [u32; 2]) -> GpuReplayTarget {
    let [scale, x, y] = ts;
    let mut viewport_ts = Transform2D::identity();
    (viewport_ts.m00, viewport_ts.m11) = (scale, scale);
    (viewport_ts.m02, viewport_ts.m12) = (x, y);
    GpuReplayTarget {
        viewport_ts,
        eff_scale,
        target_size,
        background: None,
        rounding: FigmaRounding::DEFAULT,
    }
}

/// Reserves the VRAM budget down to `left` bytes, so that a small frame can come near its end.
fn leave_vram(rig: &Rig, left: u64) -> VramReservation {
    let vram = rig.ctx.vram_budget();
    vram.try_reserve(vram.limit_bytes() - left).unwrap()
}

/// Premultiplied pixels of one render.
fn render(
    rig: &mut Rig,
    dl: &DisplayList,
    target: GpuReplayTarget,
    found: &mut Vec<CapabilityDiagnostic>,
) -> Vec<u8> {
    let texture = render_display_list_to_texture(rig.resources(), dl, target, found).unwrap();
    // As the renderer does before its own readback, or idle textures could leave no room for the staging buffer.
    wait_for_submission(&rig.ctx, None).unwrap();
    rig.resources().pool.trim();
    let ([width, height], vram) = (target.target_size, rig.ctx.vram_budget());
    assert_eq!(texture.texture().width(), width);
    assert_eq!(texture.texture().height(), height);
    let (ctx, budget, texture) = (&rig.ctx, &rig.budget, texture.texture());
    let read = readback_texture_rgba_blocking(ctx, vram, budget, texture, width, height, None);
    ensure_healthy(ctx).unwrap();
    read.unwrap().0
}

/// [`fill`] in a colour that needs no backdrop, which would take memory of its own.
fn opaque_fill(path: PathId) -> PaintCmd {
    let mut command = fill(path);
    if let PaintCmd::FillPath { paint, .. } = &mut command {
        *paint = ResolvedPaint::Solid(ColorRgba::new(0.2, 0.4, 0.6, 1.0));
    }
    command
}

fn diagnostic(code: &str) -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: code.to_owned(),
        node_id: None,
        message: code.to_lowercase(),
    }
}

fn first_plan(eff_scale: f32, size: [u32; 2], longest: u32, cap: u64) -> SupersamplePlan {
    let (dl, budget) = (list(|_| ()), RequestMemoryBudget::new(MIB));
    let target = target([1.0, 0.0, 0.0], eff_scale, size);
    let mut planner = SlicePlanner::new(&dl, &target, &budget, longest, cap);
    planner.first().unwrap()
}

fn whole(output: [u32; 2]) -> SupersamplePlan {
    SupersamplePlan::Active(SlicePlan::whole(output.map(|side| side * 2)))
}

#[test]
fn only_scales_in_the_cpu_range_are_supersampled() {
    let plan = |scale| first_plan(scale, [64, 32], 8192, u64::MAX);
    for scale in [f32::MIN_POSITIVE, 0.5, 1.0, 2.0] {
        assert_eq!(plan(scale), whole([64, 32]), "{scale}");
    }
    let infinite = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
    for scale in [0.0, -0.0, -1.0, PLAIN_SCALE].into_iter().chain(infinite) {
        assert_eq!(plan(scale), SupersamplePlan::Inactive, "{scale}");
    }
}

#[test]
fn the_plan_cuts_what_exceeds_a_texture_and_refuses_what_no_slices_help() {
    let plan = |size, cap| first_plan(1.0, size, 8192, cap);
    for size in [[4096, 1], [1, 4096]] {
        assert_eq!(plan(size, u64::MAX), whole(size));
    }
    for (size, root) in [
        ([4097, 1], [4098, 2]),
        ([1, 4097], [2, 4098]),
        ([8192, 1], [8192, 2]),
    ] {
        let SupersamplePlan::Active(slices) = plan(size, u64::MAX) else {
            panic!("{size:?} was refused");
        };
        assert_eq!((slices.root, slices.slices.len()), (root, 2), "{size:?}");
    }
    for (size, actual) in [([8193, 1], 16_386), ([u32::MAX, 1], u64::from(u32::MAX))] {
        let refused = SupersamplePlan::Refused {
            limit: "MAX_GPU_TEXTURE_DIMENSION",
            actual,
            max: 8192,
        };
        assert_eq!(plan(size, u64::MAX), refused);
    }

    // Per target pixel: 4 texels of 4x RGBA8 and 4x depth-stencil, then the output; one tile cannot be cut.
    let bytes = 100 * 50 * (4 * (4 * 4 + 4 * 8) + 4);
    assert_eq!(plan([100, 50], bytes), whole([100, 50]));
    let refused = SupersamplePlan::Refused {
        limit: "MAX_GPU_VRAM_BYTES",
        actual: bytes,
        max: bytes - 1,
    };
    assert_eq!(plan([100, 50], bytes - 1), refused);
    // Slices get seven eighths of the native budget, but what no grid cuts may use all of it.
    let native = super::super::NATIVE_VRAM_BUDGET_BYTES;
    let SupersamplePlan::Active(slices) = plan([4096, 4096], native) else {
        panic!("a large frame was refused");
    };
    assert_eq!((slices.root, slices.slices.len()), ([8192, 4096], 2));
}

#[test]
fn a_frame_is_cut_smaller_at_most_twice() {
    let (dl, budget) = (list(|_| ()), RequestMemoryBudget::new(MIB));
    let target = target([1.0, 0.0, 0.0], 1.0, [2048, 2048]);
    let mut planner = SlicePlanner::new(&dl, &target, &budget, 8192, u64::MAX);
    let SupersamplePlan::Active(mut plan) = planner.first().unwrap() else {
        panic!("not supersampled");
    };
    let mut counts = vec![plan.slices.len()];
    while let Some(smaller) = planner.smaller(&plan).unwrap() {
        counts.push(smaller.slices.len());
        plan = smaller;
    }
    // Half of what the frame needs, although the budget allowed far more; the output takes its share too.
    assert_eq!(counts, [1, 3, 8]);
    drop(planner);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn attempts_step_down_from_2x_exact_over_2x_pyramid_to_1x() {
    use ReplayAttempt::{DoubleExact, DoublePyramid, Single};

    const TEXELS: &str = "MAX_GPU_TEXEL_OPS";
    let identity = Transform2D::identity();
    let canvas = |scale| Canvas::of(&target([1.0, 0.0, 0.0], scale, SIZE), 2);
    let next = |dl: &DisplayList, scale| DoubleExact.after_limit(TEXELS, dl, &canvas(scale));
    let spread_shadow = |radius| {
        list_of(vec![PaintCmd::DropShadow {
            source: EffectSource::Path {
                path: PathId(0),
                fill_rule: PathFillRule::NonZero,
                transform: identity,
            },
            color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
            offset: [0.0; 2],
            radius,
            spread: 1.0,
            show_behind_node: true,
            blend_mode: BlendMode::Normal,
            is_layered: false,
        }])
    };
    let layer_blur = |radius| {
        list_of(vec![PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: Some(radius),
            bg_blurs: Vec::new(),
            bounds_hint: None,
        }])
    };
    assert_eq!(next(&layer_blur(100.0), 1.0), Single, "from the lattice");
    // At scale 1 the radius is the sigma of the 2x frame.
    let (large, small) = (spread_shadow(24.5), spread_shadow(24.0));
    assert_eq!(next(&large, 1.0), DoublePyramid);
    let last = DoublePyramid.after_limit(TEXELS, &large, &canvas(1.0));
    assert_eq!(last, Single);
    assert_eq!(next(&small, 1.0), Single);
    assert_eq!(next(&small, 1.5), DoublePyramid);
    for limit in ["MAX_GPU_VRAM_BYTES", "MAX_GPU_DRAW_CALLS"] {
        assert_eq!(DoubleExact.after_limit(limit, &large, &canvas(1.0)), Single);
    }
    let glass = list_of(vec![PaintCmd::BackgroundBlur {
        spec: BgBlurSpec {
            path: PathId(0),
            fill_rule: PathFillRule::NonZero,
            transform: identity,
            radius: 100.0,
            is_rect: true,
            is_in_round_clip: false,
            cut: None,
        },
        opacity: 1.0,
    }]);
    assert_eq!(next(&glass, 1.0), Single);
    // Neither a closed form nor the lattice runs a blur that a pyramid could replace.
    let shadow = |source, spread, blend_mode| {
        list_of(vec![PaintCmd::DropShadow {
            source,
            color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
            offset: [0.0; 2],
            radius: 108.0,
            spread,
            show_behind_node: true,
            blend_mode,
            is_layered: false,
        }])
    };
    let (path, fill_rule) = (PathId(0), PathFillRule::NonZero);
    let outline = EffectSource::Path {
        path,
        fill_rule,
        transform: identity,
    };
    let rect = EffectSource::RoundRect {
        path,
        rect: [0.0, 0.0, 4.0, 4.0],
        radius: 1.0,
        fill_rule,
        transform: identity,
        is_circle: false,
    };
    for (source, spread, blend_mode, expected) in [
        (outline, 0.0, BlendMode::Normal, Single),
        (outline, 1.0, BlendMode::Normal, DoublePyramid),
        (rect, 1.0, BlendMode::Normal, Single),
        (rect, 0.0, BlendMode::Multiply, Single),
        (rect, 1.0, BlendMode::Multiply, Single),
    ] {
        let scene = shadow(source, spread, blend_mode);
        assert_eq!(next(&scene, 1.0), expected, "{source:?}, {spread}");
    }

    let factors = [DoubleExact, DoublePyramid, Single].map(ReplayAttempt::factor);
    assert_eq!(factors, [2, 2, 1]);
    for (step, code) in [
        (Step::Slices(3), "GpuSliceRetry"),
        (Step::Pyramids, "GpuSupersamplePyramidRetry"),
        (Step::Single, "GpuSupersampleFallback"),
    ] {
        let found = step_diagnostic(step, &limit_reason(TEXELS, 3, 2));
        assert_eq!(found.code, code);
        assert!(found.message.contains("MAX_GPU_TEXEL_OPS (3 > 2)"));
    }
}

/// Premultiplied pixels of a plain CPU replay at `scale` times [`SIZE`].
fn cpu_replay(dl: &DisplayList, scale: u16) -> Pixmap {
    let [width, height] = SIZE.map(|side| side * u32::from(scale));
    let mut pixmap = Pixmap::new(width, height).unwrap();
    let eff_scale = f32::from(scale);
    let params = CpuReplayParams {
        viewport_ts: Transform::from_scale(eff_scale, eff_scale),
        passes: Passes::Mean,
        eff_scale,
        band_cull_active: false,
        band_cull_pad_px: 0.0,
    };
    CpuTinySkiaBackend::new(&NoAssets, RequestMemoryBudget::new(8 * MIB))
        .replay_into_pixmap(dl, &mut pixmap, params, &mut Vec::new())
        .unwrap();
    pixmap
}

#[test]
fn boolean_strokes_match_the_supersampled_cpu_replay() {
    let Some(mut rig) = Rig::new("boolean_strokes_match_the_supersampled_cpu") else {
        return;
    };
    let max_diff = |a: &[u8], b: &[u8]| {
        let diffs = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b));
        diffs.max().unwrap()
    };
    // Pixels to grow by round at the replay scale, so a centered odd weight differs from 1x.
    for (align, same_as_1x) in [
        (StrokeAlign::Inside, true),
        (StrokeAlign::Center, false),
        (StrokeAlign::Outside, true),
    ] {
        let dl = list(|b| {
            let children = [[0.0, 4.0, 24.0, 12.0], [10.0, 8.0, 20.0, 5.0]].map(|[x, y, w, h]| {
                let rect = Rect::from_xywh(x, y, w, h).unwrap();
                let path = b.push_tiny_skia_path(&PathBuilder::from_rect(rect));
                BooleanExpr::Leaf {
                    path: path.unwrap(),
                    fill_rule: PathFillRule::NonZero,
                    transform: Transform2D::identity(),
                }
            });
            let expr = BooleanExpr::Combine {
                op: BooleanOp::Subtract,
                children: children.to_vec(),
            };
            let bool_id = b.push_boolean(expr).unwrap();
            b.push_cmd(PaintCmd::StrokeBoolean {
                bool_id,
                transform: Transform2D::identity(),
                node_size: [24.0, 12.0],
                weight: 3.0,
                align,
                paint: ResolvedPaint::Solid(ColorRgba::new(0.9, 0.35, 0.1, 0.5)),
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            })
            .unwrap();
        });
        let mut expected = Pixmap::new(SIZE[0], SIZE[1]).unwrap();
        let (double, rounding) = (cpu_replay(&dl, 2), FigmaRounding::DEFAULT);
        downsample_2x_band_into_canvas(&double, &mut expected, [0, 0, SIZE[1]], rounding, 255);
        let view = target([1.0, 0.0, 0.0], 1.0, SIZE);
        let actual = render(&mut rig, &dl, view, &mut Vec::new());
        let diff = max_diff(&actual, expected.data());
        assert!(diff <= 1, "{align:?}: off by {diff}");
        let from_1x = max_diff(cpu_replay(&dl, 1).data(), expected.data());
        assert_eq!(from_1x <= 3, same_as_1x, "{align:?}: 1x off by {from_1x}");
    }
}

/// Cards of solid colour every 40 pixels, with a gap beside each.
fn cards([width, height]: [u32; 2]) -> DisplayList {
    list(|b| {
        for (x, y) in (0..height)
            .step_by(40)
            .flat_map(|y| (0..width).step_by(40).map(move |x| (x, y)))
        {
            let rect = Rect::from_xywh(x as f32 + 3.25, y as f32 + 2.5, 33.5, 30.25).unwrap();
            let path = b
                .push_tiny_skia_path(&PathBuilder::from_rect(rect))
                .unwrap();
            b.push_cmd(fill(path)).unwrap();
        }
    })
}

#[test]
fn a_target_wider_than_half_the_device_limit_stays_at_2x_in_slices() {
    let name = "a_target_wider_than_half_the_device_limit";
    let (Some(mut small), Some(mut large)) = (Rig::new(name), Rig::new(name)) else {
        return;
    };
    let (caller, recorded) = (diagnostic("Caller"), diagnostic("Recorded"));
    const EDGE: u32 = 1024;
    small.limit_texture_edge(EDGE);
    for size in [
        [EDGE / 2 + 1, 50],
        [50, EDGE / 2 + 1],
        [1000, 700],
        [EDGE, EDGE],
    ] {
        let mut dl = cards(size);
        dl.diagnostics.push(recorded.clone());
        for rig in [&mut small, &mut large] {
            rig.budget = RequestMemoryBudget::new(32 * MIB);
        }
        let view = target([1.0, 0.0, 0.0], 1.0, size);
        let mut found = vec![caller.clone()];
        let sliced = render(&mut small, &dl, view, &mut found);
        assert_eq!(found, [caller.clone(), recorded.clone()], "{size:?}");
        assert!(
            sliced == render(&mut large, &dl, view, &mut Vec::new()),
            "{size:?}"
        );
        let plain = target([1.0, 0.0, 0.0], PLAIN_SCALE, size);
        assert!(sliced != render(&mut large, &dl, plain, &mut Vec::new()));
        assert_eq!(small.budget.current_bytes(), 0);
    }

    // The real limit, on which textures of the doubled size would be invalid.
    let max = large.ctx.limits.max_texture_dimension_2d;
    let size = [max / 2 + 1, 5];
    let (dl, mut found) = (cards(size), Vec::new());
    let pixels = render(
        &mut large,
        &dl,
        target([1.0, 0.0, 0.0], 1.0, size),
        &mut found,
    );
    assert!(found.is_empty(), "{found:?}");
    let last_card = (max / 2 / 40 * 40 - 40) as usize;
    let row = 4 * size[0] as usize * 4;
    let alpha = |x: usize| pixels[row + 4 * x + 3];
    assert_eq!([alpha(last_card + 1), alpha(last_card + 20)], [0, 127]);
}

#[test]
fn slices_share_the_images_of_their_frame_and_its_work_cap_while_they_can() {
    const SCREEN: [u32; 2] = [1974, 1525];
    let Some(mut rig) = Rig::new("slices_share_the_images_and_the_work_cap") else {
        return;
    };
    rig.limit_texture_edge(2048);
    rig.budget = RequestMemoryBudget::new(64 * MIB);
    let view = target([1.0, 0.0, 0.0], 1.0, SCREEN);
    let image = PaintCmd::DrawInlineImage {
        image: InlineImage::new(64, 64, vec![200; 64 * 64 * 4]).unwrap(),
        transform: Transform2D::identity(),
        node_size: SCREEN.map(|side| side as f32),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    };
    let dl = list_of(vec![image]);
    let submissions = rig.ctx.submissions().clone();
    let mut submitted = || {
        let (before, mut found) = (submissions.submitted(), Vec::new());
        render_display_list_to_texture(rig.resources(), &dl, view, &mut found).unwrap();
        assert!(found.is_empty(), "{found:?}");
        submissions.submitted() - before
    };
    // 3948 x 3050 texels in roots of at most 2048: one submission each, and the upload once.
    assert_eq!([submitted(), submitted()], [5, 4]);

    // No slice alone comes near the cap, but the frame does not fit it, so each gets one for itself.
    let dl = multiplied(80, [0.0, 0.0, 1974.0, 1525.0]);
    let mut found = Vec::new();
    render(&mut rig, &dl, view, &mut found);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].code, "GpuSliceRetry");
    assert!(found[0].message.contains("MAX_GPU_TEXEL_OPS"), "{found:?}");
    assert!(found[0].message.contains("in 4 slices"), "{found:?}");
}

#[test]
fn a_frame_or_image_over_the_limit_of_a_small_device_is_an_error() {
    let Some(mut rig) = Rig::new("a_frame_or_image_over_the_limit_of_a_small_device") else {
        return;
    };
    rig.limit_texture_edge(64);
    let texels = InlineImage::new(65, 1, vec![255; 65 * 4]).unwrap();
    let image = PaintCmd::DrawInlineImage {
        image: texels,
        transform: Transform2D::identity(),
        node_size: [8.0, 8.0],
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    };
    for (cmd, size) in [(fill(PathId(0)), [65, 5]), (image, [16, 16])] {
        let view = target([1.0, 0.0, 0.0], PLAIN_SCALE, size);
        let (dl, mut found) = (list_of(vec![cmd]), Vec::new());
        let rendered = render_display_list_to_texture(rig.resources(), &dl, view, &mut found);
        let Err(DesignError::LimitExceeded { limit, actual, max }) = rendered else {
            panic!("{size:?} did not hit a limit");
        };
        assert_eq!((limit, actual, max), ("MAX_GPU_TEXTURE_DIMENSION", 65, 64));
    }
}

#[test]
fn idle_textures_of_a_frame_near_the_vram_cap_do_not_block_its_readback() {
    let Some(mut rig) = Rig::new("idle_textures_of_a_frame_near_the_vram_cap") else {
        return;
    };
    rig.budget = RequestMemoryBudget::new(64 * MIB);
    let _pin = leave_vram(&rig, 1024 * MIB as u64);
    // The 2x frame takes 1060 of 1073 MB, and the staging buffer needs 20 MB more.
    let view = target([1.0, 0.0, 0.0], 1.0, [2000, 2500]);
    let (dl, mut found) = (list_of(vec![opaque_fill(PathId(0))]), Vec::new());
    let rendered = render_display_list_to_rgba_blocking(rig.resources(), &dl, view, &mut found);
    assert_eq!(rendered.unwrap().0.len(), 2000 * 2500 * 4);
    assert!(found.is_empty(), "{found:?}");
}

/// `count` rectangles of `[x, y, w, h]`, each multiplied with what lies below.
fn multiplied(count: usize, [x, y, w, h]: [f32; 4]) -> DisplayList {
    list(|b| {
        let rect = PathBuilder::from_rect(Rect::from_xywh(x, y, w, h).unwrap());
        let path = b.push_tiny_skia_path(&rect).unwrap();
        for _ in 0..count {
            let mut cmd = fill(path);
            if let PaintCmd::FillPath { blend_mode, .. } = &mut cmd {
                *blend_mode = BlendMode::Multiply;
            }
            b.push_cmd(cmd).unwrap();
        }
    })
}

#[test]
fn work_and_memory_of_a_double_size_frame_follow_what_is_visible() {
    const SCREEN: [u32; 2] = [1974, 1525];
    let Some(mut rig) = Rig::new("work_and_memory_of_a_double_size_frame") else {
        return;
    };
    rig.budget = RequestMemoryBudget::new(64 * MIB);
    // At 2x the whole screen has 48 M samples, so 42 copies of it would exceed the texel cap.
    let blends = multiplied(70, [100.0, 80.0, 64.0, 40.0]);
    let _pin = leave_vram(&rig, 1024 * MIB as u64);
    // One more whole frame of layers would exceed what is left of the VRAM budget.
    let clipped_layers = list(|b| {
        let window = PathBuilder::from_rect(Rect::from_xywh(100.0, 80.0, 64.0, 40.0).unwrap());
        let window = b.push_tiny_skia_path(&window).unwrap();
        let page = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, 1974.0, 1525.0).unwrap());
        let page = b.push_tiny_skia_path(&page).unwrap();
        let mask = PaintCmd::PushMaskGroup {
            kind: MaskKind::Alpha,
            vector_mask: None,
        };
        let faded = PaintCmd::PushPassThroughLayer {
            opacity: 0.5,
            layer_blur_radius: None,
            max_bg_blur_radius: 0.0,
            roi_scene_bounds: None,
        };
        for cmd in [
            clip(window),
            mask,
            fill(page),
            PaintCmd::BeginMaskContent,
            faded,
            fill(page),
            PaintCmd::PopPassThroughLayer,
            PaintCmd::PopMaskGroup,
            PaintCmd::PopClip,
        ] {
            b.push_cmd(cmd).unwrap();
        }
    });
    // Each shadow is a line of one pixel, but its shape covers most of the screen.
    let borders = list(|b| {
        let card = PathBuilder::from_rect(Rect::from_xywh(20.0, 20.0, 1900.0, 1400.0).unwrap());
        let path = b.push_tiny_skia_path(&card).unwrap();
        for _ in 0..20 {
            b.push_cmd(PaintCmd::InnerShadow {
                source: EffectSource::Path {
                    path,
                    fill_rule: PathFillRule::NonZero,
                    transform: Transform2D::identity(),
                },
                color: ColorRgba::new(0.1, 0.1, 0.1, 1.0),
                offset: [0.0, -1.0],
                radius: 0.0,
                spread: 0.0,
                blend_mode: BlendMode::Normal,
            })
            .unwrap();
        }
    });
    let row = SCREEN[0] as usize;
    for (name, dl, inked) in [
        ("blends", blends, 80 * row + 100),
        ("clipped layers", clipped_layers, 119 * row + 163),
        ("borders", borders, 1419 * row + 1000),
    ] {
        let mut found = Vec::new();
        let view = target([1.0, 0.0, 0.0], 1.0, SCREEN);
        let pixels = render(&mut rig, &dl, view, &mut found);
        assert!(found.is_empty(), "{name}: {found:?}");
        let pixels = pixels.as_chunks::<4>().0;
        assert!(pixels[inked][3] > 0, "{name}");
        assert_eq!(pixels[0], [0; 4], "{name}");
    }
}

#[test]
fn blends_over_the_whole_frame_that_exceed_the_work_cap_stay_at_2x_in_slices() {
    const SCREEN: [u32; 2] = [1974, 1525];
    let Some(mut rig) = Rig::new("blends_that_cover_the_whole_frame") else {
        return;
    };
    rig.budget = RequestMemoryBudget::new(64 * MIB);
    let dl = multiplied(80, [0.0, 0.0, 1974.0, 1525.0]);
    let mut found = Vec::new();
    let view = target([1.0, 0.0, 0.0], 1.0, SCREEN);
    let pixels = render(&mut rig, &dl, view, &mut found);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].code, "GpuSliceRetry");
    assert!(found[0].message.contains("MAX_GPU_TEXEL_OPS"), "{found:?}");
    // They end on whole pixels, so that both scales give the same.
    let plain = target([1.0, 0.0, 0.0], PLAIN_SCALE, SCREEN);
    assert!(pixels == render(&mut rig, &dl, plain, &mut Vec::new()));
}

#[test]
fn a_failed_double_size_pass_leaves_only_the_fallback_diagnostic() {
    const BLURS: usize = 4;
    const CLIPS: usize = 400;
    // Too many even for the largest of the slices that share the work.
    const BLENDS: usize = 170;
    let Some(mut rig) = Rig::new("a_failed_double_size_pass") else {
        return;
    };
    rig.budget = RequestMemoryBudget::new(64 * MIB);
    // The last blur is approximated, and the clips exceed the texel cap, only at the double size.
    let dl = list(|b| {
        let square = Rect::from_xywh(10.0, 10.0, 980.0, 680.0).unwrap();
        let square = PathBuilder::from_rect(square);
        let path = b.push_tiny_skia_path(&square).unwrap();
        for _ in 0..BLURS {
            let shadow = PaintCmd::DropShadow {
                source: EffectSource::Path {
                    path,
                    fill_rule: PathFillRule::NonZero,
                    transform: Transform2D::identity(),
                },
                color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
                offset: [0.0; 2],
                radius: 30.0,
                // Keeps it from the lattice.
                spread: 1.0,
                show_behind_node: true,
                blend_mode: BlendMode::Normal,
                is_layered: false,
            };
            b.push_cmd(shadow).unwrap();
        }
        // The page crosses each ellipse, so every clip is marked over the whole target.
        let page = Rect::from_xywh(0.0, 0.0, 1000.0, 700.0).unwrap();
        let ellipse = PathBuilder::from_oval(page).unwrap();
        let ellipse = b.push_tiny_skia_path(&ellipse).unwrap();
        let page = b
            .push_tiny_skia_path(&PathBuilder::from_rect(page))
            .unwrap();
        for _ in 0..CLIPS {
            b.push_cmd(clip(ellipse)).unwrap();
        }
        b.push_cmd(fill(page)).unwrap();
        for _ in 0..CLIPS {
            b.push_cmd(PaintCmd::PopClip).unwrap();
        }
        for _ in 0..BLENDS {
            let mut blend = fill(page);
            if let PaintCmd::FillPath { blend_mode, .. } = &mut blend {
                *blend_mode = BlendMode::Multiply;
            }
            b.push_cmd(blend).unwrap();
        }
    });
    let mut found = Vec::new();
    let double = target([2.0, 0.0, 0.0], 4.0, [2000, 1400]);
    let failed = render_display_list_to_texture(rig.resources(), &dl, double, &mut found);
    let Err(DesignError::LimitExceeded { limit, .. }) = failed else {
        panic!("the double size did not hit a limit: {found:?}");
    };
    assert_eq!(limit, "MAX_GPU_TEXEL_OPS");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].code, "GpuBlurApproximation");

    found.clear();
    let single = target([1.0, 0.0, 0.0], 2.0, [1000, 700]);
    let pixels = render(&mut rig, &dl, single, &mut found);
    assert!(pixels.iter().any(|&byte| byte > 0));
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].code, "GpuSupersampleFallback");
    assert!(found[0].message.contains("MAX_GPU_TEXEL_OPS"), "{found:?}");
    assert_eq!(rig.budget.current_bytes(), 0);
}

#[test]
fn a_frame_that_meets_the_cap_midway_ends_at_2x_in_smaller_slices() {
    let Some(mut rig) = Rig::new("a_frame_that_meets_the_cap_midway") else {
        return;
    };
    rig.budget = RequestMemoryBudget::new(64 * MIB);

    // F245 case 1: 1200x900 with a full-frame isolated layer needs more than 256 MiB as a whole.
    let dl_layer = list(|b| {
        let rect = Rect::from_xywh(0.0, 0.0, 1200.0, 900.0).unwrap();
        let path = b
            .push_tiny_skia_path(&PathBuilder::from_rect(rect))
            .unwrap();
        b.push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 0.5,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: None,
            bg_blurs: Vec::new(),
            bounds_hint: Some([0.0, 0.0, 1200.0, 900.0]),
        })
        .unwrap();
        b.push_cmd(fill(path)).unwrap();
        b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    });
    let view = target([1.0, 0.0, 0.0], 1.0, [1200, 900]);
    let mut found = Vec::new();
    let expected = render(&mut rig, &dl_layer, view, &mut found);
    assert!(found.is_empty(), "{found:?}");
    rig.resources().pool.trim();
    let vram = rig.ctx.vram_budget().clone();
    assert_eq!(vram.current_bytes(), 0);

    let _pin = leave_vram(&rig, WASM_VRAM_BUDGET_BYTES);
    let pinned = vram.current_bytes();
    assert!(expected == render(&mut rig, &dl_layer, view, &mut found));
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].code, "GpuSliceRetry");
    assert!(found[0].message.contains("MAX_GPU_VRAM_BYTES"), "{found:?}");
    // The abandoned attempt left nothing behind.
    rig.resources().pool.trim();
    assert_eq!(rig.budget.current_bytes(), 0);
    assert_eq!(vram.current_bytes(), pinned);

    // F245 case 2: 1440x870 fits 256 MiB at 2x, retires and trims before readback staging.
    found.clear();
    let dl_plain = list(|b| {
        let rect = Rect::from_xywh(0.0, 0.0, 1440.0, 870.0).unwrap();
        let path = b
            .push_tiny_skia_path(&PathBuilder::from_rect(rect))
            .unwrap();
        b.push_cmd(opaque_fill(path)).unwrap();
    });
    let readback = render_display_list_to_rgba_blocking(
        rig.resources(),
        &dl_plain,
        target([1.0, 0.0, 0.0], 1.0, [1440, 870]),
        &mut found,
    );
    assert_eq!(readback.unwrap().0.len(), 1440 * 870 * 4);
    assert!(found.is_empty(), "{found:?}");
}
