//! GPU vs CPU byte-for-byte parity tests for Figma's `GLASS` effect.

use akort_design::ir::{
    BlendMode, CornerRadii, Effect, EffectKind, FigmaRounding, NodeKind, PropertyValue,
    UnknownEffectRaw,
};
use std::collections::BTreeMap;

use crate::{Scene, assert_parity, assert_same_bytes, filled, node, require_gpu_or_skip};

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
        ("plain", GlassCfg::default(), 24.0, 1.0),
        (
            "refract",
            GlassCfg {
                refraction: 0.8,
                ..GlassCfg::default()
            },
            24.0,
            1.0,
        ),
        (
            "sharp",
            GlassCfg {
                refraction: 0.8,
                ..GlassCfg::default()
            },
            0.0,
            1.0,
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
        ),
        (
            "frost",
            GlassCfg {
                frost: 8.0,
                ..GlassCfg::default()
            },
            24.0,
            1.0,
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
        ),
    ];
    for (name, cfg, r, scale) in cases {
        let scene = bar_backdrop_scene(glass_effect(cfg), r, scale);
        let (gpu, cpu) = assert_parity(name, &scene);
        assert_same_bytes(name, &gpu.image, &cpu.image);
    }
}

#[test]
fn glass_in_blurred_layer_uses_canvas_fallback_with_cpu_gpu_parity() {
    if !require_gpu_or_skip("glass_in_blurred_layer_uses_canvas_fallback_with_cpu_gpu_parity") {
        return;
    }
    let bar = filled("bar", NodeKind::Rectangle, [0.0, 0.0, 40.0, 80.0], [1.0, 0.0, 0.0, 1.0]);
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
    }];
    group.children = ["bar", "glass"].map(Into::into).into();
    let scene = Scene::board(80.0, 80.0, vec![group]).with_nodes(vec![bar, glass]);
    let (gpu, cpu) = assert_parity("glass in blurred layer", &scene);
    assert_same_bytes("glass in blurred layer", &gpu.image, &cpu.image);
}
