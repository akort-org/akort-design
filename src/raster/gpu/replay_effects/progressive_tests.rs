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
            clip_shadow: None,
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
        page_origin: None,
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

fn cpu_2x_rgba(dl: &DisplayList, target: GpuReplayTarget, bands: u32) -> Vec<u8> {
    struct NoAssets;
    impl crate::traits::AssetLookup for NoAssets {
        fn get_asset(&self, _: &str) -> Option<&[u8]> {
            None
        }
    }
    let [w, h] = target.target_size;
    let ss_w = w * 2;
    let band_h = h / bands;
    let mut out = tiny_skia::Pixmap::new(w, h).unwrap();
    let mut backend =
        crate::raster::cpu::CpuTinySkiaBackend::new(&NoAssets, RequestMemoryBudget::new(64 * MIB));
    backend.supersample = 2;
    let whole_ts = tiny_skia::Transform::from_scale(target.eff_scale * 2.0, target.eff_scale * 2.0);
    let mut scratch = tiny_skia::Pixmap::new(ss_w, band_h * 2).unwrap();
    let mut order =
        [(crate::raster::exact::PASS_COUNT - 1, 255_u8); crate::raster::exact::PASS_COUNT];
    for (at, step) in crate::raster::exact::PASS_BLEND_STEPS.iter().enumerate() {
        order[at + 1] = (step.pass, step.weight);
    }
    for b_idx in 0..bands {
        let y0 = b_idx * band_h;
        let shift = -(y0 as f32) * 2.0;
        for (pass, weight) in order {
            crate::raster::paint::fill_background(&mut scratch, target.background);
            let params = crate::raster::cpu::CpuReplayParams {
                viewport_ts: tiny_skia::Transform::from_translate(0.0, shift).pre_concat(whole_ts),
                eff_scale: target.eff_scale * 2.0,
                passes: crate::raster::coverage::Passes::One(pass),
                band_cull_active: bands > 1,
                band_cull_pad_px: 0.0,
            };
            backend
                .replay_band_into_pixmap(dl, &mut scratch, params, 0..band_h * 2, &mut Vec::new())
                .unwrap();
            crate::raster::supersample::downsample_2x_band_into_canvas(
                &scratch,
                &mut out,
                [0, y0, band_h],
                target.rounding,
                weight,
            );
        }
    }
    let mut rgba = out.data().to_vec();
    crate::raster::exact::unpremultiply_pixels(&mut rgba, target.rounding);
    rgba
}

#[test]
fn progressive_layer_sharp_tile_with_glass_matches_slices_whole_and_cpu() {
    let Some(mut rig) =
        Rig::new("progressive_layer_sharp_tile_with_glass_matches_slices_whole_and_cpu")
    else {
        return;
    };
    let budget = RequestMemoryBudget::new(64 * MIB);
    let target = GpuReplayTarget {
        viewport_ts: Transform2D::identity(),
        eff_scale: 1.0,
        target_size: [160, 160],
        background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        rounding: FigmaRounding::DEFAULT,
        look: BlurLook::DEFAULT,
    };
    let prog_spec = ProgressiveBlurSpec {
        start_radius: 0.25,
        end_radius: 40.0,
        start: [80.0, 96.0],
        end: [80.0, 160.0],
    };
    let axis = crate::raster::effects::progressive_axis_from_spec(
        Transform2D {
            m00: 2.0,
            m11: 2.0,
            ..Transform2D::identity()
        },
        prog_spec,
        2.0,
        target.look.kernel,
    );
    let root_seen = [0..320_i32, 0..320_i32];
    let axes = axis.picture_axes(&root_seen);
    assert!(
        crate::raster::exact::progressive_blur::ProgressiveSharpGrid::new(&axis, &axes, &root_seen)
            .any_sharp,
        "test requires sharp tiles to be active"
    );

    let colors = [
        ColorRgba::new(0.0, 0.0, 0.0, 1.0),
        ColorRgba::new(0.95, 0.1, 0.1, 1.0),
        ColorRgba::new(0.1, 0.4, 0.95, 1.0),
        ColorRgba::new(0.1, 0.9, 0.2, 1.0),
    ];
    for (name, clip_rect, [gx, gy, gw, gh]) in [
        ("edge_across_seam", None, [76.0_f32, 76.0, 64.0, 64.0]),
        (
            "edge_clipped_at_seam",
            Some([0.0_f32, 0.0, 80.0, 160.0]),
            [76.0, 76.0, 64.0, 64.0],
        ),
        ("edge_off_canvas", None, [0.0, 16.0, 64.0, 64.0]),
    ] {
        let mut b =
            DisplayListBuilder::new([0.0, 0.0, 160.0, 160.0], target.background, budget.clone())
                .unwrap();
        let clip_path = clip_rect.map(|r| rect(&mut b, r));
        let mut cells = Vec::new();
        for iy in 0..20 {
            for ix in -3..20_i32 {
                let p = rect(&mut b, [ix as f32 * 8.0, iy as f32 * 8.0, 8.0, 8.0]);
                cells.push((p, colors[(ix.rem_euclid(4) as usize + iy) % colors.len()]));
            }
        }
        let glass = rect(&mut b, [0.0, 0.0, gw, gh]);
        if let Some(cp) = clip_path {
            b.push_cmd(PaintCmd::PushClip {
                path: cp,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                inverted: false,
            })
            .unwrap();
        }
        let push_idx = b
            .push_cmd(PaintCmd::PushIsolatedLayer {
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                layer_blur_radius: Some(40.0),
                bg_blurs: Vec::new(),
                bounds_hint: None,
            })
            .unwrap();
        b.mark_progressive_layer_blur(push_idx, prog_spec).unwrap();
        for (cell, color) in cells {
            b.push_cmd(fill_rgb(cell, color)).unwrap();
        }
        b.push_cmd(PaintCmd::Glass {
            spec: crate::raster::display_list::GlassSpec {
                path: glass,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D {
                    m02: gx,
                    m12: gy,
                    ..Transform2D::identity()
                },
                params: crate::raster::exact::glass::GlassParams {
                    size: [gw, gh],
                    corner_radii: [4.0; 4],
                    depth: 20.0,
                    refraction: 0.8,
                    dispersion: 0.5,
                    light: 0.6,
                    angle_deg: 45.0,
                    frost: 4.0,
                    bevel: 0.0,
                    reflection: 0.0,
                },
                is_rounded_box: true,
            },
            opacity: 1.0,
        })
        .unwrap();
        b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
        if clip_path.is_some() {
            b.push_cmd(PaintCmd::PopClip).unwrap();
        }
        let dl = b.finish();

        let mut render_gpu = |slices: Option<ForcedSlices>| {
            rig.ctx.forced_slices = slices;
            let mut found = Vec::new();
            render_display_list_to_rgba_blocking(rig.resources(), &dl, target, &mut found)
                .unwrap()
                .0
        };
        let whole = render_gpu(None);
        let sliced = render_gpu(Some(ForcedSlices::Grid([2, 2])));
        let cpu_whole = cpu_2x_rgba(&dl, target, 1);
        let cpu_banded = cpu_2x_rgba(&dl, target, 2);

        let diff_count = |a: &[u8], b: &[u8]| {
            a.as_chunks::<4>()
                .0
                .iter()
                .zip(b.as_chunks::<4>().0)
                .filter(|(p, q)| p != q)
                .count()
        };
        assert_eq!(
            diff_count(&whole, &sliced),
            0,
            "{name}: 2x2 slices differed from GPU whole frame"
        );
        assert_eq!(
            diff_count(&whole, &cpu_whole),
            0,
            "{name}: GPU whole frame differed from CPU whole"
        );
        assert_eq!(
            diff_count(&cpu_whole, &cpu_banded),
            0,
            "{name}: CPU 2-band differed from CPU whole"
        );
    }
}

#[test]
fn sharp_children_read_pad_includes_glass_bg_blur_and_texture() {
    let budget = RequestMemoryBudget::new(64 * MIB);
    let mut b = DisplayListBuilder::new([0.0, 0.0, 120.0, 120.0], None, budget).unwrap();
    let p = rect(&mut b, [0.0, 0.0, 40.0, 40.0]);
    b.push_cmd(PaintCmd::Glass {
        spec: crate::raster::display_list::GlassSpec {
            path: p,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            params: crate::raster::exact::glass::GlassParams {
                size: [40.0, 40.0],
                corner_radii: [4.0; 4],
                depth: 10.0,
                refraction: 0.8,
                dispersion: 0.2,
                light: 0.5,
                angle_deg: 45.0,
                frost: 2.0,
                bevel: 0.0,
                reflection: 0.0,
            },
            is_rounded_box: true,
        },
        opacity: 1.0,
    })
    .unwrap();
    b.push_cmd(PaintCmd::BackgroundBlur {
        spec: BgBlurSpec {
            path: p,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            radius: 8.0,
            is_rect: true,
            is_in_round_clip: false,
            clip_shadow: None,
            cut: None,
            ink: None,
        },
        opacity: 1.0,
    })
    .unwrap();
    let tex_push = b
        .push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: None,
            bg_blurs: Vec::new(),
            bounds_hint: None,
        })
        .unwrap();
    b.mark_texture_layer(
        tex_push,
        crate::raster::display_list::TextureSpec {
            transform: Transform2D::identity(),
            node_size: [40.0, 40.0],
            noise_size: [4.0, 4.0],
            radius: 6.0,
            clip_to_shape: false,
            seed: 0,
        },
    )
    .unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    let dl = b.finish();
    let vp = Transform2D {
        m00: 2.0,
        m11: 2.0,
        ..Transform2D::identity()
    };
    let kernel = BlurLook::DEFAULT.kernel;
    let pad_glass = crate::raster::effects::sharp_children_read_pad_px(&dl, 0..1, vp, 2.0, kernel);
    let pad_bg = crate::raster::effects::sharp_children_read_pad_px(&dl, 1..2, vp, 2.0, kernel);
    let pad_tex = crate::raster::effects::sharp_children_read_pad_px(&dl, 2..4, vp, 2.0, kernel);
    let pad_all = crate::raster::effects::sharp_children_read_pad_px(&dl, 0..4, vp, 2.0, kernel);
    assert!(
        pad_glass[0] > 0 && pad_glass[1] > 0,
        "glass pad: {pad_glass:?}"
    );
    assert!(pad_bg[0] > 0 && pad_bg[1] > 0, "bg pad: {pad_bg:?}");
    assert!(pad_tex[0] > 0 && pad_tex[1] > 0, "tex pad: {pad_tex:?}");
    assert_eq!(pad_all[0], pad_glass[0] + pad_bg[0] + pad_tex[0]);
    assert_eq!(pad_all[1], pad_glass[1] + pad_bg[1] + pad_tex[1]);
}

fn diff_pixels(a: &[u8], b: &[u8]) -> usize {
    a.as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0)
        .filter(|(p, q)| p != q)
        .count()
}

#[test]
fn progressive_layer_sharp_frost_16000_renders_equal_on_gpu_and_cpu() {
    let Some(mut rig) =
        Rig::new("progressive_layer_sharp_frost_16000_renders_equal_on_gpu_and_cpu")
    else {
        return;
    };
    let budget = RequestMemoryBudget::new(128 * MIB);
    let target = GpuReplayTarget {
        viewport_ts: Transform2D::identity(),
        eff_scale: 1.0,
        target_size: [64, 64],
        background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        rounding: FigmaRounding::DEFAULT,
        look: BlurLook::DEFAULT,
    };
    let mut b = DisplayListBuilder::new([0.0, 0.0, 64.0, 64.0], target.background, budget).unwrap();
    let bg_left = rect(&mut b, [-12.0, 8.0, 40.0, 48.0]);
    let bg_right = rect(&mut b, [28.0, 8.0, 28.0, 48.0]);
    let glass = rect(&mut b, [0.0, 0.0, 36.0, 36.0]);
    let push_idx = b
        .push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: Some(128.0),
            bg_blurs: Vec::new(),
            bounds_hint: None,
        })
        .unwrap();
    b.mark_progressive_layer_blur(
        push_idx,
        ProgressiveBlurSpec {
            start_radius: 0.0,
            end_radius: 128.0,
            start: [32.0, 0.0],
            end: [32.0, 64.0],
        },
    )
    .unwrap();
    b.push_cmd(fill_rgb(bg_left, ColorRgba::new(0.9, 0.15, 0.1, 1.0)))
        .unwrap();
    b.push_cmd(fill_rgb(bg_right, ColorRgba::new(0.1, 0.35, 0.9, 1.0)))
        .unwrap();
    b.push_cmd(PaintCmd::Glass {
        spec: crate::raster::display_list::GlassSpec {
            path: glass,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D {
                m02: 14.0,
                m12: 14.0,
                ..Transform2D::identity()
            },
            params: crate::raster::exact::glass::GlassParams {
                size: [36.0, 36.0],
                corner_radii: [4.0; 4],
                depth: 12.0,
                refraction: 0.8,
                dispersion: 0.2,
                light: 0.5,
                angle_deg: 45.0,
                frost: 16000.0,
                bevel: 0.0,
                reflection: 0.0,
            },
            is_rounded_box: true,
        },
        opacity: 1.0,
    })
    .unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    let dl = b.finish();

    let mut render_gpu = |slices: Option<ForcedSlices>| {
        rig.ctx.forced_slices = slices;
        let mut found = Vec::new();
        render_display_list_to_rgba_blocking(rig.resources(), &dl, target, &mut found)
            .expect(
                "frost 16000 inside progressive layer must render without progressive_sharp_edge",
            )
            .0
    };
    let whole = render_gpu(None);
    let sliced = render_gpu(Some(ForcedSlices::Grid([2, 2])));
    let cpu_whole = cpu_2x_rgba(&dl, target, 1);
    let cpu_banded = cpu_2x_rgba(&dl, target, 2);

    assert_eq!(diff_pixels(&whole, &sliced), 0, "GPU whole vs 2x2 slices");
    assert_eq!(diff_pixels(&whole, &cpu_whole), 0, "GPU whole vs CPU whole");
    assert_eq!(
        diff_pixels(&cpu_whole, &cpu_banded),
        0,
        "CPU whole vs 2 bands"
    );
}

#[test]
fn progressive_layer_sharp_30_glass_panels_at_4x_renders_equal_on_gpu_and_cpu() {
    let Some(mut rig) =
        Rig::new("progressive_layer_sharp_30_glass_panels_at_4x_renders_equal_on_gpu_and_cpu")
    else {
        return;
    };
    let budget = RequestMemoryBudget::new(256 * MIB);
    let target = GpuReplayTarget {
        viewport_ts: Transform2D {
            m00: 4.0,
            m11: 4.0,
            ..Transform2D::identity()
        },
        eff_scale: 4.0,
        target_size: [128, 128],
        background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        rounding: FigmaRounding::DEFAULT,
        look: BlurLook::DEFAULT,
    };
    let mut b = DisplayListBuilder::new([0.0, 0.0, 32.0, 32.0], target.background, budget).unwrap();
    let stripe1 = rect(&mut b, [-4.0, 2.0, 20.0, 28.0]);
    let stripe2 = rect(&mut b, [16.0, 2.0, 14.0, 28.0]);
    let panel = rect(&mut b, [0.0, 0.0, 4.0, 4.0]);
    let push_idx = b
        .push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: Some(16.0),
            bg_blurs: Vec::new(),
            bounds_hint: None,
        })
        .unwrap();
    b.mark_progressive_layer_blur(
        push_idx,
        ProgressiveBlurSpec {
            start_radius: 0.0,
            end_radius: 16.0,
            start: [16.0, 0.0],
            end: [16.0, 32.0],
        },
    )
    .unwrap();
    b.push_cmd(fill_rgb(stripe1, ColorRgba::new(0.85, 0.2, 0.15, 1.0)))
        .unwrap();
    b.push_cmd(fill_rgb(stripe2, ColorRgba::new(0.15, 0.45, 0.9, 1.0)))
        .unwrap();
    for i in 0..30 {
        let gx = 2.0 + (i % 6) as f32 * 4.5;
        let gy = 2.0 + (i / 6) as f32 * 5.5;
        b.push_cmd(PaintCmd::Glass {
            spec: crate::raster::display_list::GlassSpec {
                path: panel,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D {
                    m02: gx,
                    m12: gy,
                    ..Transform2D::identity()
                },
                params: crate::raster::exact::glass::GlassParams {
                    size: [4.0, 4.0],
                    corner_radii: [1.0; 4],
                    depth: 20.0,
                    refraction: 0.8,
                    dispersion: 0.2,
                    light: 0.5,
                    angle_deg: 45.0,
                    frost: 40.0,
                    bevel: 0.0,
                    reflection: 0.0,
                },
                is_rounded_box: true,
            },
            opacity: 1.0,
        })
        .unwrap();
    }
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    let dl = b.finish();
    // Confirm the unlimited border for these 30 panels would exceed MAX_RENDER_EDGE.
    let raw_pad = crate::raster::effects::sharp_children_read_pad_px(
        &dl,
        1..dl.commands.len() - 1,
        Transform2D {
            m00: 8.0,
            m11: 8.0,
            ..Transform2D::identity()
        },
        8.0,
        target.look.kernel,
    );
    assert!(
        256 + 2 * (1 + raw_pad[0]) > crate::limits::MAX_RENDER_EDGE,
        "test must exceed MAX_RENDER_EDGE without bounds clamping; pad={raw_pad:?}"
    );

    let mut render_gpu = |slices: Option<ForcedSlices>| {
        rig.ctx.forced_slices = slices;
        let mut found = Vec::new();
        render_display_list_to_rgba_blocking(rig.resources(), &dl, target, &mut found)
            .expect("30 glass panels at 4x inside progressive layer must render without error")
            .0
    };
    let whole = render_gpu(None);
    let sliced = render_gpu(Some(ForcedSlices::Grid([2, 2])));
    let cpu_whole = cpu_2x_rgba(&dl, target, 1);
    let cpu_banded = cpu_2x_rgba(&dl, target, 2);

    assert_eq!(diff_pixels(&whole, &sliced), 0, "GPU whole vs 2x2 slices");
    assert_eq!(diff_pixels(&whole, &cpu_whole), 0, "GPU whole vs CPU whole");
    assert_eq!(
        diff_pixels(&cpu_whole, &cpu_banded),
        0,
        "CPU whole vs 2 bands"
    );
}

#[test]
fn progressive_layer_sharp_bounded_matches_unlimited_and_preserves_unknown_error() {
    let Some(mut rig) =
        Rig::new("progressive_layer_sharp_bounded_matches_unlimited_and_preserves_unknown_error")
    else {
        return;
    };
    let budget = RequestMemoryBudget::new(128 * MIB);
    let build = |frost: f32, extra_mode: u8| {
        let mut b = DisplayListBuilder::new(
            [0.0, 0.0, 64.0, 64.0],
            Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            budget.clone(),
        )
        .unwrap();
        // Content strictly inside [16..48, 16..48] so sharp surface is smaller than canvas [0..64, 0..64].
        let box_fill = rect(&mut b, [16.0, 16.0, 32.0, 32.0]);
        let panel = rect(&mut b, [0.0, 0.0, 16.0, 16.0]);
        let wide_invisible = rect(&mut b, [-200.0, -200.0, 464.0, 464.0]);
        let push_idx = b
            .push_cmd(PaintCmd::PushIsolatedLayer {
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                layer_blur_radius: Some(140.0),
                bg_blurs: Vec::new(),
                bounds_hint: None,
            })
            .unwrap();
        b.mark_progressive_layer_blur(
            push_idx,
            ProgressiveBlurSpec {
                start_radius: 0.0,
                end_radius: 140.0,
                start: [32.0, 0.0],
                end: [32.0, 64.0],
            },
        )
        .unwrap();
        if extra_mode == 1 {
            // Transparent rect wider than the read pad forces the exact unlimited sharp surface without drawing pixels.
            b.push_cmd(PaintCmd::FillPath {
                path: wide_invisible,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                node_size: [464.0, 464.0],
                paint: ResolvedPaint::Solid(ColorRgba::new(0.0, 0.0, 0.0, 0.0)),
                blend_mode: BlendMode::Normal,
                opacity: 0.0,
            })
            .unwrap();
        } else if extra_mode == 2 {
            // Non-finite transform makes drawn_extent -> Unknown, keeping today's unlimited rect and error.
            b.push_cmd(PaintCmd::FillPath {
                path: box_fill,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D {
                    m02: f32::NAN,
                    ..Transform2D::identity()
                },
                node_size: [32.0, 32.0],
                paint: ResolvedPaint::Solid(ColorRgba::new(0.0, 0.0, 0.0, 0.0)),
                blend_mode: BlendMode::Normal,
                opacity: 0.0,
            })
            .unwrap();
        }
        b.push_cmd(fill_rgb(box_fill, ColorRgba::new(0.95, 0.1, 0.1, 1.0)))
            .unwrap();
        b.push_cmd(PaintCmd::Glass {
            spec: crate::raster::display_list::GlassSpec {
                path: panel,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D {
                    m02: 24.0,
                    m12: 24.0,
                    ..Transform2D::identity()
                },
                params: crate::raster::exact::glass::GlassParams {
                    size: [16.0, 16.0],
                    corner_radii: [2.0; 4],
                    depth: 8.0,
                    refraction: 0.6,
                    dispersion: 0.1,
                    light: 0.4,
                    angle_deg: 45.0,
                    frost,
                    bevel: 0.0,
                    reflection: 0.0,
                },
                is_rounded_box: true,
            },
            opacity: 1.0,
        })
        .unwrap();
        b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
        b.finish()
    };

    let target = GpuReplayTarget {
        viewport_ts: Transform2D::identity(),
        eff_scale: 1.0,
        target_size: [64, 64],
        background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        rounding: FigmaRounding::DEFAULT,
        look: BlurLook::DEFAULT,
    };

    // Where unlimited fits, bounded sharp surface produces identical bytes (and transparent outside content).
    let bounded_dl = build(8.0, 0);
    let unlimited_dl = build(8.0, 1);
    let mut found = Vec::new();
    rig.ctx.forced_slices = None;
    let gpu_bounded =
        render_display_list_to_rgba_blocking(rig.resources(), &bounded_dl, target, &mut found)
            .unwrap()
            .0;
    let gpu_unlimited =
        render_display_list_to_rgba_blocking(rig.resources(), &unlimited_dl, target, &mut found)
            .unwrap()
            .0;
    let cpu_bounded = cpu_2x_rgba(&bounded_dl, target, 1);
    let cpu_unlimited = cpu_2x_rgba(&unlimited_dl, target, 1);
    assert_eq!(
        diff_pixels(&gpu_bounded, &gpu_unlimited),
        0,
        "GPU bounded vs unlimited"
    );
    assert_eq!(
        diff_pixels(&cpu_bounded, &cpu_unlimited),
        0,
        "CPU bounded vs unlimited"
    );
    assert_eq!(
        diff_pixels(&gpu_bounded, &cpu_bounded),
        0,
        "GPU vs CPU bounded"
    );
    // Corner pixel (2, 2) far outside [16..48] must remain white background (not edge-clamped red).
    assert_eq!(
        &gpu_bounded[(2 * 64 + 2) * 4..(2 * 64 + 3) * 4],
        &[255, 255, 255, 255]
    );

    // When bounds are unknown and frost 16000 overflows MAX_RENDER_EDGE, keep today's progressive_sharp_edge error.
    let unknown_huge = build(16000.0, 2);
    assert_eq!(
        crate::raster::effects::sharp_drawn_bounds(
            &unknown_huge,
            1..unknown_huge.commands.len() - 1,
            Transform2D {
                m00: 2.0,
                m11: 2.0,
                ..Transform2D::identity()
            },
            (2.0, target.look.kernel),
            &budget,
        )
        .unwrap(),
        crate::raster::effects::SharpDrawnBounds::Unknown
    );
    let gpu_err =
        render_display_list_to_rgba_blocking(rig.resources(), &unknown_huge, target, &mut found)
            .unwrap_err();
    assert!(
        matches!(
            gpu_err,
            crate::error::DesignError::LimitExceeded {
                limit: "progressive_sharp_edge",
                ..
            }
        ),
        "expected GPU progressive_sharp_edge for unknown bounds, got {gpu_err:?}"
    );
    let cpu_err = {
        struct NoAssets;
        impl crate::traits::AssetLookup for NoAssets {
            fn get_asset(&self, _: &str) -> Option<&[u8]> {
                None
            }
        }
        let mut backend = crate::raster::cpu::CpuTinySkiaBackend::new(&NoAssets, budget);
        backend.supersample = 2;
        let mut scratch = tiny_skia::Pixmap::new(128, 128).unwrap();
        let params = crate::raster::cpu::CpuReplayParams {
            viewport_ts: tiny_skia::Transform::from_scale(2.0, 2.0),
            eff_scale: 2.0,
            passes: crate::raster::coverage::Passes::One(0),
            band_cull_active: false,
            band_cull_pad_px: 0.0,
        };
        backend
            .replay_band_into_pixmap(&unknown_huge, &mut scratch, params, 0..128, &mut Vec::new())
            .unwrap_err()
    };
    assert!(
        matches!(
            cpu_err,
            crate::error::DesignError::LimitExceeded {
                limit: "progressive_sharp_edge",
                ..
            }
        ),
        "expected CPU progressive_sharp_edge for unknown bounds, got {cpu_err:?}"
    );
}
