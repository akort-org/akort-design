//! The outermost pixels of a glass, read from Figma.

use akort_design::ir::{ColorRgba, CornerRadii, EffectKind, FigmaRounding, NodeKind, PageMeta};

use crate::{
    Scene, assert_parity, assert_same_bytes, effect, filled, node, pixel_at, require_gpu_or_skip,
};

/// sds 315:30280 without the letters: a dialog over a frame that clips to round corners, whose content ends at the right and goes on above and below.
fn dialog_in_round_clip(shadow: Option<EffectKind>) -> Scene {
    let grey = [245.0 / 255.0, 245.0 / 255.0, 245.0 / 255.0, 1.0];
    let mut frame = node("frame", NodeKind::Frame, [28.0, 12.0, 375.0, 812.0]);
    (frame.clips_content, frame.corner_radii) = (true, CornerRadii::uniform(16.0));
    frame.children = ["hero", "dialog"].map(Into::into).into();
    frame.effects = shadow.map(effect).into_iter().collect();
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
        background_token: None,
        root_children: vec![scene.root.clone()],
        ..PageMeta::default()
    }];
    scene
}

fn drop_shadow([x, y]: [f32; 2], radius: f32, spread: f32) -> EffectKind {
    EffectKind::DropShadow {
        color: ColorRgba::new(0.05, 0.05, 0.05, 0.1),
        offset_x: x,
        offset_y: y,
        radius,
        spread,
        show_shadow_behind_node: false,
    }
}

fn assert_greys(what: &str, scene: &Scene, places: &[(u32, u32, u8)]) {
    let (gpu, cpu) = assert_parity(what, scene);
    assert_same_bytes(what, &gpu.image, &cpu.image);
    for &(x, y, level) in places {
        let found = pixel_at(&gpu.image, x, y);
        assert_eq!(found, [level, level, level, 255], "{what}: {x}, {y}");
    }
}

/// The shadow is the larger one of the two in the file.
#[test]
fn a_glass_in_a_round_clip_with_a_shadow_darkens_at_its_edge() {
    if !require_gpu_or_skip("a_glass_in_a_round_clip_with_a_shadow") {
        return;
    }
    let places = [
        (200, 12, 252),
        (200, 13, 253),
        (402, 60, 252),
        (401, 60, 253),
        (300, 822, 253),
        (200, 823, 252),
        (28, 60, 253),
    ];
    let shadow = drop_shadow([0.0, 16.0], 32.0, -4.0);
    assert_greys("shadow", &dialog_in_round_clip(Some(shadow)), &places);
}

/// Read from the cells `r-315-plain` and `h-shadow` of oracle7: the round clip cuts nothing behind a glass but where its shadow reaches.
#[test]
fn a_round_clip_cuts_what_a_glass_shows_only_on_the_sides_with_a_shadow() {
    if !require_gpu_or_skip("a_round_clip_cuts_only_with_a_shadow") {
        return;
    }
    let plain = [(200, 12, 253), (200, 13, 253), (200, 823, 253)];
    assert_greys("no shadow", &dialog_in_round_clip(None), &plain);
    let below = [(200, 12, 253), (200, 823, 252)];
    let shadow = drop_shadow([0.0, 4.0], 4.0, 0.0);
    assert_greys("below", &dialog_in_round_clip(Some(shadow)), &below);
}

/// Black and a glass over it, both 100 px large, but for the black that is `narrower`; `clip` makes them the content of a frame with round corners that is so much wider on each side. They lie in a tile as in Figma's sheet `G1-glass-alpha`.
fn glass_over_black(narrower: f32, clip: Option<f32>, page: [f32; 4]) -> Scene {
    let at = clip.map_or([40.0, 80.0], |wider| [wider; 2]);
    let black = [at[0], at[1], 100.0 - narrower, 100.0];
    let black = filled("black", NodeKind::Rectangle, black, [0.0, 0.0, 0.0, 1.0]);
    let faint = [1.0, 1.0, 1.0, 0.01];
    let place = [at[0], at[1], 100.0, 100.0];
    let mut glass = filled("glass", NodeKind::Rectangle, place, faint);
    glass.effects = vec![effect(EffectKind::BackgroundBlur { radius: 16.0 })];
    let mut scene = match clip {
        None => Scene::board(256.0, 256.0, vec![black, glass]),
        Some(wider) => {
            let side = 100.0 + 2.0 * wider;
            let bounds = [40.0 - wider, 80.0 - wider, side, side];
            let mut frame = node("frame", NodeKind::Frame, bounds);
            (frame.clips_content, frame.corner_radii) = (true, CornerRadii::uniform(8.0));
            frame.children = ["black", "glass"].map(Into::into).into();
            Scene::board(256.0, 256.0, vec![frame]).with_nodes(vec![black, glass])
        }
    };
    (scene.background, scene.rounding) = (None, FigmaRounding::Export);
    let [r, g, b, a] = page;
    scene.doc.pages = vec![PageMeta {
        id: "page".into(),
        background: Some(ColorRgba::new(r, g, b, a)),
        background_token: None,
        root_children: vec![scene.root.clone()],
        ..PageMeta::default()
    }];
    scene
}

/// Read from the cells `ga-shorter4` and `ga-clip-same` of Figma's `G1-glass-alpha`.
#[test]
fn the_page_does_not_show_in_a_glass_whatever_its_alpha() {
    if !require_gpu_or_skip("the_page_does_not_show_in_a_glass") {
        return;
    }
    let narrower = [
        (120, 255),
        (124, 244),
        (128, 225),
        (132, 202),
        (136, 166),
        (139, 138),
    ];
    let same = [
        (41, 252),
        (47, 254),
        (54, 255),
        (125, 254),
        (133, 250),
        (138, 245),
        (139, 243),
    ];
    for (name, narrow, clip, alphas) in [
        ("narrower", 4.0, None, narrower.as_slice()),
        ("in a round clip", 0.0, Some(0.0), same.as_slice()),
    ] {
        for page in [[1.0; 4], [1.0, 1.0, 1.0, 0.0], [0.2, 0.9, 0.4, 0.5]] {
            let what = format!("{name}, page {page:?}");
            let (gpu, cpu) = assert_parity(&what, &glass_over_black(narrow, clip, page));
            assert_same_bytes(&what, &gpu.image, &cpu.image);
            for &(x, alpha) in alphas {
                let [r, g, b, found] = pixel_at(&gpu.image, x, 130);
                assert!(found.abs_diff(alpha) <= 1, "{what}, {x}: {found}");
                assert!(r.max(g).max(b) <= 5, "{what}, {x}: {r}, {g}, {b}");
            }
        }
    }
}

/// Nothing lies behind the glass, so that it shows its own fill alone.
#[test]
fn a_glass_over_nothing_but_the_page_shows_no_page() {
    if !require_gpu_or_skip("a_glass_over_nothing_but_the_page") {
        return;
    }
    for page in [[0.2, 0.9, 0.4, 1.0], [0.2, 0.9, 0.4, 0.0]] {
        let what = format!("page {page:?}");
        let (gpu, cpu) = assert_parity(&what, &glass_over_black(99.0, None, page));
        assert_same_bytes(&what, &gpu.image, &cpu.image);
        for x in [90, 120, 139] {
            assert!(pixel_at(&gpu.image, x, 130)[3] <= 4, "{what}, {x}");
        }
    }
}

/// Read from the cell `ga-clip-20` of Figma's `G1-glass-alpha`, whose edges are those of a glass in no clip.
#[test]
fn a_round_clip_that_cuts_nothing_does_not_change_a_glass() {
    if !require_gpu_or_skip("a_round_clip_that_cuts_nothing") {
        return;
    }
    let page = [1.0; 4];
    let what = "20 px inside a round clip";
    let (gpu, cpu) = assert_parity(what, &glass_over_black(0.0, Some(20.0), page));
    assert_same_bytes(what, &gpu.image, &cpu.image);
    let (bare, _) = assert_parity("in no clip", &glass_over_black(0.0, None, page));
    assert_same_bytes(what, &gpu.image, &bare.image);
    for (x, alpha) in [(40, 247), (41, 255), (47, 255), (133, 255), (139, 255)] {
        let found = pixel_at(&gpu.image, x, 130)[3];
        assert!(found.abs_diff(alpha) <= 1, "{x}: {found}");
    }
}
