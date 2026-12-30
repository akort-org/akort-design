//! Numbers at the ends of their range: both backends show the same picture, or say why not.

use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use akort_design::ir::{
    ColorRgba, EffectKind, EllipseArc, NodeKind, NodeRecord, PageMeta, Stroke, StrokeAlign,
};
use akort_design::raster::RequestMemoryBudget;
use akort_design::raster::svg_export::export_svg_with_budget;
use akort_design::text_icons::CosmicTextShaper;

use crate::{Scene, assert_parity, effect, filled, node, pixel_at, require_gpu_or_skip, solid};

const BLUE: [f32; 4] = [0.1, 0.3, 0.8, 1.0];
const RED: [f32; 4] = [0.8, 0.1, 0.2, 1.0];

/// On an opaque page, over which what lies behind a glass is drawn again.
fn on_page([width, height]: [f32; 2], nodes: Vec<NodeRecord>) -> Scene {
    let mut scene = Scene::board(width, height, nodes);
    scene.background = None;
    scene.doc.pages = vec![PageMeta {
        id: "page".into(),
        background: Some(ColorRgba::new(0.9, 0.95, 0.9, 1.0)),
        background_token: None,
        root_children: vec![scene.root.clone()],
        ..PageMeta::default()
    }];
    scene
}

/// Fails after a minute instead of hanging.
fn within_a_minute(what: &str, run: impl FnOnce() + Send + 'static) {
    let (done, wait) = mpsc::channel();
    let runner = thread::spawn(move || {
        run();
        // The test gave up on it if nobody waits any more.
        let _ = done.send(());
    });
    if wait.recv_timeout(Duration::from_secs(60)) == Err(mpsc::RecvTimeoutError::Timeout) {
        panic!("{what} takes more than a minute");
    }
    if let Err(panic) = runner.join() {
        std::panic::resume_unwind(panic);
    }
}

/// Draws a scene on both backends and as SVG, all of which report the numbers that they limit.
fn assert_limited(what: &str, scene: &Scene) -> String {
    let (gpu, _) = assert_parity(what, scene);
    let codes = |found: &[akort_design::ir::CapabilityDiagnostic]| {
        found
            .iter()
            .filter(|found| found.code == "ExtremeNumberLimited")
            .count()
    };
    assert_eq!(codes(&gpu.diagnostics), 1, "{what}: {:?}", gpu.diagnostics);
    let svg = export_svg_with_budget(
        &scene.doc,
        &scene.root,
        &scene.resolved,
        &scene.assets,
        &CosmicTextShaper::new(),
        scene.icons.as_ref(),
        &RequestMemoryBudget::default(),
    )
    .unwrap();
    assert_eq!(codes(&svg.diagnostics), 1, "{what}: {:?}", svg.diagnostics);
    svg.svg
}

#[test]
fn an_arc_of_many_turns_is_drawn_as_one() {
    if !require_gpu_or_skip("an_arc_of_many_turns_is_drawn_as_one") {
        return;
    }
    let ring = |end_angle: f32| {
        let mut ring = node("ring", NodeKind::Ellipse, [10.0, 10.0, 60.0, 50.0]);
        ring.ellipse_arc = Some(EllipseArc {
            start_angle: 0.0,
            end_angle,
            inner_radius: 1.0,
        });
        ring.strokes = vec![Stroke {
            paint: solid(RED),
            weight: 6.0,
            align: StrokeAlign::Center,
            dash_pattern: vec![9.0, 5.0],
            ..Stroke::default()
        }];
        Scene::board(80.0, 70.0, vec![ring])
    };
    within_a_minute("a ring", move || {
        let (turn, _) = assert_parity("one turn", &ring(std::f32::consts::TAU));
        for sweep in [7.0, 2e9, f32::MAX] {
            let what = format!("{sweep} rad");
            assert_limited(&what, &ring(sweep));
            let (found, _) = assert_parity(&what, &ring(sweep));
            assert!(found.image.pixels == turn.image.pixels, "{what}");
            assert_limited(&format!("-{what}"), &ring(-sweep));
        }
    });
}

/// Both backends draw an inner shadow that lets no light into the node.
#[test]
fn an_inner_shadow_much_wider_than_its_node_fills_it() {
    if !require_gpu_or_skip("an_inner_shadow_much_wider_than_its_node") {
        return;
    }
    let mut dot = filled("dot", NodeKind::Ellipse, [8.0, 8.0, 5.0, 4.0], BLUE);
    dot.effects = vec![effect(EffectKind::InnerShadow {
        color: ColorRgba::new(0.0, 0.0, 0.0, 0.8),
        offset_x: 0.0,
        offset_y: 2.0,
        radius: 150.0,
        spread: 0.0,
    })];
    let (gpu, _) = assert_parity("a dot", &Scene::board(20.0, 20.0, vec![dot]));
    let [_, _, blue, _] = pixel_at(&gpu.image, 10, 10);
    assert!(blue < 60, "{blue}");
}

#[test]
fn blurs_of_any_radius_are_drawn_and_reported() {
    if !require_gpu_or_skip("blurs_of_any_radius_are_drawn_and_reported") {
        return;
    }
    let shadow = |radius, is_inner| {
        let color = ColorRgba::new(0.0, 0.0, 0.0, 0.8);
        let (offset_x, offset_y, spread) = (3.0, 4.0, 0.0);
        effect(if is_inner {
            EffectKind::InnerShadow {
                color,
                offset_x,
                offset_y,
                radius,
                spread,
            }
        } else {
            EffectKind::DropShadow {
                color,
                offset_x,
                offset_y,
                radius,
                spread,
                show_shadow_behind_node: false,
            }
        })
    };
    let effects = move |radius| {
        [
            ("drop shadow", shadow(radius, false)),
            ("inner shadow", shadow(radius, true)),
            ("layer blur", effect(EffectKind::LayerBlur { radius })),
            ("glass", effect(EffectKind::BackgroundBlur { radius })),
        ]
    };
    within_a_minute("a blur", move || {
        for radius in [20_000.0, 4.2e18, f32::MAX] {
            for (name, effect) in effects(radius) {
                for kind in [NodeKind::Rectangle, NodeKind::Ellipse] {
                    let stripe = filled("stripe", NodeKind::Rectangle, [0.0, 20.0, 80.0, 9.0], RED);
                    let mut shape = filled("shape", kind, [20.0, 15.0, 40.0, 30.0], BLUE);
                    shape.fills[0].opacity = 0.5;
                    shape.effects = vec![effect.clone()];
                    let what = format!("{name} of {radius}, {kind:?}");
                    let mut scene = on_page([80.0, 60.0], vec![stripe, shape]);
                    // Else the picture grows with the blur until it is too large.
                    let board = scene.doc.nodes.get_mut(&scene.root).unwrap();
                    board.clips_content = true;
                    let svg = assert_limited(&what, &scene);
                    assert!(!svg.contains("inf"), "{what}: {svg}");
                }
            }
        }
    });
}

#[test]
fn a_glass_that_begins_in_the_last_row_of_a_band_is_blurred_by_less_than_a_texel() {
    if !require_gpu_or_skip("a_glass_that_begins_in_the_last_row_of_a_band") {
        return;
    }
    // Tall enough for several bands of the CPU; the first one ends, with what its blur reads, at one of these rows.
    const SIZE: [f32; 2] = [100.0, 1000.0];
    let [width, height] = SIZE;
    for row in 150..165_u8 {
        let back = filled("back", NodeKind::Rectangle, [0.0, 0.0, width, height], BLUE);
        let stripe = filled("stripe", NodeKind::Rectangle, [40.0, 0.0, 9.3, height], RED);
        let xywh = [30.0, f32::from(row) + 0.375, 40.0, 60.0];
        let mut glass = filled("glass", NodeKind::Rectangle, xywh, [1.0, 1.0, 1.0, 0.3]);
        glass.effects = vec![effect(EffectKind::BackgroundBlur { radius: 0.4 })];
        let scene = on_page(SIZE, vec![back, stripe, glass]);
        assert_parity(&format!("a glass in row {row}"), &scene);
    }
}
