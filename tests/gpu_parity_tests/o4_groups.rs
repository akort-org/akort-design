//! CPU vs GPU byte-exact parity tests for D8 blurred pass-through groups and E1 turned glass.

use akort_design::ir::{
    BlendMode, ColorRgba, EffectKind, FigmaRounding, NodeId, NodeKind, PageMeta, Transform2D,
};
use akort_design::raster::{RasterOptions, Rasterizer, RenderBackend};
use akort_design::text_icons::CosmicTextShaper;

use super::{
    Scene, assert_parity, assert_same_bytes, effect, filled, node, pixel_at, require_gpu_or_skip,
};

fn rot_around(deg: f32, cx: f32, cy: f32, w: f32, h: f32) -> Transform2D {
    let r = deg.to_radians();
    let (c, s) = (r.cos(), r.sin());
    let (hx, hy) = (w * 0.5, h * 0.5);
    Transform2D {
        m00: c,
        m01: -s,
        m02: cx - (c * hx - s * hy),
        m10: s,
        m11: c,
        m12: cy - (s * hx + c * hy),
    }
}

#[test]
fn blurred_passthrough_group_cpu_gpu_parity_over_clear_and_orange() {
    if !require_gpu_or_skip("blurred_passthrough_group_cpu_gpu_parity") {
        return;
    }
    for (bg_name, bg) in [
        ("clear", None),
        ("orange", Some(ColorRgba::new(1.0, 0.5, 0.25, 1.0))),
    ] {
        for opacity in [1.0_f32, 0.5, 0.3] {
            let mut group = node("grp", NodeKind::Frame, [0.0, 0.0, 140.0, 140.0]);
            group.blend_mode = BlendMode::PassThrough;
            group.opacity = opacity;
            group.effects = vec![effect(EffectKind::LayerBlur { radius: 8.0 })];
            group.children = vec!["r1".into(), "r2".into()];

            let r1 = filled(
                "r1",
                NodeKind::Rectangle,
                [24.0, 24.0, 60.0, 60.0],
                [0.85, 0.2, 0.15, 1.0],
            );
            let r2 = filled(
                "r2",
                NodeKind::Rectangle,
                [56.0, 56.0, 60.0, 60.0],
                [0.15, 0.55, 0.9, 1.0],
            );

            let mut scene = Scene::board(140.0, 140.0, vec![group]);
            scene = scene.with_nodes(vec![r1, r2]);
            scene.background = bg;
            scene.rounding = FigmaRounding::Export;
            let _ = assert_parity(&format!("d8_{bg_name}_op{opacity}"), &scene);
        }
    }
}

#[test]
fn turned_glass_cpu_gpu_parity_oblique_and_near_axis() {
    if !require_gpu_or_skip("turned_glass_cpu_gpu_parity") {
        return;
    }
    for (deg, radius) in [(0.1_f32, 8.0_f32), (20.0, 8.0), (45.0, 8.0), (20.0, 4.0)] {
        let mut frame = filled(
            "bg",
            NodeKind::Rectangle,
            [0.0, 0.0, 180.0, 180.0],
            [0.0, 0.0, 0.0, 1.0],
        );
        frame.blend_mode = BlendMode::Normal;

        let mut line = filled(
            "line",
            NodeKind::Rectangle,
            [0.0, 0.0, 1.0, 160.0],
            [1.0, 1.0, 1.0, 1.0],
        );
        line.transform = rot_around(deg, 90.0, 90.0, 1.0, 160.0);

        let mut glass = filled(
            "glass",
            NodeKind::Rectangle,
            [0.0, 0.0, 110.0, 110.0],
            [1.0, 1.0, 1.0, 0.01],
        );
        glass.transform = rot_around(deg, 90.0, 90.0, 110.0, 110.0);
        glass.effects = vec![effect(EffectKind::BackgroundBlur { radius })];

        let mut scene = Scene::board(180.0, 180.0, vec![frame, line, glass]);
        scene.background = None;
        scene.rounding = FigmaRounding::Export;
        scene.doc.pages = vec![PageMeta {
            id: "page".into(),
            background: Some(ColorRgba::new(0.0, 0.0, 0.0, 1.0)),
            background_token: None,
            root_children: vec![scene.root.clone()],
            ..PageMeta::default()
        }];
        let (gpu, cpu) = assert_parity(&format!("e1_deg{deg}_r{radius}"), &scene);
        assert!(
            gpu.diagnostics
                .iter()
                .all(|d| d.code != "BlurKernelApproximation"),
            "unexpected approximation diagnostic on gpu: {:?}",
            gpu.diagnostics
        );
        assert!(
            cpu.diagnostics
                .iter()
                .all(|d| d.code != "BlurKernelApproximation"),
            "unexpected approximation diagnostic on cpu: {:?}",
            cpu.diagnostics
        );
        if (deg - 45.0).abs() < 1e-3 && (radius - 8.0).abs() < 1e-3 {
            let center = pixel_at(&gpu.image, 90, 90);
            assert!(
                center[0] >= 31,
                "expected redrawn turned blur path (peak >= 31, canvas fallback gives 28): {center:?}"
            );
        }
    }
}

#[test]
fn multi_tile_turned_glass_30_13_deg_matches_across_cpu_bands_and_gpu() {
    if !require_gpu_or_skip("multi_tile_turned_glass_30_13_deg") {
        return;
    }
    let deg = 30.13_f32;
    let side = 340.0_f32;
    let mut frame = filled(
        "bg",
        NodeKind::Rectangle,
        [0.0, 0.0, side, side],
        [0.0, 0.0, 0.0, 1.0],
    );
    frame.blend_mode = BlendMode::Normal;

    // Centered at (256, 256) so 2x supersampled coordinates cross both x=512 and y=512 tile boundaries,
    // while 340 px height splits CPU supersampling across multiple bands.
    let mut line = filled(
        "line",
        NodeKind::Rectangle,
        [0.0, 0.0, 1.0, 260.0],
        [1.0, 1.0, 1.0, 1.0],
    );
    line.transform = rot_around(deg, 256.0, 256.0, 1.0, 260.0);

    let mut glass = filled(
        "glass",
        NodeKind::Rectangle,
        [0.0, 0.0, 160.0, 160.0],
        [1.0, 1.0, 1.0, 0.01],
    );
    glass.transform = rot_around(deg, 256.0, 256.0, 160.0, 160.0);
    glass.effects = vec![effect(EffectKind::BackgroundBlur { radius: 8.0 })];

    let mut scene = Scene::board(side, side, vec![frame, line, glass]);
    scene.background = None;
    scene.rounding = FigmaRounding::Export;
    scene.doc.pages = vec![PageMeta {
        id: "page".into(),
        background: Some(ColorRgba::new(0.0, 0.0, 0.0, 1.0)),
        background_token: None,
        root_children: vec![scene.root.clone()],
        ..PageMeta::default()
    }];
    let (gpu, _) = assert_parity("e1_multi_tile_30_13_deg", &scene);
    let center = pixel_at(&gpu.image, 256, 256);
    assert!(
        center[0] >= 30,
        "expected turned blur peak across tile seam at (256,256): {center:?}"
    );
}

#[test]
fn turned_glass_on_whole_page_runs_turned_passes_on_cpu_and_gpu() {
    if !require_gpu_or_skip("turned_glass_on_whole_page_runs_turned_passes") {
        return;
    }
    let deg = 45.0_f32;
    let mut frame = filled(
        "bg",
        NodeKind::Rectangle,
        [0.0, 0.0, 180.0, 180.0],
        [0.0, 0.0, 0.0, 1.0],
    );
    frame.blend_mode = BlendMode::Normal;

    let mut line = filled(
        "line",
        NodeKind::Rectangle,
        [0.0, 0.0, 1.0, 160.0],
        [1.0, 1.0, 1.0, 1.0],
    );
    line.transform = rot_around(deg, 90.0, 90.0, 1.0, 160.0);

    let mut glass = filled(
        "glass",
        NodeKind::Rectangle,
        [0.0, 0.0, 110.0, 110.0],
        [1.0, 1.0, 1.0, 0.01],
    );
    glass.transform = rot_around(deg, 90.0, 90.0, 110.0, 110.0);
    glass.effects = vec![effect(EffectKind::BackgroundBlur { radius: 8.0 })];

    let mut scene = Scene::board(180.0, 180.0, vec![frame, line, glass]);
    let page_id = NodeId::new("page");
    scene.doc.pages = vec![PageMeta {
        id: page_id.clone(),
        background: Some(ColorRgba::new(0.0, 0.0, 0.0, 1.0)),
        background_token: None,
        root_children: vec![scene.root.clone()],
        ..PageMeta::default()
    }];
    let shaper = CosmicTextShaper::new();
    let render = |backend: RenderBackend| {
        let opts = RasterOptions {
            scale: 1.0,
            background: Some(ColorRgba::new(0.0, 0.0, 0.0, 1.0)),
            backend,
            rounding: FigmaRounding::Export,
            ..RasterOptions::default()
        };
        Rasterizer::new_with_cosmic_shaper(
            &scene.doc,
            &scene.resolved,
            &scene.assets,
            &shaper,
            scene.icons.as_ref(),
        )
        .render_page(&page_id, &opts)
        .unwrap()
    };
    let gpu = render(RenderBackend::Gpu);
    let cpu = render(RenderBackend::Cpu);
    assert_same_bytes("whole-page turned glass", &gpu.image, &cpu.image);
    // Compare against node export (which runs the redrawn turned blur path): at 45 deg center (90,90),
    // upright canvas-axis blur spreads wider along X/Y (5-6 levels darker) than the rotated blur.
    let node_out = Rasterizer::new_with_cosmic_shaper(
        &scene.doc,
        &scene.resolved,
        &scene.assets,
        &shaper,
        scene.icons.as_ref(),
    )
    .render_node(
        &scene.root,
        &RasterOptions {
            scale: 1.0,
            background: None,
            backend: RenderBackend::Gpu,
            rounding: FigmaRounding::Export,
            ..RasterOptions::default()
        },
    )
    .unwrap();
    assert_same_bytes(
        "whole-page vs node turned glass",
        &gpu.image,
        &node_out.image,
    );
    let page_center = pixel_at(&gpu.image, 90, 90);
    assert!(
        page_center[0] >= 31,
        "expected rotated blur peak >= 31 at 45 deg center: page={page_center:?}"
    );
}
