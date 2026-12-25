//! Strokes of Booleans that are wider than one pass reads.

use super::*;
use crate::ir::{
    BlendMode, BlurLook, BooleanOp, ColorRgba, FigmaRounding, StrokeAlign, Transform2D,
};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::{
    BooleanExpr, DisplayListBuilder, PaintCmd, PathFillRule, ResolvedPaint,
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
        pipes: &gpu.pipes,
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
            pipes: &gpu.pipes,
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
