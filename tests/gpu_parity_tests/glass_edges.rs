//! The outermost pixels of a glass, read from Figma.

use akort_design::ir::{ColorRgba, CornerRadii, EffectKind, FigmaRounding, NodeKind, PageMeta};

use crate::{Scene, assert_parity, effect, filled, node, pixel_at, require_gpu_or_skip};

/// sds 315:30280 without the letters and shadows: a dialog over a frame that clips to round corners, whose content ends at the right and goes on above and below.
#[test]
fn a_glass_in_a_round_clip_darkens_at_its_edge() {
    if !require_gpu_or_skip("a_glass_in_a_round_clip_darkens_at_its_edge") {
        return;
    }
    let grey = [245.0 / 255.0, 245.0 / 255.0, 245.0 / 255.0, 1.0];
    let mut frame = node("frame", NodeKind::Frame, [28.0, 12.0, 375.0, 812.0]);
    (frame.clips_content, frame.corner_radii) = (true, CornerRadii::uniform(16.0));
    frame.children = ["hero", "dialog"].map(Into::into).into();
    let hero = filled(
        "hero",
        NodeKind::Rectangle,
        [0.0, -92.0, 375.0, 988.0],
        grey,
    );
    let white = [1.0, 1.0, 1.0, 0.8];
    let mut dialog = filled("dialog", NodeKind::Frame, [0.0, 0.0, 375.0, 812.0], white);
    dialog.effects = vec![effect(EffectKind::BackgroundBlur { radius: 4.0 })];
    let section = filled(
        "section",
        NodeKind::Rectangle,
        [0.0, 0.0, 431.0, 868.0],
        grey,
    );
    let mut scene = Scene::board(431.0, 868.0, vec![section, frame]).with_nodes(vec![hero, dialog]);
    (scene.background, scene.rounding) = (None, FigmaRounding::Plugin);
    scene.doc.pages = vec![PageMeta {
        id: "page".into(),
        background: Some(ColorRgba::new(grey[0], grey[1], grey[2], 1.0)),
        root_children: vec![scene.root.clone()],
        ..PageMeta::default()
    }];
    let (gpu, _) = assert_parity("a glass in a round clip", &scene);
    for (x, y, level) in [
        (200, 12, 252),
        (200, 13, 253),
        (402, 60, 252),
        (401, 60, 253),
        (300, 822, 253),
        (200, 823, 252),
        (28, 60, 253),
    ] {
        let found = pixel_at(&gpu.image, x, y);
        assert_eq!(found, [level, level, level, 255], "{x}, {y}");
    }
}
