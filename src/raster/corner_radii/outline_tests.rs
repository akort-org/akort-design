use tiny_skia::{Path, PathBuilder, PathSegment};

use super::*;
use crate::raster::geometry::build_rounded_rect_path;

type Point = [f32; 2];
/// Its end points and handles in path order.
type Cubic = [Point; 4];

/// One outline that Figma stores: node, `[w, h]`, radii, smoothing, and the points of its first cubics.
struct Stored {
    node: &'static str,
    size: [f32; 2],
    radii: [f32; 4],
    smoothing: f32,
    corners: &'static [&'static [Point]],
}

const STORED: [Stored; 6] = [
    Stored {
        node: "52069:23913",
        size: [80.0, 426.0],
        radii: [5.0; 4],
        smoothing: 0.5,
        corners: &[&[
            [0.0, 7.50001],
            [0.0, 5.17030],
            [0.0, 4.00544],
            [0.38060, 3.08658],
            [0.88807, 1.86144],
            [1.86144, 0.88807],
            [3.08658, 0.38060],
            [4.00544, 0.0],
            [5.17029, 0.0],
            [7.5, 0.0],
        ]],
    },
    Stored {
        node: "58548:7184",
        size: [210.0, 96.0],
        radii: [20.0; 4],
        smoothing: 0.48,
        corners: &[&[
            [0.0, 29.6],
            [0.0, 20.65653],
            [0.0, 16.1848],
            [1.40447, 12.63751],
            [3.43740, 7.50291],
            [7.50291, 3.43740],
            [12.63751, 1.40447],
            [16.1848, 0.0],
            [20.65653, 0.0],
            [29.6, 0.0],
        ]],
    },
    Stored {
        node: "58548:7190",
        size: [210.0, 96.0],
        radii: [32.0; 4],
        smoothing: 0.48,
        corners: &[&[
            [0.0, 47.36],
            [0.0, 33.05045],
            [0.0, 25.89567],
            [2.24715, 20.22001],
            [5.49984, 12.00466],
            [12.00466, 5.49984],
            [20.22001, 2.24715],
            [25.89567, 0.0],
            [33.05045, 0.0],
            [47.36, 0.0],
        ]],
    },
    // The left corners take up the short side, and a smoothing of 1 leaves no arc on the right.
    Stored {
        node: "57994:15753",
        size: [81.0, 32.0],
        radii: [16.0, 4.0, 4.0, 16.0],
        smoothing: 1.0,
        corners: &[
            &[[0.0, 16.0], [0.0, 7.16344], [7.16344, 0.0], [16.0, 0.0]],
            &[
                [73.0, 0.0],
                [76.77123, 0.0],
                [78.65685, 0.0],
                [79.82843, 1.17157],
                [81.0, 2.34315],
                [81.0, 4.22876],
                [81.0, 8.0],
            ],
        ],
    },
    // A pill, which Figma does not smooth.
    Stored {
        node: "57547:2592",
        size: [96.0, 424.0],
        radii: [96.0; 4],
        smoothing: 0.5,
        corners: &[&[
            [0.0, 47.99999],
            [0.0, 21.49032],
            [21.49033, 0.0],
            [48.0, 0.0],
        ]],
    },
    Stored {
        node: "58548:7196",
        size: [210.0, 96.0],
        radii: [1000.0; 4],
        smoothing: 0.48,
        corners: &[&[[0.0, 48.0], [0.0, 21.49033], [21.49033, 0.0], [48.0, 0.0]]],
    },
];

fn corner_radii([top_left, top_right, bottom_right, bottom_left]: [f32; 4]) -> CornerRadii {
    CornerRadii {
        top_left,
        top_right,
        bottom_right,
        bottom_left,
    }
}

fn cubics_of(path: &Path) -> Vec<Cubic> {
    let (mut cubics, mut from) = (Vec::new(), [0.0; 2]);
    for segment in path.segments() {
        match segment {
            PathSegment::MoveTo(to) | PathSegment::LineTo(to) => from = [to.x, to.y],
            PathSegment::CubicTo(a, b, to) => {
                cubics.push([from, [a.x, a.y], [b.x, b.y], [to.x, to.y]]);
                from = [to.x, to.y];
            }
            PathSegment::QuadTo(..) => panic!("an outline has no quads"),
            PathSegment::Close => {}
        }
    }
    cubics
}

/// The largest distance along one axis between the points of `want` and those of its nearest cubic.
fn error_of(cubics: &[Cubic], want: Cubic) -> f32 {
    let distance = |got: &Cubic| {
        let pairs = got.iter().flatten().zip(want.iter().flatten());
        pairs.map(|(g, w)| (g - w).abs()).fold(0.0, f32::max)
    };
    cubics.iter().map(distance).fold(f32::INFINITY, f32::min)
}

#[test]
fn an_outline_has_the_control_points_that_figma_stores() {
    for stored in STORED {
        let [w, h] = stored.size;
        let radii = corner_radii(stored.radii);
        let path = build_rounded_rect_path(w, h, radii, stored.smoothing).unwrap();
        let cubics = cubics_of(&path);
        let mut corners = 0;
        for points in stored.corners {
            for four in points.windows(4).step_by(3) {
                let want: Cubic = four.try_into().unwrap();
                // The shapes are symmetric from top to bottom, so the lower corners are checked too.
                let below = [3, 2, 1, 0].map(|i: usize| [want[i][0], h - want[i][1]]);
                for cubic in [want, below] {
                    let error = error_of(&cubics, cubic);
                    assert!(
                        error <= 1e-4,
                        "{}: {cubic:?} is off by {error}",
                        stored.node
                    );
                    corners += 1;
                }
            }
        }
        let is_equal = stored.radii == [stored.radii[0]; 4];
        let sides = if is_equal { 2 } else { 1 };
        assert_eq!(cubics.len(), corners * sides, "{}", stored.node);
        for [a, b, c, d] in cubics.clone().into_iter().filter(|_| is_equal) {
            let mirrored = [d, c, b, a].map(|[x, y]| [w - x, y]);
            assert!(error_of(&cubics, mirrored) <= 1e-4, "{}", stored.node);
        }
    }
}

#[test]
fn both_starts_give_the_same_corners() {
    let radii = [20.0, 4.0, 0.0, 10.0];
    let outline = |start| {
        let mut pb = PathBuilder::new();
        let shape = RoundedBox {
            rect: [3.0, -2.0, 80.0, 60.0],
            rx: radii,
            ry: radii,
            smoothing: [0.6; 4],
        };
        shape.push_to(&mut pb, start);
        pb.finish().unwrap()
    };
    let (top, left) = (outline(OutlineStart::Top), outline(OutlineStart::Left));
    assert_eq!(cubics_of(&top).len(), 9);
    let mut turned = cubics_of(&left);
    turned.rotate_left(3);
    assert_eq!(cubics_of(&top), turned);
    let start = |path: &Path| match path.segments().next() {
        Some(PathSegment::MoveTo(p)) => [p.x, p.y],
        other => panic!("no start: {other:?}"),
    };
    assert!((start(&top)[0] - 33.0).abs() < 1e-4 && start(&top)[1] == -2.0);
    assert!((start(&left)[1] - 28.0).abs() < 1e-4 && start(&left)[0] == 3.0);
}

#[test]
fn smoothing_keeps_to_its_own_half_of_the_short_side() {
    for (size, radii, smoothing, want) in [
        ([100.0, 60.0], [10.0; 4], 0.5, [0.5; 4]),
        ([100.0, 60.0], [20.0; 4], 0.8, [0.5; 4]),
        ([100.0, 60.0], [30.0; 4], 0.8, [0.0; 4]),
        (
            [100.0, 60.0],
            [10.0, 0.0, 24.0, 30.0],
            3.0,
            [1.0, 0.0, 0.25, 0.0],
        ),
        // An arc longer than half the side leaves its neighbours less.
        (
            [40.0, 100.0],
            [30.0, 5.0, 8.0, 0.0],
            1.0,
            [0.0, 1.0, 1.0, 0.0],
        ),
        (
            [40.0, 100.0],
            [30.0, 8.0, 8.0, 0.0],
            1.0,
            [0.0, 0.25, 1.0, 0.0],
        ),
        ([100.0, 60.0], [10.0; 4], -1.0, [0.0; 4]),
        ([100.0, 60.0], [10.0; 4], f32::NAN, [0.0; 4]),
    ] {
        let got = fit_smoothing(size, radii, radii, [smoothing; 4]);
        let close = got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-5);
        assert!(close, "{size:?} {radii:?} {smoothing}: {got:?}");
    }
}

#[test]
fn elliptical_corners_are_stretched_round_ones() {
    let outline = |rect, rx, ry| {
        let mut pb = PathBuilder::new();
        let shape = RoundedBox {
            rect,
            rx,
            ry,
            smoothing: [0.5; 4],
        };
        shape.push_to(&mut pb, OutlineStart::Top);
        cubics_of(&pb.finish().unwrap())
    };
    let round = outline([0.0, 0.0, 80.0, 80.0], [10.0; 4], [10.0; 4]);
    let oval = outline([0.0, 0.0, 80.0, 160.0], [10.0; 4], [20.0; 4]);
    assert_eq!(round.len(), 12);
    for (oval, round) in oval.iter().flatten().zip(round.iter().flatten()) {
        let want = [round[0], round[1] * 2.0];
        let close = oval.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-4);
        assert!(close, "{oval:?} != {want:?}");
    }
}
