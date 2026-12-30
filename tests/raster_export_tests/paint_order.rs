//! Raster export paint order of sibling and nested nodes.

use akort_design::ir::{
    AkDesignDocument, BlendMode, ColorRgba, Effect, EffectKind, NodeId, NodeKind, NodeRecord,
    ResolvedView, RgbaImage, Stroke, StrokeAlign,
};
use akort_design::raster::{RasterOptions, Rasterizer};

use crate::common::{MockAssets, MockIcons, MockTextShaper, make_node, pixel_at, solid_paint};

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const WHITE: [u8; 4] = [255; 4];

fn render(nodes: &[NodeRecord], root: &str) -> RgbaImage {
    let mut doc = AkDesignDocument::default();
    for node in nodes {
        doc.nodes.insert(node.id.clone(), node.clone());
    }
    let (assets, shaper) = (MockAssets::new(), MockTextShaper::new());
    let resolved = ResolvedView::default();
    Rasterizer::new(&doc, &resolved, &assets, &shaper, &MockIcons)
        .render_node(&NodeId::new(root), &RasterOptions::default())
        .expect("render paint order scene")
        .image
}

fn target(kind: NodeKind, clips: bool) -> NodeRecord {
    let mut node = make_node("target", kind, 10.0, 10.0, 30.0, 30.0);
    node.clips_content = clips;
    node
}

/// White 50 x 50 board around `target`, whose blue child covers it when `covered`.
fn on_board(mut target: NodeRecord, covered: bool) -> RgbaImage {
    let mut board = make_node("board", NodeKind::Frame, 0.0, 0.0, 50.0, 50.0);
    board.clips_content = true;
    board.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));
    board.children.push(target.id.clone());
    let mut child = make_node("child", NodeKind::Rectangle, 0.0, 0.0, 30.0, 30.0);
    child.fills.push(solid_paint(0.0, 0.0, 1.0, 1.0));
    if covered {
        target.children.push(child.id.clone());
    }
    render(&[board, target, child], "board")
}

fn effect(kind: EffectKind) -> Effect {
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind,
        color_token: None,
    }
}

fn spread_shadow() -> Effect {
    effect(EffectKind::DropShadow {
        color: ColorRgba::new(0.0, 1.0, 0.0, 1.0),
        offset_x: 0.0,
        offset_y: 0.0,
        radius: 0.0,
        spread: 6.0,
        show_shadow_behind_node: false,
    })
}

#[test]
fn frame_stroke_covers_children_only_when_clipping() {
    for (clips, expected) in [(true, RED), (false, BLUE)] {
        let mut frame = target(NodeKind::Frame, clips);
        frame.strokes.push(Stroke {
            paint: solid_paint(1.0, 0.0, 0.0, 1.0),
            weight: 4.0,
            align: StrokeAlign::Inside,
            ..Stroke::default()
        });
        let image = on_board(frame, true);
        assert_eq!(pixel_at(&image, 12, 25), expected, "clips: {clips}");
        assert_eq!(pixel_at(&image, 25, 25), BLUE, "clips: {clips}");
    }
}

#[test]
fn inner_shadow_covers_children() {
    for clips in [true, false] {
        let mut frame = target(NodeKind::Frame, clips);
        frame.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));
        frame.effects.push(effect(EffectKind::InnerShadow {
            color: ColorRgba::new(0.0, 1.0, 0.0, 1.0),
            offset_x: 6.0,
            offset_y: 0.0,
            radius: 0.0,
            spread: 0.0,
        }));
        let image = on_board(frame, true);
        assert_eq!(pixel_at(&image, 12, 25), GREEN, "clips: {clips}");
        assert_eq!(pixel_at(&image, 25, 25), BLUE, "clips: {clips}");
    }
}

#[test]
fn shadow_spread_is_painted_by_clipping_frames_and_primitives() {
    for (kind, clips, expected) in [
        (NodeKind::Frame, true, GREEN),
        (NodeKind::Frame, false, WHITE),
        (NodeKind::Rectangle, false, GREEN),
    ] {
        let mut node = target(kind, clips);
        node.fills.push(solid_paint(0.0, 0.0, 1.0, 1.0));
        node.effects.push(spread_shadow());
        let image = on_board(node, false);
        assert_eq!(pixel_at(&image, 7, 25), expected, "{kind:?}, {clips}");
        assert_eq!(pixel_at(&image, 25, 25), BLUE, "{kind:?}, {clips}");
    }
}

#[test]
fn unpainted_spread_still_extends_the_export_bounds() {
    let mut frame = target(NodeKind::Frame, false);
    frame.fills.push(solid_paint(0.0, 0.0, 1.0, 1.0));
    frame.effects.push(spread_shadow());
    let image = render(&[frame], "target");
    assert_eq!((image.width, image.height), (42, 42));
    assert_eq!(pixel_at(&image, 3, 21)[3], 0);
    assert_eq!(pixel_at(&image, 21, 21), BLUE);
}
