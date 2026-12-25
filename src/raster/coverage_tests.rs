use tiny_skia::PathBuilder;

use super::*;
use crate::ir::Transform2D;
use crate::raster::display_list::{PathData, PathVerb, RoundedOutline};
use crate::raster::exact::curve::Segment;
use crate::raster::exact::curve::reference::{outline_winding, sample_point};

const SIZE: [u32; 2] = [40, 36];

fn star() -> PathData {
    let points: Vec<[f32; 2]> = [0, 2, 4, 1, 3]
        .map(|corner| {
            let turn = corner as f32 * std::f32::consts::TAU / 5.0;
            [20.0 + 18.3 * turn.sin(), 17.1 - 18.3 * turn.cos()]
        })
        .into();
    let mut verbs = vec![PathVerb::LineTo; 5];
    verbs[0] = PathVerb::MoveTo;
    PathData {
        verbs,
        bounds: PathData::compute_bounds(&points),
        points,
        ..PathData::empty()
    }
}

fn ring() -> PathData {
    let mut pb = PathBuilder::new();
    pb.push_circle(19.3, 18.2, 16.6);
    pb.push_circle(23.1, 17.0, 7.4);
    PathData::from_tiny_skia_path(&pb.finish().unwrap())
}

fn quads() -> PathData {
    let mut pb = PathBuilder::new();
    pb.move_to(-6.0, 3.0);
    pb.quad_to(60.0, -4.0, 31.0, 30.0);
    pb.quad_to(3.3, 44.0, 9.0, 12.0);
    pb.close();
    PathData::from_tiny_skia_path(&pb.finish().unwrap())
}

/// The closed contours that `walk` gives, on the grid of the canvas.
fn contours(shape: &Shape<'_>) -> Vec<Vec<Segment>> {
    let origin = shape.place.origin();
    let grid = |point: [f32; 2]| {
        [0, 1].map(|axis: usize| (point[axis] * 256.0) as i32 + origin[axis] * 256)
    };
    let mut found: Vec<Vec<Segment>> = Vec::new();
    let mut last = [0; 2];
    let walked = shape.outline.walk(&shape.place, &mut |step| {
        let segment = match step {
            Step::Start(to) => {
                last = grid(to);
                found.push(Vec::new());
                return Ok(());
            }
            Step::Line(to) => Segment::Line([last, grid(to)]),
            Step::Curve(curve) => curve,
            Step::Close => return Ok(()),
        };
        last = segment.end();
        found.last_mut().unwrap().push(segment);
        Ok(())
    });
    walked.unwrap();
    found
}

fn mask_of(shape: &Shape<'_>, passes: Passes, rows: Option<(u32, u32)>) -> Vec<u8> {
    let mut mask = Mask::new(SIZE[0], SIZE[1]).unwrap();
    shape.fill_mask(&mut mask, passes, rows).unwrap();
    mask.data().to_vec()
}

fn assert_matches_the_reference(shape: &Shape<'_>, name: &str) {
    let contours = contours(shape);
    let [left, top] = shape.place.origin();
    let mut samples = vec![0; (SIZE[0] * SIZE[1]) as usize];
    for pass in 0..PASS_COUNT {
        let drawn = mask_of(shape, Passes::One(pass), None);
        for (at, drawn) in (0..).zip(&drawn) {
            let (x, y) = (left + at % SIZE[0] as i32, top + at / SIZE[0] as i32);
            let winding = outline_winding(&contours, sample_point(x, y, pass)).unwrap();
            let is_inside = match shape.fill_rule {
                PathFillRule::NonZero => winding != 0,
                PathFillRule::EvenOdd => winding % 2 != 0,
            };
            let expected = if is_inside { 255 } else { 0 };
            assert_eq!(*drawn, expected, "{name}: texel ({x}, {y}), pass {pass}");
            samples[at as usize] += usize::from(is_inside);
        }
    }
    let mean = mask_of(shape, Passes::Mean, None);
    let expected: Vec<u8> = samples.iter().map(|&count| COVERAGE[count]).collect();
    assert_eq!(mean, expected, "{name}: all passes together");
}

#[test]
fn every_sample_has_the_winding_of_the_outline() {
    let turned = Transform2D {
        m00: 0.8,
        m01: -0.6,
        m02: 13.3,
        m10: 0.6,
        m11: 0.8,
        m12: -7.9,
    };
    for (name, path) in [("star", star()), ("ring", ring()), ("quads", quads())] {
        for transform in [Transform2D::identity(), turned] {
            for fill_rule in [PathFillRule::NonZero, PathFillRule::EvenOdd] {
                for corner in [[0, 0], [7, -3], [-5, 11]] {
                    let shape = Shape {
                        outline: (&path).into(),
                        fill_rule,
                        place: CanvasTransform::from(transform).cropped_at(corner),
                    };
                    assert_matches_the_reference(&shape, name);
                }
            }
        }
    }
}

#[test]
fn a_rounded_rect_has_true_circles() {
    let rounded = RoundedOutline {
        rect: [2.0, 3.0, 35.0, 31.0],
        radii: [9.0; 4],
        radii_down: [9.0; 4],
        has_cubic_corners: false,
        is_stroked: false,
    };
    let path = PathData::rect(rounded.rect);
    let shape = Shape {
        outline: Outline::new(&path, Some(rounded)),
        fill_rule: PathFillRule::NonZero,
        place: Transform2D::identity().into(),
    };
    assert!(
        contours(&shape)[0]
            .iter()
            .any(|side| matches!(side, Segment::Arc(_)))
    );
    assert_matches_the_reference(&shape, "rounded rect");
}

#[test]
fn only_the_asked_rows_are_drawn_and_as_without_the_cut() {
    let path = ring();
    let shape = Shape {
        outline: (&path).into(),
        fill_rule: PathFillRule::EvenOdd,
        place: Transform2D::identity().into(),
    };
    let whole = mask_of(&shape, Passes::One(2), None);
    let cut = mask_of(&shape, Passes::One(2), Some((9, 21)));
    let row = SIZE[0] as usize;
    assert_eq!(cut[9 * row..21 * row], whole[9 * row..21 * row]);
    assert!(
        cut[..9 * row]
            .iter()
            .chain(&cut[21 * row..])
            .all(|c| *c == 0)
    );
}

#[test]
fn a_mean_rounds_to_the_nearest_byte() {
    let of_pass = |pass: usize| {
        [
            [0, 1, 255, 10],
            [0, 0, 255, 10],
            [0, 1, 255, 11],
            [0, 0, 254, 11],
        ][pass]
    };
    assert_eq!(Passes::Mean.mean(of_pass), [0, 1, 255, 11]);
    assert_eq!(Passes::One(3).mean(of_pass), [0, 0, 254, 11]);
}
