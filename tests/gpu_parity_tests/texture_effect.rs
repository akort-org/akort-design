//! GPU = CPU straight-byte parity, slicing, and rule identities for Figma TEXTURE (GRAIN) effects.

use std::collections::BTreeMap;

use akort_design::ir::{
    BlendMode, BlurLook, ColorRgba, Effect, EffectKind, FigmaRounding, GradientStop, NodeKind,
    Paint, PaintKind, PropertyValue, RgbaImage, Transform2D, UnknownEffectRaw,
};
use akort_design::limits::{RequestMemoryBudget, ReservationHandle};
use akort_design::raster::RenderBackend;
use akort_design::raster::display_list::{
    DisplayList, DisplayListBuilder, PaintCmd, PathData, PathFillRule, ResolvedPaint, TextureSpec,
};
use akort_design::raster::exact::noise_field::with_noise_and_texture_enabled;
use akort_design::raster::gpu::ForcedSlices;
use akort_design::raster::gpu::device::{GpuContext, TexturePool};
use akort_design::raster::gpu::images::GpuImageCache;
use akort_design::raster::gpu::pipelines::GpuPipelines;
use akort_design::raster::gpu::replay::{
    GpuReplayResources, GpuReplayTarget, render_display_list_to_rgba_blocking,
};

use super::{
    Scene, TestAssets, assert_parity, assert_same_bytes, filled, node, require_gpu_or_skip,
};

fn prop_point(x: f32, y: f32) -> PropertyValue {
    let mut m = BTreeMap::new();
    m.insert("x".to_owned(), PropertyValue::Float(f64::from(x)));
    m.insert("y".to_owned(), PropertyValue::Float(f64::from(y)));
    PropertyValue::Object(m)
}

fn prop_color(c: ColorRgba) -> PropertyValue {
    let mut m = BTreeMap::new();
    m.insert("r".to_owned(), PropertyValue::Float(f64::from(c.r)));
    m.insert("g".to_owned(), PropertyValue::Float(f64::from(c.g)));
    m.insert("b".to_owned(), PropertyValue::Float(f64::from(c.b)));
    m.insert("a".to_owned(), PropertyValue::Float(f64::from(c.a)));
    PropertyValue::Object(m)
}

fn texture_effect(size: [f32; 2], radius: f32, clip_to_shape: bool) -> Effect {
    let mut fields = BTreeMap::new();
    fields.insert("noiseSize".to_owned(), prop_point(size[0], size[1]));
    fields.insert("radius".to_owned(), PropertyValue::Float(f64::from(radius)));
    fields.insert("clipToShape".to_owned(), PropertyValue::Bool(clip_to_shape));
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::Exotic {
            kind: "GRAIN".to_owned(),
            raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(fields)),
        },
        color_token: None,
    }
}

fn noise_mono(size: [f32; 2], density: f32, color: ColorRgba) -> Effect {
    let mut fields = BTreeMap::new();
    fields.insert(
        "noiseType".to_owned(),
        PropertyValue::String("MONOTONE".to_owned()),
    );
    fields.insert("noiseSize".to_owned(), prop_point(size[0], size[1]));
    fields.insert(
        "density".to_owned(),
        PropertyValue::Float(f64::from(density)),
    );
    fields.insert("color".to_owned(), prop_color(color));
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::Exotic {
            kind: "NOISE".to_owned(),
            raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(fields)),
        },
        color_token: None,
    }
}

fn ramp_fill() -> Paint {
    let stop = |position, r, g, b| GradientStop {
        position,
        color: ColorRgba::new(r, g, b, 1.0),
        token_ref: None,
    };
    Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::GradientLinear {
            stops: vec![stop(0.0, 0.0, 0.2, 0.8), stop(1.0, 1.0, 0.9, 0.1)],
            transform: Transform2D::identity(),
            interpolation: Default::default(),
        },
    }
}

fn crop_rect(rgba: &[u8], img_w: u32, x0: u32, y0: u32, w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in y0..y0 + h {
        let start = ((y * img_w + x0) * 4) as usize;
        out.extend_from_slice(&rgba[start..start + (w * 4) as usize]);
    }
    out
}

#[test]
fn texture_clip_and_free_match_cpu_gpu_at_1x_to_4x() {
    if !require_gpu_or_skip("texture_clip_and_free_match_cpu_gpu_at_1x_to_4x") {
        return;
    }
    with_noise_and_texture_enabled(true, || {
        for clip in [false, true] {
            for scale in [1.0, 2.0, 3.0, 4.0] {
                let mut rect = node("t", NodeKind::Rectangle, [12.0, 12.0, 32.0, 32.0]);
                rect.fills = vec![ramp_fill()];
                rect.effects.push(texture_effect([4.0, 2.0], 6.0, clip));
                let mut scene = Scene::board(56.0, 56.0, vec![rect]);
                scene.scale = scale;
                let tag = if clip { "clip" } else { "free" };
                assert_parity(&format!("texture-{tag}-{scale}x"), &scene);
            }
        }
    });
}

#[test]
fn texture_slices_equal_whole_for_clip_and_free() {
    if !require_gpu_or_skip("texture_slices_equal_whole_for_clip_and_free") {
        return;
    }
    let budget = RequestMemoryBudget::default();
    let render_dl = |dl: &DisplayList, forced: Option<ForcedSlices>| -> RgbaImage {
        let mut ctx = GpuContext::new_headless_blocking().unwrap();
        ctx.forced_slices = forced;
        let mut pipes = GpuPipelines::new(&ctx.device);
        let mut pool = TexturePool::new(&ctx);
        let mut images = GpuImageCache::new(&ctx);
        let assets = TestAssets::default();
        let mut diags = Vec::new();
        let target = GpuReplayTarget {
            viewport_ts: Transform2D {
                m00: 2.0,
                m11: 2.0,
                ..Transform2D::identity()
            },
            eff_scale: 2.0,
            target_size: [160, 160],
            background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            rounding: FigmaRounding::Export,
            look: BlurLook::DEFAULT,
        };
        let (pixels, res) = render_display_list_to_rgba_blocking(
            GpuReplayResources {
                ctx: &ctx,
                pipes: &mut pipes,
                pool: &mut pool,
                images: &mut images,
                assets: &assets,
                budget: &budget,
            },
            dl,
            target,
            &mut diags,
        )
        .unwrap();
        RgbaImage {
            width: 160,
            height: 160,
            pixels,
            budget_guard: ReservationHandle::from_reservation(res),
        }
    };

    for clip in [false, true] {
        let mut b = DisplayListBuilder::new(
            [0.0, 0.0, 80.0, 80.0],
            Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            budget.clone(),
        )
        .unwrap();
        let left = tiny_skia::PathBuilder::from_rect(
            tiny_skia::Rect::from_xywh(0.0, 0.0, 24.0, 48.0).unwrap(),
        );
        let right = tiny_skia::PathBuilder::from_rect(
            tiny_skia::Rect::from_xywh(24.0, 0.0, 24.0, 48.0).unwrap(),
        );
        let p_left = b.push_path(PathData::from_tiny_skia_path(&left)).unwrap();
        let p_right = b.push_path(PathData::from_tiny_skia_path(&right)).unwrap();
        let ts = Transform2D {
            m02: 16.0,
            m12: 16.0,
            ..Transform2D::identity()
        };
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
                transform: ts,
                node_size: [48.0, 48.0],
                noise_size: [4.0, 4.0],
                radius: 8.0,
                clip_to_shape: clip,
                seed: 0,
            },
        )
        .unwrap();
        b.push_cmd(PaintCmd::FillPath {
            path: p_left,
            fill_rule: PathFillRule::NonZero,
            transform: ts,
            node_size: [48.0, 48.0],
            paint: ResolvedPaint::Solid(ColorRgba::new(0.0, 0.0, 0.0, 1.0)),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
        b.push_cmd(PaintCmd::FillPath {
            path: p_right,
            fill_rule: PathFillRule::NonZero,
            transform: ts,
            node_size: [48.0, 48.0],
            paint: ResolvedPaint::Solid(ColorRgba::new(0.2, 0.5, 0.9, 1.0)),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
        b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
        let dl = b.finish();

        let whole = render_dl(&dl, None);
        let sliced = render_dl(&dl, Some(ForcedSlices::Grid([2, 2])));
        let tag = if clip { "clip" } else { "free" };
        assert_same_bytes(&format!("texture-{tag}-2x-slice-vs-whole"), &sliced, &whole);
    }
}

#[test]
fn texture_hash_independent_rule_identities_hold() {
    if !require_gpu_or_skip("texture_hash_independent_rule_identities_hold") {
        return;
    }
    with_noise_and_texture_enabled(true, || {
        // 1. tv-twin == tv-base (node-center anchoring invariant under translation; solid fill avoids screen-space gradient dither).
        let mk_tv = |id, x, y| {
            let mut n = filled(
                id,
                NodeKind::Rectangle,
                [x, y, 48.0, 48.0],
                [0.1, 0.3, 0.7, 1.0],
            );
            n.effects.push(texture_effect([8.0, 8.0], 8.0, false));
            n
        };
        let scene = Scene::board(
            200.0,
            96.0,
            vec![mk_tv("base", 16.0, 16.0), mk_tv("twin", 120.0, 28.0)],
        );
        let (gpu, _) = assert_parity("texture-twin", &scene);
        let c_base = crop_rect(&gpu.image.pixels, gpu.image.width, 6, 6, 68, 68);
        let c_twin = crop_rect(&gpu.image.pixels, gpu.image.width, 110, 18, 68, 68);
        assert_eq!(c_base, c_twin, "tv-twin must equal tv-base byte-for-byte");

        // 2. tx3-radius0 == tx3-control (radius 0 = identity).
        let mut ctrl = node("ctrl", NodeKind::Rectangle, [12.0, 12.0, 48.0, 48.0]);
        ctrl.fills = vec![ramp_fill()];
        let mut r0 = ctrl.clone();
        r0.effects.push(texture_effect([4.0, 4.0], 0.0, false));
        let g_ctrl = Scene::board(72.0, 72.0, vec![ctrl]).render(RenderBackend::Gpu);
        let g_r0 = Scene::board(72.0, 72.0, vec![r0]).render(RenderBackend::Gpu);
        assert_same_bytes("tx3-radius0-eq-control", &g_r0.image, &g_ctrl.image);

        // 3. clipToShape = true: zero pixels outside shape, interior core matches free, solid interior holds.
        let mut solid_clip = filled(
            "sc",
            NodeKind::Rectangle,
            [16.0, 16.0, 48.0, 48.0],
            [0.0, 0.0, 0.0, 1.0],
        );
        solid_clip
            .effects
            .push(texture_effect([4.0, 4.0], 8.0, true));
        let (g_sc, _) = assert_parity("te-clip-solid", &Scene::board(80.0, 80.0, vec![solid_clip]));
        for y in 0..80_u32 {
            for x in 0..80_u32 {
                let off = ((y * 80 + x) * 4) as usize;
                let px = &g_sc.image.pixels[off..off + 4];
                if !(16..64).contains(&x) || !(16..64).contains(&y) {
                    assert_eq!(px, [255, 255, 255, 255], "clip leaked outside at ({x},{y})");
                } else if (17..63).contains(&x) && (17..63).contains(&y) {
                    assert_eq!(px, [0, 0, 0, 255], "clip interior broke at ({x},{y})");
                }
            }
        }

        // 4. Ramp clipToShape = true core == free core (> 10u from border).
        let mut r_free = node("rf", NodeKind::Rectangle, [16.0, 16.0, 64.0, 64.0]);
        r_free.fills = vec![ramp_fill()];
        r_free.effects.push(texture_effect([4.0, 4.0], 6.0, false));
        let mut r_clip = node("rc", NodeKind::Rectangle, [16.0, 16.0, 64.0, 64.0]);
        r_clip.fills = vec![ramp_fill()];
        r_clip.effects.push(texture_effect([4.0, 4.0], 6.0, true));
        let (g_free, _) = assert_parity("tx-ramp-free", &Scene::board(96.0, 96.0, vec![r_free]));
        let (g_clip, _) = assert_parity("tx-ramp-clip", &Scene::board(96.0, 96.0, vec![r_clip]));
        let core_free = crop_rect(&g_free.image.pixels, 96, 26, 26, 44, 44);
        let core_clip = crop_rect(&g_clip.image.pixels, 96, 26, 26, 44, 44);
        assert_eq!(
            core_clip, core_free,
            "clip core must equal free core byte-for-byte"
        );

        // 5. Combined NOISE + TEXTURE + DropShadow + Ellipse.
        let mut ell = filled(
            "ell",
            NodeKind::Ellipse,
            [16.0, 16.0, 48.0, 48.0],
            [0.3, 0.6, 0.9, 1.0],
        );
        ell.effects.push(Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::DropShadow {
                color: ColorRgba::new(0.0, 0.0, 0.0, 0.4),
                offset_x: 3.0,
                offset_y: 3.0,
                radius: 4.0,
                spread: 0.0,
                show_shadow_behind_node: true,
            },
            color_token: None,
        });
        ell.effects.push(noise_mono(
            [4.0, 4.0],
            0.4,
            ColorRgba::new(1.0, 0.2, 0.1, 1.0),
        ));
        ell.effects.push(texture_effect([4.0, 4.0], 6.0, false));
        assert_parity(
            "texture-noise-shadow-ellipse",
            &Scene::board(80.0, 80.0, vec![ell]),
        );
    });
}

#[test]
fn texture_negative_scene_coords_moved_onto_canvas_renders_and_matches() {
    if !require_gpu_or_skip("texture_negative_scene_coords_moved_onto_canvas_renders_and_matches") {
        return;
    }
    // 1. Direct DisplayList: textured source at [-40, -40, -10, -10] moved onto canvas by viewport_ts (+60, +60).
    let budget = RequestMemoryBudget::default();
    let mut b = DisplayListBuilder::new(
        [-60.0, -60.0, 80.0, 80.0],
        Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        budget.clone(),
    )
    .unwrap();
    let rect_path = tiny_skia::PathBuilder::from_rect(
        tiny_skia::Rect::from_xywh(0.0, 0.0, 30.0, 30.0).unwrap(),
    );
    let pid = b
        .push_path(PathData::from_tiny_skia_path(&rect_path))
        .unwrap();
    let ts = Transform2D {
        m02: -40.0,
        m12: -40.0,
        ..Transform2D::identity()
    };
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
            transform: ts,
            node_size: [30.0, 30.0],
            noise_size: [4.0, 4.0],
            radius: 4.0,
            clip_to_shape: false,
            seed: 0,
        },
    )
    .unwrap();
    b.push_cmd(PaintCmd::FillPath {
        path: pid,
        fill_rule: PathFillRule::NonZero,
        transform: ts,
        node_size: [30.0, 30.0],
        paint: ResolvedPaint::Solid(ColorRgba::new(0.9, 0.1, 0.2, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    let dl = b.finish();

    let viewport_ts = Transform2D {
        m02: 60.0,
        m12: 60.0,
        ..Transform2D::identity()
    };
    let ctx = GpuContext::new_headless_blocking().unwrap();
    let mut pipes = GpuPipelines::new(&ctx.device);
    let mut pool = TexturePool::new(&ctx);
    let mut images = GpuImageCache::new(&ctx);
    let assets = TestAssets::default();
    let mut gpu_diags = Vec::new();
    let target = GpuReplayTarget {
        viewport_ts,
        eff_scale: 1.0,
        target_size: [80, 80],
        background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        rounding: FigmaRounding::Export,
        look: BlurLook::DEFAULT,
    };
    let (gpu_px, gpu_res) = render_display_list_to_rgba_blocking(
        GpuReplayResources {
            ctx: &ctx,
            pipes: &mut pipes,
            pool: &mut pool,
            images: &mut images,
            assets: &assets,
            budget: &budget,
        },
        &dl,
        target,
        &mut gpu_diags,
    )
    .unwrap();
    let gpu_img = RgbaImage {
        width: 80,
        height: 80,
        pixels: gpu_px,
        budget_guard: ReservationHandle::from_reservation(gpu_res),
    };
    let non_white_gpu = gpu_img
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| **px != [255, 255, 255, 255])
        .count();
    assert!(
        non_white_gpu > 500,
        "GPU drew blank ({non_white_gpu} non-white px) for negative-coord texture source"
    );

    // 2. Real Scene: clipped artboard [0,0,80,80] with textured child at [-45,-45,40,40] spilling inside.
    with_noise_and_texture_enabled(true, || {
        let mut rect = filled(
            "neg",
            NodeKind::Rectangle,
            [-45.0, -45.0, 40.0, 40.0],
            [0.9, 0.1, 0.2, 1.0],
        );
        rect.effects.push(texture_effect([4.0, 4.0], 12.0, false));
        let scene = Scene::board(80.0, 80.0, vec![rect]);
        let (gpu, _cpu) = assert_parity("texture-negative-spill", &scene);
        let spilled = gpu
            .image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| **px != [255, 255, 255, 255])
            .count();
        assert!(
            spilled > 10,
            "expected off-canvas negative-coord texture to spill into [0..80]^2, got {spilled} px"
        );
    });

    // 3. Refused canvas mapping (noise_size = [0, 0] injected directly into DisplayList) emits diagnostic on GPU.
    let mut b2 = DisplayListBuilder::new(
        [0.0, 0.0, 40.0, 40.0],
        Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        budget.clone(),
    )
    .unwrap();
    let p2 = b2
        .push_path(PathData::from_tiny_skia_path(&rect_path))
        .unwrap();
    let push2 = b2
        .push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: None,
            bg_blurs: Vec::new(),
            bounds_hint: None,
        })
        .unwrap();
    b2.mark_texture_layer(
        push2,
        TextureSpec {
            transform: Transform2D::identity(),
            node_size: [30.0, 30.0],
            noise_size: [0.0, 0.0],
            radius: 4.0,
            clip_to_shape: false,
            seed: 0,
        },
    )
    .unwrap();
    b2.push_cmd(PaintCmd::FillPath {
        path: p2,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        node_size: [30.0, 30.0],
        paint: ResolvedPaint::Solid(ColorRgba::new(0.2, 0.5, 0.9, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    b2.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    let dl2 = b2.finish();
    let mut refused_diags = Vec::new();
    let _ = render_display_list_to_rgba_blocking(
        GpuReplayResources {
            ctx: &ctx,
            pipes: &mut pipes,
            pool: &mut pool,
            images: &mut images,
            assets: &assets,
            budget: &budget,
        },
        &dl2,
        GpuReplayTarget {
            viewport_ts: Transform2D::identity(),
            eff_scale: 1.0,
            target_size: [40, 40],
            background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            rounding: FigmaRounding::Export,
            look: BlurLook::DEFAULT,
        },
        &mut refused_diags,
    )
    .unwrap();
    assert!(
        refused_diags.iter().any(|d| d.code == "NoiseEffectClamped"),
        "expected NoiseEffectClamped diagnostic when GPU canvas mapping refused, got {refused_diags:?}"
    );
}

#[test]
fn texture_scaled_stacked_unclipped_matches_padded_board_and_reports_ancestor_shadow() {
    if !require_gpu_or_skip(
        "texture_scaled_stacked_unclipped_matches_padded_board_and_reports_ancestor_shadow",
    ) {
        return;
    }
    with_noise_and_texture_enabled(true, || {
        // Two stacked unclipped textures (radius 6.25 each -> sum 12.5, reach 1.24*12.5 = 15.5) under scale(4, 2)
        // give exact integer crop reach (62, 31) so standalone export matches the padded board crop byte-for-byte.
        let mk_scaled_rect = |x: f32, y: f32| {
            let mut r = filled(
                "scaled_tex",
                NodeKind::Rectangle,
                [0.0, 0.0, 20.0, 20.0],
                [0.1, 0.2, 0.85, 1.0],
            );
            r.transform = Transform2D {
                m00: 4.0,
                m11: 2.0,
                m02: x,
                m12: y,
                ..Transform2D::identity()
            };
            r.effects.push(texture_effect([4.0, 4.0], 6.25, false));
            r.effects.push(texture_effect([4.0, 4.0], 6.25, false));
            r
        };

        // 1. Standalone export vs padded board: exact byte-for-byte crop equality and zero clipped pixels.
        let standalone_rect = mk_scaled_rect(0.0, 0.0);
        let standalone_id = standalone_rect.id.clone();
        let mut solo_scene = Scene::board(240.0, 200.0, vec![standalone_rect]);
        solo_scene.root = standalone_id;
        let (solo_gpu, _solo_cpu) = assert_parity("texture-scaled-stacked-solo", &solo_scene);
        assert_eq!(
            (solo_gpu.image.width, solo_gpu.image.height),
            (20 * 4 + 2 * 62, 20 * 2 + 2 * 31),
            "expected standalone crop 204x102"
        );

        let board_rect = mk_scaled_rect(80.0, 50.0);
        let board_scene = Scene::board(240.0, 140.0, vec![board_rect]);
        let (board_gpu, _board_cpu) = assert_parity("texture-scaled-stacked-board", &board_scene);

        let board_crop = crop_rect(
            &board_gpu.image.pixels,
            board_gpu.image.width,
            80 - 62,
            50 - 31,
            solo_gpu.image.width,
            solo_gpu.image.height,
        );
        assert_eq!(
            solo_gpu.image.pixels, board_crop,
            "standalone scaled stacked texture export must match padded board crop byte-for-byte"
        );

        // 2. Ancestor DropShadow over a textured child must report the undisplaced-outline approximation diagnostic.
        let mut child = filled(
            "child",
            NodeKind::Rectangle,
            [16.0, 16.0, 32.0, 32.0],
            [0.2, 0.4, 0.8, 1.0],
        );
        child.effects.push(texture_effect([4.0, 4.0], 6.0, false));
        let mut parent = node("parent", NodeKind::Frame, [8.0, 8.0, 64.0, 64.0]);
        parent.children = vec![child.id.clone()];
        parent.effects.push(Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::DropShadow {
                color: ColorRgba::new(0.0, 0.0, 0.0, 0.5),
                offset_x: 4.0,
                offset_y: 4.0,
                radius: 4.0,
                spread: 0.0,
                show_shadow_behind_node: true,
            },
            color_token: None,
        });
        let mut sh_scene = Scene::board(96.0, 96.0, vec![parent]);
        sh_scene.doc.nodes.insert(child.id.clone(), child);
        let sh_out = sh_scene.render(RenderBackend::Gpu);
        assert!(
            sh_out
                .diagnostics
                .iter()
                .any(|d| d.message.contains("textured layer")),
            "expected ancestor shadow approximation diagnostic for textured child, got {:?}",
            sh_out.diagnostics
        );
    });
}

#[test]
fn texture_stacked_clipped_is_linear_and_bounded() {
    if !require_gpu_or_skip("texture_stacked_clipped_is_linear_and_bounded") {
        return;
    }
    with_noise_and_texture_enabled(true, || {
        // 8 stacked clipped textures on a tiny rect: 4^8 = 65,536 replays if uncached, 8 replays when O(n).
        let mut rect = filled(
            "stacked8",
            NodeKind::Rectangle,
            [8.0, 8.0, 16.0, 16.0],
            [0.2, 0.5, 0.8, 1.0],
        );
        for i in 0..8 {
            rect.effects
                .push(texture_effect([3.0 + (i as f32) * 0.25, 4.0], 4.0, true));
        }
        let scene = Scene::board(32.0, 32.0, vec![rect]);
        let start = std::time::Instant::now();
        let (_gpu, _cpu) = assert_parity("texture-stacked-8-clipped", &scene);
        assert!(
            start.elapsed() < std::time::Duration::from_secs(5),
            "8 stacked clipped textures took {:?} (expected linear time < 5s)",
            start.elapsed()
        );

        // >16 stacked textures on one node are capped with a NoiseEffectClamped diagnostic and still match CPU==GPU.
        let mut many = filled(
            "stacked20",
            NodeKind::Rectangle,
            [8.0, 8.0, 16.0, 16.0],
            [0.8, 0.3, 0.2, 1.0],
        );
        for _ in 0..20 {
            many.effects.push(texture_effect([4.0, 4.0], 3.0, true));
        }
        let scene_many = Scene::board(32.0, 32.0, vec![many]);
        let (gpu_many, cpu_many) = assert_parity("texture-stacked-20-capped", &scene_many);
        assert!(
            gpu_many
                .diagnostics
                .iter()
                .any(|d| d.code == "NoiseEffectClamped"),
            "expected NoiseEffectClamped when stacking >16 textures, got {:?}",
            gpu_many.diagnostics
        );
        assert!(
            cpu_many
                .diagnostics
                .iter()
                .any(|d| d.code == "NoiseEffectClamped"),
            "expected NoiseEffectClamped on CPU when stacking >16 textures, got {:?}",
            cpu_many.diagnostics
        );
    });
}
