use tiny_skia::{PathBuilder, Rect};

use super::super::super::replay::tests::{MIB, Rig, fill};
use super::super::super::replay::{GpuReplayTarget, render_display_list_to_rgba_blocking};
use super::super::super::replay_state::FrameArea;
use super::super::super::slices::{Canvas, ForcedSlices, Frames, Needs};
use crate::ir::{BlendMode, BlurLook, ColorRgba, FigmaRounding, Transform2D};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::{
    BgBlurSpec, DisplayList, DisplayListBuilder, PaintCmd, PathFillRule, PathId,
    ProgressiveBlurSpec, ResolvedPaint,
};

const SIZE: [u32; 2] = [120, 100];
const TARGET: GpuReplayTarget = GpuReplayTarget {
    viewport_ts: Transform2D {
        m00: 1.0,
        m01: 0.0,
        m02: 0.0,
        m10: 0.0,
        m11: 1.0,
        m12: 0.0,
    },
    eff_scale: 1.0,
    target_size: SIZE,
    background: Some(ColorRgba {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    }),
    rounding: FigmaRounding::DEFAULT,
    look: BlurLook::DEFAULT,
};

fn rect(b: &mut DisplayListBuilder, [x, y, w, h]: [f32; 4]) -> PathId {
    let r = PathBuilder::from_rect(Rect::from_xywh(x, y, w, h).unwrap());
    b.push_tiny_skia_path(&r).unwrap()
}

fn fill_rgb(path: PathId, color: ColorRgba) -> PaintCmd {
    let mut cmd = fill(path);
    if let PaintCmd::FillPath { paint, .. } = &mut cmd {
        *paint = ResolvedPaint::Solid(color);
    }
    cmd
}

fn progressive_layer_list(slanted: bool) -> DisplayList {
    let budget = RequestMemoryBudget::new(64 * MIB);
    let mut b = DisplayListBuilder::new(
        [0.0, 0.0, SIZE[0] as f32, SIZE[1] as f32],
        TARGET.background,
        budget,
    )
    .unwrap();
    let p1 = rect(&mut b, [16.0, 12.0, 44.0, 76.0]);
    let p2 = rect(&mut b, [60.0, 12.0, 44.0, 76.0]);
    b.push_cmd(PaintCmd::PushIsolatedLayer {
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        layer_blur_radius: Some(12.0),
        bg_blurs: Vec::new(),
        bounds_hint: None,
    })
    .unwrap();
    let spec = ProgressiveBlurSpec {
        start_radius: 0.0,
        end_radius: 12.0,
        start: if slanted { [16.0, 12.0] } else { [60.0, 12.0] },
        end: if slanted { [104.0, 88.0] } else { [60.0, 88.0] },
    };
    b.mark_progressive_layer_blur(0, spec).unwrap();
    b.push_cmd(fill(p1)).unwrap();
    b.push_cmd(fill_rgb(p2, ColorRgba::new(0.1, 0.25, 0.85, 1.0)))
        .unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    b.finish()
}

fn progressive_bg_list() -> DisplayList {
    let budget = RequestMemoryBudget::new(64 * MIB);
    let mut b = DisplayListBuilder::new(
        [0.0, 0.0, SIZE[0] as f32, SIZE[1] as f32],
        TARGET.background,
        budget,
    )
    .unwrap();
    let left = rect(&mut b, [0.0, 0.0, 60.0, 100.0]);
    let right = rect(&mut b, [60.0, 0.0, 60.0, 100.0]);
    let glass = rect(&mut b, [16.0, 12.0, 88.0, 76.0]);
    b.push_cmd(fill(left)).unwrap();
    b.push_cmd(fill_rgb(right, ColorRgba::new(0.9, 0.2, 0.15, 1.0)))
        .unwrap();
    b.push_cmd(PaintCmd::BackgroundBlur {
        spec: BgBlurSpec {
            path: glass,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            radius: 12.0,
            is_rect: true,
            is_in_round_clip: false,
            cut: None,
            ink: None,
        },
        opacity: 1.0,
    })
    .unwrap();
    b.mark_progressive_bg_blur(
        2,
        0,
        ProgressiveBlurSpec {
            start_radius: 0.0,
            end_radius: 12.0,
            start: [60.0, 12.0],
            end: [60.0, 88.0],
        },
    )
    .unwrap();
    b.push_cmd(fill_rgb(glass, ColorRgba::new(1.0, 1.0, 1.0, 0.2)))
        .unwrap();
    b.finish()
}

#[test]
fn progressive_blur_slices_match_whole_frame() {
    let Some(mut rig) = Rig::new("progressive_blur_slices_match_whole_frame") else {
        return;
    };
    for (name, dl) in [
        ("layer_vertical", progressive_layer_list(false)),
        ("layer_slanted", progressive_layer_list(true)),
        ("bg_vertical", progressive_bg_list()),
    ] {
        let mut render = |slices: Option<ForcedSlices>| {
            rig.ctx.forced_slices = slices;
            let mut found = Vec::new();
            render_display_list_to_rgba_blocking(rig.resources(), &dl, TARGET, &mut found)
                .unwrap()
                .0
        };
        let whole = render(None);
        let sliced = render(Some(ForcedSlices::Grid([2, 2])));
        assert_eq!(
            whole, sliced,
            "{name}: 2x2 slices differed from whole frame"
        );
    }
}

#[test]
fn progressive_blur_charges_quad_cell_density_in_slicer() {
    let budget = RequestMemoryBudget::new(64 * MIB);
    let canvas = Canvas {
        viewport_ts: TARGET.viewport_ts,
        eff_scale: 2.0,
        kernel: TARGET.look.kernel,
        size: [SIZE[0] * 2, SIZE[1] * 2],
    };
    let core = FrameArea::full(canvas.size);
    let prog_dl = progressive_layer_list(false);
    let prog_frames = Frames::derive(&prog_dl, &canvas, &budget).unwrap();
    let prog_needs = Needs::of(&prog_frames, core, &budget).unwrap();

    let mut even_dl = progressive_layer_list(false);
    even_dl.clear_progressive_for_test();
    let even_frames = Frames::derive(&even_dl, &canvas, &budget).unwrap();
    let even_needs = Needs::of(&even_frames, core, &budget).unwrap();

    assert!(
        prog_needs.longest > even_needs.longest
            && prog_needs.bytes(canvas.size) > even_needs.bytes(canvas.size),
        "progressive ({}, {}B) should exceed even ({}, {}B)",
        prog_needs.longest,
        prog_needs.bytes(canvas.size),
        even_needs.longest,
        even_needs.bytes(canvas.size),
    );
}
