use super::*;
use crate::ir::{BlendMode, ColorRgba, Transform2D};
use crate::limits::RequestMemoryBudget;
use crate::raster::cpu::CpuReplayParams;
use crate::raster::display_list::{
    DisplayListBuilder, PaintCmd, PathData, PathFillRule, ResolvedPaint,
};
use crate::traits::AssetLookup;

struct EmptyAssets;
impl AssetLookup for EmptyAssets {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

fn build_stacked_clipped(side: u32, depth: usize, budget: &RequestMemoryBudget) -> DisplayList {
    let f = side as f32;
    let mut b = DisplayListBuilder::new([0.0, 0.0, f, f], None, budget.clone()).unwrap();
    let rect =
        tiny_skia::PathBuilder::from_rect(tiny_skia::Rect::from_xywh(0.0, 0.0, f, f).unwrap());
    let pid = b.push_path(PathData::from_tiny_skia_path(&rect)).unwrap();
    for _ in 0..depth {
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
                node_size: [f, f],
                noise_size: [8.0, 8.0],
                radius: 2.0,
                clip_to_shape: true,
                seed: 0,
            },
        )
        .unwrap();
    }
    b.push_cmd(PaintCmd::FillPath {
        path: pid,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        node_size: [f, f],
        paint: ResolvedPaint::Solid(ColorRgba::new(0.2, 0.5, 0.8, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    for _ in 0..depth {
        b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    }
    b.finish()
}

#[test]
fn aligned_texture_source_box_reads_ltrb_and_avoids_i64_overflow() {
    let vp = Transform2D {
        m02: 60.0,
        m12: 60.0,
        ..Transform2D::identity()
    };
    let (origin, size) = aligned_texture_source_box(
        [0, 0],
        [80, 80],
        [8, 8],
        2,
        vp,
        None,
        Some([-40.0, -40.0, -10.0, -10.0]),
    );
    assert_eq!(origin, [16, 16]);
    assert_eq!(size, [38, 38]);

    // Positive coords [50, 50, 70, 70] must be 20x20 (+ pad), not 70x70.
    let (pos_origin, pos_size) = aligned_texture_source_box(
        [0, 0],
        [200, 200],
        [8, 8],
        1,
        Transform2D::identity(),
        None,
        Some([50.0, 50.0, 70.0, 70.0]),
    );
    assert_eq!(pos_origin, [46, 46]);
    assert_eq!(pos_size, [28, 28]);

    // Extreme coordinates must not overflow i64 padding.
    let (_, huge_size) = aligned_texture_source_box(
        [i32::MIN, i32::MIN],
        [16, 16],
        [100, 100],
        2,
        Transform2D::identity(),
        None,
        Some([-1.0e30, -1.0e30, 1.0e30, 1.0e30]),
    );
    assert!(huge_size[0] > 0 && huge_size[1] > 0);
}

#[test]
fn stacked_clipped_textures_count_linear_misses_and_cap_depth() {
    let budget8 = RequestMemoryBudget::new(32 * 1024 * 1024);
    let dl8 = build_stacked_clipped(24, 8, &budget8);
    let mut backend = CpuTinySkiaBackend::new(&EmptyAssets, budget8);
    backend.supersample = 2;
    let mut diags = Vec::new();
    let mut memo = TextureSourceMemo::new(&dl8);
    for pass in 0..PASS_COUNT {
        let mut target = Pixmap::new(48, 48).unwrap();
        let params = CpuReplayParams {
            viewport_ts: tiny_skia::Transform::from_scale(2.0, 2.0),
            eff_scale: 2.0,
            passes: Passes::One(pass),
            band_cull_active: false,
            band_cull_pad_px: 0.0,
        };
        backend
            .replay_into_pixmap_with_memo(&dl8, &mut target, params, &mut diags, &mut memo)
            .unwrap();
    }
    assert_eq!(
        memo.misses(),
        8,
        "expected exactly 8 O(n) source renders across 4 passes, got {}",
        memo.misses()
    );

    // >MAX_TEXTURE_STACK_DEPTH raw DisplayList returns LimitExceeded cleanly.
    let budget17 = RequestMemoryBudget::new(32 * 1024 * 1024);
    let dl17 = build_stacked_clipped(24, MAX_TEXTURE_STACK_DEPTH + 1, &budget17);
    let mut backend17 = CpuTinySkiaBackend::new(&EmptyAssets, budget17);
    backend17.supersample = 1;
    let mut target17 = Pixmap::new(24, 24).unwrap();
    let err = backend17
        .replay_into_pixmap(
            &dl17,
            &mut target17,
            CpuReplayParams {
                viewport_ts: tiny_skia::Transform::identity(),
                eff_scale: 1.0,
                passes: Passes::One(0),
                band_cull_active: false,
                band_cull_pad_px: 0.0,
            },
            &mut diags,
        )
        .unwrap_err();
    assert!(
        matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_TEXTURE_STACK_DEPTH",
                ..
            }
        ),
        "expected MAX_TEXTURE_STACK_DEPTH error, got {err:?}"
    );
}

#[test]
fn four_stacked_sources_above_8mib_count_four_renders() {
    // 1100x1100 clipped texture at ss=1 -> src ~1108x1108 -> export 4.9 MiB + 4x alpha 4.9 MiB = 9.8 MiB (> 8 MiB).
    let budget = RequestMemoryBudget::new(256 * 1024 * 1024);
    let dl = build_stacked_clipped(1100, 4, &budget);
    let mut backend = CpuTinySkiaBackend::new(&EmptyAssets, budget.clone());
    backend.supersample = 1;
    let mut target = Pixmap::new(1100, 1100).unwrap();
    let mut diags = Vec::new();
    let mut memo = TextureSourceMemo::new(&dl);
    backend
        .replay_into_pixmap_with_memo(
            &dl,
            &mut target,
            CpuReplayParams {
                viewport_ts: tiny_skia::Transform::identity(),
                eff_scale: 1.0,
                passes: Passes::One(0),
                band_cull_active: false,
                band_cull_pad_px: 0.0,
            },
            &mut diags,
            &mut memo,
        )
        .unwrap();
    assert_eq!(
        memo.misses(),
        4,
        "4 stacked >8 MiB textures must render 4 sources, got {}",
        memo.misses()
    );
    drop(memo);
    drop(dl);
    assert_eq!(budget.current_bytes(), 0);

    // When the memo entry does not fit in the request budget, fail cleanly with LimitExceeded (never silent 4^n).
    let tight = RequestMemoryBudget::new(24 * 1024 * 1024);
    let dl_tight = build_stacked_clipped(1100, 4, &tight);
    let mut backend_tight = CpuTinySkiaBackend::new(&EmptyAssets, tight.clone());
    backend_tight.supersample = 1;
    let mut target_tight = Pixmap::new(1100, 1100).unwrap();
    let err = backend_tight
        .replay_into_pixmap(
            &dl_tight,
            &mut target_tight,
            CpuReplayParams {
                viewport_ts: tiny_skia::Transform::identity(),
                eff_scale: 1.0,
                passes: Passes::One(0),
                band_cull_active: false,
                band_cull_pad_px: 0.0,
            },
            &mut diags,
        )
        .unwrap_err();
    assert!(
        matches!(err, DesignError::LimitExceeded { .. }),
        "expected LimitExceeded when >8 MiB stacked sources exceed budget, got {err:?}"
    );
    drop(dl_tight);
    assert_eq!(tight.current_bytes(), 0);
}

#[test]
fn two_backdrop_redraws_same_region_different_colors_give_different_pixels() {
    let make_backdrop = |color: ColorRgba, budget: &RequestMemoryBudget| {
        let mut b = DisplayListBuilder::new([0.0, 0.0, 24.0, 24.0], None, budget.clone()).unwrap();
        let rect = tiny_skia::PathBuilder::from_rect(
            tiny_skia::Rect::from_xywh(4.0, 4.0, 16.0, 16.0).unwrap(),
        );
        let pid = b.push_path(PathData::from_tiny_skia_path(&rect)).unwrap();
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
                node_size: [16.0, 16.0],
                noise_size: [4.0, 4.0],
                radius: 4.0,
                clip_to_shape: true,
                seed: 0,
            },
        )
        .unwrap();
        b.push_cmd(PaintCmd::FillPath {
            path: pid,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            node_size: [16.0, 16.0],
            paint: ResolvedPaint::Solid(color),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
        b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
        b.finish()
    };

    let budget = RequestMemoryBudget::new(32 * 1024 * 1024);
    let mut backend = CpuTinySkiaBackend::new(&EmptyAssets, budget.clone());
    backend.supersample = 1;
    backend.eff_scale = 1.0;
    backend.passes = Passes::One(0);

    let mut red_out = Pixmap::new(24, 24).unwrap();
    let mut dl = make_backdrop(ColorRgba::new(1.0, 0.0, 0.0, 1.0), &budget);
    let view_red = ReplayView::new(tiny_skia::Transform::identity(), &dl);
    backend
        .replay_in_box(&dl, None, &mut red_out, view_red)
        .unwrap();

    // Reuse the exact same commands buffer address with a different color (simulating allocator address reuse).
    for cmd in &mut dl.commands {
        if let PaintCmd::FillPath { paint, .. } = cmd {
            *paint = ResolvedPaint::Solid(ColorRgba::new(0.0, 0.0, 1.0, 1.0));
        }
    }
    let mut blue_out = Pixmap::new(24, 24).unwrap();
    let view_blue = ReplayView::new(tiny_skia::Transform::identity(), &dl);
    backend
        .replay_in_box(&dl, None, &mut blue_out, view_blue)
        .unwrap();

    let center = (12 * 24 + 12) * 4;
    assert_eq!(&red_out.data()[center..center + 4], &[255, 0, 0, 255]);
    assert_eq!(&blue_out.data()[center..center + 4], &[0, 0, 255, 255]);
}

#[test]
fn texture_memo_reserves_entry_before_peak_allocation() {
    // 1100x1100 clipped texture at ss=1: 4 source passes (~19.7 MiB) + export/alpha (~9.8 MiB) > 24 MiB peak.
    let budget = RequestMemoryBudget::new(24 * 1024 * 1024);
    let dl = build_stacked_clipped(1100, 1, &budget);
    let mut backend = CpuTinySkiaBackend::new(&EmptyAssets, budget.clone());
    backend.supersample = 1;
    let mut target = Pixmap::new(1100, 1100).unwrap();
    let mut diags = Vec::new();
    let err = backend
        .replay_into_pixmap(
            &dl,
            &mut target,
            CpuReplayParams {
                viewport_ts: tiny_skia::Transform::identity(),
                eff_scale: 1.0,
                passes: Passes::One(0),
                band_cull_active: false,
                band_cull_pad_px: 0.0,
            },
            &mut diags,
        )
        .unwrap_err();
    assert!(
        matches!(err, DesignError::LimitExceeded { .. }),
        "expected LimitExceeded before peak exceeds 24 MiB budget, got {err:?}"
    );
    drop(dl);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn cpu_single_band_matches_multi_band_for_noise_and_texture() {
    use crate::ir::{AkDesignDocument, BlurKernel, NodeId, NodeKind, NodeRecord, ResolvedView};
    use crate::raster::display_list::NoiseSpec;
    use crate::raster::exact::noise_field::NoiseKind;
    use crate::raster::supersample::plan_banded_supersample;

    // Confirm a 160x160 board uses genuine multi-band 2x supersampling at both 1x and 3x.
    let mut doc = AkDesignDocument::default();
    let mut board = NodeRecord {
        id: NodeId::new("b"),
        kind: NodeKind::Frame,
        width: 160.0,
        height: 160.0,
        ..NodeRecord::default()
    };
    board.is_artboard = true;
    doc.nodes.insert(board.id.clone(), board);
    let budget = RequestMemoryBudget::default();
    for (side, scale) in [(160_u32, 1.0_f32), (480_u32, 3.0_f32)] {
        let plan = plan_banded_supersample(
            &doc,
            &ResolvedView::default(),
            None,
            &budget,
            side,
            side,
            (scale, BlurKernel::default()),
        );
        assert!(
            plan.is_multi_band(),
            "expected multi-band plan for {side}x{side} @ {scale}x, got {plan:?}"
        );
    }

    // Compare CPU single-band replay against 3-band culled replay byte-for-byte on NOISE + TEXTURE.
    let mut b = DisplayListBuilder::new(
        [0.0, 0.0, 96.0, 96.0],
        Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        budget.clone(),
    )
    .unwrap();
    let r = tiny_skia::PathBuilder::from_rect(
        tiny_skia::Rect::from_xywh(16.0, 16.0, 64.0, 64.0).unwrap(),
    );
    let pid = b.push_tiny_skia_path(&r).unwrap();
    b.push_cmd(PaintCmd::PushIsolatedLayer {
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        layer_blur_radius: None,
        bg_blurs: Vec::new(),
        bounds_hint: None,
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
        TextureSpec {
            transform: Transform2D {
                m02: 16.0,
                m12: 16.0,
                ..Transform2D::identity()
            },
            node_size: [64.0, 64.0],
            noise_size: [6.0, 6.0],
            radius: 4.0,
            clip_to_shape: false,
            seed: 0,
        },
    )
    .unwrap();
    b.push_cmd(PaintCmd::FillPath {
        path: pid,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        node_size: [64.0, 64.0],
        paint: ResolvedPaint::Solid(ColorRgba::new(0.2, 0.5, 0.8, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    b.push_cmd(PaintCmd::ApplyNoise {
        spec: NoiseSpec {
            kind: NoiseKind::Multitone,
            transform: Transform2D {
                m02: 16.0,
                m12: 16.0,
                ..Transform2D::identity()
            },
            node_size: [64.0, 64.0],
            noise_size: [4.0, 4.0],
            density: 0.7,
            color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
            secondary_color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
            opacity: 0.8,
            blend_mode: BlendMode::Normal,
            seed: 0,
        },
    })
    .unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    let dl = b.finish();

    let mut whole = Pixmap::new(96, 96).unwrap();
    let mut backend = CpuTinySkiaBackend::new(&EmptyAssets, budget.clone());
    backend.supersample = 1;
    backend
        .replay_band_into_pixmap(
            &dl,
            &mut whole,
            CpuReplayParams {
                viewport_ts: tiny_skia::Transform::identity(),
                eff_scale: 1.0,
                passes: Passes::One(0),
                band_cull_active: false,
                band_cull_pad_px: 0.0,
            },
            0..96,
            &mut Vec::new(),
        )
        .unwrap();

    let mut banded = vec![0_u8; 96 * 96 * 4];
    let pad = 8_u32;
    for y0 in [0_u32, 32, 64] {
        let pad_top = pad.min(y0);
        let pad_bot = pad.min(96 - (y0 + 32));
        let bh = pad_top + 32 + pad_bot;
        let mut band = Pixmap::new(96, bh).unwrap();
        let shift = -((y0 - pad_top) as f32);
        backend
            .replay_band_into_pixmap(
                &dl,
                &mut band,
                CpuReplayParams {
                    viewport_ts: tiny_skia::Transform::from_translate(0.0, shift),
                    eff_scale: 1.0,
                    passes: Passes::One(0),
                    band_cull_active: true,
                    band_cull_pad_px: pad as f32,
                },
                pad_top..pad_top + 32,
                &mut Vec::new(),
            )
            .unwrap();
        let src_start = (pad_top as usize) * 96 * 4;
        let dst_start = (y0 as usize) * 96 * 4;
        banded[dst_start..dst_start + 32 * 96 * 4]
            .copy_from_slice(&band.data()[src_start..src_start + 32 * 96 * 4]);
    }
    assert_eq!(
        banded,
        whole.data(),
        "CPU multi-band diverged from CPU whole"
    );
}

#[test]
fn texture_samples_at_canvas_resolution_not_export_resolution() {
    // At ss=2, +0.875 canvas texels inside a sharp edge must stay alpha 255 (1x export bilinear blurs to ~239).
    let budget = RequestMemoryBudget::new(32 * 1024 * 1024);
    let mut b = DisplayListBuilder::new([0.0, 0.0, 32.0, 32.0], None, budget.clone()).unwrap();
    let rect = tiny_skia::PathBuilder::from_rect(
        tiny_skia::Rect::from_xywh(8.0, 8.0, 16.0, 16.0).unwrap(),
    );
    let pid = b.push_tiny_skia_path(&rect).unwrap();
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
            transform: Transform2D {
                m02: 8.0,
                m12: 8.0,
                ..Transform2D::identity()
            },
            node_size: [16.0, 16.0],
            noise_size: [8.0, 8.0],
            radius: 1.0e-4,
            clip_to_shape: false,
            seed: 0,
        },
    )
    .unwrap();
    b.push_cmd(PaintCmd::FillPath {
        path: pid,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        node_size: [16.0, 16.0],
        paint: ResolvedPaint::Solid(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    let dl = b.finish();

    let mut backend = CpuTinySkiaBackend::new(&EmptyAssets, budget);
    backend.supersample = 2;
    let mut target = Pixmap::new(64, 64).unwrap();
    let mut diags = Vec::new();
    backend
        .replay_into_pixmap(
            &dl,
            &mut target,
            CpuReplayParams {
                viewport_ts: tiny_skia::Transform::from_scale(2.0, 2.0),
                eff_scale: 2.0,
                passes: Passes::One(1),
                band_cull_active: false,
                band_cull_pad_px: 0.0,
            },
            &mut diags,
        )
        .unwrap();
    // Canvas texel (16, 32) = design (8.0, 16.0); pass 1 sample offset x = 14/16 = +0.875 canvas texels.
    let alpha = target.data()[(32 * 64 + 16) * 4 + 3];
    assert_eq!(
        alpha, 255,
        "expected full alpha 255 at +0.875 canvas texels inside rect (1x export bilinear blurs to ~239), got {alpha}"
    );
}
