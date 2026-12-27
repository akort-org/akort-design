//! Regression parity tests for glass effect review findings (FINDINGS-5 rows 2, 3, 4, 6 and diagnostics).

use std::collections::BTreeMap;

use akort_design::ir::{
    BlendMode, ColorRgba, CornerRadii, Effect, EffectKind, FigmaRounding, NodeKind, PropertyValue,
    UnknownEffectRaw,
};

use crate::{Scene, assert_parity, assert_same_bytes, filled, require_gpu_or_skip};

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
