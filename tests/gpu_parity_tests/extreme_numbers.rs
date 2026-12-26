//! Numbers at the ends of their range: both backends show the same picture, or say why not.

use akort_design::ir::{ColorRgba, EffectKind, NodeKind, PageMeta};

use crate::{Scene, assert_parity, effect, filled, pixel_at, require_gpu_or_skip};

const BLUE: [f32; 4] = [0.1, 0.3, 0.8, 1.0];
const RED: [f32; 4] = [0.8, 0.1, 0.2, 1.0];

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
        let mut scene = Scene::board(width, height, vec![back, stripe, glass]);
        scene.background = None;
        // What lies behind a glass is drawn again only over an opaque page.
        scene.doc.pages = vec![PageMeta {
            id: "page".into(),
            background: Some(ColorRgba::new(0.9, 0.95, 0.9, 1.0)),
            root_children: vec![scene.root.clone()],
            ..PageMeta::default()
        }];
        assert_parity(&format!("a glass in row {row}"), &scene);
    }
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
