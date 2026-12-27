//! Regression parity tests for glass effect review findings (FINDINGS-5 rows 2, 3, 4, 6 and diagnostics).

use std::collections::BTreeMap;

use akort_design::ir::{
    BlendMode, BlurLook, ColorRgba, CornerRadii, Effect, EffectKind, FigmaRounding, NodeId,
    NodeKind, PropertyValue, RgbaImage, Transform2D, UnknownEffectRaw,
};
use akort_design::limits::{RequestMemoryBudget, ReservationHandle};
use akort_design::raster::gpu::ForcedSlices;
use akort_design::raster::gpu::device::{GpuContext, TexturePool};
use akort_design::raster::gpu::images::GpuImageCache;
use akort_design::raster::gpu::pipelines::GpuPipelines;
use akort_design::raster::gpu::replay::{
    GpuReplayResources, GpuReplayTarget, render_display_list_to_rgba_blocking,
};
use akort_design::raster::{RasterOptions, Rasterizer, RenderBackend};
use akort_design::text_icons::CosmicTextShaper;

use crate::{
    Scene, TestAssets, assert_parity, assert_same_bytes, filled, node, require_gpu_or_skip,
};

fn glass_effect_raw(fields: [(&str, f64); 6]) -> Effect {
    let map: BTreeMap<String, PropertyValue> = fields
        .into_iter()
        .map(|(k, v)| (k.to_owned(), PropertyValue::Float(v)))
        .collect();
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::Exotic {
            kind: "GLASS".to_owned(),
            raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(map)),
        },
    }
}

#[test]
fn huge_finite_glass_optics_match_cpu_without_overflow() {
    if !require_gpu_or_skip("huge_finite_glass_optics_match_cpu_without_overflow") {
        return;
    }
    let bar = filled(
        "bar",
        NodeKind::Rectangle,
        [0.0, 0.0, 96.0, 96.0],
        [0.9, 0.2, 0.1, 1.0],
    );
    let mut glass = filled(
        "glass",
        NodeKind::Frame,
        [16.0, 16.0, 10_000.0, 10_000.0],
        [1.0, 1.0, 1.0, 0.1],
    );
    glass.corner_radii = CornerRadii::uniform(16.0);
    glass.effects = vec![glass_effect_raw([
        ("refractionRadius", 4_096.0),
        ("refractionIntensity", 16_384.0),
        ("specularIntensity", 0.0),
        ("specularAngle", 45.0),
        ("chromaticAberration", 16_384.0),
        ("radius", 2.0),
    ])];
    let mut scene = Scene::board(96.0, 96.0, vec![bar, glass]);
    scene.doc.nodes.get_mut(&scene.root).unwrap().clips_content = true;
    scene.scale = 2.0;
    scene.rounding = FigmaRounding::Export;
    scene.background = Some(ColorRgba::new(0.1, 0.4, 0.8, 1.0));
    let (gpu, cpu) = assert_parity("huge finite glass optics", &scene);
    assert_same_bytes("huge finite glass optics", &gpu.image, &cpu.image);
}

#[test]
fn scaled_glass_over_bar_with_slice_seam_at_rim_matches_whole_and_cpu() {
    if !require_gpu_or_skip("scaled_glass_over_bar_with_slice_seam_at_rim_matches_whole_and_cpu") {
        return;
    }
    let build_scene = |in_blur: bool| {
        // 512x128 board: ForcedSlices::Grid([2, 1]) puts a slice seam at x=256 (rx=512).
        // Place a 4x scaled glass at x=240..464 so the seam at x=256 cuts right inside its left rim.
        let left_bar = filled(
            "left_bar",
            NodeKind::Rectangle,
            [0.0, 0.0, 300.0, 128.0],
            [0.1, 0.25, 0.85, 1.0],
        );
        let right_bar = filled(
            "right_bar",
            NodeKind::Rectangle,
            [300.0, 0.0, 212.0, 128.0],
            [0.95, 0.15, 0.1, 1.0],
        );
        // Glass node of local size 56x24 inside a 4x scaled group -> canvas 224x96 at (240, 16).
        let mut glass = filled(
            "glass",
            NodeKind::Frame,
            [0.0, 0.0, 56.0, 24.0],
            [1.0, 1.0, 1.0, 0.1],
        );
        glass.corner_radii = CornerRadii::uniform(4.0);
        glass.effects = vec![glass_effect_raw([
            ("refractionRadius", 8.0),
            ("refractionIntensity", 1.0),
            ("specularIntensity", 0.4),
            ("specularAngle", 45.0),
            ("chromaticAberration", 0.5),
            ("radius", 32.0),
        ])];
        let mut scaled = node("scaled", NodeKind::Frame, [240.0, 16.0, 56.0, 24.0]);
        scaled.children = vec![NodeId::new("glass")];
        scaled.transform.m00 = 4.0;
        scaled.transform.m11 = 4.0;
        scaled.blend_mode = BlendMode::PassThrough;

        let mut scene = if in_blur {
            let mut blurred = node("blurred", NodeKind::Frame, [0.0, 0.0, 512.0, 128.0]);
            blurred.children = vec![
                NodeId::new("left_bar"),
                NodeId::new("right_bar"),
                NodeId::new("scaled"),
            ];
            blurred.blend_mode = BlendMode::Normal;
            blurred.effects = vec![Effect {
                visible: true,
                blend_mode: BlendMode::Normal,
                kind: EffectKind::LayerBlur { radius: 2.0 },
            }];
            let mut s = Scene::board(512.0, 128.0, vec![blurred]);
            for extra in [left_bar, right_bar, glass, scaled] {
                s.doc.nodes.insert(extra.id.clone(), extra);
            }
            s
        } else {
            let mut s = Scene::board(512.0, 128.0, vec![left_bar, right_bar, scaled]);
            s.doc.nodes.insert(glass.id.clone(), glass);
            s
        };
        scene.doc.nodes.get_mut(&scene.root).unwrap().clips_content = true;
        scene.rounding = FigmaRounding::Export;
        scene.background = Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0));
        scene
    };

    let render_gpu = |dl: &akort_design::raster::display_list::DisplayList,
                      forced: Option<ForcedSlices>|
     -> RgbaImage {
        let mut ctx = GpuContext::new_headless_blocking().unwrap();
        ctx.forced_slices = forced;
        let pipes = GpuPipelines::new(&ctx.device);
        let mut pool = TexturePool::new(&ctx);
        let mut images = GpuImageCache::new(&ctx);
        let assets = TestAssets::default();
        let budget = RequestMemoryBudget::default();
        let mut diags = Vec::new();
        let target = GpuReplayTarget {
            viewport_ts: Transform2D::identity(),
            eff_scale: 1.0,
            target_size: [512, 128],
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
            width: 512,
            height: 128,
            pixels,
            budget_guard: ReservationHandle::from_reservation(res),
        }
    };

    for (label, in_blur) in [
        ("scaled redrawn glass with rim slice seam", false),
        ("scaled blurred-layer glass with rim slice seam", true),
    ] {
        let scene = build_scene(in_blur);
        let shaper = CosmicTextShaper::new();
        let rast = Rasterizer::new_with_cosmic_shaper(
            &scene.doc,
            &scene.resolved,
            &scene.assets,
            &shaper,
            scene.icons.as_ref(),
        );
        let cpu_opts = RasterOptions {
            scale: 1.0,
            background: scene.background,
            backend: RenderBackend::Cpu,
            rounding: FigmaRounding::Export,
            ..RasterOptions::default()
        };
        let cpu = rast.render_node(&scene.root, &cpu_opts).unwrap();
        let (dl, _) = rast.record_node(&scene.root, &cpu_opts).unwrap();
        let whole = render_gpu(&dl, None);
        let sliced = render_gpu(&dl, Some(ForcedSlices::Grid([2, 1])));
        // No clear pixels may appear along the glass rim over opaque bars.
        for y in 20..108 {
            for x in 242..462 {
                let i = ((y * sliced.width + x) * 4) as usize;
                assert_eq!(
                    sliced.pixels[i + 3],
                    255,
                    "{label}: unexpected clear/translucent px at ({x},{y}): {:?}",
                    &sliced.pixels[i..i + 4]
                );
            }
        }
        assert_same_bytes(&format!("{label} (sliced vs whole)"), &sliced, &whole);
        assert_same_bytes(&format!("{label} (whole vs cpu)"), &whole, &cpu.image);
    }
}
