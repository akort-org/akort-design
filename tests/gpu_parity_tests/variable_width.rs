//! CPU vs GPU straight-byte equality for variable-width strokes (`variableWidthPoints`).

use akort_design::ir::{
    ColorRgba, CornerRadii, EffectKind, NodeKind, NodeRecord, Stroke, StrokeAlign, StrokeCap,
    StrokeJoin, StrokeLook, VectorData, WidthPoint,
};

use super::{Scene, assert_parity, assert_same_bytes, effect, node, require_gpu_or_skip, solid};

fn wp(position: f32, ascent: f32, descent: f32) -> WidthPoint {
    WidthPoint {
        position,
        ascent,
        descent,
        segment: 0,
    }
}

fn wp_vector(
    id: &str,
    xywh: [f32; 4],
    d: &str,
    weight: f32,
    rgba: [f32; 4],
    points: Vec<WidthPoint>,
) -> NodeRecord {
    let mut rec = node(id, NodeKind::Vector, xywh);
    rec.strokes.push(Stroke {
        paint: solid(rgba),
        weight,
        align: StrokeAlign::Center,
        cap: StrokeCap::None,
        join: StrokeJoin::Miter,
        miter_limit: 4.0,
        dash_pattern: Vec::new(),
    });
    rec.vector = Some(VectorData {
        path_commands: vec![d.to_owned()],
        ..VectorData::default()
    });
    rec.stroke_look = Some(Box::new(StrokeLook {
        width_points: points,
        dynamic: None,
        stroke_seed: None,
    }));
    rec
}

fn variable_width_scene() -> Scene {
    let base = wp_vector(
        "wp_base",
        [20.0, 20.0, 220.0, 48.0],
        "M 0 24 L 220 24",
        24.0,
        [0.05, 0.1, 0.2, 1.0],
        vec![wp(0.0, 0.0, 0.0), wp(1.0, 1.0, 1.0)],
    );
    let mut peak = wp_vector(
        "wp_peak",
        [20.0, 96.0, 220.0, 48.0],
        "M 0 24 L 220 24",
        24.0,
        [0.8, 0.15, 0.1, 0.85],
        vec![wp(0.0, 0.0, 0.0), wp(0.5, 1.0, 1.0), wp(1.0, 0.0, 0.0)],
    );
    peak.effects.push(effect(EffectKind::DropShadow {
        color: ColorRgba::new(0.0, 0.0, 0.0, 0.45),
        offset_x: 3.0,
        offset_y: 5.0,
        radius: 6.0,
        spread: 0.0,
        show_shadow_behind_node: false,
    }));
    let late = wp_vector(
        "wp_late",
        [20.0, 176.0, 220.0, 48.0],
        "M 0 24 L 80 24 L 220 24",
        20.0,
        [0.1, 0.5, 0.25, 1.0],
        vec![wp(0.25, 0.5, 0.5), wp(0.75, 1.0, 1.0)],
    );
    let curve = wp_vector(
        "st_width",
        [260.0, 30.0, 96.0, 80.0],
        "M 0 80 C 20 -20 50 -20 50 40 C 50 100 80 100 96 10",
        12.0,
        [0.0, 0.0, 0.0, 1.0],
        vec![wp(0.0, 0.0, 0.0), wp(1.0, 1.0, 1.0)],
    );
    let mut rect = node("wp_rect", NodeKind::Rectangle, [260.0, 150.0, 90.0, 70.0]);
    rect.corner_radii = CornerRadii::uniform(10.0);
    rect.strokes.push(Stroke {
        paint: solid([0.2, 0.2, 0.8, 0.9]),
        weight: 10.0,
        align: StrokeAlign::Outside,
        cap: StrokeCap::Round,
        join: StrokeJoin::Miter,
        miter_limit: 4.0,
        dash_pattern: Vec::new(),
    });
    rect.stroke_look = Some(Box::new(StrokeLook {
        width_points: vec![wp(0.0, 0.3, 0.3), wp(0.5, 1.0, 1.0), wp(1.0, 0.3, 0.3)],
        dynamic: None,
        stroke_seed: None,
    }));

    let mut round_cap = wp_vector(
        "wp_round_cap",
        [20.0, 210.0, 96.0, 48.0],
        "M 16 24 L 80 24",
        16.0,
        [0.0, 0.0, 0.0, 1.0],
        vec![wp(0.0, 0.5, 0.5), wp(1.0, 1.0, 1.0)],
    );
    round_cap.strokes[0].cap = StrokeCap::Round;

    Scene::board(400.0, 280.0, vec![base, peak, late, curve, rect, round_cap])
}

#[test]
fn variable_width_strokes_match_between_cpu_and_gpu_by_straight_bytes() {
    if !require_gpu_or_skip("variable_width_strokes_match_between_cpu_and_gpu_by_straight_bytes") {
        return;
    }
    let mut scene = variable_width_scene();
    for scale in [1.0_f32, 2.0] {
        scene.scale = scale;
        let (gpu, cpu) = assert_parity(&format!("variable_width_{scale}x"), &scene);
        assert_same_bytes(
            &format!("variable_width_{scale}x_straight_bytes"),
            &gpu.image,
            &cpu.image,
        );
    }
}
