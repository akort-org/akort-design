//! GPU = CPU straight-byte parity for progressive layer and background blurs.

use std::collections::BTreeMap;

use akort_design::ir::{
    BlendMode, BlurKernel, BlurLook, ColorRgba, Effect, EffectKind, GradientStop, NodeId, NodeKind,
    Paint, PaintKind, PropertyValue, Transform2D, UnknownEffectRaw,
};
use akort_design::raster::RenderBackend;

use super::{Scene, assert_parity, assert_same_bytes, filled, node, require_gpu_or_skip};

pub(crate) fn progressive_effect(
    is_bg: bool,
    start_radius: f32,
    end_radius: f32,
    start: [f32; 2],
    end: [f32; 2],
) -> Effect {
    let pt = |[x, y]: [f32; 2]| {
        let mut m = BTreeMap::new();
        m.insert("x".to_owned(), PropertyValue::Float(f64::from(x)));
        m.insert("y".to_owned(), PropertyValue::Float(f64::from(y)));
        PropertyValue::Object(m)
    };
    let mut fields = BTreeMap::new();
    fields.insert(
        "blurOpType".to_owned(),
        PropertyValue::String("PROGRESSIVE".to_owned()),
    );
    fields.insert(
        "radius".to_owned(),
        PropertyValue::Float(f64::from(end_radius)),
    );
    fields.insert(
        "startRadius".to_owned(),
        PropertyValue::Float(f64::from(start_radius)),
    );
    fields.insert("startOffset".to_owned(), pt(start));
    fields.insert("endOffset".to_owned(), pt(end));
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::Exotic {
            kind: if is_bg {
                "BACKGROUND_BLUR"
            } else {
                "FOREGROUND_BLUR"
            }
            .to_owned(),
            raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(fields)),
        },
        color_token: None,
    }
}

fn split_fill() -> Paint {
    let stop = |position, c: f32| GradientStop {
        position,
        color: ColorRgba::new(c, c, c, 1.0),
        token_ref: None,
    };
    Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::GradientLinear {
            stops: vec![
                stop(0.0, 0.0),
                stop(0.5, 0.0),
                stop(0.5, 1.0),
                stop(1.0, 1.0),
            ],
            transform: Transform2D::identity(),
            interpolation: Default::default(),
        },
    }
}

fn layer_scene(rect: [f32; 4], start_r: f32, end_r: f32, start: [f32; 2], end: [f32; 2]) -> Scene {
    let mut item = node("item", NodeKind::Rectangle, rect);
    item.blend_mode = BlendMode::PassThrough;
    item.fills.push(split_fill());
    item.effects
        .push(progressive_effect(false, start_r, end_r, start, end));
    Scene::board(96.0, 80.0, vec![item])
}

#[test]
fn progressive_layer_blur_directions_and_edge_cases_match_cpu_and_gpu() {
    if !require_gpu_or_skip("progressive_layer_blur_directions_and_edge_cases_match_cpu_and_gpu") {
        return;
    }
    let cases = [
        (
            "vertical",
            [12.0, 8.0, 72.0, 64.0],
            0.0,
            12.0,
            [0.5, 0.0],
            [0.5, 1.0],
        ),
        (
            "horizontal",
            [12.0, 8.0, 72.0, 64.0],
            0.0,
            12.0,
            [0.0, 0.5],
            [1.0, 0.5],
        ),
        (
            "slanted",
            [12.0, 8.0, 72.0, 64.0],
            2.0,
            12.0,
            [0.0, 0.0],
            [1.0, 1.0],
        ),
        (
            "reversed",
            [12.0, 8.0, 72.0, 64.0],
            14.0,
            0.0,
            [0.5, 0.0],
            [0.5, 1.0],
        ),
        (
            "equal_radii",
            [12.0, 8.0, 72.0, 64.0],
            8.0,
            8.0,
            [0.5, 0.0],
            [0.5, 1.0],
        ),
        (
            "zero_axis",
            [12.0, 8.0, 72.0, 64.0],
            6.0,
            14.0,
            [0.5, 0.5],
            [0.5, 0.5],
        ),
        (
            "outside_offsets",
            [12.0, 8.0, 72.0, 64.0],
            0.0,
            10.0,
            [-0.5, 0.2],
            [1.5, 0.8],
        ),
        (
            "zero_radius",
            [12.0, 8.0, 72.0, 64.0],
            0.0,
            0.0,
            [0.5, 0.0],
            [0.5, 1.0],
        ),
        (
            "huge_radius",
            [12.0, 8.0, 72.0, 64.0],
            0.0,
            200.0,
            [0.5, 0.0],
            [0.5, 1.0],
        ),
        (
            "sticking_out",
            [-20.0, -10.0, 80.0, 70.0],
            0.0,
            12.0,
            [0.5, 0.0],
            [0.5, 1.0],
        ),
    ];
    for (name, rect, sr, er, s, e) in cases {
        let scene = layer_scene(rect, sr, er, s, e);
        assert_parity(name, &scene);
    }

    // Sharp-enabled tile path (m < 512 with min r <= 1.0): radius 16 at 4x -> Rc = 128, m = 256.
    let mut sharp = layer_scene([8.0, 8.0, 48.0, 48.0], 0.0, 16.0, [0.5, 0.0], [0.5, 1.0]);
    sharp.scale = 4.0;
    assert_parity("layer_sharp_tile_4x", &sharp);

    // Clear page.
    let mut clear = layer_scene([12.0, 8.0, 72.0, 64.0], 0.0, 10.0, [0.5, 0.0], [0.5, 1.0]);
    clear.background = None;
    assert_parity("layer_clear_page", &clear);

    // Faded group.
    let child = filled(
        "child",
        NodeKind::Rectangle,
        [8.0, 8.0, 40.0, 36.0],
        [0.1, 0.3, 0.8, 1.0],
    );
    let mut group = node("group", NodeKind::Frame, [16.0, 12.0, 64.0, 56.0]);
    group.opacity = 0.6;
    group.children = vec![NodeId::new("child")];
    group
        .effects
        .push(progressive_effect(false, 0.0, 10.0, [0.0, 0.0], [1.0, 1.0]));
    let faded = Scene::board(96.0, 80.0, vec![group]).with_nodes(vec![child]);
    assert_parity("layer_faded_group", &faded);

    // Gaussian kernel and dither=false: dither changes nothing on progressive blur.
    let mut gauss = layer_scene([12.0, 8.0, 72.0, 64.0], 0.0, 10.0, [0.5, 0.0], [0.5, 1.0]);
    gauss.look = BlurLook {
        kernel: BlurKernel::Gaussian,
        dither: true,
    };
    assert_parity("layer_gaussian", &gauss);

    // Dither=on vs dither=off changes nothing on the progressive blur itself (use solid fill, which has no gradient dither).
    let solid_scene = |dither: bool| {
        let mut r = filled(
            "item",
            NodeKind::Rectangle,
            [12.0, 8.0, 72.0, 64.0],
            [0.2, 0.4, 0.7, 1.0],
        );
        r.effects
            .push(progressive_effect(false, 0.0, 10.0, [0.5, 0.0], [0.5, 1.0]));
        let mut s = Scene::board(96.0, 80.0, vec![r]);
        s.look.dither = dither;
        s
    };
    let on = solid_scene(true).render(RenderBackend::Gpu);
    let off = solid_scene(false).render(RenderBackend::Gpu);
    assert_same_bytes("layer_dither_no_effect", &on.image, &off.image);
}

#[test]
fn progressive_layer_sharp_tile_gpu_matches_cpu() {
    let mut r = filled(
        "item",
        NodeKind::Rectangle,
        [6.0, 6.0, 28.0, 24.0],
        [0.0, 0.0, 0.0, 1.0],
    );
    r.effects
        .push(progressive_effect(false, 0.0, 16.0, [0.0, 0.0], [1.0, 1.0]));
    let mut s = Scene::board(40.0, 36.0, vec![r]);
    s.scale = 4.0;
    s.rounding = akort_design::ir::FigmaRounding::Export;
    let cpu = s.render(RenderBackend::Cpu);
    let gpu = s.render(RenderBackend::Gpu);
    assert_same_bytes("layer_sharp_tile_slanted_4x", &cpu.image, &gpu.image);
}

#[test]
fn progressive_background_blur_matches_cpu_and_gpu() {
    let make_bg_scene = |start_r: f32, end_r: f32, s_off: [f32; 2], e_off: [f32; 2]| {
        let mut stripe1 = filled(
            "s1",
            NodeKind::Rectangle,
            [0.0, 0.0, 48.0, 80.0],
            [0.1, 0.2, 0.8, 1.0],
        );
        let mut stripe2 = filled(
            "s2",
            NodeKind::Rectangle,
            [48.0, 0.0, 48.0, 80.0],
            [0.9, 0.25, 0.15, 1.0],
        );
        let mut bar = filled(
            "bar",
            NodeKind::Rectangle,
            [0.0, 34.0, 96.0, 12.0],
            [0.95, 0.85, 0.1, 1.0],
        );
        stripe1.opacity = 1.0;
        stripe2.opacity = 1.0;
        bar.opacity = 1.0;
        let mut glass = filled(
            "glass",
            NodeKind::Rectangle,
            [12.0, 10.0, 72.0, 60.0],
            [1.0, 1.0, 1.0, 0.2],
        );
        glass
            .effects
            .push(progressive_effect(true, start_r, end_r, s_off, e_off));
        Scene::board(96.0, 80.0, vec![stripe1, stripe2, bar, glass])
    };

    let cases = [
        ("bg_vertical", 0.0, 12.0, [0.5, 0.0], [0.5, 1.0]),
        ("bg_horizontal", 0.0, 12.0, [0.0, 0.5], [1.0, 0.5]),
        ("bg_slanted", 2.0, 12.0, [0.0, 0.0], [1.0, 1.0]),
        ("bg_reversed", 12.0, 0.0, [0.5, 0.0], [0.5, 1.0]),
        ("bg_equal", 8.0, 8.0, [0.5, 0.0], [0.5, 1.0]),
        ("bg_zero_axis", 6.0, 12.0, [0.5, 0.5], [0.5, 0.5]),
        ("bg_outside_offsets", 0.0, 12.0, [0.5, -0.25], [0.5, 1.25]),
        ("bg_zero_radius", 0.0, 0.0, [0.5, 0.0], [0.5, 1.0]),
    ];
    for (name, sr, er, so, eo) in cases {
        let s = make_bg_scene(sr, er, so, eo);
        let cpu = s.render(RenderBackend::Cpu);
        let gpu = s.render(RenderBackend::Gpu);
        assert_same_bytes(name, &cpu.image, &gpu.image);
    }

    // Round clip around progressive background blur.
    {
        let bg = filled(
            "bg",
            NodeKind::Rectangle,
            [0.0, 0.0, 48.0, 80.0],
            [0.15, 0.6, 0.25, 1.0],
        );
        let mut glass = filled(
            "glass",
            NodeKind::Rectangle,
            [10.0, 10.0, 60.0, 60.0],
            [1.0, 1.0, 1.0, 0.2],
        );
        glass
            .effects
            .push(progressive_effect(true, 0.0, 10.0, [0.5, 0.0], [0.5, 1.0]));
        let mut clip = node("clip", NodeKind::Frame, [8.0, 8.0, 64.0, 64.0]);
        clip.clips_content = true;
        clip.corner_radii = akort_design::ir::CornerRadii::uniform(12.0);
        clip.children = vec![NodeId::new("bg"), NodeId::new("glass")];
        let mut s = Scene::board(80.0, 80.0, vec![clip]);
        s.doc.nodes.insert(NodeId::new("bg"), bg);
        s.doc.nodes.insert(NodeId::new("glass"), glass);
        let cpu = s.render(RenderBackend::Cpu);
        let gpu = s.render(RenderBackend::Gpu);
        assert_same_bytes("bg_round_clip", &cpu.image, &gpu.image);
    }

    // Over a clear page (canvas fallback path).
    {
        let mut s = make_bg_scene(0.0, 10.0, [0.5, 0.0], [0.5, 1.0]);
        s.background = None;
        let cpu = s.render(RenderBackend::Cpu);
        let gpu = s.render(RenderBackend::Gpu);
        assert_same_bytes("bg_clear_page", &cpu.image, &gpu.image);
    }

    // Sticking out of the canvas + huge radius on progressive background blur.
    {
        let s1 = filled(
            "s1",
            NodeKind::Rectangle,
            [0.0, 0.0, 48.0, 80.0],
            [0.1, 0.3, 0.8, 1.0],
        );
        let s2 = filled(
            "s2",
            NodeKind::Rectangle,
            [48.0, 0.0, 48.0, 80.0],
            [0.9, 0.2, 0.1, 1.0],
        );
        let mut glass = filled(
            "glass",
            NodeKind::Rectangle,
            [-20.0, -10.0, 80.0, 70.0],
            [1.0, 1.0, 1.0, 0.2],
        );
        glass
            .effects
            .push(progressive_effect(true, 0.0, 12.0, [0.5, 0.0], [0.5, 1.0]));
        let s = Scene::board(96.0, 80.0, vec![s1, s2, glass]);
        let cpu = s.render(RenderBackend::Cpu);
        let gpu = s.render(RenderBackend::Gpu);
        assert_same_bytes("bg_sticking_out", &cpu.image, &gpu.image);
    }
    {
        let s = make_bg_scene(0.0, 120.0, [0.5, 0.0], [0.5, 1.0]);
        let cpu = s.render(RenderBackend::Cpu);
        let gpu = s.render(RenderBackend::Gpu);
        assert_same_bytes("bg_huge_radius", &cpu.image, &gpu.image);
    }

    // Inside a faded group.
    {
        let bg = filled(
            "bg",
            NodeKind::Rectangle,
            [0.0, 0.0, 48.0, 80.0],
            [0.2, 0.2, 0.9, 1.0],
        );
        let mut glass = filled(
            "glass",
            NodeKind::Rectangle,
            [12.0, 10.0, 72.0, 60.0],
            [1.0, 1.0, 1.0, 0.25],
        );
        glass
            .effects
            .push(progressive_effect(true, 0.0, 10.0, [0.5, 0.0], [0.5, 1.0]));
        let mut group = node("faded", NodeKind::Group, [0.0, 0.0, 96.0, 80.0]);
        group.opacity = 0.6;
        group.children = vec![NodeId::new("glass")];
        let mut s = Scene::board(96.0, 80.0, vec![bg, group]);
        s.doc.nodes.insert(NodeId::new("glass"), glass);
        let cpu = s.render(RenderBackend::Cpu);
        let gpu = s.render(RenderBackend::Gpu);
        assert_same_bytes("bg_faded_group", &cpu.image, &gpu.image);
    }

    // Sharp-tile 4x progressive background blur (banded CPU vs GPU).
    for (label, sr, er, scale) in [
        ("bg_sharp_tile_4x", 0.0, 8.0, 4.0),
        ("bg_sharp_tile_4x_r2", 0.0, 2.0, 4.0),
        ("bg_even_4x", 8.0, 8.0, 4.0),
    ] {
        let bg1 = filled(
            "b1",
            NodeKind::Rectangle,
            [0.0, 0.0, 20.0, 36.0],
            [0.0, 0.0, 0.0, 1.0],
        );
        let bg2 = filled(
            "b2",
            NodeKind::Rectangle,
            [20.0, 0.0, 20.0, 36.0],
            [1.0, 1.0, 1.0, 1.0],
        );
        let mut glass = filled(
            "glass",
            NodeKind::Rectangle,
            [6.0, 6.0, 28.0, 24.0],
            [1.0, 1.0, 1.0, 0.15],
        );
        glass
            .effects
            .push(progressive_effect(true, sr, er, [0.5, 0.0], [0.5, 1.0]));
        let mut s = Scene::board(40.0, 36.0, vec![bg1, bg2, glass]);
        s.scale = scale;
        let cpu = s.render(RenderBackend::Cpu);
        let gpu = s.render(RenderBackend::Gpu);
        assert_same_bytes(label, &cpu.image, &gpu.image);
    }

    // Gaussian kernel & dither no-op on progressive background blur.
    {
        let mut s = make_bg_scene(0.0, 10.0, [0.5, 0.0], [0.5, 1.0]);
        s.look.kernel = BlurKernel::Gaussian;
        let cpu = s.render(RenderBackend::Cpu);
        let gpu = s.render(RenderBackend::Gpu);
        assert_same_bytes("bg_gaussian", &cpu.image, &gpu.image);
    }
    {
        let mut on = make_bg_scene(0.0, 10.0, [0.5, 0.0], [0.5, 1.0]);
        on.look.dither = true;
        let mut off = make_bg_scene(0.0, 10.0, [0.5, 0.0], [0.5, 1.0]);
        off.look.dither = false;
        let a = on.render(RenderBackend::Gpu);
        let b = off.render(RenderBackend::Gpu);
        assert_same_bytes("bg_dither_no_effect", &a.image, &b.image);
    }
}

#[test]
fn progressive_layer_blur_with_shadows_matches_cpu_and_gpu() {
    let mut card = filled(
        "card",
        NodeKind::Rectangle,
        [24.0, 20.0, 64.0, 56.0],
        [0.2, 0.45, 0.9, 1.0],
    );
    card.corner_radii = akort_design::ir::CornerRadii::uniform(10.0);
    card.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: ColorRgba::new(0.0, 0.0, 0.0, 0.55),
            offset_x: 6.0,
            offset_y: 8.0,
            radius: 6.0,
            spread: 0.0,
            show_shadow_behind_node: false,
        },
        color_token: None,
    });
    card.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::InnerShadow {
            color: ColorRgba::new(1.0, 1.0, 1.0, 0.5),
            offset_x: 0.0,
            offset_y: 3.0,
            radius: 4.0,
            spread: 0.0,
        },
        color_token: None,
    });
    card.effects
        .push(progressive_effect(false, 0.0, 10.0, [0.5, 0.0], [0.5, 1.0]));

    let s = Scene::board(120.0, 112.0, vec![card]);
    let cpu = s.render(RenderBackend::Cpu);
    let gpu = s.render(RenderBackend::Gpu);
    assert_same_bytes("layer_with_drop_and_inner_shadow", &cpu.image, &gpu.image);

    // Shadow offset (6, 8) + blur reaches below y=76; verify blurred shadow is painted there.
    let w = cpu.image.width as usize;
    let below_shadow = &cpu.image.pixels[(86 * w + 60) * 4..(86 * w + 60) * 4 + 4];
    assert!(
        below_shadow[0] < 250 || below_shadow[1] < 250 || below_shadow[2] < 250,
        "expected drop shadow blurred below card, got {below_shadow:?}"
    );
}

#[test]
fn progressive_bg_blur_includes_shapes_touching_glass_box() {
    if !require_gpu_or_skip("progressive_bg_blur_includes_shapes_touching_glass_box") {
        return;
    }
    let make_scene = |scale: f32, start_r: f32, end_r: f32| {
        let board_bg = filled(
            "board_bg",
            NodeKind::Rectangle,
            [0.0, 0.0, 100.0, 80.0],
            [1.0, 1.0, 1.0, 1.0],
        );
        let abutting = filled(
            "abutting",
            NodeKind::Rectangle,
            [0.0, 0.0, 40.0, 80.0],
            [1.0, 0.0, 0.0, 1.0],
        );
        let mut glass = filled(
            "glass",
            NodeKind::Rectangle,
            [40.0, 10.0, 50.0, 60.0],
            [1.0, 1.0, 1.0, 0.01],
        );
        glass.effects.push(progressive_effect(
            true,
            start_r,
            end_r,
            [0.5, 0.0],
            [0.5, 1.0],
        ));
        let mut s = Scene::board(100.0, 80.0, vec![board_bg, abutting, glass]);
        s.scale = scale;
        s.background = None;
        s.doc.pages = vec![akort_design::ir::PageMeta {
            id: "page".into(),
            background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            background_token: None,
            root_children: vec![s.root.clone()],
            ..akort_design::ir::PageMeta::default()
        }];
        s
    };

    // 1x with start_r=1.1, end_r=64 (m=256, h=2, any_sharp=false): pure Wanted::Border cell read at (40, 10).
    let s1 = make_scene(1.0, 1.1, 64.0);
    let (gpu1, cpu1) = assert_parity("bg_touching_border_1x", &s1);
    assert_same_bytes("bg_touching_border_1x", &gpu1.image, &cpu1.image);
    let px1 = crate::pixel_at(&cpu1.image, 40, 10);
    assert!(
        px1[0] >= px1[1].saturating_add(5),
        "1x blurred border edge at (40, 10) missed abutting red shape: {px1:?}"
    );

    // 4x with start_r=0, end_r=16 (m=256, h=2, any_sharp=true): tests sharp_at(-1, 0) at y=42 and border cell at y=56.
    let s4 = make_scene(4.0, 0.0, 16.0);
    let (gpu4, cpu4) = assert_parity("bg_touching_sharp_4x", &s4);
    assert_same_bytes("bg_touching_sharp_4x", &gpu4.image, &cpu4.image);
    let px4_top = crate::pixel_at(&cpu4.image, 160, 42);
    assert!(
        px4_top[0] >= px4_top[1].saturating_add(12),
        "4x sharp edge at (160, 42) missed abutting red shape: {px4_top:?}"
    );
    let px4_blur = crate::pixel_at(&cpu4.image, 160, 56);
    assert!(
        px4_blur[0] >= px4_blur[1].saturating_add(3),
        "4x blurred border edge at (160, 56) missed abutting red shape: {px4_blur:?}"
    );
}

#[test]
fn progressive_bg_blur_standalone_export_matches_whole_page_crop() {
    if !require_gpu_or_skip("progressive_bg_blur_standalone_export_matches_whole_page_crop") {
        return;
    }
    let make_nodes = |[bw, bh]: [f32; 2], [gx, gy]: [f32; 2], start_r: f32, end_r: f32| {
        let board_bg = filled(
            "board_bg",
            NodeKind::Rectangle,
            [0.0, 0.0, bw, bh],
            [1.0, 1.0, 1.0, 1.0],
        );
        let abutting = filled(
            "abutting",
            NodeKind::Rectangle,
            [0.0, 0.0, gx, bh],
            [1.0, 0.0, 0.0, 1.0],
        );
        let mut glass = filled(
            "glass",
            NodeKind::Rectangle,
            [gx, gy, 50.0, 60.0],
            [1.0, 1.0, 1.0, 0.01],
        );
        glass.effects.push(progressive_effect(
            true,
            start_r,
            end_r,
            [0.5, 0.0],
            [0.5, 1.0],
        ));
        (board_bg, abutting, glass)
    };
    let crop = |img: &akort_design::ir::RgbaImage, x0: u32, y0: u32, w: u32, h: u32| {
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for y in y0..y0 + h {
            let start = ((y * img.width + x0) * 4) as usize;
            pixels.extend_from_slice(&img.pixels[start..start + (w * 4) as usize]);
        }
        akort_design::ir::RgbaImage {
            width: w,
            height: h,
            pixels,
            budget_guard: Default::default(),
        }
    };

    // Align the 4x sharp glass to a 512-texel tile origin (64 px * 8 = 512) so whole and standalone share tile clamping.
    for (name, scale, board, origin, start_r, end_r) in [
        (
            "standalone_border_1x",
            1.0_f32,
            [100.0, 80.0],
            [40.0, 10.0],
            1.1_f32,
            64.0_f32,
        ),
        (
            "standalone_sharp_4x",
            4.0_f32,
            [128.0, 136.0],
            [64.0, 64.0],
            0.0_f32,
            16.0_f32,
        ),
    ] {
        let (bg, strip, glass) = make_nodes(board, origin, start_r, end_r);
        let mut whole = Scene::board(
            board[0],
            board[1],
            vec![bg.clone(), strip.clone(), glass.clone()],
        );
        whole.scale = scale;
        whole.background = None;
        whole.doc.pages = vec![akort_design::ir::PageMeta {
            id: "page".into(),
            background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            background_token: None,
            root_children: vec![whole.root.clone()],
            ..akort_design::ir::PageMeta::default()
        }];
        let (whole_gpu, whole_cpu) = assert_parity(&format!("{name}_whole"), &whole);
        assert_same_bytes(&format!("{name}_whole"), &whole_gpu.image, &whole_cpu.image);

        let s = scale as u32;
        let expected = crop(
            &whole_cpu.image,
            origin[0] as u32 * s,
            origin[1] as u32 * s,
            50 * s,
            60 * s,
        );

        let mut standalone = Scene::board(board[0], board[1], vec![]);
        standalone.doc.nodes.clear();
        standalone.doc.nodes.insert(bg.id.clone(), bg);
        standalone.doc.nodes.insert(strip.id.clone(), strip);
        standalone.doc.nodes.insert(glass.id.clone(), glass);
        standalone.root = NodeId::new("glass");
        standalone.scale = scale;
        standalone.background = None;
        standalone.doc.pages = vec![akort_design::ir::PageMeta {
            id: "page".into(),
            background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            background_token: None,
            root_children: vec![
                NodeId::new("board_bg"),
                NodeId::new("abutting"),
                NodeId::new("glass"),
            ],
            ..akort_design::ir::PageMeta::default()
        }];
        let (solo_gpu, solo_cpu) = assert_parity(name, &standalone);
        assert_same_bytes(name, &solo_gpu.image, &solo_cpu.image);
        assert_same_bytes(&format!("{name}_vs_crop"), &solo_cpu.image, &expected);
        let any_red_tint = (0..60 * s).any(|y| {
            let px = crate::pixel_at(&solo_cpu.image, 0, y);
            px[0] >= px[1].saturating_add(3)
        });
        assert!(
            any_red_tint,
            "{name}: abutting red sibling must tint left border"
        );
    }
}

#[test]
fn progressive_bg_blur_standalone_downscaled_matches_whole_page_crop() {
    if !require_gpu_or_skip("progressive_bg_blur_standalone_downscaled_matches_whole_page_crop") {
        return;
    }
    let crop = |img: &akort_design::ir::RgbaImage, x0: u32, y0: u32, w: u32, h: u32| {
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for y in y0..y0 + h {
            let start = ((y * img.width + x0) * 4) as usize;
            pixels.extend_from_slice(&img.pixels[start..start + (w * 4) as usize]);
        }
        akort_design::ir::RgbaImage {
            width: w,
            height: h,
            pixels,
            budget_guard: Default::default(),
        }
    };

    // Case 1 (reviewer's case): scale = 1/128, radius = 7, red sibling 6..9 design px outside glass.
    // Case 2 (thumbnail scale): scale = 0.1, radius = 0..640 (m = 256, h = 2 texels = 10 design px), red sibling 6..10 design px outside glass.
    let cases = [
        (
            "scale_1_128_r7",
            1.0_f32 / 128.0,
            [2048.0_f32, 1024.0],
            [1015.0_f32, 0.0, 3.0, 1024.0],
            [1024.0_f32, 256.0, 512.0, 512.0],
            (8_u32, 2_u32, 4_u32, 4_u32),
            (7.0_f32, 7.0_f32),
        ),
        (
            "scale_0_1_thumb",
            0.1_f32,
            [1000.0_f32, 800.0],
            [390.0_f32, 0.0, 4.0, 800.0],
            [400.0_f32, 100.0, 500.0, 600.0],
            (40_u32, 10_u32, 50_u32, 60_u32),
            (0.0_f32, 640.0_f32),
        ),
    ];

    for (name, scale, [pw, ph], strip_rect, glass_rect, (cx, cy, cw, ch), (start_r, end_r)) in cases
    {
        let board_bg = filled(
            "board_bg",
            NodeKind::Rectangle,
            [0.0, 0.0, pw, ph],
            [1.0, 1.0, 1.0, 1.0],
        );
        let strip = filled(
            "strip",
            NodeKind::Rectangle,
            strip_rect,
            [1.0, 0.0, 0.0, 1.0],
        );
        let mut glass = filled(
            "glass",
            NodeKind::Rectangle,
            glass_rect,
            [1.0, 1.0, 1.0, 0.01],
        );
        glass.effects.push(progressive_effect(
            true,
            start_r,
            end_r,
            [0.5, 0.0],
            [0.5, 1.0],
        ));

        let mut whole = Scene::board(pw, ph, vec![board_bg.clone(), strip.clone(), glass.clone()]);
        whole.scale = scale;
        whole.background = None;
        whole.doc.pages = vec![akort_design::ir::PageMeta {
            id: "page".into(),
            background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            background_token: None,
            root_children: vec![whole.root.clone()],
            ..akort_design::ir::PageMeta::default()
        }];
        let (whole_gpu, whole_cpu) = assert_parity(&format!("{name}_whole"), &whole);
        assert_same_bytes(&format!("{name}_whole"), &whole_gpu.image, &whole_cpu.image);
        let expected = crop(&whole_cpu.image, cx, cy, cw, ch);

        let mut standalone = Scene::board(pw, ph, vec![]);
        standalone.doc.nodes.clear();
        standalone.doc.nodes.insert(board_bg.id.clone(), board_bg);
        standalone.doc.nodes.insert(strip.id.clone(), strip);
        standalone.doc.nodes.insert(glass.id.clone(), glass);
        standalone.root = NodeId::new("glass");
        standalone.scale = scale;
        standalone.background = None;
        standalone.doc.pages = vec![akort_design::ir::PageMeta {
            id: "page".into(),
            background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            background_token: None,
            root_children: vec![
                NodeId::new("board_bg"),
                NodeId::new("strip"),
                NodeId::new("glass"),
            ],
            ..akort_design::ir::PageMeta::default()
        }];
        let (solo_gpu, solo_cpu) = assert_parity(name, &standalone);
        assert_same_bytes(name, &solo_gpu.image, &solo_cpu.image);
        assert_same_bytes(&format!("{name}_vs_crop"), &solo_cpu.image, &expected);

        // Verify the sibling outside the glass box actually affected the left border edge.
        let any_red_tint = (0..ch).any(|y| {
            let px = crate::pixel_at(&solo_cpu.image, 0, y);
            px[0] > px[1]
        });
        assert!(
            any_red_tint,
            "{name}: expected red sibling to tint at least one left border pixel"
        );
    }
}
