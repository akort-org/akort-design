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

fn layer_scene(
    rect: [f32; 4],
    start_r: f32,
    end_r: f32,
    start: [f32; 2],
    end: [f32; 2],
) -> Scene {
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
        ("vertical", [12.0, 8.0, 72.0, 64.0], 0.0, 12.0, [0.5, 0.0], [0.5, 1.0]),
        ("horizontal", [12.0, 8.0, 72.0, 64.0], 0.0, 12.0, [0.0, 0.5], [1.0, 0.5]),
        ("slanted", [12.0, 8.0, 72.0, 64.0], 2.0, 12.0, [0.0, 0.0], [1.0, 1.0]),
        ("reversed", [12.0, 8.0, 72.0, 64.0], 14.0, 0.0, [0.5, 0.0], [0.5, 1.0]),
        ("equal_radii", [12.0, 8.0, 72.0, 64.0], 8.0, 8.0, [0.5, 0.0], [0.5, 1.0]),
        ("zero_axis", [12.0, 8.0, 72.0, 64.0], 6.0, 14.0, [0.5, 0.5], [0.5, 0.5]),
        ("outside_offsets", [12.0, 8.0, 72.0, 64.0], 0.0, 10.0, [-0.5, 0.2], [1.5, 0.8]),
        ("zero_radius", [12.0, 8.0, 72.0, 64.0], 0.0, 0.0, [0.5, 0.0], [0.5, 1.0]),
        ("huge_radius", [12.0, 8.0, 72.0, 64.0], 0.0, 200.0, [0.5, 0.0], [0.5, 1.0]),
        ("sticking_out", [-20.0, -10.0, 80.0, 70.0], 0.0, 12.0, [0.5, 0.0], [0.5, 1.0]),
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
    let child = filled("child", NodeKind::Rectangle, [8.0, 8.0, 40.0, 36.0], [0.1, 0.3, 0.8, 1.0]);
    let mut group = node("group", NodeKind::Frame, [16.0, 12.0, 64.0, 56.0]);
    group.opacity = 0.6;
    group.children = vec![NodeId::new("child")];
    group.effects.push(progressive_effect(
        false,
        0.0,
        10.0,
        [0.0, 0.0],
        [1.0, 1.0],
    ));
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
        let mut r = filled("item", NodeKind::Rectangle, [12.0, 8.0, 72.0, 64.0], [0.2, 0.4, 0.7, 1.0]);
        r.effects.push(progressive_effect(false, 0.0, 10.0, [0.5, 0.0], [0.5, 1.0]));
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
    let mut r = filled("item", NodeKind::Rectangle, [6.0, 6.0, 28.0, 24.0], [0.0, 0.0, 0.0, 1.0]);
    r.effects.push(progressive_effect(false, 0.0, 16.0, [0.0, 0.0], [1.0, 1.0]));
    let mut s = Scene::board(40.0, 36.0, vec![r]);
    s.scale = 4.0;
    s.rounding = akort_design::ir::FigmaRounding::Export;
    let cpu = s.render(RenderBackend::Cpu);
    let gpu = s.render(RenderBackend::Gpu);
    assert_same_bytes("layer_sharp_tile_slanted_4x", &cpu.image, &gpu.image);
}
