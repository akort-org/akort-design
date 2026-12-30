//! GPU vs CPU byte-for-byte parity tests for Figma's `GLASS` effect.

use std::collections::BTreeMap;

use akort_design::ir::{
    BlendMode, BlurLook, ColorRgba, CornerRadii, Effect, EffectKind, FigmaRounding, NodeKind,
    PropertyValue, RgbaImage, Transform2D, UnknownEffectRaw,
};
use akort_design::limits::{RequestMemoryBudget, ReservationHandle};
use akort_design::raster::display_list::{
    DisplayList, DisplayListBuilder, GlassSpec, PaintCmd, PathData, PathFillRule, ResolvedPaint,
};
use akort_design::raster::exact::glass::GlassParams;
use akort_design::raster::gpu::ForcedSlices;
use akort_design::raster::gpu::device::{GpuContext, TexturePool};
use akort_design::raster::gpu::images::GpuImageCache;
use akort_design::raster::gpu::pipelines::GpuPipelines;
use akort_design::raster::gpu::replay::{
    GpuReplayResources, GpuReplayTarget, render_display_list_to_rgba_blocking,
};
use akort_design::raster::{RasterOptions, Rasterizer, RenderBackend, export_svg_with_budget};
use akort_design::text_icons::CosmicTextShaper;

use crate::{
    Scene, TestAssets, assert_parity, assert_same_bytes, filled, has_diag, node,
    require_gpu_or_skip,
};

#[derive(Clone, Copy)]
struct GlassCfg {
    depth: f32,
    refraction: f32,
    light: f32,
    angle: f32,
    dispersion: f32,
    frost: f32,
    bevel: f32,
    reflection: f32,
}

impl Default for GlassCfg {
    fn default() -> Self {
        Self {
            depth: 20.0,
            refraction: 0.0,
            light: 0.0,
            angle: 45.0,
            dispersion: 0.0,
            frost: 0.0,
            bevel: 0.0,
            reflection: 0.0,
        }
    }
}

fn glass_effect(cfg: GlassCfg) -> Effect {
    let mut fields = BTreeMap::new();
    for (k, v) in [
        ("refractionRadius", cfg.depth),
        ("refractionIntensity", cfg.refraction),
        ("specularIntensity", cfg.light),
        ("specularAngle", cfg.angle),
        ("chromaticAberration", cfg.dispersion),
        ("radius", cfg.frost),
        ("bevelSize", cfg.bevel),
        ("reflectionDistance", cfg.reflection),
    ] {
        fields.insert(k.to_owned(), PropertyValue::Float(f64::from(v)));
    }
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::Exotic {
            kind: "GLASS".to_owned(),
            raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(fields)),
        },
        color_token: None,
    }
}

fn bar_backdrop_scene(effect: Effect, corner_radius: f32, scale: f32) -> Scene {
    let mut nodes = Vec::new();
    let colors = [
        [1.0, 1.0, 1.0, 1.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0, 1.0, 1.0, 1.0],
        [1.0, 0.0, 0.0, 1.0],
    ];
    for i in 0..16 {
        let x = i as f32 * 8.0;
        nodes.push(filled(
            &format!("bar-{i}"),
            NodeKind::Rectangle,
            [x, 0.0, 8.0, 100.0],
            colors[i % 4],
        ));
    }
    let mut glass = filled(
        "glass",
        NodeKind::Frame,
        [20.0, 14.0, 84.0, 72.0],
        [1.0, 1.0, 1.0, 0.1],
    );
    glass.clips_content = true;
    glass.corner_radii = CornerRadii::uniform(corner_radius);
    glass.effects = vec![effect];
    nodes.push(glass);
    let mut scene = Scene::board(128.0, 100.0, nodes);
    scene.scale = scale;
    scene.rounding = FigmaRounding::Export;
    scene
}

#[test]
fn glass_settings_match_cpu_and_gpu_byte_for_byte() {
    if !require_gpu_or_skip("glass_settings_match_cpu_and_gpu_byte_for_byte") {
        return;
    }
    let cases = [
        ("plain", GlassCfg::default(), 24.0, 1.0, false),
        (
            "refract",
            GlassCfg {
                refraction: 0.8,
                ..GlassCfg::default()
            },
            24.0,
            1.0,
            false,
        ),
        (
            "sharp",
            GlassCfg {
                refraction: 0.8,
                ..GlassCfg::default()
            },
            0.0,
            1.0,
            false,
        ),
        (
            "dispersion",
            GlassCfg {
                refraction: 0.8,
                dispersion: 1.0,
                ..GlassCfg::default()
            },
            24.0,
            1.0,
            false,
        ),
        (
            "light",
            GlassCfg {
                light: 0.8,
                angle: -90.0,
                ..GlassCfg::default()
            },
            24.0,
            1.0,
            false,
        ),
        (
            "frost",
            GlassCfg {
                frost: 8.0,
                ..GlassCfg::default()
            },
            24.0,
            1.0,
            false,
        ),
        (
            "bevel",
            GlassCfg {
                refraction: 0.8,
                bevel: 10.0,
                ..GlassCfg::default()
            },
            24.0,
            1.0,
            false,
        ),
        (
            "reflect",
            GlassCfg {
                refraction: 0.8,
                reflection: 20.0,
                ..GlassCfg::default()
            },
            24.0,
            1.0,
            true,
        ),
        (
            "all-2x",
            GlassCfg {
                refraction: 0.6,
                light: 0.5,
                dispersion: 0.3,
                frost: 3.0,
                ..GlassCfg::default()
            },
            24.0,
            2.0,
            false,
        ),
    ];
    for (name, cfg, r, scale, expect_approx) in cases {
        let scene = bar_backdrop_scene(glass_effect(cfg), r, scale);
        let (gpu, cpu) = assert_parity(name, &scene);
        assert_same_bytes(name, &gpu.image, &cpu.image);
        assert!(
            !has_diag(&gpu, "UnsupportedEffectDiagnostic"),
            "{name}: unexpected unsupported diag: {:?}",
            gpu.diagnostics
        );
        assert_eq!(
            has_diag(&gpu, "GlassEffectApproximated"),
            expect_approx,
            "{name}: diagnostics = {:?}",
            gpu.diagnostics
        );
    }
}

#[test]
fn glass_in_blurred_layer_uses_canvas_fallback_with_cpu_gpu_parity() {
    if !require_gpu_or_skip("glass_in_blurred_layer_uses_canvas_fallback_with_cpu_gpu_parity") {
        return;
    }
    let bar = filled(
        "bar",
        NodeKind::Rectangle,
        [0.0, 0.0, 40.0, 80.0],
        [1.0, 0.0, 0.0, 1.0],
    );
    let mut glass = filled(
        "glass",
        NodeKind::Rectangle,
        [10.0, 10.0, 60.0, 60.0],
        [1.0, 1.0, 1.0, 0.1],
    );
    glass.corner_radii = CornerRadii::uniform(12.0);
    glass.effects = vec![glass_effect(GlassCfg {
        depth: 16.0,
        refraction: 0.6,
        light: 0.5,
        dispersion: 0.3,
        frost: 2.0,
        ..GlassCfg::default()
    })];
    let mut group = node("group", NodeKind::Frame, [0.0, 0.0, 80.0, 80.0]);
    group.blend_mode = BlendMode::Normal;
    group.effects = vec![Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: 4.0 },
        color_token: None,
    }];
    group.children = ["bar", "glass"].map(Into::into).into();
    let scene = Scene::board(80.0, 80.0, vec![group]).with_nodes(vec![bar, glass]);
    let (gpu, cpu) = assert_parity("glass in blurred layer", &scene);
    assert_same_bytes("glass in blurred layer", &gpu.image, &cpu.image);
}

#[test]
fn glass_over_clear_page_and_canvas_overhang_match_cpu_and_gpu() {
    if !require_gpu_or_skip("glass_over_clear_page_and_canvas_overhang_match_cpu_and_gpu") {
        return;
    }
    let cfg = GlassCfg {
        depth: 16.0,
        refraction: 0.8,
        light: 0.6,
        dispersion: 0.4,
        frost: 2.0,
        ..GlassCfg::default()
    };

    // Glass over a clear page with a partial red bar behind half of it.
    let bar = filled(
        "bar",
        NodeKind::Rectangle,
        [0.0, 0.0, 48.0, 96.0],
        [0.9, 0.1, 0.1, 1.0],
    );
    let mut clear_glass = filled(
        "glass",
        NodeKind::Frame,
        [16.0, 12.0, 68.0, 72.0],
        [1.0, 1.0, 1.0, 0.1],
    );
    clear_glass.corner_radii = CornerRadii::uniform(16.0);
    clear_glass.effects = vec![glass_effect(cfg)];
    let mut clear_scene = Scene::board(100.0, 96.0, vec![bar, clear_glass]);
    clear_scene.background = None;
    clear_scene.rounding = FigmaRounding::Export;
    let (gpu, cpu) = assert_parity("glass over clear page", &clear_scene);
    assert_same_bytes("glass over clear page", &gpu.image, &cpu.image);

    // Glasses overhanging top-left and bottom-right canvas edges.
    let bg_l = filled(
        "l",
        NodeKind::Rectangle,
        [0.0, 0.0, 50.0, 80.0],
        [0.1, 0.2, 0.8, 1.0],
    );
    let bg_r = filled(
        "r",
        NodeKind::Rectangle,
        [50.0, 0.0, 50.0, 80.0],
        [0.9, 0.8, 0.1, 1.0],
    );
    let mut tl = filled(
        "tl",
        NodeKind::Frame,
        [-20.0, -15.0, 72.0, 64.0],
        [1.0, 1.0, 1.0, 0.1],
    );
    tl.corner_radii = CornerRadii::uniform(16.0);
    tl.effects = vec![glass_effect(cfg)];
    let mut br = filled(
        "br",
        NodeKind::Frame,
        [52.0, 38.0, 72.0, 64.0],
        [1.0, 1.0, 1.0, 0.1],
    );
    br.corner_radii = CornerRadii::uniform(16.0);
    br.effects = vec![glass_effect(cfg)];
    let mut overhang = Scene::board(100.0, 80.0, vec![bg_l, bg_r, tl, br]);
    overhang.rounding = FigmaRounding::Export;
    let (gpu, cpu) = assert_parity("glass overhanging canvas", &overhang);
    assert_same_bytes("glass overhanging canvas", &gpu.image, &cpu.image);
}

#[test]
fn stacked_glasses_and_faded_groups_match_cpu_and_gpu() {
    if !require_gpu_or_skip("stacked_glasses_and_faded_groups_match_cpu_and_gpu") {
        return;
    }
    let cfg_a = GlassCfg {
        depth: 18.0,
        refraction: 0.7,
        frost: 3.0,
        ..GlassCfg::default()
    };
    let cfg_b = GlassCfg {
        depth: 16.0,
        refraction: 0.8,
        dispersion: 0.5,
        light: 0.5,
        frost: 2.0,
        ..GlassCfg::default()
    };

    // Two overlapping glasses over striped bars.
    let mut nodes = vec![
        filled(
            "b0",
            NodeKind::Rectangle,
            [0.0, 0.0, 32.0, 100.0],
            [0.0, 0.0, 0.0, 1.0],
        ),
        filled(
            "b1",
            NodeKind::Rectangle,
            [32.0, 0.0, 32.0, 100.0],
            [1.0, 0.2, 0.2, 1.0],
        ),
        filled(
            "b2",
            NodeKind::Rectangle,
            [64.0, 0.0, 36.0, 100.0],
            [0.1, 0.6, 1.0, 1.0],
        ),
    ];
    let mut ga = filled(
        "ga",
        NodeKind::Frame,
        [10.0, 10.0, 60.0, 60.0],
        [1.0, 1.0, 1.0, 0.15],
    );
    ga.corner_radii = CornerRadii::uniform(12.0);
    ga.effects = vec![glass_effect(cfg_a)];
    let mut gb = filled(
        "gb",
        NodeKind::Frame,
        [30.0, 26.0, 60.0, 60.0],
        [0.9, 0.95, 1.0, 0.15],
    );
    gb.corner_radii = CornerRadii::uniform(16.0);
    gb.effects = vec![glass_effect(cfg_b)];
    nodes.push(ga);
    nodes.push(gb);
    let mut stacked = Scene::board(100.0, 100.0, nodes);
    stacked.rounding = FigmaRounding::Export;
    let (gpu, cpu) = assert_parity("two glasses over each other", &stacked);
    assert_same_bytes("two glasses over each other", &gpu.image, &cpu.image);

    // Glass inside a pass-through faded group, an isolated faded group, and faded directly.
    for (label, mode, group_op, glass_op) in [
        ("faded passthrough group", BlendMode::PassThrough, 0.5, 1.0),
        ("faded isolated group", BlendMode::Normal, 0.5, 1.0),
        ("faded glass node", BlendMode::PassThrough, 1.0, 0.5),
    ] {
        let ground = filled(
            "ground",
            NodeKind::Rectangle,
            [0.0, 0.0, 48.0, 96.0],
            [0.1, 0.5, 0.2, 1.0],
        );
        let sib = filled(
            "sib",
            NodeKind::Rectangle,
            [40.0, 0.0, 20.0, 96.0],
            [0.9, 0.1, 0.2, 1.0],
        );
        let mut g = filled(
            "g",
            NodeKind::Frame,
            [14.0, 14.0, 72.0, 68.0],
            [1.0, 1.0, 1.0, 0.15],
        );
        g.opacity = glass_op;
        g.corner_radii = CornerRadii::uniform(16.0);
        g.effects = vec![glass_effect(cfg_b)];
        let mut group = node("grp", NodeKind::Frame, [0.0, 0.0, 100.0, 96.0]);
        group.blend_mode = mode;
        group.opacity = group_op;
        group.children = ["sib", "g"].map(Into::into).into();
        let mut s = Scene::board(100.0, 96.0, vec![ground, group]).with_nodes(vec![sib, g]);
        s.rounding = FigmaRounding::Export;
        let (gpu, cpu) = assert_parity(label, &s);
        assert_same_bytes(label, &gpu.image, &cpu.image);
    }
}

#[test]
fn glass_sizes_zero_tiny_huge_and_diagnostics_match_cpu_and_gpu() {
    if !require_gpu_or_skip("glass_sizes_zero_tiny_huge_and_diagnostics_match_cpu_and_gpu") {
        return;
    }
    let cfg = GlassCfg {
        depth: 20.0,
        refraction: 0.8,
        light: 0.5,
        dispersion: 0.3,
        frost: 2.0,
        ..GlassCfg::default()
    };

    // Zero-sized glass boxes (must not panic, must match CPU byte-for-byte).
    for (label, w, h) in [("size-0w", 0.0, 40.0), ("size-0h", 40.0, 0.0)] {
        let bg = filled(
            "bg",
            NodeKind::Rectangle,
            [0.0, 0.0, 32.0, 64.0],
            [0.2, 0.4, 0.8, 1.0],
        );
        let mut g = filled(
            "g",
            NodeKind::Frame,
            [16.0, 12.0, w, h],
            [1.0, 1.0, 1.0, 0.1],
        );
        g.effects = vec![glass_effect(cfg)];
        let mut s = Scene::board(64.0, 64.0, vec![bg, g]);
        s.rounding = FigmaRounding::Export;
        let (gpu, cpu) = assert_parity(label, &s);
        assert_same_bytes(label, &gpu.image, &cpu.image);
    }

    // Tiny glass boxes (subpixel and 2x2).
    for (label, w, h) in [("tiny-subpx", 0.25, 0.25), ("tiny-2x2", 2.0, 2.0)] {
        let bg = filled(
            "bg",
            NodeKind::Rectangle,
            [0.0, 0.0, 32.0, 64.0],
            [0.8, 0.1, 0.1, 1.0],
        );
        let mut g = filled(
            "g",
            NodeKind::Frame,
            [30.0, 30.0, w, h],
            [1.0, 1.0, 1.0, 0.2],
        );
        g.effects = vec![glass_effect(cfg)];
        let mut s = Scene::board(64.0, 64.0, vec![bg, g]);
        s.rounding = FigmaRounding::Export;
        let (gpu, cpu) = assert_parity(label, &s);
        assert_same_bytes(label, &gpu.image, &cpu.image);
    }

    // Large glass crossing 512-texel tile boundaries (600x96 -> 1200x192 canvas texels, 3 tiles wide).
    let mut big_nodes = vec![
        filled(
            "l",
            NodeKind::Rectangle,
            [0.0, 0.0, 260.0, 96.0],
            [0.0, 0.0, 0.0, 1.0],
        ),
        filled(
            "m",
            NodeKind::Rectangle,
            [260.0, 0.0, 120.0, 96.0],
            [0.9, 0.1, 0.1, 1.0],
        ),
        filled(
            "r",
            NodeKind::Rectangle,
            [380.0, 0.0, 220.0, 96.0],
            [0.1, 0.3, 0.9, 1.0],
        ),
    ];
    let mut wide = filled(
        "wide",
        NodeKind::Frame,
        [20.0, 12.0, 560.0, 72.0],
        [1.0, 1.0, 1.0, 0.1],
    );
    wide.corner_radii = CornerRadii::uniform(18.0);
    wide.effects = vec![glass_effect(cfg)];
    big_nodes.push(wide);
    let mut wide_scene = Scene::board(600.0, 96.0, big_nodes);
    wide_scene.rounding = FigmaRounding::Export;
    let (gpu, cpu) = assert_parity("huge multi-tile glass", &wide_scene);
    assert_same_bytes("huge multi-tile glass", &gpu.image, &cpu.image);

    // Huge clamped parameters must emit GlassLimitClamped and stay byte-exact between GPU and CPU.
    let huge_cfg = GlassCfg {
        depth: 20_000.0,
        refraction: 20_000.0,
        frost: 20_000.0,
        ..GlassCfg::default()
    };
    let huge_scene = bar_backdrop_scene(glass_effect(huge_cfg), 16.0, 1.0);
    let (gpu, cpu) = assert_parity("huge clamped glass", &huge_scene);
    assert_same_bytes("huge clamped glass", &gpu.image, &cpu.image);
    assert!(has_diag(&gpu, "GlassLimitClamped"), "{:?}", gpu.diagnostics);

    // Narrowed diagnostic cases: negative intensity, turned glass, ellipse shape, and open switch zone (9 < P_des < 16).
    let neg_scene = bar_backdrop_scene(
        glass_effect(GlassCfg {
            refraction: -0.5,
            ..GlassCfg::default()
        }),
        16.0,
        1.0,
    );
    let (gpu, _) = assert_parity("negative refraction", &neg_scene);
    assert!(has_diag(&gpu, "GlassEffectApproximated"));

    let switch_scene = bar_backdrop_scene(
        glass_effect(GlassCfg {
            depth: 19.0,
            refraction: 0.5,
            ..GlassCfg::default()
        }),
        16.0,
        1.0,
    );
    let (gpu, _) = assert_parity("switch zone D*refr=9.5", &switch_scene);
    assert!(has_diag(&gpu, "GlassEffectApproximated"));

    let bar = filled(
        "bar",
        NodeKind::Rectangle,
        [0.0, 0.0, 48.0, 96.0],
        [0.8, 0.2, 0.1, 1.0],
    );
    let mut turned = filled(
        "turned",
        NodeKind::Frame,
        [20.0, 18.0, 56.0, 56.0],
        [1.0, 1.0, 1.0, 0.1],
    );
    let angle = 20.0_f32.to_radians();
    (turned.transform.m00, turned.transform.m01) = (angle.cos(), -angle.sin());
    (turned.transform.m10, turned.transform.m11) = (angle.sin(), angle.cos());
    turned.corner_radii = CornerRadii::uniform(12.0);
    turned.effects = vec![glass_effect(cfg)];
    let mut turned_scene = Scene::board(96.0, 96.0, vec![bar.clone(), turned]);
    turned_scene.rounding = FigmaRounding::Export;
    let (gpu, _) = assert_parity("turned glass", &turned_scene);
    assert!(
        !has_diag(&gpu, "GlassEffectApproximated"),
        "rigid rotation is verified: {:?}",
        gpu.diagnostics
    );

    let mut oval = filled(
        "oval",
        NodeKind::Ellipse,
        [16.0, 16.0, 64.0, 64.0],
        [1.0, 1.0, 1.0, 0.1],
    );
    oval.effects = vec![glass_effect(cfg)];
    let mut oval_scene = Scene::board(96.0, 96.0, vec![bar, oval]);
    oval_scene.rounding = FigmaRounding::Export;
    let (gpu, _) = assert_parity("ellipse glass", &oval_scene);
    assert!(
        !has_diag(&gpu, "GlassEffectApproximated"),
        "plain glass on an ellipse is verified: {:?}",
        gpu.diagnostics
    );

    // SVG export must report SvgUnsupportedGlass.
    let svg_scene = bar_backdrop_scene(glass_effect(cfg), 16.0, 1.0);
    let shaper = CosmicTextShaper::new();
    let svg_budget = RequestMemoryBudget::default();
    let svg = export_svg_with_budget(
        &svg_scene.doc,
        &svg_scene.root,
        &svg_scene.resolved,
        &svg_scene.assets,
        &shaper,
        svg_scene.icons.as_ref(),
        &svg_budget,
    )
    .unwrap();
    assert!(
        svg.diagnostics
            .iter()
            .any(|d| d.code == "SvgUnsupportedGlass"),
        "expected SvgUnsupportedGlass, got {:?}",
        svg.diagnostics
    );
}

#[test]
fn glass_slices_match_whole_frame_byte_for_byte() {
    if !require_gpu_or_skip("glass_slices_match_whole_frame_byte_for_byte") {
        return;
    }
    let build_list = |in_blur: bool| {
        let budget = RequestMemoryBudget::default();
        let mut b = DisplayListBuilder::new(
            [0.0, 0.0, 160.0, 128.0],
            Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            budget,
        )
        .unwrap();
        if in_blur {
            b.push_cmd(PaintCmd::PushIsolatedLayer {
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                layer_blur_radius: Some(2.0),
                bg_blurs: Vec::new(),
                bounds_hint: None,
            })
            .unwrap();
        }
        let colors = [
            ColorRgba::new(0.0, 0.0, 0.0, 1.0),
            ColorRgba::new(0.95, 0.1, 0.1, 1.0),
            ColorRgba::new(0.1, 0.4, 0.95, 1.0),
            ColorRgba::new(1.0, 1.0, 1.0, 1.0),
        ];
        for i in 0..16 {
            let x = i as f32 * 10.0;
            let p = b
                .push_path(PathData::rect([x, 0.0, x + 10.0, 128.0]))
                .unwrap();
            b.push_cmd(PaintCmd::FillPath {
                path: p,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                node_size: [10.0, 128.0],
                paint: ResolvedPaint::Solid(colors[i % 4]),
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            })
            .unwrap();
        }
        // Glass sits straddling the exact 2x2 slice seams (x=80, y=64).
        let gp = b.push_path(PathData::rect([0.0, 0.0, 88.0, 76.0])).unwrap();
        let ts = Transform2D {
            m02: 36.0,
            m12: 26.0,
            ..Transform2D::identity()
        };
        b.push_cmd(PaintCmd::Glass {
            spec: GlassSpec {
                path: gp,
                fill_rule: PathFillRule::NonZero,
                transform: ts,
                params: GlassParams {
                    size: [88.0, 76.0],
                    corner_radii: [18.0; 4],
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
        if in_blur {
            b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
        }
        b.finish()
    };

    let render = |dl: &DisplayList, forced: Option<ForcedSlices>| -> RgbaImage {
        let mut ctx = GpuContext::new_headless_blocking().unwrap();
        ctx.forced_slices = forced;
        let mut pipes = GpuPipelines::new(&ctx.device);
        let mut pool = TexturePool::new(&ctx);
        let mut images = GpuImageCache::new(&ctx);
        let assets = TestAssets::default();
        let budget = RequestMemoryBudget::default();
        let mut diags = Vec::new();
        let target = GpuReplayTarget {
            viewport_ts: Transform2D::identity(),
            eff_scale: 1.0,
            target_size: [160, 128],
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
            height: 128,
            pixels,
            budget_guard: ReservationHandle::from_reservation(res),
        }
    };

    for (label, in_blur) in [
        ("sliced redrawn glass", false),
        ("sliced blurred-layer glass", true),
    ] {
        let dl = build_list(in_blur);
        let whole = render(&dl, None);
        let sliced = render(&dl, Some(ForcedSlices::Grid([2, 2])));
        assert_same_bytes(label, &sliced, &whole);
    }
}

#[test]
fn thirty_glasses_at_3x_stay_at_2x_supersampling_and_match_cpu() {
    if !require_gpu_or_skip("thirty_glasses_at_3x_stay_at_2x_supersampling_and_match_cpu") {
        return;
    }
    let mut nodes = Vec::new();
    let presets = [
        GlassCfg {
            refraction: 0.8,
            ..GlassCfg::default()
        },
        GlassCfg {
            refraction: 0.8,
            dispersion: 1.0,
            ..GlassCfg::default()
        },
        GlassCfg {
            light: 0.8,
            angle: 45.0,
            ..GlassCfg::default()
        },
        GlassCfg {
            frost: 6.0,
            ..GlassCfg::default()
        },
        GlassCfg {
            refraction: 0.8,
            bevel: 10.0,
            ..GlassCfg::default()
        },
        GlassCfg {
            refraction: 0.8,
            reflection: 20.0,
            ..GlassCfg::default()
        },
    ];
    for idx in 0..30 {
        let col = (idx % 6) as f32;
        let row = (idx / 6) as f32;
        let x = 40.0 + col * 256.0;
        let y = 40.0 + row * 300.0;
        nodes.push(filled(
            &format!("bar-a-{idx}"),
            NodeKind::Rectangle,
            [x - 8.0, y - 8.0, 20.0, 44.0],
            [0.0, 0.0, 0.0, 1.0],
        ));
        nodes.push(filled(
            &format!("bar-b-{idx}"),
            NodeKind::Rectangle,
            [x + 12.0, y - 8.0, 20.0, 44.0],
            [0.95, 0.1, 0.1, 1.0],
        ));
        let mut g = filled(
            &format!("glass-{idx}"),
            NodeKind::Frame,
            [x, y, 28.0, 28.0],
            [1.0, 1.0, 1.0, 0.1],
        );
        g.clips_content = true;
        g.corner_radii = CornerRadii::uniform(8.0);
        g.effects = vec![glass_effect(presets[idx % presets.len()])];
        nodes.push(g);
    }
    let mut scene = Scene::board(1600.0, 1600.0, nodes);
    scene.scale = 3.0;
    scene.rounding = FigmaRounding::Export;
    let gpu = scene.render(RenderBackend::Gpu);
    assert!(
        !has_diag(&gpu, "GpuSupersampleFallback"),
        "expected 2x supersampling without fallback, got {:?}",
        gpu.diagnostics
    );
    let cpu = scene.render(RenderBackend::Cpu);
    assert_same_bytes("30 glasses at 3x", &gpu.image, &cpu.image);
}

#[test]
fn glass_1000x1000_at_2x_reports_bounded_vram_and_cpu_memory() {
    if !require_gpu_or_skip("glass_1000x1000_at_2x_reports_bounded_vram_and_cpu_memory") {
        return;
    }
    let budget = RequestMemoryBudget::default();
    let mut b = DisplayListBuilder::new(
        [0.0, 0.0, 1000.0, 1000.0],
        Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        budget.clone(),
    )
    .unwrap();
    let left = b
        .push_path(PathData::rect([0.0, 0.0, 500.0, 1000.0]))
        .unwrap();
    b.push_cmd(PaintCmd::FillPath {
        path: left,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        node_size: [500.0, 1000.0],
        paint: ResolvedPaint::Solid(ColorRgba::new(0.1, 0.2, 0.8, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    let gp = b
        .push_path(PathData::rect([0.0, 0.0, 1000.0, 1000.0]))
        .unwrap();
    b.push_cmd(PaintCmd::Glass {
        spec: GlassSpec {
            path: gp,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            params: GlassParams {
                size: [1000.0, 1000.0],
                corner_radii: [24.0; 4],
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
    let dl = b.finish();

    let ctx = GpuContext::new_headless_blocking().unwrap();
    let mut pipes = GpuPipelines::new(&ctx.device);
    let mut pool = TexturePool::new(&ctx);
    let mut images = GpuImageCache::new(&ctx);
    let assets = TestAssets::default();
    let gpu_host_budget = RequestMemoryBudget::default();
    let mut diags = Vec::new();
    let target = GpuReplayTarget {
        viewport_ts: Transform2D {
            m00: 2.0,
            m11: 2.0,
            ..Transform2D::identity()
        },
        eff_scale: 2.0,
        target_size: [2000, 2000],
        background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        rounding: FigmaRounding::Export,
        look: BlurLook::DEFAULT,
    };
    let (_pixels, _res) = render_display_list_to_rgba_blocking(
        GpuReplayResources {
            ctx: &ctx,
            pipes: &mut pipes,
            pool: &mut pool,
            images: &mut images,
            assets: &assets,
            budget: &gpu_host_budget,
        },
        &dl,
        target,
        &mut diags,
    )
    .unwrap();
    let peak_vram = ctx.vram_budget().peak_bytes();
    eprintln!(
        "1000x1000@2x GPU peak VRAM = {} bytes ({:.1} MiB), host peak = {} bytes ({:.1} MiB), diags = {:?}",
        peak_vram,
        peak_vram as f64 / (1024.0 * 1024.0),
        gpu_host_budget.peak_bytes(),
        gpu_host_budget.peak_bytes() as f64 / (1024.0 * 1024.0),
        diags
    );
    assert!(
        !diags.iter().any(|d| d.code == "GpuSupersampleFallback"),
        "unexpected fallback: {diags:?}"
    );
    // Whole 4000x4000 2x SS frame (1024 MiB) + output (16 MiB) + 1 glass tile (~76 MiB) should stay well under 1.5 GiB.
    assert!(
        peak_vram < 1_600 * 1024 * 1024,
        "1000x1000@2x peak VRAM too high: {peak_vram} bytes"
    );

    // Also measure CPU peak memory on the same 1000x1000 glass at 2x (must stay at 2x SS within budget).
    let left_node = filled(
        "left",
        NodeKind::Rectangle,
        [0.0, 0.0, 500.0, 1000.0],
        [0.1, 0.2, 0.8, 1.0],
    );
    let mut g_node = filled(
        "glass",
        NodeKind::Frame,
        [0.0, 0.0, 1000.0, 1000.0],
        [1.0, 1.0, 1.0, 0.1],
    );
    g_node.clips_content = true;
    g_node.corner_radii = CornerRadii::uniform(24.0);
    g_node.effects = vec![glass_effect(GlassCfg {
        depth: 20.0,
        refraction: 0.8,
        dispersion: 0.5,
        light: 0.6,
        angle: 45.0,
        frost: 4.0,
        ..GlassCfg::default()
    })];
    let scene = Scene::board(1000.0, 1000.0, vec![left_node, g_node]);
    let shaper = CosmicTextShaper::new();
    let cpu_budget = RequestMemoryBudget::default();
    let cpu_opts = RasterOptions {
        scale: 2.0,
        background: scene.background,
        budget: cpu_budget.clone(),
        backend: RenderBackend::Cpu,
        rounding: FigmaRounding::Export,
        ..RasterOptions::default()
    };
    let cpu = Rasterizer::new_with_cosmic_shaper(
        &scene.doc,
        &scene.resolved,
        &scene.assets,
        &shaper,
        scene.icons.as_ref(),
    )
    .render_node(&scene.root, &cpu_opts)
    .unwrap();
    let cpu_peak = cpu_budget.peak_bytes();
    eprintln!(
        "1000x1000@2x CPU peak budget = {} bytes ({:.1} MiB), diags = {:?}",
        cpu_peak,
        cpu_peak as f64 / (1024.0 * 1024.0),
        cpu.diagnostics
    );
    assert!(
        !has_diag(&cpu, "SupersampleBudgetFallback"),
        "unexpected CPU fallback: {:?}",
        cpu.diagnostics
    );
}
