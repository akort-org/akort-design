//! Diagnostics, SVG messages, limits/budget, extreme values, lattice extents, and real E1-effects identities.

use std::collections::BTreeMap;
use std::path::Path;

use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::error::DesignError;
use akort_design::ir::{
    BlendMode, ColorRgba, Effect, EffectKind, FigmaRounding, NodeId, NodeKind, PropertyValue,
    UnknownEffectRaw,
};
use akort_design::kiwi::import_fig;
use akort_design::limits::RequestMemoryBudget;
use akort_design::raster::exact::noise_field::with_noise_and_texture_enabled;
use akort_design::raster::gpu::device::GpuContext;
use akort_design::raster::{RasterOptions, Rasterizer, RenderBackend, export_svg_with_budget};
use akort_design::text_icons::CosmicTextShaper;

use super::{Scene, assert_parity, assert_same_bytes, filled, require_gpu_or_skip};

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

fn noise_fx(
    variant: &str,
    size: [f32; 2],
    density: f32,
    color: ColorRgba,
    opacity: f32,
    seed: Option<u64>,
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
    if variant == "MULTITONE" {
        fields.insert(
            "opacity".to_owned(),
            PropertyValue::Float(f64::from(opacity)),
        );
    }
    if let Some(s) = seed {
        fields.insert("seed".to_owned(), PropertyValue::Uint(s));
    }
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

fn texture_fx(size: [f32; 2], radius: f32, clip: bool, seed: Option<u64>) -> Effect {
    let mut fields = BTreeMap::new();
    fields.insert("noiseSize".to_owned(), prop_point(size[0], size[1]));
    fields.insert("radius".to_owned(), PropertyValue::Float(f64::from(radius)));
    fields.insert("clipToShape".to_owned(), PropertyValue::Bool(clip));
    if let Some(s) = seed {
        fields.insert("seed".to_owned(), PropertyValue::Uint(s));
    }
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

fn has_code(diags: &[akort_design::ir::CapabilityDiagnostic], code: &str) -> bool {
    diags.iter().any(|d| d.code == code)
}

#[test]
fn svg_export_reports_noise_and_texture_messages_for_switch_off_and_on() {
    let mut rect = filled(
        "r",
        NodeKind::Rectangle,
        [8.0, 8.0, 32.0, 32.0],
        [0.4, 0.5, 0.6, 1.0],
    );
    rect.effects.push(noise_fx(
        "MONOTONE",
        [2.0, 2.0],
        0.5,
        ColorRgba::new(0.0, 0.0, 0.0, 1.0),
        1.0,
        None,
    ));
    rect.effects.push(texture_fx([4.0, 4.0], 8.0, true, None));
    let scene = Scene::board(48.0, 48.0, vec![rect]);
    let shaper = CosmicTextShaper::new();

    // Switch off: keeps existing UnsupportedEffectDiagnostic messages.
    let svg_off = with_noise_and_texture_enabled(false, || {
        export_svg_with_budget(
            &scene.doc,
            &scene.root,
            &scene.resolved,
            &scene.assets,
            &shaper,
            scene.icons.as_ref(),
            &RequestMemoryBudget::default(),
        )
        .unwrap()
    });
    assert!(
        svg_off
            .diagnostics
            .iter()
            .any(|d| d.code == "UnsupportedEffectDiagnostic" && d.message.contains("noise effect")),
        "expected noise UnsupportedEffectDiagnostic when switch off, got {:?}",
        svg_off.diagnostics
    );
    assert!(
        svg_off.diagnostics.iter().any(
            |d| d.code == "UnsupportedEffectDiagnostic" && d.message.contains("texture effect")
        ),
        "expected texture UnsupportedEffectDiagnostic when switch off, got {:?}",
        svg_off.diagnostics
    );

    // Switch on: reports dedicated SvgUnsupportedNoise and SvgUnsupportedTexture diagnostics.
    with_noise_and_texture_enabled(true, || {
        let svg_on = export_svg_with_budget(
            &scene.doc,
            &scene.root,
            &scene.resolved,
            &scene.assets,
            &shaper,
            scene.icons.as_ref(),
            &RequestMemoryBudget::default(),
        )
        .unwrap();
        assert!(
            has_code(&svg_on.diagnostics, "SvgUnsupportedNoise"),
            "expected SvgUnsupportedNoise, got {:?}",
            svg_on.diagnostics
        );
        assert!(
            has_code(&svg_on.diagnostics, "SvgUnsupportedTexture"),
            "expected SvgUnsupportedTexture, got {:?}",
            svg_on.diagnostics
        );
    });
}

#[test]
fn extreme_values_emit_diagnostics_and_stay_byte_exact_cpu_gpu() {
    if !require_gpu_or_skip("extreme_values_emit_diagnostics_and_stay_byte_exact_cpu_gpu") {
        return;
    }
    let black = ColorRgba::new(0.0, 0.0, 0.0, 1.0);
    with_noise_and_texture_enabled(true, || {
        let cases: Vec<(&str, Effect, &str)> = vec![
            (
                "noise-size-zero",
                noise_fx("MONOTONE", [0.0, 0.0], 0.5, black, 1.0, None),
                "NoiseEffectClamped",
            ),
            (
                "noise-size-tiny",
                noise_fx("MONOTONE", [1.0e-9, 1.0e-9], 0.5, black, 1.0, None),
                "NoiseEffectClamped",
            ),
            (
                "noise-size-huge",
                noise_fx("MONOTONE", [1.0e9, 1.0e9], 0.5, black, 1.0, None),
                "NoiseEffectClamped",
            ),
            (
                "noise-size-nan",
                noise_fx("MONOTONE", [f32::NAN, f32::INFINITY], 0.5, black, 1.0, None),
                "NoiseEffectClamped",
            ),
            (
                "noise-density-neg",
                noise_fx("MONOTONE", [2.0, 2.0], -0.5, black, 1.0, None),
                "NoiseEffectClamped",
            ),
            (
                "noise-density-high",
                noise_fx("MONOTONE", [2.0, 2.0], 2.5, black, 1.0, None),
                "NoiseEffectClamped",
            ),
            (
                "noise-multi-opacity-oob",
                noise_fx("MULTITONE", [2.0, 2.0], 0.5, black, 1.8, None),
                "NoiseEffectClamped",
            ),
            (
                "noise-seed-approx",
                noise_fx("MONOTONE", [2.0, 2.0], 0.5, black, 1.0, Some(7)),
                "NoiseEffectApproximated",
            ),
            (
                "noise-seed-above-2-24",
                noise_fx(
                    "MULTITONE",
                    [2.0, 2.0],
                    0.5,
                    black,
                    1.0,
                    Some((1_u64 << 24) + 1),
                ),
                "NoiseEffectClamped",
            ),
            (
                "noise-seed-u32-max",
                noise_fx(
                    "MONOTONE",
                    [2.0, 2.0],
                    0.5,
                    black,
                    1.0,
                    Some(u64::from(u32::MAX)),
                ),
                "NoiseEffectClamped",
            ),
            (
                "noise-seed-fractional",
                {
                    let mut fx = noise_fx("MONOTONE", [2.0, 2.0], 0.5, black, 1.0, None);
                    if let EffectKind::Exotic { raw, .. } = &mut fx.kind
                        && let Some(PropertyValue::Object(m)) = &mut raw.metadata
                    {
                        m.insert("seed".to_owned(), PropertyValue::Float(1.7));
                    }
                    fx
                },
                "NoiseEffectClamped",
            ),
            (
                "tex-seed-negative",
                {
                    let mut fx = texture_fx([4.0, 4.0], 4.0, true, None);
                    if let EffectKind::Exotic { raw, .. } = &mut fx.kind
                        && let Some(PropertyValue::Object(m)) = &mut raw.metadata
                    {
                        m.insert("seed".to_owned(), PropertyValue::Int(-3));
                    }
                    fx
                },
                "NoiseEffectClamped",
            ),
            (
                "tex-radius-neg",
                texture_fx([4.0, 4.0], -5.0, false, None),
                "NoiseEffectClamped",
            ),
            (
                "tex-radius-nan",
                texture_fx([4.0, 4.0], f32::NAN, false, None),
                "NoiseEffectClamped",
            ),
            (
                "tex-size-zero",
                texture_fx([0.0, 4.0], 8.0, false, None),
                "NoiseEffectClamped",
            ),
            (
                "tex-seed-approx",
                texture_fx([4.0, 4.0], 4.0, true, Some(99)),
                "NoiseEffectApproximated",
            ),
        ];
        for (name, fx, expected_diag) in cases {
            let mut r = filled(
                "n",
                NodeKind::Rectangle,
                [8.0, 8.0, 32.0, 32.0],
                [0.4, 0.6, 0.8, 1.0],
            );
            r.effects.push(fx);
            let scene = Scene::board(48.0, 48.0, vec![r]);
            let (gpu, cpu) = assert_parity(name, &scene);
            assert!(
                has_code(&gpu.diagnostics, expected_diag),
                "{name}: expected {expected_diag} on GPU, got {:?}",
                gpu.diagnostics
            );
            assert!(
                has_code(&cpu.diagnostics, expected_diag),
                "{name}: expected {expected_diag} on CPU, got {:?}",
                cpu.diagnostics
            );
        }

        // Huge radius (1e6) clamps to MAX_TEXTURE_RADIUS (1024) on a tiny clipped layer without OOM.
        let mut r = filled(
            "huge",
            NodeKind::Rectangle,
            [8.0, 8.0, 24.0, 24.0],
            [0.2, 0.3, 0.7, 1.0],
        );
        r.effects.push(texture_fx([4.0, 4.0], 1.0e6, true, None));
        let scene = Scene::board(40.0, 40.0, vec![r]);
        let (gpu, _) = assert_parity("tex-radius-huge-clamped", &scene);
        assert!(has_code(&gpu.diagnostics, "NoiseEffectClamped"));
    });
}

#[test]
fn seed_zero_emits_approximation_diagnostic_once_per_effect() {
    if !require_gpu_or_skip("seed_zero_emits_approximation_diagnostic_once_per_effect") {
        return;
    }
    with_noise_and_texture_enabled(true, || {
        let mut n1 = filled(
            "n1",
            NodeKind::Rectangle,
            [4.0, 4.0, 24.0, 24.0],
            [0.4, 0.5, 0.6, 1.0],
        );
        n1.effects.push(noise_fx(
            "MONOTONE",
            [2.0, 2.0],
            0.5,
            ColorRgba::new(0.0, 0.0, 0.0, 1.0),
            1.0,
            Some(0),
        ));
        n1.effects.push(texture_fx([4.0, 4.0], 4.0, true, Some(0)));
        let mut n2 = filled(
            "n2",
            NodeKind::Rectangle,
            [32.0, 4.0, 24.0, 24.0],
            [0.6, 0.4, 0.3, 1.0],
        );
        n2.effects.push(noise_fx(
            "MULTITONE",
            [2.0, 2.0],
            0.5,
            ColorRgba::new(0.0, 0.0, 0.0, 1.0),
            1.0,
            None,
        ));
        let scene = Scene::board(64.0, 32.0, vec![n1, n2]);
        let (gpu, cpu) = assert_parity("seed0-approx-diag", &scene);
        let approx_gpu: Vec<_> = gpu
            .diagnostics
            .iter()
            .filter(|d| d.code == "NoiseEffectApproximated")
            .collect();
        let approx_cpu: Vec<_> = cpu
            .diagnostics
            .iter()
            .filter(|d| d.code == "NoiseEffectApproximated")
            .collect();
        assert_eq!(
            approx_gpu.len(),
            3,
            "expected 1 NoiseEffectApproximated per effect (3 total), got {approx_gpu:?}"
        );
        assert_eq!(approx_cpu.len(), 3, "CPU mismatch: {approx_cpu:?}");
        for d in approx_gpu.into_iter().chain(approx_cpu) {
            assert!(
                d.message.contains("Figma's formula") && d.message.contains("other cards"),
                "unexpected approximation message: {d:?}"
            );
        }
    });
}

#[test]
fn lattice_coord_clamp_emits_diagnostic_for_noise_and_texture_cpu_and_gpu() {
    if !require_gpu_or_skip(
        "lattice_coord_clamp_emits_diagnostic_for_noise_and_texture_cpu_and_gpu",
    ) {
        return;
    }
    let black = ColorRgba::new(0.0, 0.0, 0.0, 1.0);
    with_noise_and_texture_enabled(true, || {
        // Exact review repro: 512x512 MULTITONE with noiseSize [0.0001, 0.0001] (256/0.0001 = 2_560_000 > 2_097_152).
        let mut big_noise = filled(
            "big-noise",
            NodeKind::Rectangle,
            [0.0, 0.0, 512.0, 512.0],
            [0.5, 0.5, 0.5, 1.0],
        );
        big_noise.effects.push(noise_fx(
            "MULTITONE",
            [0.0001, 0.0001],
            1.0,
            black,
            1.0,
            None,
        ));
        let big_noise_scene = Scene::board(512.0, 512.0, vec![big_noise]);
        let gpu_big = big_noise_scene.render(RenderBackend::Gpu);
        assert!(
            gpu_big
                .diagnostics
                .iter()
                .any(|d| d.code == "NoiseEffectClamped" && d.message.contains("lattice")),
            "GPU 512x512 noise must diagnose lattice clamp, got {:?}",
            gpu_big.diagnostics
        );

        // Same lattice extent along X (512x8) for fast CPU+GPU byte-exact parity in debug builds.
        let mut wide_noise = filled(
            "wide-noise",
            NodeKind::Rectangle,
            [0.0, 0.0, 512.0, 8.0],
            [0.5, 0.5, 0.5, 1.0],
        );
        wide_noise.effects.push(noise_fx(
            "MULTITONE",
            [0.0001, 0.0001],
            1.0,
            black,
            1.0,
            None,
        ));
        let noise_scene = Scene::board(512.0, 8.0, vec![wide_noise]);
        let (gpu_n, cpu_n) = assert_parity("noise-512x8-min-size-clamped", &noise_scene);
        for (tag, out) in [("GPU", &gpu_n), ("CPU", &cpu_n)] {
            assert!(
                out.diagnostics
                    .iter()
                    .any(|d| d.code == "NoiseEffectClamped" && d.message.contains("lattice")),
                "{tag} 512x8 noise must diagnose lattice clamp, got {:?}",
                out.diagnostics
            );
        }

        // Clipped TEXTURE exceeding MAX_LATTICE_COORD along X (512x8, noiseSize [0.0001, 0.0001]).
        let mut wide_tex = filled(
            "wide-tex",
            NodeKind::Rectangle,
            [0.0, 0.0, 512.0, 8.0],
            [0.3, 0.6, 0.8, 1.0],
        );
        wide_tex
            .effects
            .push(texture_fx([0.0001, 0.0001], 4.0, true, None));
        let tex_scene = Scene::board(512.0, 8.0, vec![wide_tex]);
        let (gpu_t, cpu_t) = assert_parity("tex-512x8-min-size-clamped", &tex_scene);
        for (tag, out) in [("GPU", &gpu_t), ("CPU", &cpu_t)] {
            assert!(
                out.diagnostics
                    .iter()
                    .any(|d| d.code == "NoiseEffectClamped" && d.message.contains("lattice")),
                "{tag} clipped texture must diagnose lattice clamp, got {:?}",
                out.diagnostics
            );
        }

        // Unclipped TEXTURE where node half-width (200) is within limit, but 200 + 1.24*16 = 219.84 exceeds it.
        let mut reach_tex = filled(
            "reach-tex",
            NodeKind::Rectangle,
            [24.0, 24.0, 400.0, 8.0],
            [0.3, 0.6, 0.8, 1.0],
        );
        reach_tex
            .effects
            .push(texture_fx([0.0001, 0.0001], 16.0, false, None));
        let reach_scene = Scene::board(448.0, 56.0, vec![reach_tex]);
        let (gpu_r, cpu_r) = assert_parity("tex-400x8-reach-clamped", &reach_scene);
        for (tag, out) in [("GPU", &gpu_r), ("CPU", &cpu_r)] {
            assert!(
                out.diagnostics
                    .iter()
                    .any(|d| d.code == "NoiseEffectClamped" && d.message.contains("lattice")),
                "{tag} unclipped texture reach must diagnose lattice clamp, got {:?}",
                out.diagnostics
            );
        }

        // Tiny 10x10 unclipped group with child at x=300..320 (painted area exceeds lattice limit, node box does not).
        let child = filled(
            "far-child",
            NodeKind::Rectangle,
            [300.0, 0.0, 20.0, 16.0],
            [0.5, 0.5, 0.5, 1.0],
        );
        let mut grp = super::node("tiny-grp", NodeKind::Group, [0.0, 0.0, 10.0, 10.0]);
        grp.children = vec![child.id.clone()];
        grp.effects.push(noise_fx(
            "MULTITONE",
            [0.0001, 0.0001],
            1.0,
            black,
            1.0,
            None,
        ));
        let grp_scene = Scene::board(336.0, 32.0, vec![grp]).with_nodes(vec![child]);
        let (gpu_g, cpu_g) = assert_parity("noise-tiny-group-far-child-clamped", &grp_scene);
        for (tag, out) in [("GPU", &gpu_g), ("CPU", &cpu_g)] {
            assert!(
                out.diagnostics
                    .iter()
                    .any(|d| d.code == "NoiseEffectClamped" && d.message.contains("lattice")),
                "{tag} unclipped group with far child must diagnose lattice clamp, got {:?}",
                out.diagnostics
            );
        }

        // Negative control: 32x32 with noiseSize [0.0001, 0.0001] (16 / 0.0001 = 160_000 <= 2_097_152) must NOT clamp.
        let mut small = filled(
            "small",
            NodeKind::Rectangle,
            [8.0, 8.0, 32.0, 32.0],
            [0.5, 0.5, 0.5, 1.0],
        );
        small.effects.push(noise_fx(
            "MULTITONE",
            [0.0001, 0.0001],
            1.0,
            black,
            1.0,
            None,
        ));
        let small_scene = Scene::board(48.0, 48.0, vec![small]);
        let (gpu_s, cpu_s) = assert_parity("noise-32-min-size-no-clamp", &small_scene);
        for (tag, out) in [("GPU", &gpu_s), ("CPU", &cpu_s)] {
            assert!(
                !has_code(&out.diagnostics, "NoiseEffectClamped"),
                "{tag} 32x32 noise should not emit NoiseEffectClamped, got {:?}",
                out.diagnostics
            );
        }
    });
}

#[test]
fn lattice_extents_and_memory_limits_hold() {
    if !require_gpu_or_skip("lattice_extents_and_memory_limits_hold") {
        return;
    }
    let _ctx = GpuContext::new_headless_blocking().unwrap();

    with_noise_and_texture_enabled(true, || {
        // Large node coordinates (+500_000, -500_000) stay exact and translation-invariant vs (0, 0).
        let mk_far = |x, y| {
            let mut r = filled(
                "far",
                NodeKind::Rectangle,
                [x, y, 40.0, 40.0],
                [0.3, 0.5, 0.8, 1.0],
            );
            r.effects.push(noise_fx(
                "MONOTONE",
                [4.0, 4.0],
                0.5,
                ColorRgba::new(0.0, 0.0, 0.0, 1.0),
                1.0,
                None,
            ));
            r.effects.push(texture_fx([4.0, 4.0], 6.0, true, None));
            let mut s = Scene::board(40.0, 40.0, vec![r]);
            s.root = NodeId::new("far");
            s
        };
        let (near_gpu, _) = assert_parity("lattice-near", &mk_far(0.0, 0.0));
        let (far_gpu, _) = assert_parity("lattice-far", &mk_far(500_000.0, -500_000.0));
        assert_same_bytes("lattice-far-eq-near", &far_gpu.image, &near_gpu.image);

        // Bounds expansion: unclipped TEXTURE (radius 12 -> ceil(1.24 * 12) = 15) expands rendered node bounds;
        // clipToShape = true keeps exact node dimensions.
        let mk_bounds = |clip: bool| {
            let mut r = filled(
                "box",
                NodeKind::Rectangle,
                [0.0, 0.0, 40.0, 40.0],
                [0.1, 0.2, 0.3, 1.0],
            );
            r.effects.push(texture_fx([4.0, 4.0], 12.0, clip, None));
            let mut s = Scene::board(40.0, 40.0, vec![r]);
            s.root = NodeId::new("box");
            s.render(RenderBackend::Gpu)
        };
        let clipped = mk_bounds(true);
        let unclipped = mk_bounds(false);
        assert_eq!((clipped.image.width, clipped.image.height), (40, 40));
        assert!(
            unclipped.image.width >= 40 + 2 * 15 && unclipped.image.height >= 40 + 2 * 15,
            "expected unclipped TEXTURE bounds >= 70x70, got {}x{}",
            unclipped.image.width,
            unclipped.image.height
        );

        // Tight memory budget: plain 256x256 render must PASS under the same budget that TEXTURE exceeds.
        let mk_budget_scene = |with_texture: bool| {
            let mut r = filled(
                "big",
                NodeKind::Rectangle,
                [16.0, 16.0, 224.0, 224.0],
                [0.2, 0.4, 0.6, 1.0],
            );
            if with_texture {
                r.effects.push(texture_fx([4.0, 4.0], 16.0, false, None));
            }
            Scene::board(256.0, 256.0, vec![r])
        };
        let tight = RequestMemoryBudget::new(1280 * 1024);
        let shaper = CosmicTextShaper::new();
        let plain_scene = mk_budget_scene(false);
        let plain_rast = Rasterizer::new(
            &plain_scene.doc,
            &plain_scene.resolved,
            &plain_scene.assets,
            &shaper,
            plain_scene.icons.as_ref(),
        );
        let opts = RasterOptions {
            backend: RenderBackend::Cpu,
            budget: tight.clone(),
            ..RasterOptions::default()
        };
        let plain_out = plain_rast
            .render_node(&plain_scene.root, &opts)
            .expect("plain 256x256 render must fit in 1280 KiB budget");
        drop(plain_out);
        assert_eq!(tight.current_bytes(), 0);

        let tex_scene = mk_budget_scene(true);
        let tex_rast = Rasterizer::new(
            &tex_scene.doc,
            &tex_scene.resolved,
            &tex_scene.assets,
            &shaper,
            tex_scene.icons.as_ref(),
        );
        let err = tex_rast.render_node(&tex_scene.root, &opts).unwrap_err();
        assert!(
            matches!(err, DesignError::LimitExceeded { .. }),
            "expected TEXTURE to exceed 1280 KiB budget that plain render passed, got {err:?}"
        );
        assert_eq!(tight.current_bytes(), 0);

        // Using ctx directly to draw a NOISE command uploads the gradient buffer lazily.
        let mut b = akort_design::raster::display_list::DisplayListBuilder::new(
            [0.0, 0.0, 16.0, 16.0],
            Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            RequestMemoryBudget::default(),
        )
        .unwrap();
        let rect_p = tiny_skia::PathBuilder::from_rect(
            tiny_skia::Rect::from_xywh(0.0, 0.0, 16.0, 16.0).unwrap(),
        );
        let pid = b
            .push_path(akort_design::raster::display_list::PathData::from_tiny_skia_path(&rect_p))
            .unwrap();
        b.push_cmd(
            akort_design::raster::display_list::PaintCmd::PushIsolatedLayer {
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                layer_blur_radius: None,
                bg_blurs: Vec::new(),
                bounds_hint: None,
            },
        )
        .unwrap();
        b.push_cmd(akort_design::raster::display_list::PaintCmd::FillPath {
            path: pid,
            fill_rule: akort_design::raster::display_list::PathFillRule::NonZero,
            transform: akort_design::ir::Transform2D::identity(),
            node_size: [16.0, 16.0],
            paint: akort_design::raster::display_list::ResolvedPaint::Solid(ColorRgba::new(
                0.5, 0.5, 0.5, 1.0,
            )),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
        b.push_cmd(akort_design::raster::display_list::PaintCmd::ApplyNoise {
            spec: akort_design::raster::display_list::NoiseSpec {
                kind: akort_design::raster::exact::noise_field::NoiseKind::Monotone,
                transform: akort_design::ir::Transform2D::identity(),
                node_size: [16.0, 16.0],
                noise_size: [2.0, 2.0],
                density: 0.5,
                color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
                secondary_color: ColorRgba::new(1.0, 0.0, 0.0, 1.0),
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                seed: 0,
            },
        })
        .unwrap();
        b.push_cmd(akort_design::raster::display_list::PaintCmd::PopIsolatedLayer)
            .unwrap();
        let dl = b.finish();
        let ctx = _ctx;
        let mut pipes = akort_design::raster::gpu::pipelines::GpuPipelines::new(&ctx.device);
        let mut pool = akort_design::raster::gpu::device::TexturePool::new(&ctx);
        let mut images = akort_design::raster::gpu::images::GpuImageCache::new(&ctx);
        let assets = super::TestAssets::default();
        let mut diags = Vec::new();
        let _ = akort_design::raster::gpu::replay::render_display_list_to_rgba_blocking(
            akort_design::raster::gpu::replay::GpuReplayResources {
                ctx: &ctx,
                pipes: &mut pipes,
                pool: &mut pool,
                images: &mut images,
                assets: &assets,
                budget: &RequestMemoryBudget::default(),
            },
            &dl,
            akort_design::raster::gpu::replay::GpuReplayTarget {
                viewport_ts: akort_design::ir::Transform2D::identity(),
                eff_scale: 1.0,
                target_size: [16, 16],
                background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
                rounding: FigmaRounding::Export,
                look: akort_design::ir::BlurLook::DEFAULT,
            },
            &mut diags,
        )
        .unwrap();
    });
}

#[test]
#[ignore = "needs /tmp/figma-oracle/exact-color/oracle/oracle-export-3/source.fig"]
fn e1_effects_source_fig_hash_independent_identities_hold() {
    if !require_gpu_or_skip("e1_effects_source_fig_hash_independent_identities_hold") {
        return;
    }
    let fig_path = Path::new("/tmp/figma-oracle/exact-color/oracle/oracle-export-3/source.fig");
    assert!(
        fig_path.exists(),
        "missing external oracle file {}",
        fig_path.display()
    );
    let fig_bytes = std::fs::read(fig_path).unwrap();
    let (doc, _assets) = import_fig(&fig_bytes).unwrap();
    let engine = DesignEngine::new(fig_path.parent().unwrap()).unwrap();

    let e1_id = doc
        .nodes
        .iter()
        .find(|(_, n)| n.name == "E1-effects")
        .map(|(id, _)| id.clone())
        .expect("E1-effects frame");
    let cell_box = |name: &str| -> [f32; 4] {
        let (mut cur, n) = doc
            .nodes
            .iter()
            .find(|(_, n)| n.name == name)
            .unwrap_or_else(|| panic!("missing cell {name}"));
        let (mut x, mut y) = (0.0_f32, 0.0_f32);
        while cur != &e1_id {
            let rec = &doc.nodes[cur];
            x += rec.transform.m02;
            y += rec.transform.m12;
            let Some(parent) = rec.parent.as_ref() else {
                break;
            };
            cur = parent;
        }
        [x, y, n.width, n.height]
    };

    with_noise_and_texture_enabled(true, || {
        // Verify CPU == GPU byte-for-byte directly on representative real Figma E1-effects cells.
        for cell_name in [
            "nz-base",
            "nz-duo",
            "nz-multi",
            "nz-clear",
            "no3-alpha",
            "tv-base",
            "te-4-12-clip",
            "tx3-photo-free",
            "tx3-ramp-clip",
        ] {
            let cell_id = doc
                .nodes
                .iter()
                .find(|(_, n)| n.name == cell_name)
                .map(|(id, _)| id.as_str())
                .unwrap_or_else(|| panic!("missing cell {cell_name}"));
            let req = |backend| RenderRequest {
                scale: 1.0,
                backend,
                rounding: FigmaRounding::Export,
                ..RenderRequest::default()
            };
            let gpu = engine
                .render_direct("source.fig", Some(cell_id), &req(RenderBackend::Gpu))
                .unwrap();
            let cpu = engine
                .render_direct("source.fig", Some(cell_id), &req(RenderBackend::Cpu))
                .unwrap();
            assert_same_bytes(
                &format!("E1-cell-{cell_name}-1x-cpu-vs-gpu"),
                &gpu.output.image,
                &cpu.output.image,
            );
        }

        // Verify ALL 12 verify_all.py zero-parameter full-cell identities across 1x..4x on the full E1-effects board.
        for scale in [1.0_f32, 2.0_f32, 3.0_f32, 4.0_f32] {
            let s = scale as i32;
            let req = RenderRequest {
                scale,
                backend: RenderBackend::Gpu,
                rounding: FigmaRounding::Export,
                ..RenderRequest::default()
            };
            let gpu = engine
                .render_direct("source.fig", Some(e1_id.as_str()), &req)
                .unwrap();

            let crop = |name: &str, pad: i32| -> (u32, u32, Vec<u8>) {
                let [x, y, w, h] = cell_box(name);
                let x0 = ((x - pad as f32) * scale).round() as i32;
                let y0 = ((y - pad as f32) * scale).round() as i32;
                let cw = ((w + (2 * pad) as f32) * scale).round() as u32;
                let ch = ((h + (2 * pad) as f32) * scale).round() as u32;
                let mut out = Vec::with_capacity((cw * ch * 4) as usize);
                for dy in 0..ch as i32 {
                    let row = (y0 + dy) as usize * gpu.output.image.width as usize;
                    let start = (row + x0 as usize) * 4;
                    out.extend_from_slice(
                        &gpu.output.image.pixels[start..start + (cw as usize) * 4],
                    );
                }
                (cw, ch, out)
            };

            let max_diff = |a: &[u8], b: &[u8]| -> u8 {
                a.iter()
                    .zip(b)
                    .map(|(&x, &y)| x.abs_diff(y))
                    .max()
                    .unwrap_or(0)
            };

            // 1. nz-twin == nz-base
            assert_eq!(
                crop("nz-twin", 0).2,
                crop("nz-base", 0).2,
                "nz-twin @ {scale}x"
            );
            // 2. tv-twin == tv-base (pad 8)
            assert_eq!(
                crop("tv-twin", 8).2,
                crop("tv-base", 8).2,
                "tv-twin @ {scale}x"
            );
            // 3. nz-clear == 255 - 0.5*(255 - nz-base)
            let (_, _, nz_base) = crop("nz-base", 0);
            let (_, _, nz_clear) = crop("nz-clear", 0);
            let clear_max = nz_base
                .as_chunks::<4>()
                .0
                .iter()
                .zip(nz_clear.as_chunks::<4>().0)
                .map(|(b, c)| (f32::from(c[0]) - (255.0 - 0.5 * (255.0 - f32::from(b[0])))).abs())
                .fold(0.0_f32, f32::max);
            assert!(clear_max <= 1.5, "nz-clear @ {scale}x max={clear_max}");
            // 4. no3-alpha == bg*(1 - cov*128/255)
            let (_, _, mono) = crop("no-mono-2-0.5", 0);
            let (_, _, alpha) = crop("no3-alpha", 0);
            let bg = [102.0_f32, 153.0, 204.0];
            let alpha_max = mono
                .as_chunks::<4>()
                .0
                .iter()
                .zip(alpha.as_chunks::<4>().0)
                .map(|(m, a)| {
                    let cov = (bg[0] - f32::from(m[0])) / bg[0];
                    (0..3)
                        .map(|c| (f32::from(a[c]) - bg[c] * (1.0 - cov * (128.0 / 255.0))).abs())
                        .fold(0.0_f32, f32::max)
                })
                .fold(0.0_f32, f32::max);
            assert!(alpha_max <= 2.0, "no3-alpha @ {scale}x max={alpha_max}");
            // 5. no3-empty == #ffffff
            let (_, _, empty) = crop("no3-empty", 0);
            assert!(empty.iter().all(|&b| b == 255), "no3-empty @ {scale}x");
            // 6. no3-mode (MULTIPLY #000) == no-mono-2-0.5
            assert_eq!(crop("no3-mode", 0).2, mono, "no3-mode @ {scale}x");
            // 7. no3-moved (+0.5,+0.5) == no-mono-2-0.5 (exact at 2x and 4x!)
            if s == 2 || s == 4 {
                assert_eq!(crop("no3-moved", 0).2, mono, "no3-moved @ {scale}x");
            }
            // 8. nz-duo red == nz-base black (L < d/2)
            let (_, _, nz_duo) = crop("nz-duo", 0);
            let duo_nz_max = nz_base
                .as_chunks::<4>()
                .0
                .iter()
                .zip(nz_duo.as_chunks::<4>().0)
                .map(|(b, d)| {
                    let want = 255 - i32::from(b[0]);
                    let got = i32::from(d[0]) - i32::from(d[1]);
                    (want - got).abs()
                })
                .max()
                .unwrap_or(0);
            assert!(
                duo_nz_max <= 1,
                "nz-duo vs nz-base @ {scale}x max={duo_nz_max}"
            );
            // 9. no-duo-2-0.5 red == no-mono-2-0.5
            let (_, _, no_duo) = crop("no-duo-2-0.5", 0);
            let duo_no_max = mono
                .as_chunks::<4>()
                .0
                .iter()
                .zip(no_duo.as_chunks::<4>().0)
                .map(|(m, d)| {
                    let cm = (153.0 - f32::from(m[1])) / 153.0;
                    let cr = (f32::from(d[0]) - f32::from(d[1]) * (102.0 / 153.0)) / 255.0;
                    ((cm - cr) * 255.0).abs()
                })
                .fold(0.0_f32, f32::max);
            assert!(
                duo_no_max <= 2.5,
                "no-duo-2-0.5 @ {scale}x max={duo_no_max}"
            );
            // 10. tx3-radius0 == tx3-control
            assert_eq!(
                max_diff(&crop("tx3-radius0", 0).2, &crop("tx3-control", 0).2),
                0,
                "tx3-radius0 @ {scale}x"
            );
            // 11. tx3-ramp-clip == disp OVER orig on left half (d >= 1)
            let (rw, rh, hf) = crop("tx3-half-free", 0);
            let (_, _, rf) = crop("tx3-ramp-free", 0);
            let (_, _, rc) = crop("tx3-ramp-clip", 0);
            let mut ramp_max = 0.0_f32;
            let x_end = (32 * s as u32).min(rw - 1);
            for y in 1..rh - 1 {
                for x in 1..x_end {
                    let idx = ((y * rw + x) * 4) as usize;
                    let rx = 255.0 * (x as f32 + 0.5) / rw as f32;
                    let pred = f32::from(rf[idx]) - (f32::from(hf[idx]) / 255.0) * (255.0 - rx);
                    ramp_max = ramp_max.max((f32::from(rc[idx]) - pred).abs());
                }
            }
            assert!(ramp_max <= 2.5, "tx3-ramp-clip @ {scale}x max={ramp_max}");
            // 12. tx3-photo-clip core == tx3-photo-free core (margin 10*s)
            let (pw, ph, pc) = crop("tx3-photo-clip", 0);
            let (_, _, pf) = crop("tx3-photo-free", 0);
            let m = 10 * s as u32;
            for y in m..ph - m {
                for x in m..pw - m {
                    let idx = ((y * pw + x) * 4) as usize;
                    assert_eq!(
                        &pc[idx..idx + 4],
                        &pf[idx..idx + 4],
                        "tx3-photo core mismatch @ {scale}x ({x},{y})"
                    );
                }
            }
        }
    });
}
