use super::*;
use crate::ir::{ColorRgba, Paint, PaintKind, StrokeAlign};

fn paint() -> Paint {
    Paint {
        visible: true,
        kind: PaintKind::Solid {
            color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
            token_ref: None,
        },
        ..Paint::default()
    }
}

fn stroked(kind: NodeKind, align: StrokeAlign, weight: f32) -> NodeRecord {
    let stroke = Stroke {
        paint: paint(),
        weight,
        align,
        ..Stroke::default()
    };
    NodeRecord {
        kind,
        width: 40.0,
        height: 40.0,
        strokes: vec![stroke],
        ..NodeRecord::default()
    }
}

/// The left edge and the covered area of what `node` adds.
fn covered(node: &NodeRecord) -> (f32, f64) {
    let budget = RequestMemoryBudget::new(1 << 24);
    let (operand, problem) = operand(node, [40.0, 40.0], &budget).unwrap();
    assert_eq!(problem, None);
    let path = build_node_path(&operand, 40.0, 40.0).unwrap().unwrap();
    let shape = BooleanShape::leaf(&path, Affine::IDENTITY, false);
    let outline = outline_of(&shape).unwrap().unwrap();
    (path.bounds().left(), kurbo::Shape::area(&outline).abs())
}

#[test]
fn a_layer_without_a_fill_adds_its_stroke() {
    use StrokeAlign::{Center, Inside, Outside};
    for (align, left, outer, inner) in [
        (Center, -2.0, 44.0, 36.0),
        (Inside, 0.0, 40.0, 32.0),
        (Outside, -4.0, 48.0, 40.0),
    ] {
        let (at, area) = covered(&stroked(NodeKind::Rectangle, align, 4.0));
        let want: f64 = outer * outer - inner * inner;
        assert!((at - left).abs() < 1e-3, "{align:?}: {at}");
        assert!(
            (area - want).abs() < 0.01,
            "{align:?}: {area} is not {want}"
        );
    }
    let (at, area) = covered(&stroked(NodeKind::Ellipse, Center, 6.0));
    let want = std::f64::consts::PI * (23.0 * 23.0 - 17.0 * 17.0);
    assert!(
        (at + 3.0).abs() < 1e-3 && (area - want).abs() < 1.0,
        "{at} {area}"
    );
}

#[test]
fn a_filled_layer_ignores_its_stroke() {
    // Moontekno 281:1357 has a stroke of 5 px outside, and its Boolean stays 428 px wide.
    let mut node = stroked(NodeKind::Rectangle, StrokeAlign::Outside, 5.0);
    node.fills = vec![paint()];
    assert_eq!(covered(&node), (0.0, 1600.0));
    node.fills[0].visible = false;
    assert!(covered(&node).0 < -4.0);
    node.strokes.clear();
    assert_eq!(covered(&node), (0.0, 1600.0));
}
