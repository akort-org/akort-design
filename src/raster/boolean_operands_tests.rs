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
    let outcome = operand(node, [40.0, 40.0], &budget).unwrap();
    assert_eq!(outcome.problem, None);
    let Some(operand) = outcome.shape.as_node() else {
        panic!("expected non-empty operand");
    };
    let path = build_node_path(operand, 40.0, 40.0).unwrap().unwrap();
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

#[test]
fn zero_width_stroked_rect_is_empty_in_union_and_subtract_and_forwards_diagnostics() {
    use crate::ir::{NodeId, StrokeLook, WidthPoint};
    use crate::raster::display_list::PaintCmd;
    use crate::raster::display_list::record_boolean::test_support::{node, record_root, solid};

    let mut zero_rect = node("zero", NodeKind::Rectangle, [0.0, 0.0, 40.0, 40.0], &[]);
    zero_rect.strokes.push(Stroke {
        paint: paint(),
        weight: 4.0,
        align: StrokeAlign::Outside,
        ..Stroke::default()
    });
    zero_rect.stroke_look = Some(Box::new(StrokeLook {
        width_points: vec![
            WidthPoint {
                position: 0.0,
                ascent: 0.0,
                descent: 0.0,
                segment: 0,
            },
            WidthPoint {
                position: 1.0,
                ascent: 0.0,
                descent: 0.0,
                segment: 0,
            },
        ],
        dynamic: None,
        stroke_seed: None,
    }));

    let mut small = node("small", NodeKind::Rectangle, [5.0, 5.0, 10.0, 10.0], &[]);
    small.fills = vec![solid(1.0)];

    // 1. Union(zero_rect, small) must contain only `small` (1 leaf), NOT `zero_rect` as filled!
    let mut union_root = node(
        "union",
        NodeKind::BooleanOperation,
        [0.0, 0.0, 40.0, 40.0],
        &["zero", "small"],
    );
    union_root.boolean_op = Some(BooleanOp::Union);
    union_root.fills = vec![solid(0.5)];
    let union_dl = record_root(
        vec![union_root, zero_rect.clone(), small.clone()],
        &ResolvedView::default(),
        "union",
    );
    assert!(
        union_dl
            .diagnostics
            .iter()
            .any(|d| d.code == "VariableStrokeWidthApproximated"),
        "expected operand stroke-look diagnostics to be forwarded, got {:?}",
        union_dl.diagnostics
    );
    let [crate::raster::display_list::BooleanExpr::Combine { children, .. }] =
        union_dl.booleans.as_slice()
    else {
        panic!("expected union combine, got {:?}", union_dl.booleans);
    };
    assert_eq!(
        children.len(),
        1,
        "zero-width rect must not become a filled 40x40 leaf in union: {children:?}"
    );

    // 2. Subtract(zero_rect, small) must produce an empty Boolean (no FillBoolean drawn)!
    let mut sub_root = node(
        "sub",
        NodeKind::BooleanOperation,
        [0.0, 0.0, 40.0, 40.0],
        &["zero", "small"],
    );
    sub_root.boolean_op = Some(BooleanOp::Subtract);
    sub_root.fills = vec![solid(0.5)];
    let sub_dl = record_root(
        vec![sub_root, zero_rect.clone(), small.clone()],
        &ResolvedView::default(),
        "sub",
    );
    assert!(
        !sub_dl
            .commands
            .iter()
            .any(|c| matches!(c, PaintCmd::FillBoolean { .. })),
        "Subtract(empty, small) must draw nothing, got {:?}",
        sub_dl.commands
    );

    // 3. boolean_shape must agree: Union area = 100, Subtract area = None.
    let mut doc = AkDesignDocument::default();
    let mut sub_node = node(
        "sub",
        NodeKind::BooleanOperation,
        [0.0, 0.0, 40.0, 40.0],
        &["zero", "small"],
    );
    sub_node.boolean_op = Some(BooleanOp::Subtract);
    doc.nodes.insert(NodeId::new("sub"), sub_node.clone());
    doc.nodes.insert(NodeId::new("zero"), zero_rect);
    doc.nodes.insert(NodeId::new("small"), small);
    let resolved = ResolvedView::default();
    let occ = crate::layout::resolve_root_occurrence(&doc, &resolved, &NodeId::new("sub")).unwrap();
    let budget = RequestMemoryBudget::new(1 << 24);
    let shape = boolean_shape(
        &doc,
        &resolved,
        &occ,
        (0.0, 0.0),
        Affine::IDENTITY,
        &budget,
        0,
    )
    .unwrap()
    .unwrap();
    assert!(
        outline_of(&shape).unwrap().is_none(),
        "boolean_shape Subtract(empty, small) must have empty outline"
    );
}
