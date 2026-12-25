//! Exports above @2x: Figma draws with two texels along each side of an output pixel at every scale.

use akort_design::ir::{ColorRgba, EffectKind, FigmaRounding, NodeKind, NodeRecord, VectorData};

use crate::{Scene, assert_parity, effect, filled, node, pixel_at, require_gpu_or_skip, solid};

/// A white card of 160 units with round corners, which is a path, and a black shadow.
fn card(y: f32, blur: f32) -> NodeRecord {
    let path = "M 0 14 C 0 6.265625 6.265625 0 14 0 L 146 0 C 153.734375 0 160 6.265625 160 14 \
                L 160 146 C 160 153.734375 153.734375 160 146 160 \
                L 14 160 C 6.265625 160 0 153.734375 0 146 Z";
    let mut card = node("card", NodeKind::Vector, [64.0, y, 160.0, 160.0]);
    card.vector = Some(VectorData {
        winding_rule: Some("NONZERO".to_owned()),
        path_commands: vec![path.to_owned()],
        ..VectorData::default()
    });
    card.fills = vec![solid([1.0; 4])];
    card.effects = vec![effect(EffectKind::DropShadow {
        color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
        offset_x: 0.0,
        offset_y: 0.0,
        radius: blur,
        spread: 0.0,
        show_shadow_behind_node: false,
    })];
    card
}

/// A transparent board that cuts its content, exported at `scale` as by Figma's Export button.
fn export([w, h]: [f32; 2], nodes: Vec<NodeRecord>, scale: f32) -> Scene {
    let mut scene = Scene::board(w, h, nodes);
    let root = scene.root.clone();
    scene.doc.nodes.get_mut(&root).unwrap().clips_content = true;
    scene.background = None;
    scene.rounding = FigmaRounding::Export;
    scene.scale = scale;
    scene
}

/// The pixels are those of Figma's own exports of these shapes.
#[test]
fn shadows_and_edges_above_2x_are_those_of_figma() {
    if !require_gpu_or_skip("shadows_and_edges_above_2x_are_those_of_figma") {
        return;
    }
    let shadow = |name: &str, scene: &Scene, [x, y]: [u32; 2], golden: &[[u8; 4]]| {
        let (gpu, _) = assert_parity(name, scene);
        let found = (x..).take(golden.len()).map(|x| pixel_at(&gpu.image, x, y));
        assert_eq!(found.collect::<Vec<_>>(), golden, "{name}");
    };
    let at_4x = [
        [0, 0, 0, 2],
        [0, 0, 0, 6],
        [0, 0, 0, 13],
        [0, 0, 0, 25],
        [0, 0, 0, 41],
        [4, 4, 4, 61],
        [3, 3, 3, 84],
        [2, 2, 2, 112],
        [255, 255, 255, 255],
    ];
    let scene = export([72.0, 152.0], vec![card(64.0, 2.0)], 4.0);
    shadow("shadow at 4x", &scene, [248, 576], &at_4x);
    let at_3x = [
        [0, 0, 0, 1],
        [0, 0, 0, 4],
        [0, 0, 0, 10],
        [0, 0, 0, 20],
        [0, 0, 0, 32],
        [5, 5, 5, 48],
        [0, 0, 0, 68],
        [0, 0, 0, 89],
        [0, 0, 0, 114],
        [255, 255, 255, 255],
    ];
    let scene = export([72.0, 664.0], vec![card(576.0, 3.0)], 3.0);
    shadow("shadow at 3x", &scene, [183, 1968], &at_3x);

    // Each edge lies elsewhere between two pixels.
    let squares = [
        (4.75, 0x79),
        (20.125, 0x7b),
        (36.5, 0x7b),
        (52.5, 0x7d),
        (68.375, 0x36),
    ];
    let squares = squares.map(|(x, gray): (f32, u8)| {
        let v = f32::from(gray) / 255.0;
        let xywh = [x, 36.0, 8.0, 8.0];
        filled(
            &format!("at-{x}"),
            NodeKind::Rectangle,
            xywh,
            [v, v, v, 1.0],
        )
    });
    let scene = export([80.0, 48.0], squares.to_vec(), 3.0);
    let (gpu, _) = assert_parity("edges at 3x", &scene);
    for (x, golden) in [
        (38, [121, 121, 121, 63]),
        (60, [123, 123, 123, 159]),
        (84, [123, 123, 123, 95]),
        (109, [124, 124, 124, 127]),
        (205, [54, 54, 54, 223]),
    ] {
        assert_eq!(pixel_at(&gpu.image, x, 131), golden, "{x}");
    }
}
