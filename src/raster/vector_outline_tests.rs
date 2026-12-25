use tiny_skia::{FillRule, Mask, Transform};

use super::*;
use crate::ir::VertexStyle;

const MIB: usize = 1024 * 1024;

fn data(path: &str, styles: &[VertexStyle]) -> VectorData {
    VectorData {
        path_commands: vec![path.to_owned()],
        vertex_styles: styles.to_vec(),
        ..VectorData::default()
    }
}

fn vector(data: VectorData, radius: f32) -> NodeRecord {
    NodeRecord {
        kind: NodeKind::Vector,
        name: "shape".to_owned(),
        corner_radii: CornerRadii::uniform(radius),
        vector: Some(data),
        ..NodeRecord::default()
    }
}

fn radius(vertex: u32, radius: f32) -> VertexStyle {
    VertexStyle {
        vertex,
        radius: Some(radius),
        ..VertexStyle::default()
    }
}

fn numbers(path: &str) -> Vec<f32> {
    let words = path.split_whitespace();
    words.filter_map(|word| word.parse().ok()).collect()
}

fn assert_path(found: &str, expected: &str) {
    let letters =
        |path: &str| -> String { path.chars().filter(char::is_ascii_alphabetic).collect() };
    assert_eq!(letters(found), letters(expected), "{found}");
    let pairs = numbers(found).into_iter().zip(numbers(expected));
    for (a, b) in pairs {
        assert!((a - b).abs() < 2e-3, "{a} is not {b} in {found}");
    }
}

/// Outlines that Figma stored for vectors of DashStack (0:740, 0:4529) and Material 3 (58966:4144).
#[test]
fn corners_are_round_like_the_outlines_that_figma_stores() {
    let cases = [
        (
            "M 0.6263922 0 L 1.9597256 0 L 2.6263924 6.6666665 L 7.293059 9.333333 L 7.293059 10.666667 L -0.040274397 8.666667 Z",
            vec![
                radius(0, 0.5),
                radius(1, 0.5),
                radius(3, 0.5),
                radius(4, 0.5),
                radius(5, 0.5),
            ],
            "M 0.5909 0.4617 C 0.6109 0.2012 0.8281 0 1.0894 0 L 1.5072 0 C 1.7641 0 1.9792 0.1946 2.0048 0.4502 L 2.6264 6.6667 L 7.0411 9.1894 C 7.1969 9.2784 7.2931 9.4441 7.2931 9.6235 L 7.2931 10.012 C 7.2931 10.3417 6.9796 10.5812 6.6615 10.4944 L 0.3584 8.7754 C 0.127 8.7123 -0.027 8.4938 -0.0086 8.2547 L 0.5909 0.4617 Z",
        ),
        (
            // Beside a curve, and a radius of 0 on the corners of the curve itself.
            "M 183.5 3.5 L 183.5 29 L 0 29 C 0 9.118 59.933 0 134.4815 0 C 156.8405 0 164.93 0.933 183.5 3.5 Z",
            vec![radius(1, 4.0)],
            "M 183.5 3.5 L 183.5 25 C 183.5 27.2091 181.7091 29 179.5 29 L 0 29 C 0 9.118 59.933 0 134.4815 0 C 156.8405 0 164.93 0.933 183.5 3.5 Z",
        ),
    ];
    for (outline, styles, expected) in cases {
        let mut node = vector(data(outline, &styles), 0.0);
        round_authored_vector(&mut node).unwrap();
        let found = node.vector.clone().unwrap();
        assert_path(&found.path_commands[0], expected);
        assert_eq!(found.outline, [outline]);
        // A second pass, as after an import, leaves it alone.
        let once = node.clone();
        round_authored_vector(&mut node).unwrap();
        assert_eq!(node, once);
    }
    // A radius of more than half a side takes that half.
    let mut bar = vector(
        data(
            "M 0 0 L 8 0 L 8 80 L 0 80 Z",
            &[radius(0, 100.0), radius(1, 100.0)],
        ),
        0.0,
    );
    round_authored_vector(&mut bar).unwrap();
    let k = 4.0 - 4.0 * KAPPA as f32;
    let expected = format!(
        "M 0 4 C 0 {k} {k} 0 4 0 L 4 0 C {} 0 8 {k} 8 4 L 8 80 L 0 80 L 0 4 Z",
        8.0 - k
    );
    assert_path(&bar.vector.unwrap().path_commands[0], &expected);
}

#[test]
fn a_radius_that_cannot_be_drawn_is_an_error() {
    let curved = "M 0 0 C 0 40 40 40 40 0 L 20 -30 Z";
    let error = round_authored_vector(&mut vector(data(curved, &[]), 5.0)).unwrap_err();
    assert!(error.to_string().contains("beside a curve"), "{error}");
    let mut bound = vector(data("M 0 0 L 9 0 L 9 9 Z", &[]), 5.0);
    let fields = &mut bound.variable_bindings.fields;
    fields.insert("corner_radius".to_owned(), "card".to_owned());
    let error = round_authored_vector(&mut bound).unwrap_err();
    assert!(error.to_string().contains("must be a number"), "{error}");
}

fn covered(node: &NodeRecord, stroke: &Stroke) -> Mask {
    let budget = RequestMemoryBudget::new(MIB);
    let data = node.vector.as_ref().unwrap();
    let area = stroke_with_vertex_styles(node, data, stroke, None, &budget).unwrap();
    let mut mask = Mask::new(120, 80).unwrap();
    mask.fill_path(
        &area.unwrap(),
        FillRule::Winding,
        false,
        Transform::identity(),
    );
    mask
}

#[test]
fn every_end_has_its_own_cap_and_every_vertex_its_own_join() {
    let stroke = Stroke {
        weight: 10.0,
        align: StrokeAlign::Center,
        cap: StrokeCap::Square,
        ..Stroke::default()
    };
    let cap = |vertex, cap| VertexStyle {
        vertex,
        cap: Some(cap),
        ..VertexStyle::default()
    };
    let is_in = |mask: &Mask, x: u32, y: u32| mask.data()[(y * 120 + x) as usize] != 0;
    for (last, beyond, corner) in [
        (StrokeCap::None, false, false),
        (StrokeCap::Round, true, false),
        (StrokeCap::Square, true, true),
    ] {
        let line = vector(data("M 20 40 L 80 40", &[cap(1, last)]), 0.0);
        let mask = covered(&line, &stroke);
        // The first end keeps the square cap of the stroke.
        assert!(is_in(&mask, 15, 36) && !is_in(&mask, 14, 40), "{last:?}");
        assert!(is_in(&mask, 79, 40) && is_in(&mask, 50, 44), "{last:?}");
        assert_eq!(
            (is_in(&mask, 83, 40), is_in(&mask, 84, 36)),
            (beyond, corner),
            "{last:?}"
        );
    }
    let arrow = vector(
        data("M 20 40 L 80 40", &[cap(1, StrokeCap::TriangleArrow)]),
        0.0,
    );
    let mask = covered(&arrow, &stroke);
    // The head starts 50 px before the tip and narrows to it.
    assert!(is_in(&mask, 35, 15) && !is_in(&mask, 28, 30));
    assert!(is_in(&mask, 60, 30) && !is_in(&mask, 65, 30));
    // Nothing cancels where the parts overlap.
    assert!((16..79).all(|x| is_in(&mask, x, 40)));

    for (join, tip, inner) in [
        (StrokeJoin::Miter, true, true),
        (StrokeJoin::Round, false, true),
        (StrokeJoin::Bevel, false, false),
    ] {
        let style = VertexStyle {
            vertex: 1,
            join: Some(join),
            ..VertexStyle::default()
        };
        let elbow = vector(data("M 20 20 L 80 20 L 80 70", &[style]), 0.0);
        let round = Stroke {
            join: StrokeJoin::Round,
            ..stroke.clone()
        };
        let mask = covered(&elbow, &round);
        assert_eq!(
            (is_in(&mask, 84, 15), is_in(&mask, 83, 17)),
            (tip, inner),
            "{join:?}"
        );
    }
}

#[test]
fn vertices_count_like_the_points_of_a_path() {
    let count = |path: &str| vertex_count(&[path.to_owned()]);
    assert_eq!(count("M 0 0 L 9 0 L 9 9"), 3);
    assert_eq!(count("M 0 0 L 9 0 L 9 9 Z"), 3);
    assert_eq!(
        count("M 0 0 L 9 0 L 9 9 L 0 0 Z M 20 20 C 30 20 30 30 20 20 Z"),
        4
    );
    assert_eq!(count(""), 0);
}

#[test]
fn the_box_of_an_open_arrow_ends_at_its_round_ends() {
    let line = vector(data("M 0 0 L 80 0", &[]), 0.0);
    let stroke = Stroke {
        weight: 4.0,
        cap: StrokeCap::LineArrow,
        ..Stroke::default()
    };
    let found = heads_bounds(&line, &stroke, 80.0, 0.0).unwrap();
    // A leg of 18 at 45 degrees, and half the weight around all of it.
    let side = 18.0 * std::f32::consts::FRAC_1_SQRT_2 + 2.0;
    for (a, b) in found.into_iter().zip([-2.0, -side, 82.0, side]) {
        assert!((a - b).abs() < 0.01, "{found:?}");
    }
}
