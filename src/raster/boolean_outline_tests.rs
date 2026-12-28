use kurbo::{Affine, PathEl};

use super::*;

fn rect(x: f32, y: f32, w: f32, h: f32) -> BooleanShape {
    let path = PathBuilder::from_rect(tiny_skia::Rect::from_xywh(x, y, w, h).unwrap());
    BooleanShape::leaf(&path, Affine::IDENTITY, false)
}

fn circle(x: f64, y: f64, side: f32) -> BooleanShape {
    let path = crate::raster::geometry::build_oval_path(side, side).unwrap();
    BooleanShape::leaf(&path, Affine::translate((x, y)), false)
}

fn combine(op: BooleanOp, parts: Vec<BooleanShape>) -> BooleanShape {
    BooleanShape::Combine { op, parts }
}

fn outline(op: BooleanOp, parts: Vec<BooleanShape>) -> BezPath {
    outline_of(&combine(op, parts)).unwrap().unwrap()
}

/// Rings, lines and curves; the line that closes a ring is not among them.
fn counts(path: &BezPath) -> [usize; 3] {
    let count = |is: fn(&PathEl) -> bool| path.elements().iter().filter(|e| is(e)).count();
    [
        count(|e| matches!(e, PathEl::MoveTo(_))),
        count(|e| matches!(e, PathEl::LineTo(_))),
        count(|e| matches!(e, PathEl::CurveTo(..))),
    ]
}

/// The square and the circle of the oracle's cells, 62 px each.
fn oracle(op: BooleanOp) -> BezPath {
    outline(
        op,
        vec![rect(0.0, 0.0, 62.0, 62.0), circle(30.0, 28.0, 62.0)],
    )
}

#[test]
fn a_square_and_a_circle_meet_at_two_vertices() {
    // One quarter of the circle is hidden, and two are cut.
    let union = oracle(BooleanOp::Union);
    assert_eq!(counts(&union), [1, 3, 3]);
    assert_eq!(counts(&oracle(BooleanOp::Subtract))[0], 1);
    assert_eq!(counts(&oracle(BooleanOp::Intersect))[0], 1);
    assert_eq!(counts(&oracle(BooleanOp::Exclude))[0], 2);
}

#[test]
fn areas_add_up_and_every_ring_runs_the_same_way() {
    let area = |op| oracle(op).area();
    let [union, both, left, either] = [
        area(BooleanOp::Union),
        area(BooleanOp::Intersect),
        area(BooleanOp::Subtract),
        area(BooleanOp::Exclude),
    ];
    let (square, disc) = (62.0 * 62.0, std::f64::consts::PI * 31.0 * 31.0);
    assert!((union.abs() + both.abs() - square - disc).abs() < 1.0);
    assert!((left.abs() + both.abs() - square).abs() < 1e-3);
    assert!(
        (union - both - either).abs() < 1e-3,
        "{union} {both} {either}"
    );
}

#[test]
fn exclude_rings_follow_each_crescent_instead_of_union_and_lens() {
    let rings = |path: &BezPath| -> Vec<BezPath> {
        let mut out = Vec::new();
        for el in path.elements() {
            if matches!(el, PathEl::MoveTo(_)) {
                out.push(BezPath::new());
            }
            if let Some(ring) = out.last_mut() {
                ring.push(*el);
            }
        }
        out
    };
    let circles = outline(
        BooleanOp::Exclude,
        vec![circle(0.0, 0.0, 60.0), circle(36.0, 0.0, 60.0)],
    );
    let parts = rings(&circles);
    assert_eq!(parts.len(), 2);
    for part in &parts {
        assert!(
            part.area() > 0.0,
            "each crescent of Exclude must wind positively, got area {}",
            part.area()
        );
    }
    assert!(
        (parts[0].area() - parts[1].area()).abs() < 1e-3,
        "symmetric circles produce equal crescents, got {} and {}",
        parts[0].area(),
        parts[1].area()
    );
}

#[test]
fn holes_and_separate_parts_get_rings_of_their_own() {
    let ring = outline(
        BooleanOp::Subtract,
        vec![rect(0.0, 0.0, 60.0, 60.0), circle(14.0, 14.0, 32.0)],
    );
    assert_eq!(counts(&ring), [2, 3, 4]);
    let apart = outline(
        BooleanOp::Union,
        vec![rect(0.0, 0.0, 9.0, 9.0), rect(20.0, 0.0, 9.0, 9.0)],
    );
    assert_eq!(counts(&apart), [2, 6, 0]);
}

#[test]
fn sides_that_lie_on_each_other_vanish_or_stay_once() {
    let joined = outline(
        BooleanOp::Union,
        vec![rect(0.0, 0.0, 10.0, 10.0), rect(10.0, 0.0, 10.0, 10.0)],
    );
    assert!((joined.area().abs() - 200.0).abs() < 1e-6);
    assert_eq!(counts(&joined)[0], 1);
    let twice = outline(
        BooleanOp::Union,
        vec![circle(0.0, 0.0, 30.0), circle(0.0, 0.0, 30.0)],
    );
    assert_eq!(counts(&twice), [1, 0, 4]);
    let nothing = combine(
        BooleanOp::Exclude,
        vec![rect(0.0, 0.0, 5.0, 5.0), rect(0.0, 0.0, 5.0, 5.0)],
    );
    assert!(outline_of(&nothing).unwrap().is_none());
}

#[test]
fn a_side_keeps_no_vertex_where_a_hidden_side_ends() {
    // The upper side of the wide bar passes the narrow one only below its edge.
    let cross = outline(
        BooleanOp::Union,
        vec![rect(0.0, 10.0, 60.0, 20.0), rect(20.0, 10.0, 20.0, 40.0)],
    );
    assert!((cross.area().abs() - 1600.0).abs() < 1e-6);
    let own = circle(0.0, 0.0, 40.0);
    let inside = outline(BooleanOp::Union, vec![own, rect(18.0, 18.0, 4.0, 4.0)]);
    assert_eq!(counts(&inside), [1, 0, 4]);
}

#[test]
fn nested_operations_and_even_odd_parts_keep_their_rules() {
    let hole = combine(
        BooleanOp::Subtract,
        vec![rect(0.0, 0.0, 60.0, 60.0), rect(20.0, 20.0, 20.0, 20.0)],
    );
    let filled = outline(BooleanOp::Union, vec![hole, rect(25.0, 25.0, 10.0, 10.0)]);
    assert_eq!(counts(&filled)[0], 3);
    assert!((filled.area().abs() - 3300.0).abs() < 1e-6);
}
