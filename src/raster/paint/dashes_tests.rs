use super::*;

/// The ends of each dash, from the outline of `path`.
fn ends(path: &Path, pattern: &[f32]) -> Vec<[f32; 4]> {
    let budget = RequestMemoryBudget::new(1 << 24);
    let (dashes, _res) = dashes_of(path, pattern, &budget).unwrap().unwrap();
    let mut out: Vec<[f32; 4]> = Vec::new();
    for segment in dashes.segments() {
        match segment {
            PathSegment::MoveTo(p) => out.push([p.x, p.y, p.x, p.y]),
            PathSegment::LineTo(p) | PathSegment::QuadTo(_, p) | PathSegment::CubicTo(_, _, p) => {
                out.last_mut().unwrap()[2..].copy_from_slice(&[p.x, p.y]);
            }
            PathSegment::Close => {}
        }
    }
    out
}

fn line(length: f32) -> Path {
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 0.0);
    pb.line_to(length, 0.0);
    pb.finish().unwrap()
}

/// Where the dashes of a line start and end.
fn along(length: f32, pattern: &[f32]) -> Vec<[f32; 2]> {
    let ends = ends(&line(length), pattern);
    ends.iter().map(|end| [end[0], end[2]]).collect()
}

fn assert_near<const N: usize>(got: &[[f32; N]], want: &[[f32; N]]) {
    let is_near = got.len() == want.len()
        && got
            .iter()
            .flatten()
            .zip(want.iter().flatten())
            .all(|(a, b)| (a - b).abs() < 0.006);
    assert!(is_near, "{got:?} is not {want:?}");
}

#[test]
fn lines_hold_whole_patterns_as_in_real_files() {
    // Carbon 1785:1759, 1785:1800 and the round caps of 389:13504, whose line leaves them out.
    assert_near(
        &along(12.0, &[2.0, 2.0]),
        &[[0.0, 1.0], [3.0, 5.0], [7.0, 9.0], [11.0, 12.0]],
    );
    assert_near(&along(2.0, &[2.0, 2.0]), &[[0.0, 0.5], [1.5, 2.0]]);
    let dots = along(156.0, &[0.05, 8.0]);
    assert_eq!(dots.len(), 20);
    assert_near(&dots[1..2], &[[8.185, 8.236]]);
}

#[test]
fn a_single_number_counts_as_one_pattern_and_may_end_in_a_gap() {
    // The straight sides of the oracle's cell dash-round8.
    assert_near(
        &along(40.0, &[8.0]),
        &[[0.0, 4.0], [12.0, 20.0], [28.0, 36.0]],
    );
    assert_near(
        &along(32.0, &[8.0]),
        &[[0.0, 4.0], [12.0, 20.0], [28.0, 32.0]],
    );
}

#[test]
fn half_dashes_that_meet_at_a_vertex_are_one_line() {
    let square = PathBuilder::from_rect(tiny_skia::Rect::from_xywh(0.0, 0.0, 30.0, 30.0).unwrap());
    let got = ends(&square, &[10.0, 5.0]);
    assert_eq!(got.len(), 8);
    assert_near(&got[1..2], &[[25.0, 0.0, 30.0, 5.0]]);
    assert_near(&got[7..], &[[0.0, 5.0, 5.0, 0.0]]);
}

#[test]
fn a_corner_fits_its_own_length() {
    // Material 3 53923:27888: an arc of 5 px holds one pattern of 15, so half a dash is 30 degrees.
    let (r, k) = (5.0_f32, 5.0 * 0.552_284_8);
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, r);
    pb.cubic_to(0.0, r - k, r - k, 0.0, r, 0.0);
    let got = ends(&pb.finish().unwrap(), &[10.0, 5.0]);
    let (far, near) = (r - r * 30_f32.to_radians().cos(), r * 0.5);
    assert_near(&got, &[[0.0, r, far, near], [near, far, r, 0.0]]);
}

#[test]
fn zeros_are_dropped_from_a_pattern() {
    // The oracle's cells dp0-8 and dp20-0.
    assert_eq!(along(96.0, &[0.0, 8.0]), along(96.0, &[8.0]));
    assert_near(
        &along(96.0, &[20.0, 0.0]),
        &[[0.0, 9.6], [28.8, 48.0], [67.2, 86.4]],
    );
    assert_near(&along(20.0, &[0.0, 0.0]), &[[0.0, 20.0]]);
}

#[test]
fn a_corner_shorter_than_a_dash_is_whole() {
    let corners = |radius: f32, pattern: &[f32]| {
        let radii = crate::ir::CornerRadii::uniform(radius);
        let path = crate::raster::build_rounded_rect_path(80.0, 80.0, radii, 0.0).unwrap();
        ends(&path, pattern).len()
    };
    // Four sides of 72 px hold five patterns each, so five dashes, whose halves at the corners are one line.
    assert_eq!(corners(4.0, &[10.0, 6.0]), 4 * 4 + 4);
    // An arc of 15.7 px is longer than a dash and has a gap of its own.
    assert_eq!(corners(10.0, &[10.0, 6.0]), 4 * 3 + 8);
}

#[test]
fn too_many_dashes_are_an_error() {
    let budget = RequestMemoryBudget::new(1 << 24);
    let error = dashes_of(&line(1.0e7), &[1.0, 1.0], &budget).unwrap_err();
    let is_limit = matches!(
        error,
        DesignError::LimitExceeded {
            limit: "stroke_dash_segments",
            ..
        }
    );
    assert!(is_limit, "{error:?}");
}

/// The connectors umcode 6:197 and 6:203, whose dashes Figma stores.
#[test]
fn dashes_on_a_curve_end_where_figma_measures_them() {
    let curve = |[x1, y1, x2, y2, x, y]: [f32; 6]| {
        let mut pb = PathBuilder::new();
        pb.move_to(0.0, 0.0);
        pb.cubic_to(x1, y1, x2, y2, x, y);
        pb.finish().unwrap()
    };
    let flat = ends(&curve([48.0, 0.0, 48.0, 66.0, 96.0, 66.0]), &[5.0, 4.0]);
    assert_eq!(flat.len(), 15);
    for (at, want) in [
        (0, [0.0, 0.0, 2.4501, 0.0586]),
        (1, [6.2991, 0.4022, 11.0441, 1.2958]),
        (5, [35.7943, 17.3748, 38.9471, 21.0464]),
        (14, [93.5499, 65.9414, 96.0, 66.0]),
    ] {
        let near = flat[at].iter().zip(want).all(|(a, b)| (a - b).abs() < 2e-4);
        assert!(near, "{at}: {:?} is not {want:?}", flat[at]);
    }
    let steep = ends(&curve([48.0, 0.0, 48.0, 115.0, 96.0, 115.0]), &[3.0, 4.0]);
    assert_eq!(steep.len(), 24);
}
