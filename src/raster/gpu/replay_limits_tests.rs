//! Frames that meet a limit of their own and yet stay at 2x.

use tiny_skia::{PathBuilder, Rect};

use super::super::readback::{readback_texture_rgba_blocking, wait_for_submission};
use super::tests::{MIB, Rig, fill, list};
use super::*;
use crate::ir::{BlendMode, BlurLook, FigmaRounding};
use crate::raster::display_list::{BgBlurSpec, EffectSource, PathFillRule, ResolvedPaint};

/// Premultiplied pixels and the codes of what the frame tells.
fn render(rig: &mut Rig, dl: &DisplayList, target_size: [u32; 2]) -> (Vec<u8>, Vec<String>) {
    let (pixels, codes, _) = render_within(rig, dl, target_size, RequestMemoryBudget::default());
    (pixels, codes)
}

/// [`render`] with a budget for the replay alone, and with its outcome.
fn render_within(
    rig: &mut Rig,
    dl: &DisplayList,
    target_size: [u32; 2],
    budget: RequestMemoryBudget,
) -> (Vec<u8>, Vec<String>, GpuOutcome) {
    rig.budget = budget;
    let target = GpuReplayTarget {
        viewport_ts: Transform2D::identity(),
        eff_scale: 1.0,
        target_size,
        background: None,
        rounding: FigmaRounding::Export,
        look: BlurLook::DEFAULT,
    };
    let (mut found, mut outcome) = (Vec::new(), GpuOutcome::Clean);
    let drawn = render_display_list_to_texture_reported(
        rig.resources(),
        dl,
        target,
        &mut found,
        &mut outcome,
    );
    let texture = futures_executor::block_on(drawn).unwrap();
    wait_for_submission(&rig.ctx, None).unwrap();
    rig.resources().pool.trim();
    rig.budget = RequestMemoryBudget::default();
    let ([width, height], ctx) = (target_size, &rig.ctx);
    let (vram, texture) = (ctx.vram_budget(), texture.texture());
    let read = readback_texture_rgba_blocking(ctx, vram, &rig.budget, texture, width, height, None);
    let codes = found.iter().map(|found| found.code.clone()).collect();
    (read.unwrap().0, codes, outcome)
}

/// The shadow of an outline over the whole frame, in a colour that takes three planes of cells.
fn tinted_shadow([width, height]: [u32; 2]) -> DisplayList {
    list(|b| {
        let (width, height) = (width as f32, height as f32);
        let mut path = PathBuilder::new();
        for inset in [6.0, 40.0] {
            let rect = Rect::from_ltrb(inset, inset, width - inset, height - inset);
            path.push_oval(rect.unwrap());
        }
        let path = b.push_tiny_skia_path(&path.finish().unwrap()).unwrap();
        b.push_cmd(PaintCmd::DropShadow {
            source: EffectSource::Path {
                path,
                fill_rule: PathFillRule::EvenOdd,
                transform: Transform2D::identity(),
            },
            color: ColorRgba::new(0.2, 0.5, 0.2, 0.6),
            offset: [0.0, 1.0],
            radius: 2.0,
            spread: 0.0,
            show_behind_node: true,
            blend_mode: BlendMode::Normal,
            is_layered: false,
        })
        .unwrap();
    })
}

#[test]
fn a_shadow_with_more_cells_than_a_binding_holds_stays_at_2x() {
    let Some(mut rig) = Rig::new("a_shadow_with_more_cells_than_a_binding_holds") else {
        return;
    };
    const SCREEN: [u32; 2] = [1440, 2200];
    let (_, codes) = render(&mut rig, &tinted_shadow(SCREEN), SCREEN);
    assert!(codes.is_empty(), "{codes:?}");
}

#[test]
fn a_shadow_covered_in_parts_has_the_bytes_of_one_cover() {
    let Some(mut rig) = Rig::new("a_shadow_covered_in_parts") else {
        return;
    };
    const SIZE: [u32; 2] = [700, 650];
    let dl = tinted_shadow(SIZE);
    let (whole, codes) = render(&mut rig, &dl, SIZE);
    assert!(codes.is_empty(), "{codes:?}");
    assert!(whole.iter().any(|byte| *byte > 0));
    // Room for one tile of the three planes, of which the canvas has three each way.
    rig.ctx.limits.max_storage_buffer_binding_size = 6 * MIB as u64;
    let (parts, codes) = render(&mut rig, &dl, SIZE);
    assert!(codes.is_empty(), "{codes:?}");
    assert!(parts == whole);
}

#[test]
fn a_frame_with_too_many_vertices_is_cut_into_slices() {
    let Some(mut rig) = Rig::new("a_frame_with_too_many_vertices_is_cut") else {
        return;
    };
    // One outline of many edges, small and far from each other as letters are.
    const SIZE: [u32; 2] = [400, 1000];
    const EDGES: u32 = 10_000;
    let dl = list(|b| {
        let mut path = PathBuilder::new();
        path.move_to(0.0, 0.0);
        for edge in 1..EDGES {
            let at = [7, 11].map(|step| (edge * step % 97) as f32 / 16.0);
            path.line_to(at[0], at[1]);
        }
        path.close();
        let path = b.push_tiny_skia_path(&path.finish().unwrap()).unwrap();
        for index in 0..300_u16 {
            let mut cmd = fill(path);
            if let PaintCmd::FillPath {
                transform,
                fill_rule,
                ..
            } = &mut cmd
            {
                transform.m02 = f32::from(index % 10) * 40.3;
                transform.m12 = f32::from(index / 10) * 33.1;
                *fill_rule = PathFillRule::EvenOdd;
            }
            b.push_cmd(cmd).unwrap();
        }
    });
    let budget = RequestMemoryBudget::default();
    let (_, codes, outcome) = render_within(&mut rig, &dl, SIZE, budget);
    assert_eq!(codes, ["GpuSliceRetry"]);
    // The cap is a constant, so free memory had no say in it.
    assert_eq!(outcome, GpuOutcome::Clean);
}

#[test]
fn a_frame_that_too_little_memory_changed_is_reported_although_it_succeeds() {
    let Some(mut rig) = Rig::new("a_frame_that_too_little_memory_changed") else {
        return;
    };
    const SIZE: [u32; 2] = [400, 300];
    let dl = tinted_shadow(SIZE);
    let (double, codes, outcome) =
        render_within(&mut rig, &dl, SIZE, RequestMemoryBudget::default());
    assert_eq!((codes, outcome), (vec![], GpuOutcome::Clean));

    let host = RequestMemoryBudget::new(14 * MIB);
    let (from_host, codes, outcome) = render_within(&mut rig, &dl, SIZE, host);
    assert_eq!(codes, ["GpuSupersampleFallback"]);
    assert_eq!(outcome, GpuOutcome::MemoryLimited);
    assert!(from_host != double);

    for (left, code) in [(12, "GpuSupersampleFallback"), (28, "GpuSliceRetry")] {
        let vram = rig.ctx.vram_budget();
        let taken = vram.limit_bytes() - left * MIB as u64;
        let _held = vram.try_reserve(taken).unwrap();
        let budget = RequestMemoryBudget::default();
        let (pixels, codes, outcome) = render_within(&mut rig, &dl, SIZE, budget);
        assert_eq!(codes, [code], "{left} MiB of VRAM");
        assert_eq!(outcome, GpuOutcome::MemoryLimited, "{left} MiB of VRAM");
        let single = code == "GpuSupersampleFallback";
        assert!(pixels == if single { &from_host } else { &double }[..]);
    }
}

#[test]
fn draws_that_share_a_pass_are_submitted_in_parts() {
    let Some(mut rig) = Rig::new("draws_that_share_a_pass_are_submitted") else {
        return;
    };
    const SIZE: [u32; 2] = [400, 300];
    let mut submitted = |count: u16| {
        let dl = list(|b| {
            let oval = Rect::from_xywh(0.0, 0.0, 6.0, 5.0).unwrap();
            let oval = PathBuilder::from_oval(oval).unwrap();
            let path = b.push_tiny_skia_path(&oval).unwrap();
            for index in 0..count {
                let mut cmd = fill(path);
                if let PaintCmd::FillPath {
                    transform, paint, ..
                } = &mut cmd
                {
                    transform.m02 = f32::from(index % 50) * 7.7;
                    transform.m12 = f32::from(index / 50) * 9.3;
                    // An opaque colour needs no backdrop, whose copy would end the pass.
                    *paint = ResolvedPaint::Solid(ColorRgba::new(0.2, 0.4, 0.6, 1.0));
                }
                b.push_cmd(cmd).unwrap();
            }
        });
        let before = rig.ctx.submissions().submitted();
        let (_, codes) = render(&mut rig, &dl, SIZE);
        assert!(codes.is_empty(), "{codes:?}");
        rig.ctx.submissions().submitted() - before
    };
    // Three draws each: 4,500 are more than one recording takes.
    let few = submitted(1);
    assert_eq!(submitted(1500), few + 1);
}

#[test]
fn a_canvas_too_long_for_exact_samples_that_no_cut_shortens_is_reported() {
    let Some(mut rig) = Rig::new("a_canvas_too_long_for_exact_samples") else {
        return;
    };
    let glass = |[width, height]: [u32; 2], radius| {
        list(|b| {
            let rect = Rect::from_xywh(0.0, 0.0, width as f32, height as f32).unwrap();
            let path = b
                .push_tiny_skia_path(&PathBuilder::from_rect(rect))
                .unwrap();
            b.push_cmd(fill(path)).unwrap();
            let spec = BgBlurSpec {
                path,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                radius,
                is_rect: true,
                is_in_round_clip: false,
                clip_shadow: None,
                cut: None,
                ink: None,
            };
            b.push_cmd(PaintCmd::BackgroundBlur { spec, opacity: 1.0 })
                .unwrap();
        })
    };
    // The canvas has 8,192 texels, or two more, and the glass reads all of them or few.
    for (size, radius, expected) in [
        ([4096, 24], 4000.0, vec![]),
        ([4097, 24], 4.0, vec![]),
        ([4097, 24], 4000.0, vec!["GpuInexactSamples"]),
        ([24, 4097], 4000.0, vec!["GpuInexactSamples"]),
    ] {
        let (_, codes) = render(&mut rig, &glass(size, radius), size);
        assert_eq!(codes, expected, "{size:?} with a blur of {radius}");
    }
    // The canvas at 1x is short enough again, so the step down is all there is to tell.
    rig.ctx.single_texel = true;
    let (_, codes) = render(&mut rig, &glass([4097, 24], 4000.0), [4097, 24]);
    assert!(codes.is_empty(), "{codes:?}");
}

#[test]
fn initial_vram_refusal_reports_memory_limited_while_edge_refusal_stays_clean() {
    let Some(mut rig) = Rig::new("initial_vram_refusal_reports_memory_limited") else {
        return;
    };
    const SIZE: [u32; 2] = [120, 90];
    let dl = list(|b| {
        let rect = Rect::from_xywh(10.0, 10.0, 100.0, 70.0).unwrap();
        let path = b
            .push_tiny_skia_path(&PathBuilder::from_rect(rect))
            .unwrap();
        b.push_cmd(fill(path)).unwrap();
    });
    let target = GpuReplayTarget {
        viewport_ts: Transform2D::identity(),
        eff_scale: 1.0,
        target_size: SIZE,
        background: None,
        rounding: FigmaRounding::Export,
        look: BlurLook::DEFAULT,
    };
    let bare_2x = super::super::slices::bare_frame_bytes(SIZE.map(|s| s * 2));
    let (mut found, mut outcome) = (Vec::new(), GpuOutcome::Clean);
    let _tex = futures_executor::block_on(render_display_list_to_texture_reported_with_cap(
        rig.resources(),
        &dl,
        target,
        bare_2x - 1,
        &mut found,
        &mut outcome,
    ))
    .unwrap();
    wait_for_submission(&rig.ctx, None).unwrap();
    rig.resources().pool.trim();
    let codes: Vec<_> = found.iter().map(|d| d.code.as_str()).collect();
    assert_eq!(codes, ["GpuSupersampleFallback"]);
    assert_eq!(outcome, GpuOutcome::MemoryLimited);

    rig.limit_texture_edge(SIZE[0] * 2 - 1);
    let (mut found, mut outcome) = (Vec::new(), GpuOutcome::Clean);
    let _tex = futures_executor::block_on(render_display_list_to_texture_reported(
        rig.resources(),
        &dl,
        target,
        &mut found,
        &mut outcome,
    ))
    .unwrap();
    wait_for_submission(&rig.ctx, None).unwrap();
    rig.resources().pool.trim();
    let codes: Vec<_> = found.iter().map(|d| d.code.as_str()).collect();
    assert_eq!(codes, ["GpuSupersampleFallback"]);
    assert_eq!(outcome, GpuOutcome::Clean);
}
