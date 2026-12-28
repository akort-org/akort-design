//! GPU vs CPU byte-exact parity and shape-field regression tests for non-rounded-rect `GLASS`.

use std::collections::BTreeMap;

use akort_design::ir::{
    BlendMode, BooleanOp, ColorRgba, Effect, EffectKind, FigmaRounding, GradientInterpolation,
    GradientStop, NodeId, NodeKind, NodeRecord, Paint, PaintKind, PropertyValue, Transform2D,
    UnknownEffectRaw, VectorData,
};
use akort_design::raster::RenderBackend;

use crate::{Scene, assert_same_bytes, filled, has_diag, node, require_gpu_or_skip};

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
            refraction: 0.8,
            light: 0.5,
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

fn uv_ramp_backdrop() -> Vec<NodeRecord> {
    let mut ramp = node("ramp", NodeKind::Rectangle, [0.0, 0.0, 112.0, 96.0]);
    ramp.fills = vec![
        Paint {
            kind: PaintKind::GradientLinear {
                stops: vec![
                    GradientStop {
                        position: 0.0,
                        color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
                        token_ref: None,
                    },
                    GradientStop {
                        position: 1.0,
                        color: ColorRgba::new(1.0, 0.0, 0.0, 1.0),
                        token_ref: None,
                    },
                ],
                transform: Transform2D::identity(),
                interpolation: GradientInterpolation::default(),
            },
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
        },
        Paint {
            kind: PaintKind::GradientLinear {
                stops: vec![
                    GradientStop {
                        position: 0.0,
                        color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
                        token_ref: None,
                    },
                    GradientStop {
                        position: 1.0,
                        color: ColorRgba::new(0.0, 1.0, 0.0, 1.0),
                        token_ref: None,
                    },
                ],
                transform: Transform2D {
                    m00: 0.0,
                    m01: 1.0,
                    m02: 0.0,
                    m10: -1.0,
                    m11: 0.0,
                    m12: 1.0,
                },
                interpolation: GradientInterpolation::default(),
            },
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::LinearDodge,
        },
    ];
    vec![ramp]
}

fn pixel_at(img: &akort_design::ir::RgbaImage, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * img.width + x) * 4) as usize;
    [
        img.pixels[idx],
        img.pixels[idx + 1],
        img.pixels[idx + 2],
        img.pixels[idx + 3],
    ]
}

#[test]
fn glass_ellipse_and_star_rim_highlight_and_cpu_gpu_parity() {
    if !require_gpu_or_skip("glass_ellipse_and_star_rim_highlight_and_cpu_gpu_parity") {
        return;
    }
    let cfg = GlassCfg::default();
    for (label, kind) in [("ellipse", NodeKind::Ellipse), ("star", NodeKind::Star)] {
        let mut nodes = uv_ramp_backdrop();
        let mut shape = filled(
            "glass",
            kind,
            [16.0, 12.0, 80.0, 72.0],
            [1.0, 1.0, 1.0, 0.01],
        );
        if kind == NodeKind::Star {
            shape.polygon_sides = Some(5);
            shape.star_inner_radius = Some(0.4);
        }
        shape.effects = vec![glass_effect(cfg)];
        nodes.push(shape);
        let mut scene = Scene::board(112.0, 96.0, nodes);
        scene.rounding = FigmaRounding::Export;
        let cpu = scene.render(RenderBackend::Cpu);
        let gpu = scene.render(RenderBackend::Gpu);
        assert!(
            has_diag(&cpu, "GlassEffectApproximated"),
            "{label}: expected GlassEffectApproximated diagnostic"
        );
        assert_same_bytes(label, &gpu.image, &cpu.image);

        if kind == NodeKind::Ellipse {
            let rim_bl = pixel_at(&cpu.image, 27, 72);
            let rim_tr = pixel_at(&cpu.image, 84, 23);
            let center = pixel_at(&cpu.image, 56, 48);
            assert!(
                rim_bl[2] >= 115 && rim_bl[2] <= 135,
                "ellipse bottom-left rim blue expected ~129, got {rim_bl:?}"
            );
            assert!(
                rim_tr[2] >= 70 && rim_tr[2] <= 86,
                "ellipse top-right rim blue expected ~78, got {rim_tr:?}"
            );
            assert!(
                center[2] <= 6,
                "ellipse center blue expected ~3 (dark core), got {center:?}"
            );
        } else {
            // Star left-facing edges catch strong specular highlight while inner valleys stay dark.
            let mut max_blue = 0_u8;
            let mut bright_px = 0_u32;
            for y in 12..84 {
                for x in 16..96 {
                    let b = pixel_at(&cpu.image, x, y)[2];
                    max_blue = max_blue.max(b);
                    if b >= 80 {
                        bright_px += 1;
                    }
                }
            }
            assert!(
                max_blue >= 120 && bright_px >= 150,
                "star expected strong rim highlight (max_blue >= 120, bright_px >= 150), got max_blue={max_blue}, bright_px={bright_px}"
            );
        }
    }
}

#[test]
fn glass_polygon_vector_boolean_and_optics_cpu_gpu_parity() {
    if !require_gpu_or_skip("glass_polygon_vector_boolean_and_optics_cpu_gpu_parity") {
        return;
    }
    let mut nodes = vec![
        filled(
            "bg0",
            NodeKind::Rectangle,
            [0.0, 0.0, 160.0, 180.0],
            [0.15, 0.25, 0.65, 1.0],
        ),
        filled(
            "bg1",
            NodeKind::Rectangle,
            [160.0, 0.0, 160.0, 180.0],
            [0.85, 0.35, 0.15, 1.0],
        ),
    ];

    let mut poly = filled(
        "poly",
        NodeKind::Polygon,
        [16.0, 16.0, 72.0, 72.0],
        [1.0, 1.0, 1.0, 0.05],
    );
    poly.polygon_sides = Some(6);
    poly.effects = vec![glass_effect(GlassCfg {
        depth: 18.0,
        refraction: 0.7,
        light: 0.5,
        angle: 30.0,
        dispersion: 0.6,
        frost: 3.0,
        ..GlassCfg::default()
    })];
    nodes.push(poly);

    let mut vec_node = filled(
        "vec",
        NodeKind::Vector,
        [112.0, 16.0, 72.0, 72.0],
        [1.0, 1.0, 1.0, 0.05],
    );
    vec_node.vector = Some(VectorData {
        path_commands: vec!["M 36 0 L 72 36 L 36 72 L 0 36 Z".to_owned()],
        ..VectorData::default()
    });
    vec_node.effects = vec![glass_effect(GlassCfg {
        depth: 20.0,
        refraction: 0.0,
        light: 0.6,
        angle: 60.0,
        ..GlassCfg::default()
    })];
    nodes.push(vec_node);

    let mut rot = filled(
        "rot",
        NodeKind::Ellipse,
        [208.0, 16.0, 72.0, 64.0],
        [1.0, 1.0, 1.0, 0.05],
    );
    let ang = 25.0_f32.to_radians();
    rot.transform = Transform2D {
        m00: ang.cos(),
        m01: -ang.sin(),
        m02: 224.0,
        m10: ang.sin(),
        m11: ang.cos(),
        m12: 20.0,
    };
    rot.effects = vec![glass_effect(GlassCfg {
        depth: 16.0,
        refraction: 0.6,
        light: 0.5,
        angle: 45.0,
        bevel: 6.0,
        reflection: 12.0,
        ..GlassCfg::default()
    })];
    nodes.push(rot);

    let outer = filled(
        "outer",
        NodeKind::Ellipse,
        [0.0, 0.0, 80.0, 72.0],
        [1.0, 1.0, 1.0, 0.05],
    );
    let hole = filled(
        "hole",
        NodeKind::Ellipse,
        [24.0, 20.0, 32.0, 32.0],
        [1.0, 1.0, 1.0, 1.0],
    );
    let mut bool_node = filled(
        "donut",
        NodeKind::BooleanOperation,
        [112.0, 96.0, 80.0, 72.0],
        [1.0, 1.0, 1.0, 0.05],
    );
    bool_node.boolean_op = Some(BooleanOp::Subtract);
    bool_node.children = vec![NodeId::new("outer"), NodeId::new("hole")];
    bool_node.effects = vec![glass_effect(GlassCfg::default())];
    nodes.push(bool_node);

    let mut scene = Scene::board(320.0, 180.0, nodes).with_nodes(vec![outer, hole]);
    scene.rounding = FigmaRounding::Export;
    let cpu = scene.render(RenderBackend::Cpu);
    let gpu = scene.render(RenderBackend::Gpu);
    assert_same_bytes("non-rect glass shapes cpu vs gpu", &gpu.image, &cpu.image);
}
