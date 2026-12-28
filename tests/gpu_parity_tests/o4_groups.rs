//! CPU vs GPU byte-exact parity tests for D8 blurred pass-through groups and E1 turned glass.

use akort_design::ir::{BlendMode, ColorRgba, EffectKind, FigmaRounding, NodeKind, Transform2D};

use super::{Scene, assert_parity, effect, filled, node, require_gpu_or_skip};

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
        scene.background = Some(ColorRgba::new(0.0, 0.0, 0.0, 1.0));
        scene.rounding = FigmaRounding::Export;
        let _ = assert_parity(&format!("e1_deg{deg}_r{radius}"), &scene);
    }
}
