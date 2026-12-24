//! Layers, groups and masks sample by sample: S6p for pass-through groups, S7 and S2m for isolated layers, all of it under clips that cross their edges.

use akort_design::ir::{BlendMode, BooleanOp, MaskKind, Transform2D};
use akort_design::raster::display_list::{
    BooleanExpr, DisplayListBuilder, EffectSource, PaintCmd, PathFillRule, PathId, ResolvedPaint,
};
use akort_design::raster::exact::{blend, fade_seeded, masked, over, store};
use tiny_skia::PathBuilder;

use super::harness::{Canvas, Gpu, MODES, View, fill, list, unit};
use super::translucent::assert_whole_and_sliced;

const RULE: PathFillRule = PathFillRule::NonZero;
/// Large enough for slices.
const SIZE: [u32; 2] = [290, 280];

/// A triangle whose corners are in 1/32 px; no sample may lie on its outline.
type Corners = [[i32; 2]; 3];

const LARGE: Corners = [[203, 151], [8757, 1703], [2609, 8611]];
const STEEP: Corners = [[7001, 307], [8903, 8407], [1105, 6707]];
const FLAT: Corners = [[507, 5205], [8809, 3307], [6403, 7909]];
const WINDOW: Corners = [[1303, 803], [8207, 2909], [3101, 8003]];

fn holds(corners: Corners, at: [u32; 2]) -> bool {
    let [x, y] = at.map(i64::from);
    let corners = corners.map(|corner| corner.map(i64::from));
    let sides = [0, 1, 2].map(|index| {
        let ([ax, ay], [bx, by]) = (corners[index], corners[(index + 1) % 3]);
        (bx - ax) * (y - ay) - (by - ay) * (x - ax)
    });
    let on_outline = sides.contains(&0)
        && (sides.iter().all(|side| *side >= 0) || sides.iter().all(|side| *side <= 0));
    assert!(!on_outline, "{corners:?} has {at:?} on its outline");
    sides.iter().all(|side| *side > 0) || sides.iter().all(|side| *side < 0)
}

fn moved(corners: Corners, [x, y]: [i32; 2]) -> Corners {
    corners.map(|corner| [corner[0] + x, corner[1] + y])
}

fn triangle(b: &mut DisplayListBuilder, corners: Corners) -> PathId {
    let [a, second, third] = corners.map(|corner| corner.map(|v| v as f32 / 32.0));
    let mut path = PathBuilder::new();
    path.move_to(a[0], a[1]);
    path.line_to(second[0], second[1]);
    path.line_to(third[0], third[1]);
    path.close();
    b.push_tiny_skia_path(&path.finish().unwrap()).unwrap()
}

/// What a scene consists of; each node is both recorded and evaluated for one sample.
enum Node {
    Fill(Corners, [u8; 4]),
    Boolean(BooleanOp, [Corners; 3], [u8; 4]),
    Clip(Corners, Vec<Node>),
    /// What casts it, the node itself, and the offset in 1/32 px; the bool shows it behind the node.
    Drop([Corners; 2], [i32; 2], [u8; 4], bool),
    Inner([Corners; 2], [i32; 2], [u8; 4]),
    Group(f32, Vec<Node>),
    Layer(f32, BlendMode, Vec<Node>),
    /// Its source and its content.
    AlphaMask(Vec<Node>, Vec<Node>),
    VectorMask(Corners, Vec<Node>),
}

fn record(b: &mut DisplayListBuilder, nodes: &[Node]) {
    for node in nodes {
        let (open, inner, close) = match node {
            Node::Fill(corners, ink) => {
                let path = triangle(b, *corners);
                b.push_cmd(fill(path, *ink)).unwrap();
                continue;
            }
            Node::Drop(outlines, offset, ink, _) | Node::Inner(outlines, offset, ink) => {
                let [spread_path, path] = outlines.map(|corners| triangle(b, corners));
                let source = EffectSource::SpreadPath {
                    path,
                    spread_path,
                    fill_rule: RULE,
                    transform: Transform2D::identity(),
                };
                let (color, offset) = (unit(*ink), offset.map(|v| v as f32 / 32.0));
                // The path that casts it already holds the spread.
                let (radius, spread, blend_mode) = (0.0, 2.0, BlendMode::Normal);
                let shadow = if let Node::Drop(.., show_behind_node) = node {
                    PaintCmd::DropShadow {
                        source,
                        color,
                        offset,
                        radius,
                        spread,
                        show_behind_node: *show_behind_node,
                        blend_mode,
                    }
                } else {
                    PaintCmd::InnerShadow {
                        source,
                        color,
                        offset,
                        radius,
                        spread,
                        blend_mode,
                    }
                };
                b.push_cmd(shadow).unwrap();
                continue;
            }
            Node::Boolean(op, shapes, ink) => {
                let children = shapes.map(|corners| BooleanExpr::Leaf {
                    path: triangle(b, corners),
                    fill_rule: RULE,
                    transform: Transform2D::identity(),
                });
                let expr = BooleanExpr::Combine {
                    op: *op,
                    children: children.into(),
                };
                let fill = PaintCmd::FillBoolean {
                    bool_id: b.push_boolean(expr).unwrap(),
                    transform: Transform2D::identity(),
                    node_size: SIZE.map(|side| side as f32),
                    paint: ResolvedPaint::Solid(unit(*ink)),
                    blend_mode: BlendMode::Normal,
                    opacity: 1.0,
                };
                b.push_cmd(fill).unwrap();
                continue;
            }
            Node::Clip(corners, inner) => {
                let clip = PaintCmd::PushClip {
                    path: triangle(b, *corners),
                    fill_rule: RULE,
                    transform: Transform2D::identity(),
                    inverted: false,
                };
                (clip, inner, PaintCmd::PopClip)
            }
            Node::Group(opacity, inner) => {
                let group = PaintCmd::PushPassThroughLayer {
                    opacity: *opacity,
                    layer_blur_radius: None,
                    max_bg_blur_radius: 0.0,
                    roi_scene_bounds: None,
                };
                (group, inner, PaintCmd::PopPassThroughLayer)
            }
            Node::AlphaMask(source, inner) => {
                let mask = PaintCmd::PushMaskGroup {
                    kind: MaskKind::Alpha,
                    vector_mask: None,
                };
                b.push_cmd(mask).unwrap();
                record(b, source);
                (PaintCmd::BeginMaskContent, inner, PaintCmd::PopMaskGroup)
            }
            Node::VectorMask(corners, inner) => {
                let path = triangle(b, *corners);
                let mask = PaintCmd::PushMaskGroup {
                    kind: MaskKind::Vector,
                    vector_mask: Some((path, RULE, Transform2D::identity())),
                };
                b.push_cmd(mask).unwrap();
                (PaintCmd::BeginMaskContent, inner, PaintCmd::PopMaskGroup)
            }
            Node::Layer(opacity, blend_mode, inner) => {
                let layer = PaintCmd::PushIsolatedLayer {
                    opacity: *opacity,
                    blend_mode: *blend_mode,
                    layer_blur_radius: None,
                    bg_blurs: Vec::new(),
                    bounds_hint: None,
                };
                (layer, inner, PaintCmd::PopIsolatedLayer)
            }
        };
        b.push_cmd(open).unwrap();
        record(b, inner);
        b.push_cmd(close).unwrap();
    }
}

fn faded(bytes: [u8; 4], opacity: f32) -> [u8; 4] {
    bytes.map(|byte| store(f32::from(byte) / 255.0 * opacity))
}

fn ink_of(ink: [u8; 4]) -> [u8; 4] {
    let [r, g, b, a] = ink.map(|byte| f32::from(byte) / 255.0);
    [r * a, g * a, b * a, a].map(store)
}

fn shown(nodes: &[Node], below: [u8; 4], at: [u32; 2]) -> [u8; 4] {
    nodes.iter().fold(below, |below, node| match node {
        Node::Fill(corners, ink) if holds(*corners, at) => over(ink_of(*ink), below),
        Node::Clip(corners, inner) if holds(*corners, at) => shown(inner, below, at),
        Node::VectorMask(corners, inner) if holds(*corners, at) => {
            over(shown(inner, [0; 4], at), below)
        }
        Node::Drop([cast, own], offset, ink, shows_behind) => {
            let is_hidden = !shows_behind && holds(*own, at);
            if holds(moved(*cast, *offset), at) && !is_hidden {
                over(ink_of(*ink), below)
            } else {
                below
            }
        }
        Node::Inner([cast, own], offset, ink) => {
            if holds(*own, at) && !holds(moved(*cast, *offset), at) {
                over(ink_of(*ink), below)
            } else {
                below
            }
        }
        Node::Boolean(op, shapes, ink) => {
            let [first, rest @ ..] = shapes.map(|corners| holds(corners, at));
            let covered = rest.into_iter().fold(first, |total, next| match op {
                BooleanOp::Union => total || next,
                BooleanOp::Intersect => total && next,
                BooleanOp::Subtract => total && !next,
                BooleanOp::Exclude => total != next,
            });
            if covered {
                over(ink_of(*ink), below)
            } else {
                below
            }
        }
        Node::Fill(..) | Node::Clip(..) | Node::VectorMask(..) => below,
        Node::AlphaMask(source, inner) => {
            let [_, _, _, mask] = shown(source, [0; 4], at);
            over(masked(shown(inner, [0; 4], at), mask), below)
        }
        Node::Group(opacity, inner) => fade_seeded(shown(inner, below, at), below, store(*opacity)),
        Node::Layer(opacity, mode, inner) => {
            blend(*mode, faded(shown(inner, [0; 4], at), *opacity), below)
        }
    })
}

fn assert_scenes(gpu: &mut Gpu, scenes: Vec<(&str, Vec<Node>)>) {
    assert_scenes_on(gpu, scenes, &[Canvas::Double, Canvas::Single]);
}

fn assert_scenes_on(gpu: &mut Gpu, scenes: Vec<(&str, Vec<Node>)>, canvases: &[Canvas]) {
    for (what, nodes) in scenes {
        let dl = list(|b| record(b, &nodes));
        for &canvas in canvases {
            for background in [[0; 4], [250, 240, 230, 255]] {
                let view = View {
                    size: SIZE,
                    canvas,
                    background: (background[3] > 0).then(|| unit(background)),
                    rounding: MODES[0],
                };
                let expected =
                    super::harness::four_passes(view, |at| shown(&nodes, background, at));
                let what = format!("{what} on {background:?}");
                assert_whole_and_sliced(gpu, &what, &dl, view, &expected);
            }
        }
    }
}

const GREEN: [u8; 4] = [23, 179, 87, 128];
const RED: [u8; 4] = [255, 0, 90, 201];
const BLUE: [u8; 4] = [40, 130, 220, 255];

#[test]
fn every_sample_of_a_layer_meets_its_own_backdrop() {
    let Some(mut gpu) = Gpu::open("every_sample_of_a_layer_meets_its_own_backdrop") else {
        return;
    };
    let below = || Node::Fill(LARGE, GREEN);
    let inner = || vec![Node::Fill(STEEP, RED), Node::Fill(FLAT, BLUE)];
    let window = |nodes| Node::Clip(WINDOW, nodes);
    let mut scenes = vec![
        ("group", vec![below(), Node::Group(0.3, inner())]),
        ("opaque group", vec![below(), Node::Group(1.0, inner())]),
        (
            "clipped group",
            vec![below(), window(vec![Node::Group(0.3, inner())])],
        ),
        (
            "group that clips",
            vec![below(), Node::Group(0.62, vec![window(inner())])],
        ),
        (
            "group in a layer in a clipped group",
            vec![
                below(),
                window(vec![Node::Group(
                    0.503,
                    vec![
                        Node::Fill(FLAT, GREEN),
                        Node::Layer(0.75, BlendMode::Normal, vec![Node::Group(0.37, inner())]),
                    ],
                )]),
            ],
        ),
    ];
    for mode in [BlendMode::Normal, BlendMode::Multiply, BlendMode::Screen] {
        let layer = || Node::Layer(0.6, mode, inner());
        scenes.push(("layer", vec![below(), layer()]));
        scenes.push(("clipped layer", vec![below(), window(vec![layer()])]));
    }
    assert_scenes(&mut gpu, scenes);
}

#[test]
fn every_sample_of_a_mask_meets_its_own_content() {
    let Some(mut gpu) = Gpu::open("every_sample_of_a_mask_meets_its_own_content") else {
        return;
    };
    let below = || Node::Fill(LARGE, GREEN);
    let inner = || vec![Node::Fill(STEEP, RED), Node::Fill(FLAT, BLUE)];
    let mut scenes = vec![(
        "vector mask",
        vec![below(), Node::VectorMask(WINDOW, inner())],
    )];
    for (what, ink) in [("hard mask", BLUE), ("soft mask", RED)] {
        let mask = || Node::AlphaMask(vec![Node::Fill(WINDOW, ink)], inner());
        scenes.push((what, vec![below(), mask()]));
        scenes.push((what, vec![below(), Node::Group(0.37, vec![mask()])]));
        scenes.push((what, vec![below(), Node::Clip(LARGE, vec![mask()])]));
    }
    assert_scenes(&mut gpu, scenes);
}

#[test]
fn booleans_combine_sample_by_sample() {
    let Some(mut gpu) = Gpu::open("booleans_combine_sample_by_sample") else {
        return;
    };
    let mut scenes = Vec::new();
    for (what, op) in [
        ("union", BooleanOp::Union),
        ("intersection", BooleanOp::Intersect),
        ("difference", BooleanOp::Subtract),
        ("exclusion", BooleanOp::Exclude),
    ] {
        for ink in [BLUE, RED] {
            let shape = || Node::Boolean(op, [LARGE, FLAT, STEEP], ink);
            let below = || Node::Fill(WINDOW, GREEN);
            scenes.push((what, vec![below(), shape()]));
            // The mask and the frame of the layer start at different texels.
            let clipped = Node::Clip(
                WINDOW,
                vec![Node::Layer(0.6, BlendMode::Normal, vec![shape()])],
            );
            scenes.push((what, vec![below(), clipped]));
        }
    }
    assert_scenes(&mut gpu, scenes);
}

#[test]
fn a_shadow_without_blur_covers_whole_samples() {
    let Some(mut gpu) = Gpu::open("a_shadow_without_blur_covers_whole_samples") else {
        return;
    };
    let below = || Node::Fill(FLAT, GREEN);
    let pair = [LARGE, WINDOW];
    let offset = [66, -38];
    let scenes = vec![
        (
            "drop shadow",
            vec![below(), Node::Drop(pair, offset, RED, false)],
        ),
        (
            "drop shadow behind its node",
            vec![below(), Node::Drop(pair, offset, RED, true)],
        ),
        (
            "opaque drop shadow",
            vec![below(), Node::Drop(pair, offset, BLUE, false)],
        ),
        (
            "inner shadow",
            vec![below(), Node::Inner([WINDOW, LARGE], offset, RED)],
        ),
        (
            "clipped inner shadow",
            vec![
                below(),
                Node::Clip(STEEP, vec![Node::Inner([WINDOW, LARGE], offset, RED)]),
            ],
        ),
    ];
    // On the other canvas the harness scales offsets, but no paths.
    assert_scenes_on(&mut gpu, scenes, &[Canvas::Double]);
}
