//! The looks that `--blur-kernel` and `--dither` choose beside Figma's own.

use std::collections::BTreeSet;

use akort_design::ir::{
    BlendMode, BlurKernel, BlurLook, BooleanOp, ColorRgba, CornerRadii, EffectKind, FigmaRounding,
    GradientStop, NodeId, NodeKind, NodeRecord, PageMeta, PaintKind, Stroke, StrokeAlign, TextData,
    TextStyle, Transform2D,
};
use akort_design::raster::{RasterOutput, RenderBackend};

use super::{
    Scene, assert_parity, effect, filled, node, pixel_at, pixel_diff, require_gpu_or_skip, solid,
};

fn look(kernel: BlurKernel, dither: bool) -> BlurLook {
    BlurLook { kernel, dither }
}

fn shadow(is_inner: bool, radius: f32, spread: f32) -> EffectKind {
    let (offset_x, offset_y) = (2.0, 3.0);
    let color = ColorRgba::new(0.1, 0.1, 0.5, 0.7);
    if is_inner {
        EffectKind::InnerShadow {
            offset_x,
            offset_y,
            radius,
            spread,
            color,
        }
    } else {
        EffectKind::DropShadow {
            offset_x,
            offset_y,
            radius,
            spread,
            color,
            show_shadow_behind_node: false,
        }
    }
}

fn ramp() -> PaintKind {
    let stop = |position, [r, g, b]: [f32; 3]| GradientStop {
        position,
        color: ColorRgba::new(r, g, b, 1.0),
        token_ref: None,
    };
    PaintKind::GradientLinear {
        stops: vec![stop(0.0, [0.9, 0.8, 0.1]), stop(1.0, [0.2, 0.3, 0.9])],
        transform: Transform2D::identity(),
        interpolation: Default::default(),
    }
}

/// Stripes on a gradient under a `kind` of node with one effect.
fn scene(kind: NodeKind, blend_mode: BlendMode, opacity: f32, given: EffectKind) -> Scene {
    let mut ground = filled(
        "ground",
        NodeKind::Rectangle,
        [0.0, 0.0, 120.0, 90.0],
        [1.0; 4],
    );
    ground.fills[0].kind = ramp();
    let mut nodes = vec![ground];
    nodes.extend((0..6).map(|index| {
        let x = 20.0 * index as f32 + 3.0;
        filled(
            &format!("stripe{index}"),
            NodeKind::Rectangle,
            [x, 0.0, 9.0, 90.0],
            [0.1, 0.5, 0.2, 1.0],
        )
    }));
    let mut node = filled("node", kind, [30.0, 22.0, 60.0, 44.0], [0.9, 0.9, 1.0, 0.4]);
    node.corner_radii = CornerRadii::uniform(7.0);
    (node.blend_mode, node.opacity) = (blend_mode, opacity);
    node.effects = vec![effect(given)];
    nodes.push(node);
    on_page(
        Scene::board(120.0, 90.0, nodes),
        Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
    )
}

fn on_page(mut scene: Scene, background: Option<ColorRgba>) -> Scene {
    scene.doc.pages = vec![PageMeta {
        id: NodeId::new("page"),
        name: "page".to_owned(),
        background,
        background_token: None,
        root_children: vec![scene.root.clone()],
    }];
    scene
}

/// Every effect that a look changes.
fn scenes() -> Vec<(String, Scene)> {
    let mut found = Vec::new();
    for radius in [5.0, 24.0] {
        for (is_inner, kind, spread) in [
            (false, NodeKind::Rectangle, 0.0),
            (false, NodeKind::Rectangle, 3.0),
            (false, NodeKind::Ellipse, 0.0),
            (true, NodeKind::Rectangle, 0.0),
            (true, NodeKind::Ellipse, 0.0),
        ] {
            let name = format!("shadow of a {kind:?}, inner {is_inner}, {radius} and {spread}");
            let given = shadow(is_inner, radius, spread);
            found.push((name, scene(kind, BlendMode::Normal, 1.0, given)));
        }
        for (blend_mode, opacity) in [
            (BlendMode::Normal, 1.0),
            (BlendMode::Normal, 0.5),
            (BlendMode::Multiply, 0.8),
        ] {
            for given in [
                EffectKind::LayerBlur { radius },
                EffectKind::BackgroundBlur { radius },
            ] {
                let name = format!("{given:?}, {blend_mode:?} at {opacity}");
                found.push((name, scene(NodeKind::Frame, blend_mode, opacity, given)));
            }
        }
    }
    found
}

/// Casters and layers that no closed form covers, a pattern, and radii that reach farther than any table of a Gaussian over finished pixels.
fn uncommon_scenes() -> Vec<(String, Scene)> {
    let mut found = Vec::new();
    let turn = |node: &mut NodeRecord| {
        (node.transform.m00, node.transform.m01) = (0.8, -0.6);
        (node.transform.m10, node.transform.m11) = (0.6, 0.8);
    };
    let edited = |given: EffectKind, edit: &dyn Fn(&mut NodeRecord)| {
        let mut scene = scene(NodeKind::Rectangle, BlendMode::Normal, 1.0, given);
        edit(scene.doc.nodes.get_mut(&NodeId::new("node")).unwrap());
        scene
    };
    for is_inner in [false, true] {
        for spread in [0.0, 4.0, -4.0, -40.0] {
            let given = shadow(is_inner, 8.0, spread);
            let name = format!("inner {is_inner}, spread {spread}");
            found.push((format!("turned rect, {name}"), edited(given.clone(), &turn)));
            let uneven = |node: &mut NodeRecord| node.corner_radii.top_left = 0.0;
            found.push((format!("uneven rect, {name}"), edited(given, &uneven)));
        }
        // Without a fill the strokes cast it, and an inner one falls into them.
        for align in [StrokeAlign::Inside, StrokeAlign::Center] {
            let ring = |node: &mut NodeRecord| {
                node.fills.clear();
                node.strokes = vec![Stroke {
                    weight: 9.0,
                    align,
                    paint: solid([0.8, 0.3, 0.2, 1.0]),
                    ..Stroke::default()
                }];
            };
            let name = format!("{align:?} strokes, inner {is_inner}");
            found.push((name, edited(shadow(is_inner, 6.0, 3.0), &ring)));
        }
        for radius in [0.4, 1.0, 200.0] {
            let given = shadow(is_inner, radius, 0.0);
            let name = format!("rect, inner {is_inner}, radius {radius}");
            found.push((name, edited(given, &|_| ())));
        }
        let text = |node: &mut NodeRecord| {
            node.kind = NodeKind::Text;
            node.text = Some(TextData {
                content: "Glow".to_owned(),
                default_style: TextStyle {
                    font_size: 28.0,
                    color: Some(ColorRgba::new(0.7, 0.2, 0.1, 1.0)),
                    ..TextStyle::default()
                },
                ..TextData::default()
            });
        };
        let given = shadow(is_inner, 5.0, 0.0);
        found.push((format!("text, inner {is_inner}"), edited(given, &text)));
        let mut boolean = edited(shadow(is_inner, 6.0, 0.0), &|node| {
            node.kind = NodeKind::BooleanOperation;
            node.boolean_op = Some(BooleanOp::Subtract);
            node.children = ["left", "right"].map(NodeId::new).to_vec();
        });
        let operands = [
            ("left", [0.0, 0.0, 40.0, 40.0]),
            ("right", [20.0, 10.0, 30.0, 30.0]),
        ];
        boolean = boolean.with_nodes(
            operands
                .map(|(id, xywh)| filled(id, NodeKind::Ellipse, xywh, [1.0; 4]))
                .to_vec(),
        );
        found.push((format!("boolean, inner {is_inner}"), boolean));
    }
    for radius in [0.4, 1.0, 200.0] {
        for given in [
            EffectKind::LayerBlur { radius },
            EffectKind::BackgroundBlur { radius },
        ] {
            found.push((format!("{given:?}"), edited(given, &|_| ())));
        }
    }
    found.push(("pass-through layer".to_owned(), pass_through_layer()));
    found
}

/// A blurred layer whose content blends with what lies below it.
fn pass_through_layer() -> Scene {
    let blur = EffectKind::LayerBlur { radius: 6.0 };
    let mut layer = scene(NodeKind::Frame, BlendMode::PassThrough, 1.0, blur);
    let node = layer.doc.nodes.get_mut(&NodeId::new("node")).unwrap();
    node.children = vec![NodeId::new("shade")];
    let mut shade = filled(
        "shade",
        NodeKind::Rectangle,
        [8.0, 6.0, 30.0, 20.0],
        [0.8, 0.4, 0.4, 1.0],
    );
    shade.blend_mode = BlendMode::Multiply;
    layer.with_nodes(vec![shade])
}

/// A glass that a round frame clips, exported without what is around it, over a page of this colour.
fn exported_glass(page: Option<ColorRgba>) -> Scene {
    let mut pane = filled(
        "pane",
        NodeKind::Frame,
        [6.0, 5.0, 60.0, 40.0],
        [0.0, 0.0, 0.0, 0.3],
    );
    pane.effects = vec![effect(EffectKind::BackgroundBlur { radius: 9.0 })];
    let child =
        |parent: &mut NodeRecord, child: &NodeRecord| parent.children = vec![child.id.clone()];
    let mut holder = filled(
        "holder",
        NodeKind::Frame,
        [24.0, 16.0, 56.0, 40.0],
        [0.9, 0.4, 0.2, 0.6],
    );
    (holder.clips_content, holder.corner_radii) = (true, CornerRadii::uniform(8.0));
    child(&mut holder, &pane);
    let mut section = filled(
        "section",
        NodeKind::Section,
        [0.0, 0.0, 60.0, 70.0],
        [1.0; 4],
    );
    section.fills = vec![solid([0.1, 0.4, 0.3, 0.8])];
    child(&mut section, &holder);
    let scene = Scene::board(100.0, 70.0, vec![section]).with_nodes(vec![holder, pane]);
    let mut scene = on_page(scene, page);
    (scene.root, scene.background) = (NodeId::new("holder"), None);
    scene
}

fn codes(out: &RasterOutput) -> BTreeSet<&str> {
    out.diagnostics.iter().map(|d| d.code.as_str()).collect()
}

#[test]
fn a_tent_without_noise_is_the_same_on_both_backends_and_a_level_from_figmas() {
    if !require_gpu_or_skip("a_tent_without_noise") {
        return;
    }
    for (name, mut scene) in scenes() {
        let (_, figma) = assert_parity(&name, &scene);
        scene.look = look(BlurKernel::Tent, false);
        let (_, plain) = assert_parity(&format!("{name}, dither off"), &scene);
        let diff = pixel_diff(&plain.image, &figma.image);
        assert!(diff.changed_px > 0, "{name}: the noise is still there");
        // The gradient, the shadow and what lies over both carry up to a level each.
        assert!(diff.max_delta <= 3, "{name}: {diff}");
    }
}

#[test]
fn a_gaussian_is_a_look_of_its_own_and_the_same_on_both_backends() {
    if !require_gpu_or_skip("a_gaussian_is_a_look_of_its_own") {
        return;
    }
    let glasses = [Some(1.0), Some(0.5), None].map(|alpha| {
        let page = alpha.map(|alpha| ColorRgba::new(0.9, 0.8, 0.7, alpha));
        (
            format!("glass on a page of {alpha:?}"),
            exported_glass(page),
        )
    });
    for (name, mut scene) in scenes().into_iter().chain(glasses) {
        let tent = scene.render(RenderBackend::Cpu);
        for dither in [true, false] {
            scene.look = look(BlurKernel::Gaussian, dither);
            let (_, cpu) = assert_parity(&format!("{name}, gaussian, dither {dither}"), &scene);
            assert_eq!(codes(&cpu), codes(&tent), "{name}");
            let change = pixel_diff(&cpu.image, &tent.image);
            assert!(change.max_delta >= 2, "{name}: {change}");
        }
    }
}

#[test]
fn every_path_of_a_blur_is_the_same_on_both_backends_in_every_look() {
    if !require_gpu_or_skip("every_path_of_a_blur") {
        return;
    }
    for (name, mut scene) in uncommon_scenes() {
        for kernel in [BlurKernel::Tent, BlurKernel::Gaussian] {
            for dither in [true, false] {
                scene.look = look(kernel, dither);
                assert_parity(&format!("{name}, {kernel}, dither {dither}"), &scene);
            }
        }
    }
}

/// The corner cell of a blur can weigh so little that a texture unit reads nothing of it, which dither must leave clear, as in Figma; this is `lb8-group` of the oracle.
#[test]
fn the_faintest_corners_of_a_layer_blur_are_clear_on_both_backends() {
    if !require_gpu_or_skip("the_faintest_corners_of_a_layer_blur") {
        return;
    }
    // The blur of a single shape would be drawn as its shadow.
    let mut group = node("group", NodeKind::Group, [56.0, 56.0, 80.0, 80.0]);
    group.effects = vec![effect(EffectKind::LayerBlur { radius: 8.0 })];
    group.children = ["red", "blue"].map(Into::into).into();
    let half = |id: &str, x, ink| {
        let place = [x, 0.0, 40.0, 80.0];
        filled(id, NodeKind::Rectangle, place, ink)
    };
    let halves = vec![
        half("red", 0.0, [1.0, 0.0, 0.0, 1.0]),
        half("blue", 40.0, [0.0, 0.0, 1.0, 1.0]),
    ];
    let mut scene = Scene::board(160.0, 160.0, vec![group]).with_nodes(halves);
    (scene.background, scene.rounding, scene.scale) = (None, FigmaRounding::Export, 2.0);
    let (gpu, _) = assert_parity("the corners", &scene);
    for (x, y) in [(285, 103), (103, 285)] {
        assert_eq!(pixel_at(&gpu.image, x, y), [0; 4], "{x}, {y}");
    }
}
