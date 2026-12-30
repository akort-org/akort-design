//! Strokes of Booleans that are wider than one pass reads.

use super::*;
use crate::ir::{
    BlendMode, BlurLook, BooleanOp, ColorRgba, FigmaRounding, StrokeAlign, Transform2D,
};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::{
    BooleanExpr, DisplayList, DisplayListBuilder, PaintCmd, PathFillRule, ResolvedPaint,
};
use crate::raster::gpu::replay::{
    GpuReplayResources, GpuReplayTarget, render_display_list_to_rgba_blocking,
};
use crate::raster::gpu::replay_draw::tests::{Gpu, MIB, push_rects};
use crate::raster::gpu::replay_state::GpuReplayInputs;
use crate::traits::AssetLookup;

struct NoAssets;

impl AssetLookup for NoAssets {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

#[test]
fn no_pass_of_a_morph_reads_more_than_256_texels_to_either_side() {
    let Some(mut gpu) = Gpu::open("no_pass_of_a_morph_reads_more") else {
        return;
    };
    let budget = RequestMemoryBudget::new(8 * MIB);
    let mut diagnostics = Vec::new();
    let mut session = GpuReplaySession::new(GpuReplayInputs {
        ctx: &gpu.ctx,
        pipes: &mut gpu.pipes,
        vram: gpu.ctx.vram_budget(),
        pool: &mut gpu.pool,
        images: &mut gpu.images,
        assets: &NoAssets,
        budget: &budget,
        diagnostics: &mut diagnostics,
        viewport_ts: Transform2D::identity(),
        eff_scale: 1.0,
        target_size: [2000, 8],
        rounding: FigmaRounding::Export,
    })
    .unwrap();
    let size = [2000, 8];
    let mask = acquire_msaa(&mut session, PoolTextureFormat::R8Unorm, size).unwrap();
    // The short side is read as a whole.
    for (radius, draws, taps) in [(256, 2, 513 + 8), (600, 4, 513 + 513 + 177 + 8)] {
        let before = session.work.clone();
        morph(&mut session, &mask, size, Morph::Dilate, radius).unwrap();
        let work = &session.work;
        assert_eq!(work.draw_calls() - before.draw_calls(), draws, "{radius}");
        let texels = work.texel_ops() - before.texel_ops();
        assert_eq!(texels, msaa_texels(size) * taps, "{radius}");
    }
}

#[test]
fn a_thick_stroke_of_a_boolean_is_as_wide_as_its_weight() {
    let Some(mut gpu) = Gpu::open("a_thick_stroke_of_a_boolean") else {
        return;
    };
    const SIDE: u32 = 400;
    let budget = RequestMemoryBudget::new(64 * MIB);
    // Half-open squares: the shape, what the stroke of 150, so of 300 texels, covers and what it leaves inside.
    for (align, shape, outer, inner) in [
        (StrokeAlign::Outside, [198, 202], [48, 352], [198, 202]),
        (StrokeAlign::Inside, [20, 380], [20, 380], [170, 230]),
    ] {
        let mut b = DisplayListBuilder::new([0.0; 4], None, budget.clone()).unwrap();
        let [from, to] = shape.map(|v| v as f32);
        let path = push_rects(&mut b, &[[from, from, to - from, to - from]]);
        let leaf = BooleanExpr::Leaf {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
        };
        let bool_id = b
            .push_boolean(BooleanExpr::Combine {
                op: BooleanOp::Union,
                children: vec![leaf.clone(), leaf],
            })
            .unwrap();
        b.push_cmd(PaintCmd::StrokeBoolean {
            bool_id,
            transform: Transform2D::identity(),
            node_size: [SIDE as f32; 2],
            weight: 150.0,
            align,
            paint: ResolvedPaint::Solid(ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
        let resources = GpuReplayResources {
            ctx: &gpu.ctx,
            pipes: &mut gpu.pipes,
            pool: &mut gpu.pool,
            images: &mut gpu.images,
            assets: &NoAssets,
            budget: &budget,
        };
        let target = GpuReplayTarget {
            viewport_ts: Transform2D::identity(),
            eff_scale: 1.0,
            target_size: [SIDE; 2],
            background: None,
            rounding: FigmaRounding::Export,
            look: BlurLook::DEFAULT,
        };
        let mut found = Vec::new();
        let (pixels, _res) =
            render_display_list_to_rgba_blocking(resources, &b.finish(), target, &mut found)
                .unwrap();
        assert!(found.is_empty(), "{align:?}: {found:?}");
        let within =
            |x, y, [from, to]: [u32; 2]| (from..to).contains(&x) && (from..to).contains(&y);
        for (at, pixel) in (0..).zip(pixels.as_chunks::<4>().0) {
            let (x, y) = (at % SIDE, at / SIDE);
            let covered = within(x, y, outer) && !within(x, y, inner);
            let expected = if covered { [255, 0, 0, 255] } else { [0; 4] };
            assert_eq!(*pixel, expected, "{align:?} at {x}, {y}");
        }
    }
}

fn cpu_render_like_gpu(dl: &DisplayList, target: GpuReplayTarget) -> Vec<u8> {
    let [w, h] = target.target_size;
    let (ss_w, ss_h) = (w * 2, h * 2);
    let mut out = tiny_skia::Pixmap::new(w, h).unwrap();
    let mut backend =
        crate::raster::cpu::CpuTinySkiaBackend::new(&NoAssets, RequestMemoryBudget::new(64 * MIB));
    backend.supersample = 2;
    backend.look = target.look;
    let whole_ts = tiny_skia::Transform::from_scale(target.eff_scale * 2.0, target.eff_scale * 2.0);
    let mut scratch = tiny_skia::Pixmap::new(ss_w, ss_h).unwrap();
    let mut order =
        [(crate::raster::exact::PASS_COUNT - 1, 255_u8); crate::raster::exact::PASS_COUNT];
    for (at, step) in crate::raster::exact::PASS_BLEND_STEPS.iter().enumerate() {
        order[at + 1] = (step.pass, step.weight);
    }
    for (pass, weight) in order {
        crate::raster::paint::fill_background(&mut scratch, target.background);
        let params = crate::raster::cpu::CpuReplayParams {
            viewport_ts: whole_ts,
            eff_scale: target.eff_scale * 2.0,
            passes: crate::raster::coverage::Passes::One(pass),
            band_cull_active: false,
            band_cull_pad_px: 0.0,
        };
        backend
            .replay_band_into_pixmap(dl, &mut scratch, params, 0..ss_h, &mut Vec::new())
            .unwrap();
        crate::raster::supersample::downsample_2x_band_into_canvas(
            &scratch,
            &mut out,
            [0, 0, h],
            target.rounding,
            weight,
        );
    }
    let mut rgba = out.data().to_vec();
    crate::raster::exact::unpremultiply_pixels(&mut rgba, target.rounding);
    rgba
}

#[test]
fn boolean_bounds_at_far_page_origin_match_cpu_and_gpu() {
    let Some(mut gpu) = Gpu::open("boolean_bounds_at_far_page_origin") else {
        return;
    };
    const W: u32 = 40;
    const H: u32 = 8;
    let budget = RequestMemoryBudget::new(64 * MIB);
    let mut b =
        DisplayListBuilder::new([0.0, 0.0, W as f32, H as f32], None, budget.clone()).unwrap();
    let path = push_rects(&mut b, &[[0.0, 0.0, 10.536, 4.0]]);
    let shift = Transform2D {
        m02: 0.125,
        ..Transform2D::identity()
    };
    let leaf = BooleanExpr::Leaf {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: shift,
    };
    let bool_id = b
        .push_boolean(BooleanExpr::Combine {
            op: BooleanOp::Union,
            children: vec![leaf.clone(), leaf],
        })
        .unwrap();
    b.push_cmd(PaintCmd::FillBoolean {
        bool_id,
        transform: shift,
        node_size: [10.536, 4.0],
        paint: ResolvedPaint::Solid(ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    let mut dl = b.finish();
    dl.page_origin = Some([1_000_001.0, 0.0]);

    let target = GpuReplayTarget {
        viewport_ts: Transform2D {
            m00: 3.0,
            m11: 3.0,
            ..Transform2D::identity()
        },
        eff_scale: 3.0,
        target_size: [W, H],
        background: None,
        rounding: FigmaRounding::Export,
        look: BlurLook::DEFAULT,
    };
    let cpu_rgba = cpu_render_like_gpu(&dl, target);
    let px32 = ((2 * W + 32) * 4) as usize;
    assert!(
        cpu_rgba[px32 + 3] > 0,
        "CPU should cover sample 64.125 at x=32, got {:?}",
        &cpu_rgba[px32..px32 + 4]
    );

    let resources = GpuReplayResources {
        ctx: &gpu.ctx,
        pipes: &mut gpu.pipes,
        pool: &mut gpu.pool,
        images: &mut gpu.images,
        assets: &NoAssets,
        budget: &budget,
    };
    let mut gpu_diags = Vec::new();
    let (gpu_rgba, _res) =
        render_display_list_to_rgba_blocking(resources, &dl, target, &mut gpu_diags).unwrap();
    assert!(gpu_diags.is_empty(), "{gpu_diags:?}");
    assert_eq!(
        &gpu_rgba[px32..px32 + 4],
        &cpu_rgba[px32..px32 + 4],
        "GPU lost sample 64.125 at x=32"
    );
    assert_eq!(gpu_rgba, cpu_rgba, "CPU and GPU must be byte-equal");
}

#[test]
fn overlapping_glyph_run_at_far_page_origin_matches_cpu_and_gpu() {
    let Some(mut gpu) = Gpu::open("overlapping_glyph_run_at_far_page_origin") else {
        return;
    };
    const W: u32 = 56;
    const H: u32 = 16;
    let budget = RequestMemoryBudget::new(64 * MIB);
    let mut b =
        DisplayListBuilder::new([0.0, 0.0, W as f32, H as f32], None, budget.clone()).unwrap();
    // At page_origin x = 1e8 (ULP = 8), m02 = 4.5 shifts +37 texels (+18.5 output px) at 3x.
    let g1 = push_rects(&mut b, &[[0.0, 2.0, 4.0, 6.0]]);
    let g2 = push_rects(&mut b, &[[2.0, 2.0, 4.0, 6.0]]);
    for path in [g1, g2] {
        b.push_cmd(PaintCmd::FillPath {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D {
                m02: 4.5,
                ..Transform2D::identity()
            },
            node_size: [6.0, 6.0],
            paint: ResolvedPaint::Solid(ColorRgba::new(0.8, 0.2, 0.1, 0.5)),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
        b.mark_glyph(0).unwrap();
    }
    let mut dl = b.finish();
    dl.page_origin = Some([100_000_000.0, 0.0]);

    let target = GpuReplayTarget {
        viewport_ts: Transform2D {
            m00: 3.0,
            m11: 3.0,
            ..Transform2D::identity()
        },
        eff_scale: 3.0,
        target_size: [W, H],
        background: None,
        rounding: FigmaRounding::Export,
        look: BlurLook::DEFAULT,
    };
    let cpu_rgba = cpu_render_like_gpu(&dl, target);
    // Overlap must blend once (alpha ~127), never twice (~191), and land past unrounded x=30.
    let overlap_px = ((8 * W + 40) * 4) as usize;
    assert_eq!(cpu_rgba[overlap_px + 3], 127, "overlap must blend once");

    let resources = GpuReplayResources {
        ctx: &gpu.ctx,
        pipes: &mut gpu.pipes,
        pool: &mut gpu.pool,
        images: &mut gpu.images,
        assets: &NoAssets,
        budget: &budget,
    };
    let mut gpu_diags = Vec::new();
    let (gpu_rgba, _res) =
        render_display_list_to_rgba_blocking(resources, &dl, target, &mut gpu_diags).unwrap();
    assert!(gpu_diags.is_empty(), "{gpu_diags:?}");
    assert_eq!(gpu_rgba, cpu_rgba, "glyph run CPU and GPU must match");
}
