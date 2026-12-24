//! Gradients of one colour are flat on both backends, wherever a paint can be: fills, strokes, text and Booleans.

use akort_design::ir::{
    BooleanOp, ColorRgba, FontSpec, GradientStop, NodeKind, NodeRecord, Paint, PaintKind, Stroke,
    StrokeAlign, TextData, TextStyle, Transform2D,
};
use akort_design::raster::RenderBackend;

use crate::{Scene, filled, node, pixel_diff, require_gpu_or_skip, solid};

/// A colour that dither would scatter, opaque and translucent.
const INKS: [[f32; 4]; 2] = [
    [243.0 / 255.0, 232.0 / 255.0, 1.0, 1.0],
    [0.506, 0.549, 0.973, 0.35],
];

const KINDS: [fn(Vec<GradientStop>, Transform2D) -> PaintKind; 4] = [
    |stops, transform| PaintKind::GradientLinear {
        stops,
        transform,
        interpolation: Default::default(),
    },
    |stops, transform| PaintKind::GradientRadial {
        stops,
        transform,
        interpolation: Default::default(),
    },
    |stops, transform| PaintKind::GradientAngular {
        stops,
        transform,
        interpolation: Default::default(),
    },
    |stops, transform| PaintKind::GradientDiamond {
        stops,
        transform,
        interpolation: Default::default(),
    },
];

fn scene(paint: &Paint) -> Scene {
    let ground = filled(
        "ground",
        NodeKind::Rectangle,
        [0.0, 0.0, 120.0, 90.0],
        [0.1, 0.4, 0.2, 1.0],
    );
    let painted = |mut record: NodeRecord| {
        record.fills = vec![paint.clone()];
        record
    };
    let stroked = |mut record: NodeRecord| {
        record.strokes = vec![Stroke {
            paint: paint.clone(),
            weight: 6.0,
            align: StrokeAlign::Inside,
            ..Stroke::default()
        }];
        record
    };
    let mut label = node("text", NodeKind::Text, [4.0, 44.0, 60.0, 40.0]);
    label.text = Some(TextData {
        content: "MW".to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: "Inter".to_owned(),
                ..FontSpec::default()
            },
            font_size: 32.0,
            ..TextStyle::default()
        },
        ..TextData::default()
    });
    let part = |id, xywh| node(id, NodeKind::Rectangle, xywh);
    let parts = [
        part("a", [0.0, 0.0, 30.0, 30.0]),
        part("b", [15.0, 10.0, 30.0, 30.0]),
    ];
    let mut union = painted(node(
        "union",
        NodeKind::BooleanOperation,
        [68.0, 44.0, 45.0, 40.0],
    ));
    union.boolean_op = Some(BooleanOp::Union);
    union.children = parts.iter().map(|part| part.id.clone()).collect();
    let nodes = vec![
        ground,
        painted(node("fill", NodeKind::Rectangle, [4.0, 4.0, 40.0, 32.0])),
        stroked(node("stroke", NodeKind::Ellipse, [50.0, 4.0, 60.0, 34.0])),
        painted(label),
        union,
    ];
    Scene::board(120.0, 90.0, nodes).with_nodes(parts.into())
}

#[test]
fn gradients_of_one_colour_equal_the_solid_on_both_backends() {
    if !require_gpu_or_skip("gradients_of_one_colour_equal_the_solid_on_both_backends") {
        return;
    }
    for ink in INKS {
        let [r, g, b, a] = ink;
        let stops = [0.0, 0.3, 1.0].map(|position| GradientStop {
            position,
            color: ColorRgba::new(r, g, b, a),
            token_ref: None,
        });
        for backend in [RenderBackend::Cpu, RenderBackend::Gpu] {
            let flat = scene(&solid(ink)).render(backend).image;
            for (index, kind) in KINDS.iter().enumerate() {
                let gradient = Paint {
                    kind: kind(stops.to_vec(), Transform2D::identity()),
                    ..solid(ink)
                };
                let diff = pixel_diff(&scene(&gradient).render(backend).image, &flat);
                assert_eq!(
                    diff.changed_px, 0,
                    "{backend}, kind {index}, {ink:?}: {diff}"
                );
            }
        }
    }
}
