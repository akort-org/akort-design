use super::*;

fn strokes(weights: [f32; 4], radius: f32, align: StrokeAlign, dashes: &[f32]) -> SideStrokes<'_> {
    let [top, right, bottom, left] = weights;
    SideStrokes {
        size: [80.0, 80.0],
        radii: CornerRadii::uniform(radius),
        smoothing: 0.0,
        weights: StrokeWeights {
            top,
            right,
            bottom,
            left,
        },
        align,
        dashes,
    }
}

/// The bounds and the size of the area.
fn measured(strokes: &SideStrokes<'_>) -> ([f32; 4], f64) {
    let budget = RequestMemoryBudget::new(1 << 24);
    let area = strokes.area(&budget).unwrap().unwrap().unwrap();
    let bounds = area.bounds();
    let shape = BooleanShape::leaf(&area, Affine::IDENTITY, false);
    let outline = outline_of(&shape).unwrap().unwrap();
    let bounds = [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()];
    (bounds, kurbo::Shape::area(&outline).abs())
}

fn assert_near(got: [f32; 4], want: [f32; 4]) {
    let is_near = got.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.01);
    assert!(is_near, "{got:?} is not {want:?}");
}

#[test]
fn an_inside_side_has_a_square_inner_edge() {
    // The oracle's cell w8-0-0-0-r30: at 8 px below the top the round box starts 30 - sqrt(30² - 22²) px in.
    let (bounds, _) = measured(&strokes(
        [8.0, 0.0, 0.0, 0.0],
        30.0,
        StrokeAlign::Inside,
        &[],
    ));
    let start = 30.0 - (30.0_f32 * 30.0 - 22.0 * 22.0).sqrt();
    assert_near(bounds, [start, 0.0, 80.0 - start, 8.0]);
}

#[test]
fn an_outside_side_reaches_into_the_corners() {
    // The oracle's cell w-out: the line is as wide as the box and twice its weight high, without the round box.
    let (bounds, _) = measured(&strokes(
        [8.0, 0.0, 0.0, 0.0],
        20.0,
        StrokeAlign::Outside,
        &[],
    ));
    assert_near(bounds, [0.0, -8.0, 80.0, 8.0]);
}

#[test]
fn centred_sides_ignore_round_corners() {
    // The oracle's cells w3-4-0-4-0-center-r24 and w3-8-2-4-0-center-r24.
    let (bounds, area) = measured(&strokes(
        [4.0, 0.0, 4.0, 0.0],
        24.0,
        StrokeAlign::Center,
        &[],
    ));
    assert_near(bounds, [0.0, -2.0, 80.0, 82.0]);
    assert!((area - 2.0 * 80.0 * 4.0).abs() < 0.01, "{area}");
    let (bounds, _) = measured(&strokes(
        [8.0, 2.0, 4.0, 0.0],
        24.0,
        StrokeAlign::Center,
        &[],
    ));
    assert_near(bounds, [0.0, -4.0, 81.0, 82.0]);
}

#[test]
fn sides_that_meet_outside_have_a_square_join() {
    let (bounds, area) = measured(&strokes(
        [4.0, 6.0, 0.0, 0.0],
        0.0,
        StrokeAlign::Outside,
        &[],
    ));
    assert_near(bounds, [0.0, -4.0, 86.0, 80.0]);
    assert!(
        (area - (80.0 * 4.0 + 80.0 * 6.0 + 24.0)).abs() < 0.01,
        "{area}"
    );
}

#[test]
fn each_side_has_its_own_dashes() {
    // The oracle's cell dr-sides: five patterns of 16 px on each side with a weight.
    let sides = strokes([4.0, 0.0, 4.0, 0.0], 0.0, StrokeAlign::Inside, &[10.0, 6.0]);
    let (bounds, area) = measured(&sides);
    assert_near(bounds, [0.0, 0.0, 80.0, 80.0]);
    assert!((area - 2.0 * 50.0 * 4.0).abs() < 0.01, "{area}");
}

#[test]
fn a_box_without_weights_has_no_area() {
    let budget = RequestMemoryBudget::new(1 << 20);
    let none = strokes([0.0; 4], 10.0, StrokeAlign::Inside, &[]);
    assert!(none.area(&budget).unwrap().unwrap().is_none());
}
