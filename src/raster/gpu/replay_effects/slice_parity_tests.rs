use tiny_skia::{PathBuilder, Rect};

use super::super::replay::tests::{MIB, Rig, fill};
use super::super::replay::{GpuReplayTarget, render_display_list_to_rgba_blocking};
use super::super::slices::ForcedSlices;
use crate::ir::{BlendMode, BlurKernel, BlurLook, ColorRgba, FigmaRounding, Transform2D};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::{
    BgBlurSpec, DisplayList, DisplayListBuilder, GlassSpec, PaintCmd, PathFillRule, PathId,
    ProgressiveBlurSpec, ResolvedPaint,
};
use crate::raster::exact::glass::GlassParams;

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

fn cpu_2x_rgba(dl: &DisplayList, target: GpuReplayTarget) -> Vec<u8> {
    struct NoAssets;
    impl crate::traits::AssetLookup for NoAssets {
        fn get_asset(&self, _: &str) -> Option<&[u8]> {
            None
        }
    }
    let [w, h] = target.target_size;
    let ss_w = w * 2;
    let ss_h = h * 2;
    let mut out = tiny_skia::Pixmap::new(w, h).unwrap();
    let mut backend =
        crate::raster::cpu::CpuTinySkiaBackend::new(&NoAssets, RequestMemoryBudget::new(128 * MIB));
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

fn max_diff(a: &[u8], b: &[u8]) -> (usize, u8) {
    let (mut count, mut worst) = (0, 0);
    for (pa, pb) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter()) {
        let d = (0..4).map(|c| pa[c].abs_diff(pb[c])).max().unwrap();
        if d > 0 {
            count += 1;
            worst = worst.max(d);
        }
    }
    (count, worst)
}

fn with_white_underlay(mut dl: DisplayList, board: [u32; 2]) -> DisplayList {
    let budget = RequestMemoryBudget::new(64 * MIB);
    let ul = DisplayListBuilder::new(
        [0.0, 0.0, board[0] as f32, board[1] as f32],
        Some(ColorRgba::new(0.9, 0.9, 0.9, 1.0)),
        budget,
    )
    .unwrap()
    .finish();
    dl.underlay = Some(Box::new(ul));
    dl
}

fn pb64_scene(
    board: [u32; 2],
    [gx, gy, gw, gh]: [f32; 4],
    radius: f32,
    slanted: bool,
    with_underlay: bool,
    earlier_layer: bool,
) -> DisplayList {
    let budget = RequestMemoryBudget::new(64 * MIB);
    let white = ColorRgba::new(1.0, 1.0, 1.0, 1.0);
    let mut b = DisplayListBuilder::new(
        [0.0, 0.0, board[0] as f32, board[1] as f32],
        Some(white),
        budget,
    )
    .unwrap();
    let bg = rect(&mut b, [0.0, 0.0, board[0] as f32, board[1] as f32]);
    let early = rect(&mut b, [16.0, 16.0, 64.0, 64.0]);
    let abut = rect(&mut b, [gx - 12.0, gy - 12.0, 12.0, gh + 24.0]);
    let left = rect(&mut b, [gx, gy, gw * 0.5, gh]);
    let right = rect(&mut b, [gx + gw * 0.5, gy, gw * 0.5, gh]);
    let glass = rect(&mut b, [gx, gy, gw, gh]);
    b.push_cmd(fill_rgb(bg, white)).unwrap();
    if earlier_layer {
        b.push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: Some(8.0),
            bg_blurs: Vec::new(),
            bounds_hint: None,
        })
        .unwrap();
        b.push_cmd(fill_rgb(early, ColorRgba::new(0.2, 0.4, 0.8, 1.0)))
            .unwrap();
        b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    }
    b.push_cmd(fill_rgb(abut, ColorRgba::new(1.0, 0.0, 0.0, 1.0)))
        .unwrap();
    b.push_cmd(fill_rgb(left, ColorRgba::new(0.0, 0.0, 0.0, 1.0)))
        .unwrap();
    b.push_cmd(fill_rgb(right, white)).unwrap();
    let blur_idx = if earlier_layer { 7 } else { 4 };
    b.push_cmd(PaintCmd::BackgroundBlur {
        spec: BgBlurSpec {
            path: glass,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            radius,
            is_rect: true,
            is_in_round_clip: false,
            clip_shadow: None,
            cut: None,
            ink: None,
        },
        opacity: 1.0,
    })
    .unwrap();
    b.mark_progressive_bg_blur(
        blur_idx,
        0,
        ProgressiveBlurSpec {
            start_radius: 0.0,
            end_radius: radius,
            start: if slanted {
                [gx, gy]
            } else {
                [gx + gw * 0.5, gy]
            },
            end: if slanted {
                [gx + gw, gy + gh]
            } else {
                [gx + gw * 0.5, gy + gh]
            },
        },
    )
    .unwrap();
    b.push_cmd(fill_rgb(glass, ColorRgba::new(1.0, 1.0, 1.0, 0.01)))
        .unwrap();
    let dl = b.finish();
    if with_underlay {
        with_white_underlay(dl, board)
    } else {
        dl
    }
}

fn plain_bg_scene(
    board: [u32; 2],
    [gx, gy, gw, gh]: [f32; 4],
    radius: f32,
    with_underlay: bool,
) -> DisplayList {
    let budget = RequestMemoryBudget::new(64 * MIB);
    let white = ColorRgba::new(1.0, 1.0, 1.0, 1.0);
    let mut b = DisplayListBuilder::new(
        [0.0, 0.0, board[0] as f32, board[1] as f32],
        Some(white),
        budget,
    )
    .unwrap();
    let bg = rect(&mut b, [0.0, 0.0, board[0] as f32, board[1] as f32]);
    let abut = rect(&mut b, [gx - 16.0, gy - 16.0, 16.0, gh + 32.0]);
    let left = rect(&mut b, [gx, gy, gw * 0.5, gh]);
    let right = rect(&mut b, [gx + gw * 0.5, gy, gw * 0.5, gh]);
    let glass = rect(&mut b, [gx, gy, gw, gh]);
    b.push_cmd(fill_rgb(bg, white)).unwrap();
    b.push_cmd(fill_rgb(abut, ColorRgba::new(1.0, 0.0, 0.0, 1.0)))
        .unwrap();
    b.push_cmd(fill_rgb(left, ColorRgba::new(0.0, 0.0, 0.0, 1.0)))
        .unwrap();
    b.push_cmd(fill_rgb(right, ColorRgba::new(0.1, 0.7, 0.2, 1.0)))
        .unwrap();
    b.push_cmd(PaintCmd::BackgroundBlur {
        spec: BgBlurSpec {
            path: glass,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            radius,
            is_rect: true,
            is_in_round_clip: false,
            clip_shadow: None,
            cut: None,
            ink: None,
        },
        opacity: 1.0,
    })
    .unwrap();
    let dl = b.finish();
    if with_underlay {
        with_white_underlay(dl, board)
    } else {
        dl
    }
}

fn prog_layer_scene(
    board: [u32; 2],
    [gx, gy, gw, gh]: [f32; 4],
    radius: f32,
    slanted: bool,
) -> DisplayList {
    let budget = RequestMemoryBudget::new(64 * MIB);
    let white = ColorRgba::new(1.0, 1.0, 1.0, 1.0);
    let mut b = DisplayListBuilder::new(
        [0.0, 0.0, board[0] as f32, board[1] as f32],
        Some(white),
        budget,
    )
    .unwrap();
    let bg = rect(&mut b, [0.0, 0.0, board[0] as f32, board[1] as f32]);
    let left = rect(&mut b, [gx, gy, gw * 0.5, gh]);
    let right = rect(&mut b, [gx + gw * 0.5, gy, gw * 0.5, gh]);
    b.push_cmd(fill_rgb(bg, white)).unwrap();
    b.push_cmd(PaintCmd::PushIsolatedLayer {
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        layer_blur_radius: Some(radius),
        bg_blurs: Vec::new(),
        bounds_hint: None,
    })
    .unwrap();
    b.mark_progressive_layer_blur(
        1,
        ProgressiveBlurSpec {
            start_radius: 0.0,
            end_radius: radius,
            start: if slanted {
                [gx, gy]
            } else {
                [gx + gw * 0.5, gy]
            },
            end: if slanted {
                [gx + gw, gy + gh]
            } else {
                [gx + gw * 0.5, gy + gh]
            },
        },
    )
    .unwrap();
    b.push_cmd(fill_rgb(left, ColorRgba::new(0.0, 0.0, 0.0, 1.0)))
        .unwrap();
    b.push_cmd(fill_rgb(right, ColorRgba::new(0.9, 0.2, 0.1, 1.0)))
        .unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    b.finish()
}

fn glass_scene(board: [u32; 2], [gx, gy, gw, gh]: [f32; 4], in_blurred_layer: bool) -> DisplayList {
    let budget = RequestMemoryBudget::new(64 * MIB);
    let white = ColorRgba::new(1.0, 1.0, 1.0, 1.0);
    let mut b = DisplayListBuilder::new(
        [0.0, 0.0, board[0] as f32, board[1] as f32],
        Some(white),
        budget,
    )
    .unwrap();
    let bg = rect(&mut b, [0.0, 0.0, board[0] as f32, board[1] as f32]);
    let left = rect(&mut b, [gx - 40.0, gy - 40.0, gw * 0.5 + 40.0, gh + 80.0]);
    let right = rect(
        &mut b,
        [gx + gw * 0.5, gy - 40.0, gw * 0.5 + 40.0, gh + 80.0],
    );
    let panel = rect(&mut b, [0.0, 0.0, gw, gh]);
    b.push_cmd(fill_rgb(bg, white)).unwrap();
    if in_blurred_layer {
        b.push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: Some(6.0),
            bg_blurs: Vec::new(),
            bounds_hint: None,
        })
        .unwrap();
    }
    b.push_cmd(fill_rgb(left, ColorRgba::new(0.1, 0.2, 0.9, 1.0)))
        .unwrap();
    b.push_cmd(fill_rgb(right, ColorRgba::new(0.95, 0.6, 0.1, 1.0)))
        .unwrap();
    b.push_cmd(PaintCmd::Glass {
        spec: GlassSpec {
            path: panel,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D {
                m02: gx,
                m12: gy,
                ..Transform2D::identity()
            },
            params: GlassParams {
                size: [gw, gh],
                corner_radii: [16.0; 4],
                depth: 40.0,
                refraction: 0.9,
                dispersion: 0.4,
                light: 0.5,
                angle_deg: 45.0,
                frost: 32.0,
                bevel: 0.2,
                reflection: 0.2,
            },
            is_rounded_box: true,
        },
        opacity: 1.0,
    })
    .unwrap();
    if in_blurred_layer {
        b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    }
    b.finish()
}

#[test]
fn pb256_canvas_edge_on_seam_slices_match_whole() {
    let Some(mut rig) = Rig::new("pb256_canvas_edge_on_seam_slices_match_whole") else {
        return;
    };
    let board = [384, 384];
    let target = GpuReplayTarget {
        viewport_ts: Transform2D::identity(),
        eff_scale: 1.0,
        target_size: board,
        background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        rounding: FigmaRounding::Export,
        look: BlurLook {
            kernel: BlurKernel::Tent,
            dither: false,
        },
    };
    let dl = pb64_scene(
        board,
        [256.0, 256.0, 112.0, 96.0],
        256.0,
        false,
        false,
        false,
    );
    rig.ctx.forced_slices = None;
    let whole = render_display_list_to_rgba_blocking(rig.resources(), &dl, target, &mut Vec::new())
        .unwrap()
        .0;
    rig.ctx.forced_slices = Some(ForcedSlices::Grid([2, 2]));
    let sliced =
        render_display_list_to_rgba_blocking(rig.resources(), &dl, target, &mut Vec::new())
            .unwrap()
            .0;
    let ws = max_diff(&whole, &sliced);
    assert_eq!(
        ws,
        (0, 0),
        "pb256_canvas_edge_on_seam whole_vs_sliced={ws:?}"
    );
}

#[test]
fn large_radius_effects_slices_match_whole_and_cpu() {
    let Some(mut rig) = Rig::new("large_radius_effects_slices_match_whole_and_cpu") else {
        return;
    };
    let board = [384, 384];
    let target = GpuReplayTarget {
        viewport_ts: Transform2D::identity(),
        eff_scale: 1.0,
        target_size: board,
        background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        rounding: FigmaRounding::Export,
        look: BlurLook {
            kernel: BlurKernel::Tent,
            dither: false,
        },
    };
    let cases: Vec<(&str, DisplayList)> = vec![
        (
            "pb64_redrawn_earlier_layer",
            pb64_scene(board, [260.0, 260.0, 112.0, 96.0], 64.0, false, true, true),
        ),
        (
            "pb120_redrawn_slanted_seam",
            pb64_scene(board, [200.0, 210.0, 112.0, 96.0], 120.0, true, true, false),
        ),
        (
            "pb120_canvas_edge_on_seam",
            pb64_scene(
                board,
                [256.0, 256.0, 112.0, 96.0],
                120.0,
                false,
                false,
                false,
            ),
        ),
        (
            "pb120_canvas_slanted_seam",
            pb64_scene(
                board,
                [200.0, 210.0, 112.0, 96.0],
                120.0,
                true,
                false,
                false,
            ),
        ),
        (
            "pb120_redrawn_edge_on_seam",
            pb64_scene(
                board,
                [256.0, 256.0, 112.0, 96.0],
                120.0,
                false,
                true,
                false,
            ),
        ),
        (
            "plain_bg128_canvas_edge_on_seam",
            plain_bg_scene(board, [256.0, 256.0, 112.0, 96.0], 128.0, false),
        ),
        (
            "plain_bg128_canvas_straddle_seam",
            plain_bg_scene(board, [200.0, 210.0, 112.0, 96.0], 128.0, false),
        ),
        (
            "plain_bg128_redrawn_straddle_seam",
            plain_bg_scene(board, [200.0, 210.0, 112.0, 96.0], 128.0, true),
        ),
        (
            "prog_layer120_straddle_seam",
            prog_layer_scene(board, [200.0, 210.0, 112.0, 96.0], 120.0, false),
        ),
        (
            "prog_layer120_slanted_seam",
            prog_layer_scene(board, [200.0, 210.0, 112.0, 96.0], 120.0, true),
        ),
        (
            "glass_redrawn_straddle_seam",
            glass_scene(board, [200.0, 210.0, 112.0, 96.0], false),
        ),
        (
            "glass_blurred_fallback_seam",
            glass_scene(board, [200.0, 210.0, 112.0, 96.0], true),
        ),
    ];
    let mut failures = Vec::new();
    for (name, dl) in cases {
        let cpu = cpu_2x_rgba(&dl, target);
        rig.ctx.forced_slices = None;
        let whole =
            render_display_list_to_rgba_blocking(rig.resources(), &dl, target, &mut Vec::new())
                .unwrap()
                .0;
        rig.ctx.forced_slices = Some(ForcedSlices::Grid([2, 2]));
        let sliced =
            render_display_list_to_rgba_blocking(rig.resources(), &dl, target, &mut Vec::new())
                .unwrap()
                .0;
        let wc = max_diff(&whole, &cpu);
        let sc = max_diff(&sliced, &cpu);
        let ws = max_diff(&whole, &sliced);
        if wc.0 > 0 || sc.0 > 0 || ws.0 > 0 {
            let mut sample = String::new();
            if ws.0 > 0 {
                let w = board[0] as usize;
                let mut shown = 0;
                for y in 0..board[1] as usize {
                    for x in 0..w {
                        let i = (y * w + x) * 4;
                        if whole[i..i + 4] != sliced[i..i + 4] && shown < 10 {
                            sample.push_str(&format!(
                                " ({x},{y}):w={:?}/s={:?}",
                                &whole[i..i + 4],
                                &sliced[i..i + 4]
                            ));
                            shown += 1;
                        }
                    }
                }
            }
            failures.push(format!(
                "{name}: whole_vs_cpu={wc:?}, sliced_vs_cpu={sc:?}, whole_vs_sliced={ws:?}{sample}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn outline_glass_on_seam_slices_match_whole_and_cpu() {
    let Some(mut rig) = Rig::new("outline_glass_on_seam_slices_match_whole_and_cpu") else {
        return;
    };
    let board = [256, 256];
    let target = GpuReplayTarget {
        viewport_ts: Transform2D::identity(),
        eff_scale: 1.0,
        target_size: board,
        background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        rounding: FigmaRounding::Export,
        look: BlurLook {
            kernel: BlurKernel::Tent,
            dither: false,
        },
    };
    let mut b = DisplayListBuilder::new(
        [0.0, 0.0, board[0] as f32, board[1] as f32],
        None,
        RequestMemoryBudget::default(),
    )
    .unwrap();
    let left = rect(&mut b, [0.0, 0.0, 128.0, board[1] as f32]);
    let right = rect(&mut b, [128.0, 0.0, 128.0, board[1] as f32]);
    let mut pb = PathBuilder::new();
    pb.move_to(48.0, 0.0);
    pb.line_to(96.0, 48.0);
    pb.line_to(48.0, 96.0);
    pb.line_to(0.0, 48.0);
    pb.close();
    let diamond = b.push_tiny_skia_path(&pb.finish().unwrap()).unwrap();
    b.push_cmd(fill_rgb(left, ColorRgba::new(0.1, 0.2, 0.9, 1.0)))
        .unwrap();
    b.push_cmd(fill_rgb(right, ColorRgba::new(0.95, 0.6, 0.1, 1.0)))
        .unwrap();
    b.push_cmd(PaintCmd::Glass {
        spec: GlassSpec {
            path: diamond,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D {
                m02: 80.0,
                m12: 80.0,
                ..Transform2D::identity()
            },
            params: GlassParams {
                size: [96.0, 96.0],
                corner_radii: [0.0; 4],
                depth: 20.0,
                refraction: 0.8,
                dispersion: 0.3,
                light: 0.5,
                angle_deg: 45.0,
                frost: 4.0,
                bevel: 0.0,
                reflection: 0.1,
            },
            is_rounded_box: false,
        },
        opacity: 1.0,
    })
    .unwrap();
    let dl = b.finish();
    let cpu = cpu_2x_rgba(&dl, target);
    rig.ctx.forced_slices = None;
    let whole = render_display_list_to_rgba_blocking(rig.resources(), &dl, target, &mut Vec::new())
        .unwrap()
        .0;
    rig.ctx.forced_slices = Some(ForcedSlices::Grid([2, 2]));
    let sliced =
        render_display_list_to_rgba_blocking(rig.resources(), &dl, target, &mut Vec::new())
            .unwrap()
            .0;
    assert_eq!(
        max_diff(&whole, &cpu).0,
        0,
        "whole GPU != CPU on outline glass"
    );
    assert_eq!(
        max_diff(&sliced, &whole).0,
        0,
        "sliced GPU != whole GPU on outline glass"
    );

    // 160x100 closed vector scaled by 4 crossing the x=512 canvas texel tile seam and a 2x2 slice seam.
    let sboard = [660, 420];
    let starget = GpuReplayTarget {
        target_size: sboard,
        ..target
    };
    let mut sb = DisplayListBuilder::new(
        [0.0, 0.0, sboard[0] as f32, sboard[1] as f32],
        None,
        RequestMemoryBudget::default(),
    )
    .unwrap();
    let sbg = rect(&mut sb, [0.0, 0.0, sboard[0] as f32, sboard[1] as f32]);
    let svec = rect(&mut sb, [0.0, 0.0, 160.0, 100.0]);
    sb.push_cmd(fill_rgb(sbg, ColorRgba::new(0.0, 0.0, 0.0, 1.0)))
        .unwrap();
    sb.push_cmd(PaintCmd::Glass {
        spec: GlassSpec {
            path: svec,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D {
                m00: 4.0,
                m11: 4.0,
                ..Transform2D::identity()
            },
            params: GlassParams {
                size: [160.0, 100.0],
                corner_radii: [0.0; 4],
                depth: 20.0,
                refraction: 0.0,
                dispersion: 0.0,
                light: 0.5,
                angle_deg: 90.0,
                frost: 0.0,
                bevel: 0.0,
                reflection: 0.0,
            },
            is_rounded_box: false,
        },
        opacity: 1.0,
    })
    .unwrap();
    let sdl = sb.finish();
    let scpu = cpu_2x_rgba(&sdl, starget);
    rig.ctx.forced_slices = None;
    let swhole =
        render_display_list_to_rgba_blocking(rig.resources(), &sdl, starget, &mut Vec::new())
            .unwrap()
            .0;
    rig.ctx.forced_slices = Some(ForcedSlices::Grid([2, 2]));
    let ssliced =
        render_display_list_to_rgba_blocking(rig.resources(), &sdl, starget, &mut Vec::new())
            .unwrap()
            .0;
    assert_eq!(
        max_diff(&swhole, &scpu).0,
        0,
        "scaled outline glass whole GPU != CPU"
    );
    assert_eq!(
        max_diff(&ssliced, &swhole).0,
        0,
        "scaled outline glass sliced GPU != whole GPU"
    );
}
