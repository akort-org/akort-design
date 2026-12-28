//! GPU = CPU straight-byte parity, slicing, and rule identities for Figma NOISE and TEXTURE (GRAIN) effects.

use std::collections::BTreeMap;

use akort_design::ir::{
    BlendMode, BlurLook, ColorRgba, CornerRadii, Effect, EffectKind, FigmaRounding, NodeKind,
    PropertyValue, RgbaImage, Transform2D, UnknownEffectRaw,
};
use akort_design::limits::{RequestMemoryBudget, ReservationHandle};
use akort_design::raster::RenderBackend;
use akort_design::raster::display_list::{
    DisplayList, DisplayListBuilder, NoiseSpec, PaintCmd, PathData, PathFillRule, ResolvedPaint,
};
use akort_design::raster::exact::noise_field::{NoiseKind, with_noise_and_texture_enabled};
use akort_design::raster::gpu::ForcedSlices;
use akort_design::raster::gpu::device::{GpuContext, TexturePool};
use akort_design::raster::gpu::images::GpuImageCache;
use akort_design::raster::gpu::pipelines::GpuPipelines;
use akort_design::raster::gpu::replay::{
    GpuReplayResources, GpuReplayTarget, render_display_list_to_rgba_blocking,
};

use super::{
    Scene, TestAssets, assert_parity, assert_same_bytes, filled, require_gpu_or_skip, solid,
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

fn noise_effect(
    variant: &str,
    size: [f32; 2],
    density: f32,
    color: ColorRgba,
    secondary: Option<ColorRgba>,
    opacity: Option<f32>,
    blend_mode: BlendMode,
) -> Effect {
    let mut fields = BTreeMap::new();
    fields.insert(
        "noiseType".to_owned(),
        PropertyValue::String(variant.to_owned()),
    );
    fields.insert("noiseSize".to_owned(), prop_point(size[0], size[1]));
    fields.insert(
        "density".to_owned(),
        PropertyValue::Float(f64::from(density)),
    );
    fields.insert("color".to_owned(), prop_color(color));
    if let Some(sec) = secondary {
        fields.insert("secondaryColor".to_owned(), prop_color(sec));
    }
    if let Some(op) = opacity {
        fields.insert("opacity".to_owned(), PropertyValue::Float(f64::from(op)));
    }
    Effect {
        visible: true,
        blend_mode,
        kind: EffectKind::Exotic {
            kind: "NOISE".to_owned(),
            raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(fields)),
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
fn noise_monotone_draws_and_matches_gpu_and_cpu() {
    if !require_gpu_or_skip("noise_monotone_draws_and_matches_gpu_and_cpu") {
        return;
    }
    with_noise_and_texture_enabled(true, || {
        let mut rect = filled(
            "n",
            NodeKind::Rectangle,
            [8.0, 8.0, 64.0, 64.0],
            [1.0, 1.0, 1.0, 1.0],
        );
        rect.effects.push(noise_effect(
            "MONOTONE",
            [4.0, 4.0],
            0.5,
            ColorRgba::new(0.0, 0.0, 0.0, 1.0),
            None,
            None,
            BlendMode::Normal,
        ));
        let scene = Scene::board(80.0, 80.0, vec![rect]);
        let (gpu_out, _cpu_out) = assert_parity("noise-mono-1x", &scene);
        let dark_pixels = gpu_out
            .image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] < 200 && px[3] == 255)
            .count();
        assert!(
            dark_pixels > 50,
            "expected noise grains to be drawn, got {dark_pixels}"
        );
    });
}

#[test]
fn noise_all_variants_scales_1x_to_4x_and_slices_match_cpu_gpu() {
    if !require_gpu_or_skip("noise_all_variants_scales_1x_to_4x_and_slices_match_cpu_gpu") {
        return;
    }
    with_noise_and_texture_enabled(true, || {
        let black = ColorRgba::new(0.0, 0.0, 0.0, 1.0);
        let red = ColorRgba::new(1.0, 0.0, 0.0, 1.0);
        let blue = [0.4, 0.6, 0.8, 1.0];

        for (label, eff) in [
            (
                "mono",
                noise_effect(
                    "MONOTONE",
                    [2.0, 2.0],
                    0.5,
                    black,
                    None,
                    None,
                    BlendMode::Normal,
                ),
            ),
            (
                "duo",
                noise_effect(
                    "DUOTONE",
                    [3.0, 2.0],
                    0.5,
                    black,
                    Some(red),
                    None,
                    BlendMode::Normal,
                ),
            ),
            (
                "multi",
                noise_effect(
                    "MULTITONE",
                    [4.0, 4.0],
                    0.5,
                    black,
                    None,
                    Some(0.75),
                    BlendMode::Normal,
                ),
            ),
        ] {
            for scale in [1.0, 2.0, 3.0, 4.0] {
                let mut rect = filled("r", NodeKind::Rectangle, [4.0, 4.0, 32.0, 32.0], blue);
                rect.effects.push(eff.clone());
                let mut scene = Scene::board(40.0, 40.0, vec![rect]);
                scene.scale = scale;
                assert_parity(&format!("noise-{label}-{scale}x"), &scene);
            }
        }

        // Slices vs whole frame across a 2x2 grid splitting directly through a noisy rect.
        let budget = RequestMemoryBudget::default();
        let mut b = DisplayListBuilder::new(
            [0.0, 0.0, 80.0, 80.0],
            Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            budget.clone(),
        )
        .unwrap();
        let rect_path = tiny_skia::PathBuilder::from_rect(
            tiny_skia::Rect::from_xywh(0.0, 0.0, 64.0, 64.0).unwrap(),
        );
        let pid = b
            .push_path(PathData::from_tiny_skia_path(&rect_path))
            .unwrap();
        let ts = Transform2D {
            m02: 8.0,
            m12: 8.0,
            ..Transform2D::identity()
        };
        b.push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: None,
            bg_blurs: Vec::new(),
            bounds_hint: None,
        })
        .unwrap();
        b.push_cmd(PaintCmd::FillPath {
            path: pid,
            fill_rule: PathFillRule::NonZero,
            transform: ts,
            node_size: [64.0, 64.0],
            paint: ResolvedPaint::Solid(ColorRgba::new(0.4, 0.6, 0.8, 1.0)),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
        b.push_cmd(PaintCmd::ApplyNoise {
            spec: NoiseSpec {
                kind: NoiseKind::Duotone,
                transform: ts,
                node_size: [64.0, 64.0],
                noise_size: [4.0, 4.0],
                density: 0.5,
                color: black,
                secondary_color: red,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                seed: 0,
            },
        })
        .unwrap();
        b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
        let dl = b.finish();
        let render_dl = |dl: &DisplayList, forced: Option<ForcedSlices>| -> RgbaImage {
            let mut ctx = GpuContext::new_headless_blocking().unwrap();
            ctx.forced_slices = forced;
            let pipes = GpuPipelines::new(&ctx.device);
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
                    pipes: &pipes,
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
        let whole = render_dl(&dl, None);
        let sliced = render_dl(&dl, Some(ForcedSlices::Grid([2, 2])));
        assert_same_bytes("noise-duo-2x-slice-vs-whole", &sliced, &whole);
    });
}

#[test]
fn noise_blend_modes_opacity_rounded_and_multi_effect_order() {
    if !require_gpu_or_skip("noise_blend_modes_opacity_rounded_and_multi_effect_order") {
        return;
    }
    with_noise_and_texture_enabled(true, || {
        let orange = ColorRgba::new(1.0, 0.5, 0.25, 0.8);
        let teal = ColorRgba::new(0.1, 0.7, 0.6, 0.6);
        for mode in [
            BlendMode::Multiply,
            BlendMode::Screen,
            BlendMode::Overlay,
            BlendMode::Difference,
            BlendMode::Luminosity,
        ] {
            let mut rect = filled(
                "bm",
                NodeKind::RoundedRectangle,
                [8.0, 8.0, 48.0, 48.0],
                [0.4, 0.6, 0.8, 0.75],
            );
            rect.corner_radii = CornerRadii::uniform(12.0);
            rect.opacity = 0.85;
            rect.effects.push(noise_effect(
                "MONOTONE",
                [4.0, 4.0],
                0.5,
                orange,
                None,
                None,
                mode,
            ));
            let scene = Scene::board(64.0, 64.0, vec![rect]);
            assert_parity(&format!("noise-blend-{mode:?}"), &scene);
        }

        // Stacked effects on one node: DropShadow + InnerShadow + 2x NOISE + LayerBlur.
        let mut combo = filled(
            "combo",
            NodeKind::RoundedRectangle,
            [16.0, 16.0, 48.0, 48.0],
            [0.85, 0.85, 0.9, 1.0],
        );
        combo.corner_radii = CornerRadii::uniform(10.0);
        combo.effects.push(Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::DropShadow {
                color: ColorRgba::new(0.0, 0.0, 0.0, 0.4),
                offset_x: 2.0,
                offset_y: 4.0,
                radius: 4.0,
                spread: 0.0,
                show_shadow_behind_node: true,
            },
        });
        combo.effects.push(Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::InnerShadow {
                color: ColorRgba::new(0.1, 0.1, 0.3, 0.5),
                offset_x: 0.0,
                offset_y: 2.0,
                radius: 3.0,
                spread: 0.0,
            },
        });
        combo.effects.push(noise_effect(
            "MONOTONE",
            [4.0, 4.0],
            0.4,
            orange,
            None,
            None,
            BlendMode::Normal,
        ));
        combo.effects.push(noise_effect(
            "MONOTONE",
            [2.0, 2.0],
            0.3,
            teal,
            None,
            None,
            BlendMode::Multiply,
        ));
        combo.effects.push(Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::LayerBlur { radius: 2.0 },
        });
        let scene = Scene::board(80.0, 80.0, vec![combo]);
        assert_parity("noise-stacked-shadows-blur", &scene);
    });
}

#[test]
fn noise_hash_independent_rule_identities_hold() {
    if !require_gpu_or_skip("noise_hash_independent_rule_identities_hold") {
        return;
    }
    with_noise_and_texture_enabled(true, || {
        let black = ColorRgba::new(0.0, 0.0, 0.0, 1.0);
        let red = ColorRgba::new(1.0, 0.0, 0.0, 1.0);

        // 1. nz-twin == nz-base (node-center anchoring invariant under translation).
        let mk_nz = |id, x, y, fill_a| {
            let mut n = filled(
                id,
                NodeKind::Rectangle,
                [x, y, 48.0, 48.0],
                [1.0, 1.0, 1.0, 1.0],
            );
            n.fills[0].opacity = fill_a;
            n.effects.push(noise_effect(
                "MONOTONE",
                [4.0, 4.0],
                0.5,
                black,
                None,
                None,
                BlendMode::Normal,
            ));
            n
        };
        let scene = Scene::board(
            180.0,
            80.0,
            vec![
                mk_nz("base", 10.0, 16.0, 1.0),
                mk_nz("twin", 110.0, 24.0, 1.0),
            ],
        );
        let (gpu, _) = assert_parity("noise-twin", &scene);
        let base_crop = crop_rect(&gpu.image.pixels, gpu.image.width, 10, 16, 48, 48);
        let twin_crop = crop_rect(&gpu.image.pixels, gpu.image.width, 110, 24, 48, 48);
        assert_eq!(
            base_crop, twin_crop,
            "nz-twin must equal nz-base byte-for-byte"
        );

        // 2. nz-clear (fill opacity 0.5) matches 255 - 0.5*(255 - nz-base) within 1 level.
        let scene_clear = Scene::board(80.0, 80.0, vec![mk_nz("clear", 10.0, 16.0, 0.5)]);
        let (gpu_clear, _) = assert_parity("noise-clear", &scene_clear);
        let clear_crop = crop_rect(
            &gpu_clear.image.pixels,
            gpu_clear.image.width,
            10,
            16,
            48,
            48,
        );
        let max_clear_err = base_crop
            .as_chunks::<4>()
            .0
            .iter()
            .zip(clear_crop.as_chunks::<4>().0.iter())
            .map(|(b, c)| {
                let want = 255.0 - 0.5 * (255.0 - f32::from(b[0]));
                (f32::from(c[0]) - want).abs()
            })
            .fold(0.0_f32, f32::max);
        assert!(max_clear_err <= 1.5, "nz-clear error {max_clear_err} > 1.5");

        // 3. no3-empty (fill opacity 0) == solid white #ffffff.
        let mut empty = filled(
            "empty",
            NodeKind::Rectangle,
            [8.0, 8.0, 32.0, 32.0],
            [0.4, 0.6, 0.8, 1.0],
        );
        empty.fills[0].opacity = 0.0;
        empty.effects.push(noise_effect(
            "MONOTONE",
            [2.0, 2.0],
            0.5,
            black,
            None,
            None,
            BlendMode::Normal,
        ));
        let empty_scene = Scene::board(48.0, 48.0, vec![empty]);
        let cpu_empty = empty_scene.render(RenderBackend::Cpu);
        let gpu_empty = empty_scene.render(RenderBackend::Gpu);
        assert_same_bytes("noise-empty-cpu-gpu", &gpu_empty.image, &cpu_empty.image);
        assert!(
            gpu_empty
                .image
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| *px == [255, 255, 255, 255]),
            "no3-empty must leave canvas #ffffff"
        );

        // 4. no3-mode (MULTIPLY #000) == mono, and no3-moved (+0.5,+0.5) == mono at 2x.
        let mk_blue = |id, x, y, mode| {
            let mut n = filled(
                id,
                NodeKind::Rectangle,
                [x, y, 32.0, 32.0],
                [0.4, 0.6, 0.8, 1.0],
            );
            n.effects.push(noise_effect(
                "MONOTONE",
                [2.0, 2.0],
                0.5,
                black,
                None,
                None,
                mode,
            ));
            n
        };
        let mut s_mono = Scene::board(48.0, 48.0, vec![mk_blue("m", 8.0, 8.0, BlendMode::Normal)]);
        s_mono.scale = 2.0;
        let mut s_mul = Scene::board(
            48.0,
            48.0,
            vec![mk_blue("mul", 8.0, 8.0, BlendMode::Multiply)],
        );
        s_mul.scale = 2.0;
        let mut s_moved =
            Scene::board(48.0, 48.0, vec![mk_blue("mv", 8.5, 8.5, BlendMode::Normal)]);
        s_moved.scale = 2.0;
        let g_mono = s_mono.render(RenderBackend::Gpu);
        let g_mul = s_mul.render(RenderBackend::Gpu);
        let g_moved = s_moved.render(RenderBackend::Gpu);
        assert_same_bytes("no3-mode-eq-mono", &g_mul.image, &g_mono.image);
        let c_mono = crop_rect(&g_mono.image.pixels, g_mono.image.width, 16, 16, 64, 64);
        let c_moved = crop_rect(&g_moved.image.pixels, g_moved.image.width, 17, 17, 64, 64);
        assert_eq!(
            c_mono, c_moved,
            "no3-moved at 2x must equal mono byte-for-byte"
        );

        // 5. nz-duo secondaryColor (red) mask == nz-base black mask (L < d/2 identity).
        let mut duo = filled(
            "duo",
            NodeKind::Rectangle,
            [10.0, 16.0, 48.0, 48.0],
            [1.0, 1.0, 1.0, 1.0],
        );
        duo.effects.push(noise_effect(
            "DUOTONE",
            [4.0, 4.0],
            0.5,
            black,
            Some(red),
            None,
            BlendMode::Normal,
        ));
        let (g_duo, _) = assert_parity("noise-duo-identity", &Scene::board(80.0, 80.0, vec![duo]));
        let duo_crop = crop_rect(&g_duo.image.pixels, g_duo.image.width, 10, 16, 48, 48);
        let max_duo_err = base_crop
            .as_chunks::<4>()
            .0
            .iter()
            .zip(duo_crop.as_chunks::<4>().0.iter())
            .map(|(b, d)| {
                let mono_dark = 255_i32 - i32::from(b[0]);
                let duo_red = i32::from(d[0]) - i32::from(d[1]);
                (mono_dark - duo_red).abs()
            })
            .max()
            .unwrap_or(0);
        assert!(
            max_duo_err <= 1,
            "nz-duo red mask diverged from nz-base by {max_duo_err}"
        );
    });
}

#[test]
fn noise_switch_off_skips_with_diagnostic() {
    if !require_gpu_or_skip("noise_switch_off_skips_with_diagnostic") {
        return;
    }
    let mut rect = filled(
        "r",
        NodeKind::Rectangle,
        [8.0, 8.0, 32.0, 32.0],
        [0.4, 0.6, 0.8, 1.0],
    );
    rect.fills = vec![solid([0.4, 0.6, 0.8, 1.0])];
    rect.effects.push(noise_effect(
        "MONOTONE",
        [2.0, 2.0],
        0.5,
        ColorRgba::new(0.0, 0.0, 0.0, 1.0),
        None,
        None,
        BlendMode::Normal,
    ));
    let scene = Scene::board(48.0, 48.0, vec![rect]);
    let (gpu, _cpu) =
        with_noise_and_texture_enabled(false, || assert_parity("noise-switch-off", &scene));
    assert!(
        gpu.diagnostics
            .iter()
            .any(|d| d.code == "UnsupportedEffectDiagnostic"
                && d.message.contains("unsupported noise effect skipped")),
        "expected UnsupportedEffectDiagnostic with switch off, got {:?}",
        gpu.diagnostics
    );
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
    }
}

#[test]
fn texture_displaces_and_matches_gpu_and_cpu() {
    if !require_gpu_or_skip("texture_displaces_and_matches_gpu_and_cpu") {
        return;
    }
    with_noise_and_texture_enabled(true, || {
        let mut rect = filled(
            "t",
            NodeKind::Rectangle,
            [20.0, 20.0, 40.0, 40.0],
            [0.0, 0.0, 0.0, 1.0],
        );
        rect.effects.push(texture_effect([4.0, 4.0], 8.0, false));
        let scene = Scene::board(80.0, 80.0, vec![rect]);
        let (gpu, _cpu) = assert_parity("texture-free-1x", &scene);
        // Unclipped texture must displace black pixels outside the [20..60] rect onto the white margin.
        let spilled = (0..80_u32)
            .flat_map(|y| (0..80_u32).map(move |x| (x, y)))
            .filter(|&(x, y)| !(20..60).contains(&x) || !(20..60).contains(&y))
            .filter(|&(x, y)| {
                let off = ((y * 80 + x) * 4) as usize;
                gpu.image.pixels[off] < 240
            })
            .count();
        assert!(
            spilled > 20,
            "expected unclipped texture to spill outside rect, got {spilled} pixels"
        );
    });
}

#[test]
fn passthrough_group_with_noise_or_texture_diagnoses_isolated_blending() {
    if !require_gpu_or_skip("passthrough_group_with_noise_or_texture_diagnoses_isolated_blending") {
        return;
    }
    let build_scene = |child_mode: BlendMode, group_opacity: f32, fx: Effect| {
        let bg = filled(
            "bg",
            NodeKind::Rectangle,
            [0.0, 0.0, 64.0, 64.0],
            [0.5, 0.5, 0.5, 1.0],
        );
        let mut child = filled(
            "orange",
            NodeKind::Rectangle,
            [12.0, 12.0, 40.0, 40.0],
            [1.0, 0.5, 0.0, 1.0],
        );
        child.blend_mode = child_mode;
        let mut group = super::node("grp", NodeKind::Group, [12.0, 12.0, 40.0, 40.0]);
        group.blend_mode = BlendMode::PassThrough;
        group.opacity = group_opacity;
        group.children = vec![child.id.clone()];
        group.effects.push(fx);
        Scene::board(64.0, 64.0, vec![bg, group]).with_nodes(vec![child])
    };
    let mono_noise = noise_effect(
        "MONOTONE",
        [2.0, 2.0],
        0.5,
        ColorRgba::new(0.0, 0.0, 0.0, 1.0),
        None,
        None,
        BlendMode::Normal,
    );
    let tex = texture_effect([4.0, 4.0], 4.0, true);

    with_noise_and_texture_enabled(true, || {
        // Multiply child inside pass-through group with NOISE must diagnose isolation (both GPU and CPU).
        let noise_scene = build_scene(BlendMode::Multiply, 1.0, mono_noise.clone());
        let (gpu_n, cpu_n) = assert_parity("pt-group-noise-multiply", &noise_scene);
        for (tag, out) in [("GPU", &gpu_n), ("CPU", &cpu_n)] {
            assert!(
                out.diagnostics
                    .iter()
                    .any(|d| d.code == "NoiseGroupIsolated"
                        && d.node_id.as_deref() == Some("grp")
                        && d.message.contains("noise effect")
                        && d.message.contains("pass-through")),
                "{tag}: expected NoiseGroupIsolated for noise on pass-through group, got {:?}",
                out.diagnostics
            );
        }

        // Same for TEXTURE.
        let tex_scene = build_scene(BlendMode::Multiply, 1.0, tex);
        let (gpu_t, cpu_t) = assert_parity("pt-group-texture-multiply", &tex_scene);
        for (tag, out) in [("GPU", &gpu_t), ("CPU", &cpu_t)] {
            assert!(
                out.diagnostics
                    .iter()
                    .any(|d| d.code == "NoiseGroupIsolated"
                        && d.node_id.as_deref() == Some("grp")
                        && d.message.contains("texture effect")),
                "{tag}: expected NoiseGroupIsolated for texture on pass-through group, got {:?}",
                out.diagnostics
            );
        }

        // Negative control: plain Normal child inside faded pass-through group with NOISE must not emit NoiseGroupIsolated.
        let plain_scene = build_scene(BlendMode::Normal, 0.5, mono_noise);
        let (gpu_p, cpu_p) = assert_parity("pt-group-noise-plain-faded", &plain_scene);
        for (tag, out) in [("GPU", &gpu_p), ("CPU", &cpu_p)] {
            assert!(
                !out.diagnostics
                    .iter()
                    .any(|d| d.code == "NoiseGroupIsolated"),
                "{tag}: plain child must not emit NoiseGroupIsolated, got {:?}",
                out.diagnostics
            );
        }
    });
}
