use std::io::Cursor;

use tiny_skia::{PathBuilder, Rect};

use super::readback::{ensure_healthy, wait_for_submission};
use super::replay::tests::{MIB, Rig, fill};
use super::replay::{GpuReplayTarget, render_display_list_to_rgba_blocking};
use super::replay_state::{
    EARLY_SUBMIT_PASSES, MAX_RECORDED_PASSES, MAX_SUBMIT_TEXEL_OPS, RecordedLoad,
};
use super::replay_state_tests::{BLACK, Rig as SessionRig, SIZE};
use super::replay_upload::InFlight;
use crate::ir::{
    BlendMode, BlurKernel, BlurLook, ColorRgba, FigmaRounding, ImageFilters, ImageScaleMode,
    Transform2D,
};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::{
    BgBlurSpec, DisplayList, DisplayListBuilder, GlassSpec, NoiseSpec, PaintCmd, PathFillRule,
    PathId, ProgressiveBlurSpec, ResolvedPaint, TextureSpec,
};
use crate::raster::exact::glass::GlassParams;
use crate::raster::exact::noise_field::NoiseKind;
use crate::traits::AssetLookup;

struct OnePng {
    hash: String,
    bytes: Vec<u8>,
}

impl AssetLookup for OnePng {
    fn get_asset(&self, hash: &str) -> Option<&[u8]> {
        (hash == self.hash).then_some(self.bytes.as_slice())
    }
}

fn swatch_png(side: u32) -> Vec<u8> {
    let mut img = image::RgbaImage::new(side, side);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = image::Rgba([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8, 255]);
    }
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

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

fn target(size: [u32; 2], scale: f32) -> GpuReplayTarget {
    GpuReplayTarget {
        viewport_ts: Transform2D {
            m00: scale,
            m01: 0.0,
            m02: 0.0,
            m10: 0.0,
            m11: scale,
            m12: 0.0,
        },
        eff_scale: scale,
        target_size: size.map(|s| (s as f32 * scale) as u32),
        background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        rounding: FigmaRounding::Export,
        look: BlurLook {
            kernel: BlurKernel::Tent,
            dither: false,
        },
    }
}

fn adjusted_image_dl(size: [u32; 2], hash: &str) -> DisplayList {
    let budget = RequestMemoryBudget::new(64 * MIB);
    let mut b = DisplayListBuilder::new(
        [0.0, 0.0, size[0] as f32, size[1] as f32],
        Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        budget,
    )
    .unwrap();
    let p = rect(&mut b, [0.0, 0.0, size[0] as f32, size[1] as f32]);
    b.push_cmd(PaintCmd::FillPath {
        path: p,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        node_size: [size[0] as f32, size[1] as f32],
        paint: ResolvedPaint::Image {
            asset_hash: hash.to_owned(),
            node_id: "adj".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            turns: Default::default(),
            filters: Some(ImageFilters {
                exposure: 0.25,
                contrast: 0.5,
                saturation: 0.25,
                temperature: 0.25,
                tint: 0.25,
                highlights: 0.25,
                shadows: 0.25,
            }),
            is_video_poster: false,
            is_direct: true,
        },
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    let mut dl = b.finish();
    dl.is_bicubic = true;
    dl
}

fn heavy_bg_blur_dl(size: [u32; 2]) -> DisplayList {
    let budget = RequestMemoryBudget::new(64 * MIB);
    let mut b = DisplayListBuilder::new(
        [0.0, 0.0, size[0] as f32, size[1] as f32],
        Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        budget,
    )
    .unwrap();
    let left = rect(&mut b, [0.0, 0.0, size[0] as f32 * 0.5, size[1] as f32]);
    let right = rect(
        &mut b,
        [
            size[0] as f32 * 0.5,
            0.0,
            size[0] as f32 * 0.5,
            size[1] as f32,
        ],
    );
    let glass = rect(&mut b, [0.0, 0.0, size[0] as f32, size[1] as f32]);
    b.push_cmd(fill_rgb(left, ColorRgba::new(0.1, 0.2, 0.8, 1.0)))
        .unwrap();
    b.push_cmd(fill_rgb(right, ColorRgba::new(0.9, 0.3, 0.1, 1.0)))
        .unwrap();
    b.push_cmd(PaintCmd::BackgroundBlur {
        spec: BgBlurSpec {
            path: glass,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            radius: 32.0,
            is_rect: true,
            is_in_round_clip: false,
            clip_shadow: None,
            cut: None,
            ink: None,
        },
        opacity: 1.0,
    })
    .unwrap();
    b.finish()
}

fn heavy_progressive_dl(size: [u32; 2]) -> DisplayList {
    let budget = RequestMemoryBudget::new(64 * MIB);
    let mut b = DisplayListBuilder::new(
        [0.0, 0.0, size[0] as f32, size[1] as f32],
        Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        budget,
    )
    .unwrap();
    let left = rect(&mut b, [0.0, 0.0, size[0] as f32 * 0.5, size[1] as f32]);
    let right = rect(
        &mut b,
        [
            size[0] as f32 * 0.5,
            0.0,
            size[0] as f32 * 0.5,
            size[1] as f32,
        ],
    );
    b.push_cmd(PaintCmd::PushIsolatedLayer {
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        layer_blur_radius: Some(32.0),
        bg_blurs: Vec::new(),
        bounds_hint: None,
    })
    .unwrap();
    b.mark_progressive_layer_blur(
        0,
        ProgressiveBlurSpec {
            start_radius: 4.0,
            end_radius: 32.0,
            start: [0.0, 0.0],
            end: [size[0] as f32, size[1] as f32],
        },
    )
    .unwrap();
    b.push_cmd(fill_rgb(left, ColorRgba::new(0.1, 0.2, 0.8, 1.0)))
        .unwrap();
    b.push_cmd(fill_rgb(right, ColorRgba::new(0.9, 0.3, 0.1, 1.0)))
        .unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    b.finish()
}

fn heavy_glass_dl(size: [u32; 2]) -> DisplayList {
    let budget = RequestMemoryBudget::new(64 * MIB);
    let mut b = DisplayListBuilder::new(
        [0.0, 0.0, size[0] as f32, size[1] as f32],
        Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        budget,
    )
    .unwrap();
    let left = rect(&mut b, [0.0, 0.0, size[0] as f32 * 0.5, size[1] as f32]);
    let right = rect(
        &mut b,
        [
            size[0] as f32 * 0.5,
            0.0,
            size[0] as f32 * 0.5,
            size[1] as f32,
        ],
    );
    let panel = rect(&mut b, [0.0, 0.0, size[0] as f32, size[1] as f32]);
    b.push_cmd(fill_rgb(left, ColorRgba::new(0.1, 0.2, 0.8, 1.0)))
        .unwrap();
    b.push_cmd(fill_rgb(right, ColorRgba::new(0.9, 0.3, 0.1, 1.0)))
        .unwrap();
    b.push_cmd(PaintCmd::Glass {
        spec: GlassSpec {
            path: panel,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            params: GlassParams {
                size: [size[0] as f32, size[1] as f32],
                corner_radii: [16.0; 4],
                depth: 40.0,
                refraction: 0.9,
                dispersion: 0.5,
                light: 0.5,
                angle_deg: 45.0,
                frost: 16.0,
                bevel: 0.2,
                reflection: 0.2,
            },
            is_rounded_box: true,
        },
        opacity: 1.0,
    })
    .unwrap();
    b.finish()
}

fn heavy_noise_dl(size: [u32; 2]) -> DisplayList {
    let budget = RequestMemoryBudget::new(64 * MIB);
    let mut b = DisplayListBuilder::new(
        [0.0, 0.0, size[0] as f32, size[1] as f32],
        Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        budget,
    )
    .unwrap();
    let panel = rect(&mut b, [0.0, 0.0, size[0] as f32, size[1] as f32]);
    b.push_cmd(PaintCmd::PushIsolatedLayer {
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        layer_blur_radius: None,
        bg_blurs: Vec::new(),
        bounds_hint: None,
    })
    .unwrap();
    b.push_cmd(fill_rgb(panel, ColorRgba::new(0.2, 0.4, 0.7, 1.0)))
        .unwrap();
    b.push_cmd(PaintCmd::ApplyNoise {
        spec: NoiseSpec {
            kind: NoiseKind::Multitone,
            transform: Transform2D::identity(),
            node_size: [size[0] as f32, size[1] as f32],
            noise_size: [8.0, 8.0],
            density: 1.0,
            color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
            secondary_color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            seed: 0,
        },
    })
    .unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    b.finish()
}

fn heavy_texture_dl(size: [u32; 2]) -> DisplayList {
    let budget = RequestMemoryBudget::new(64 * MIB);
    let mut b = DisplayListBuilder::new(
        [0.0, 0.0, size[0] as f32, size[1] as f32],
        Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        budget,
    )
    .unwrap();
    let left = rect(&mut b, [0.0, 0.0, size[0] as f32 * 0.5, size[1] as f32]);
    let right = rect(
        &mut b,
        [
            size[0] as f32 * 0.5,
            0.0,
            size[0] as f32 * 0.5,
            size[1] as f32,
        ],
    );
    let push = b
        .push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: None,
            bg_blurs: Vec::new(),
            bounds_hint: None,
        })
        .unwrap();
    b.mark_texture_layer(
        push,
        TextureSpec {
            transform: Transform2D::identity(),
            node_size: [size[0] as f32, size[1] as f32],
            noise_size: [8.0, 8.0],
            radius: 8.0,
            clip_to_shape: true,
            seed: 0,
        },
    )
    .unwrap();
    b.push_cmd(fill_rgb(left, ColorRgba::new(0.1, 0.2, 0.8, 1.0)))
        .unwrap();
    b.push_cmd(fill_rgb(right, ColorRgba::new(0.9, 0.3, 0.1, 1.0)))
        .unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    b.finish()
}

fn cpu_2x_rgba(dl: &DisplayList, tgt: GpuReplayTarget, assets: &dyn AssetLookup) -> Vec<u8> {
    let [w, h] = tgt.target_size;
    let ss_w = w * 2;
    let ss_h = h * 2;
    let mut out = tiny_skia::Pixmap::new(w, h).unwrap();
    let mut backend =
        crate::raster::cpu::CpuTinySkiaBackend::new(assets, RequestMemoryBudget::new(256 * MIB));
    backend.supersample = 2;
    backend.look = tgt.look;
    backend.rounding = tgt.rounding;
    backend.sampling = crate::raster::exact::image_levels::ImageSampling::of_export(
        dl.is_bicubic,
        tgt.rounding,
        2,
    );
    let whole_ts = tiny_skia::Transform::from_scale(tgt.eff_scale * 2.0, tgt.eff_scale * 2.0);
    let mut scratch = tiny_skia::Pixmap::new(ss_w, ss_h).unwrap();
    let mut order =
        [(crate::raster::exact::PASS_COUNT - 1, 255_u8); crate::raster::exact::PASS_COUNT];
    for (at, step) in crate::raster::exact::PASS_BLEND_STEPS.iter().enumerate() {
        order[at + 1] = (step.pass, step.weight);
    }
    for (pass, weight) in order {
        crate::raster::paint::fill_background(&mut scratch, tgt.background);
        let params = crate::raster::cpu::CpuReplayParams {
            viewport_ts: whole_ts,
            eff_scale: tgt.eff_scale * 2.0,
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
            tgt.rounding,
            weight,
        );
    }
    let mut rgba = out.data().to_vec();
    crate::raster::exact::unpremultiply_pixels(&mut rgba, tgt.rounding);
    rgba
}

#[test]
fn submissions_in_flight_hold_less_than_one_full_submission() {
    let passes = |passes| RecordedLoad {
        passes,
        ..Default::default()
    };
    let texels = |texels| RecordedLoad {
        texels,
        ..Default::default()
    };
    let half = MAX_RECORDED_PASSES / 2;
    let mut in_flight = InFlight::default();
    assert_eq!(in_flight.push(Some(1), passes(half - 1)), None);
    assert_eq!(in_flight.push(Some(2), passes(half)), None);
    assert_eq!(in_flight.push(Some(3), passes(1)), Some(1));
    assert_eq!(in_flight.push(None, passes(MAX_RECORDED_PASSES)), None);
    assert_eq!(
        in_flight.push(Some(4), texels(MAX_SUBMIT_TEXEL_OPS)),
        Some(3)
    );
    assert_eq!(in_flight.push(Some(5), texels(1)), Some(4));
    assert_eq!(in_flight.push(Some(6), texels(1)), None);

    let mut full = InFlight::default();
    assert_eq!(full.push(Some(1), texels(u64::MAX)), None);
    assert_eq!(full.push(Some(2), texels(u64::MAX)), Some(1));
}

#[test]
fn gpu_long_recordings_are_submitted_early_and_release_their_charges() {
    let Some(mut rig) = SessionRig::new("gpu_long_recordings_are_submitted_early", MIB) else {
        return;
    };
    let submissions = rig.ctx.submissions().clone();
    let mut session = rig.session();
    for frame in 1..=3 * EARLY_SUBMIT_PASSES {
        session.push_target_frame(SIZE, [0, 0], BLACK).unwrap();
        drop(session.pop_target_frame().unwrap());
        session.submit_full().unwrap();
        let expected = frame / EARLY_SUBMIT_PASSES;
        assert_eq!(submissions.submitted(), u64::from(expected));
    }
    assert_eq!(session.pool.live_count(), 2, "one frame serves them all");
    session.finish().unwrap();
    wait_for_submission(&rig.ctx, None).unwrap();
    rig.pool.trim();
    assert_eq!(rig.charged(), (0, 0));
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn heavy_passes_split_into_multiple_bounded_submissions() {
    let Some(mut rig) = Rig::new("heavy_passes_split_into_multiple_bounded_submissions") else {
        return;
    };
    rig.budget = RequestMemoryBudget::new(128 * MIB);
    let assets = OnePng {
        hash: "aa".repeat(32),
        bytes: swatch_png(1200),
    };
    let size = [512, 512];
    let tgt = target(size, 2.0);

    let cases: [(&str, DisplayList, bool); 6] = [
        (
            "adjusted_image",
            adjusted_image_dl(size, &assets.hash),
            true,
        ),
        ("bg_blur", heavy_bg_blur_dl(size), false),
        ("progressive_layer", heavy_progressive_dl(size), false),
        ("glass_dispersion", heavy_glass_dl(size), false),
        ("noise_multitone", heavy_noise_dl(size), false),
        ("texture_grain", heavy_texture_dl(size), false),
    ];

    for (name, dl, use_assets) in cases {
        let _ = rig.ctx.submissions().take_max_texels();
        let before = rig.ctx.submissions().submitted();
        let mut resources = rig.resources();
        if use_assets {
            resources.assets = &assets;
        }
        let mut diags = Vec::new();
        let (gpu_px, _) =
            render_display_list_to_rgba_blocking(resources, &dl, tgt, &mut diags).unwrap();
        let submits = rig.ctx.submissions().submitted() - before;
        let max_texels = rig.ctx.submissions().take_max_texels();
        assert!(
            submits >= 4,
            "{name}: expected >= 4 total submissions, got {submits} (max_texels={max_texels}, diags={diags:?})"
        );
        assert!(
            max_texels <= MAX_SUBMIT_TEXEL_OPS,
            "{name}: single submission exceeded MAX_SUBMIT_TEXEL_OPS ({max_texels} > {MAX_SUBMIT_TEXEL_OPS})"
        );
        // Also verify strip-splitting matches CPU bit-for-bit on adjusted_image and noise_multitone.
        if name == "adjusted_image" || name == "noise_multitone" {
            if name == "adjusted_image" {
                assert!(diags.is_empty(), "{name}: unexpected diags {diags:?}");
            }
            let small_size = [128, 128];
            let small_tgt = target(small_size, 2.0);
            let small_dl = if name == "adjusted_image" {
                adjusted_image_dl(small_size, &assets.hash)
            } else {
                heavy_noise_dl(small_size)
            };
            let mut res = rig.resources();
            res.assets = &assets;
            let (small_gpu, _) =
                render_display_list_to_rgba_blocking(res, &small_dl, small_tgt, &mut Vec::new())
                    .unwrap();
            let small_cpu = cpu_2x_rgba(&small_dl, small_tgt, &assets);
            assert_eq!(small_gpu, small_cpu, "{name}: strip-split GPU != CPU");
        }
        assert_eq!(
            gpu_px.len(),
            (tgt.target_size[0] * tgt.target_size[1] * 4) as usize
        );
    }
}

#[test]
fn redrawn_glass_frost512_splits_within_submit_cap_and_matches_cpu() {
    let Some(mut rig) = Rig::new("redrawn_glass_frost512_splits_within_submit_cap") else {
        return;
    };
    rig.budget = RequestMemoryBudget::new(128 * MIB);
    let size = [256, 256];
    let tgt = target(size, 1.0);
    let budget = RequestMemoryBudget::new(64 * MIB);
    let mut b = DisplayListBuilder::new(
        [0.0, 0.0, size[0] as f32, size[1] as f32],
        Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        budget,
    )
    .unwrap();
    let left = rect(&mut b, [0.0, 0.0, 128.0, 256.0]);
    let right = rect(&mut b, [128.0, 0.0, 128.0, 256.0]);
    let panel = rect(&mut b, [0.0, 0.0, 256.0, 256.0]);
    b.push_cmd(fill_rgb(left, ColorRgba::new(0.1, 0.2, 0.8, 1.0)))
        .unwrap();
    b.push_cmd(fill_rgb(right, ColorRgba::new(0.9, 0.3, 0.1, 1.0)))
        .unwrap();
    b.push_cmd(PaintCmd::Glass {
        spec: GlassSpec {
            path: panel,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            params: GlassParams {
                size: [256.0, 256.0],
                corner_radii: [0.0; 4],
                depth: 20.0,
                refraction: 0.8,
                dispersion: 0.0,
                light: 0.0,
                angle_deg: 45.0,
                frost: 512.0,
                bevel: 0.0,
                reflection: 50.0,
            },
            is_rounded_box: true,
        },
        opacity: 1.0,
    })
    .unwrap();
    let dl = b.finish();
    let assets = OnePng {
        hash: String::new(),
        bytes: Vec::new(),
    };

    let _ = rig.ctx.submissions().take_max_texels();
    let before = rig.ctx.submissions().submitted();
    let mut diags = Vec::new();
    let (gpu_px, _) =
        render_display_list_to_rgba_blocking(rig.resources(), &dl, tgt, &mut diags).unwrap();
    let submits = rig.ctx.submissions().submitted() - before;
    let max_texels = rig.ctx.submissions().take_max_texels();
    assert!(
        max_texels <= MAX_SUBMIT_TEXEL_OPS,
        "redrawn glass frost=512 exceeded MAX_SUBMIT_TEXEL_OPS: {max_texels} > {MAX_SUBMIT_TEXEL_OPS} (submits={submits})"
    );
    assert!(
        submits >= 8,
        "expected redrawn glass frost=512 to split across >= 8 submissions, got {submits}"
    );
    let cpu_px = cpu_2x_rgba(&dl, tgt, &assets);
    assert_eq!(gpu_px, cpu_px, "strip-split redrawn glass GPU != CPU");
}

#[test]
fn noise_2048_layer_splits_into_bounded_submissions_for_real_sine_work() {
    let Some(mut rig) =
        Rig::new("noise_2048_layer_splits_into_bounded_submissions_for_real_sine_work")
    else {
        return;
    };
    rig.budget = RequestMemoryBudget::new(256 * MIB);
    let size = [2048, 2048];
    let tgt = target(size, 1.0);
    let budget = RequestMemoryBudget::new(64 * MIB);
    let mut b = DisplayListBuilder::new(
        [0.0, 0.0, size[0] as f32, size[1] as f32],
        Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        budget,
    )
    .unwrap();
    let panel = rect(&mut b, [0.0, 0.0, size[0] as f32, size[1] as f32]);
    b.push_cmd(PaintCmd::PushIsolatedLayer {
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        layer_blur_radius: None,
        bg_blurs: Vec::new(),
        bounds_hint: None,
    })
    .unwrap();
    b.push_cmd(fill_rgb(panel, ColorRgba::new(0.2, 0.4, 0.7, 1.0)))
        .unwrap();
    b.push_cmd(PaintCmd::ApplyNoise {
        spec: NoiseSpec {
            kind: NoiseKind::Monotone,
            transform: Transform2D::identity(),
            node_size: [size[0] as f32, size[1] as f32],
            noise_size: [8.0, 8.0],
            density: 0.5,
            color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
            secondary_color: ColorRgba::new(1.0, 0.0, 0.0, 1.0),
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            seed: 0,
        },
    })
    .unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    let dl = b.finish();

    let _ = rig.ctx.submissions().take_max_texels();
    let before = rig.ctx.submissions().submitted();
    let mut diags = Vec::new();
    let (gpu_px, _) =
        render_display_list_to_rgba_blocking(rig.resources(), &dl, tgt, &mut diags).unwrap();
    let submits = rig.ctx.submissions().submitted() - before;
    let max_texels = rig.ctx.submissions().take_max_texels();
    assert_eq!(gpu_px.len(), (size[0] * size[1] * 4) as usize);
    assert!(
        max_texels <= MAX_SUBMIT_TEXEL_OPS,
        "2048x2048 noise exceeded MAX_SUBMIT_TEXEL_OPS: {max_texels} > {MAX_SUBMIT_TEXEL_OPS}"
    );
    // 2048x2048 at 2x SS (4096x4096, 67.1M MSAA samples) * 84 sines * 2 ops/sine = 11.3B ops >= 50 submits.
    assert!(
        submits >= 50,
        "2048x2048 monotone noise must split for real portable-sine work (>= 50 submits), got {submits}"
    );
}
